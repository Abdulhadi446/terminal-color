//! CPU fluid solver: Jos Stam "Stable Fluids" with the exact pass order of
//! Pavel Dobryakov's WebGL demo.
//!
//! ## Layout
//!
//! Every field is a flat, row-major `Vec<f32>`, double buffered and ping-ponged
//! with `std::mem::swap`. Velocity is stored **interleaved** (`[u, v]` per
//! cell) and dye **interleaved** (`[r, g, b]` per cell): every advection step
//! bilinearly reads all components at the same four taps, so interleaving keeps
//! each tap inside one cache line instead of touching two (or three) separate
//! planes. The single-component passes (curl, divergence, Jacobi) walk the
//! buffer sequentially, so the doubled stride there is bandwidth-neutral.
//!
//! Every pass is a rayon `par_chunks_mut` over rows (one row per task) and none
//! of them allocates.
//!
//! ## Units
//!
//! Velocity is stored in *normalised field widths per second*: `1.0` means
//! "crosses the whole field in one second". That keeps texel-size factors out
//! of the solver, so the motion feels identical at 32 and at 512 resolution.

use rand::Rng;
use rayon::prelude::*;

/// Jacobi pressure iterations per frame (same as the WebGL version).
pub const PRESSURE_ITERATIONS: usize = 20;
/// Hard clamp on velocity: the projection can overshoot on huge splats.
pub const VELOCITY_LIMIT: f32 = 8.0;
/// Dye clamp; the display saturates at 1.0 anyway, this only stops runaway.
pub const DYE_LIMIT: f32 = 4.0;

/// Tunables exposed by the UI, defaults match the original demo.
#[derive(Clone, Copy, Debug)]
pub struct Params {
    pub density_diffusion: f32,
    pub velocity_diffusion: f32,
    pub pressure: f32,
    pub vorticity: f32,
    pub splat_radius: f32,
    pub shading: bool,
    pub colorful: bool,
    pub bloom: bool,
    pub paused: bool,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            density_diffusion: 1.0,
            velocity_diffusion: 0.2,
            pressure: 0.8,
            vorticity: 30.0,
            splat_radius: 0.25,
            shading: true,
            colorful: true,
            bloom: true,
            paused: false,
        }
    }
}

#[inline(always)]
fn clamp_finite(v: f32, limit: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-limit, limit)
    } else {
        0.0
    }
}

#[inline(always)]
fn clamp01_finite(v: f32, limit: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, limit)
    } else {
        0.0
    }
}

/// Bilinear sample of the interleaved velocity plane.
/// `x`/`y` are cell-index space (integer == cell centre), clamp-to-edge.
#[inline(always)]
fn sample_vel(src: &[f32], w: usize, h: usize, x: f32, y: f32) -> (f32, f32) {
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let x0 = x as usize;
    let y0 = y as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = x - x0 as f32;
    let ty = y - y0 as f32;
    let i00 = (y0 * w + x0) * 2;
    let i10 = (y0 * w + x1) * 2;
    let i01 = (y1 * w + x0) * 2;
    let i11 = (y1 * w + x1) * 2;
    let u = (src[i00] * (1.0 - tx) + src[i10] * tx) * (1.0 - ty)
        + (src[i01] * (1.0 - tx) + src[i11] * tx) * ty;
    let v = (src[i00 + 1] * (1.0 - tx) + src[i10 + 1] * tx) * (1.0 - ty)
        + (src[i01 + 1] * (1.0 - tx) + src[i11 + 1] * tx) * ty;
    (u, v)
}

/// Bilinear sample of the interleaved dye plane, clamp-to-edge.
#[inline(always)]
fn sample_dye(src: &[f32], w: usize, h: usize, x: f32, y: f32) -> [f32; 3] {
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let x0 = x as usize;
    let y0 = y as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = x - x0 as f32;
    let ty = y - y0 as f32;
    let i00 = (y0 * w + x0) * 3;
    let i10 = (y0 * w + x1) * 3;
    let i01 = (y1 * w + x0) * 3;
    let i11 = (y1 * w + x1) * 3;
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        out[c] = (src[i00 + c] * (1.0 - tx) + src[i10 + c] * tx) * (1.0 - ty)
            + (src[i01 + c] * (1.0 - tx) + src[i11 + c] * tx) * ty;
    }
    out
}

pub struct Sim {
    /// Velocity grid width / height (square).
    pub w: usize,
    pub h: usize,
    /// Dye grid width / height (2x the velocity grid).
    pub dw: usize,
    pub dh: usize,
    /// Render aspect (width / height of the character grid in pixels); used to
    /// keep splats round on screen instead of smeared across the wide grid.
    pub aspect: f32,

    vel: Vec<f32>,
    vel_tmp: Vec<f32>,
    dye: Vec<f32>,
    dye_tmp: Vec<f32>,
    curl: Vec<f32>,
    div: Vec<f32>,
    pressure: Vec<f32>,
    pressure_tmp: Vec<f32>,
}

impl Sim {
    pub fn new(res: usize, aspect: f32) -> Self {
        let w = res.max(8);
        let h = w;
        let dw = w * 2;
        let dh = h * 2;
        Self {
            w,
            h,
            dw,
            dh,
            aspect,
            vel: vec![0.0; w * h * 2],
            vel_tmp: vec![0.0; w * h * 2],
            dye: vec![0.0; dw * dh * 3],
            dye_tmp: vec![0.0; dw * dh * 3],
            curl: vec![0.0; w * h],
            div: vec![0.0; w * h],
            pressure: vec![0.0; w * h],
            pressure_tmp: vec![0.0; w * h],
        }
    }

    /// Read-only view of the dye field for the renderer.
    #[inline]
    pub fn dye(&self) -> &[f32] {
        &self.dye
    }

    /// One simulation step, in the same order as the WebGL demo.
    pub fn step(&mut self, dt: f32, p: &Params) {
        self.curl_pass();
        self.vorticity_pass(dt, p.vorticity);
        self.div_pass();

        // Pressure: keep `pressure` (0.8) of the previous solution, then Jacobi.
        for v in self.pressure.iter_mut() {
            *v *= p.pressure;
        }
        self.pressure_iter_pass();

        self.grad_sub_pass();
        self.advect_velocity(dt, p.velocity_diffusion);
        self.advect_dye(dt, p.density_diffusion);
    }

    /// Curl of the velocity field (scalar, per velocity cell).
    fn curl_pass(&mut self) {
        let (w, h) = (self.w, self.h);
        let vel = &self.vel;
        self.curl.par_chunks_mut(w).enumerate().for_each(|(j, row)| {
            let jm = j.saturating_sub(1);
            let jp = (j + 1).min(h - 1);
            for (i, out) in row.iter_mut().enumerate() {
                let im = i.saturating_sub(1);
                let ip = (i + 1).min(w - 1);
                let u_t = vel[(jm * w + i) * 2];
                let u_b = vel[(jp * w + i) * 2];
                let v_l = vel[(j * w + im) * 2 + 1];
                let v_r = vel[(j * w + ip) * 2 + 1];
                *out = 0.5 * ((u_b - u_t) - (v_r - v_l));
            }
        });
    }

    /// Vorticity confinement: push the velocity along the curl gradient so the
    /// small swirls do not get eaten by the advection step.
    fn vorticity_pass(&mut self, dt: f32, strength: f32) {
        let (w, h) = (self.w, self.h);
        let curl = &self.curl;
        let vel = &mut self.vel;
        vel.par_chunks_mut(w * 2).enumerate().for_each(|(j, row)| {
            let jm = j.saturating_sub(1);
            let jp = (j + 1).min(h - 1);
            for (i, cell) in row.chunks_mut(2).enumerate() {
                let im = i.saturating_sub(1);
                let ip = (i + 1).min(w - 1);
                let c = curl[j * w + i];
                let c_t = curl[jm * w + i].abs();
                let c_b = curl[jp * w + i].abs();
                let c_l = curl[j * w + im].abs();
                let c_r = curl[j * w + ip].abs();

                // Force = normalize(grad |curl|) rotated 90 degrees, times curl.
                let mut fx = 0.5 * (c_t - c_b);
                let mut fy = 0.5 * (c_r - c_l);
                let len = (fx * fx + fy * fy).sqrt() + 1e-4;
                let s = strength * c * dt / len;
                fx *= s;
                fy *= s;

                cell[0] = clamp_finite(cell[0] + fx, VELOCITY_LIMIT);
                cell[1] = clamp_finite(cell[1] + fy, VELOCITY_LIMIT);
            }
        });
    }

    /// Divergence with reflective (no-flow) walls: outside samples mirror the
    /// boundary cell with the opposite sign, which keeps the fluid in the box.
    fn div_pass(&mut self) {
        let (w, h) = (self.w, self.h);
        let vel = &self.vel;
        self.div.par_chunks_mut(w).enumerate().for_each(|(j, row)| {
            for (i, out) in row.iter_mut().enumerate() {
                let idx = (j * w + i) * 2;
                let u_c = vel[idx];
                let v_c = vel[idx + 1];
                let u_l = if i == 0 { -u_c } else { vel[idx - 2] };
                let u_r = if i + 1 == w { -u_c } else { vel[idx + 2] };
                let v_t = if j == 0 { -v_c } else { vel[idx - w * 2 + 1] };
                let v_b = if j + 1 == h { -v_c } else { vel[idx + w * 2 + 1] };
                *out = 0.5 * ((u_r - u_l) + (v_b - v_t));
            }
        });
    }

    /// Jacobi iterations of the pressure Poisson equation, ping-pong buffers.
    fn pressure_iter_pass(&mut self) {
        let (w, h) = (self.w, self.h);
        let div = &self.div;
        for _ in 0..PRESSURE_ITERATIONS {
            {
                let src = &self.pressure;
                let dst = &mut self.pressure_tmp;
                dst.par_chunks_mut(w).enumerate().for_each(|(j, row)| {
                    let jm = j.saturating_sub(1);
                    let jp = (j + 1).min(h - 1);
                    for (i, out) in row.iter_mut().enumerate() {
                        let im = i.saturating_sub(1);
                        let ip = (i + 1).min(w - 1);
                        *out = (src[j * w + im] + src[j * w + ip] + src[jm * w + i]
                            + src[jp * w + i]
                            - div[j * w + i])
                            * 0.25;
                    }
                });
            }
            std::mem::swap(&mut self.pressure, &mut self.pressure_tmp);
        }
    }

    /// Projection: subtract the pressure gradient, leaving a divergence-free
    /// velocity field.
    fn grad_sub_pass(&mut self) {
        let (w, h) = (self.w, self.h);
        let p = &self.pressure;
        self.vel
            .par_chunks_mut(w * 2)
            .enumerate()
            .for_each(|(j, row)| {
                let jm = j.saturating_sub(1);
                let jp = (j + 1).min(h - 1);
                for (i, cell) in row.chunks_mut(2).enumerate() {
                    let im = i.saturating_sub(1);
                    let ip = (i + 1).min(w - 1);
                    let u = cell[0] - (p[j * w + ip] - p[j * w + im]);
                    let v = cell[1] - (p[jp * w + i] - p[jm * w + i]);
                    cell[0] = clamp_finite(u, VELOCITY_LIMIT);
                    cell[1] = clamp_finite(v, VELOCITY_LIMIT);
                }
            });
    }

    /// Semi-Lagrangian self-advection of velocity.
    fn advect_velocity(&mut self, dt: f32, dissipation: f32) {
        let (w, h) = (self.w, self.h);
        let decay = 1.0 + dissipation * dt;
        let src = &self.vel;
        let dst = &mut self.vel_tmp;
        dst.par_chunks_mut(w * 2).enumerate().for_each(|(j, row)| {
            for (i, cell) in row.chunks_mut(2).enumerate() {
                let u = src[(j * w + i) * 2];
                let v = src[(j * w + i) * 2 + 1];
                let x = i as f32 - dt * u * w as f32;
                let y = j as f32 - dt * v * h as f32;
                let (su, sv) = sample_vel(src, w, h, x, y);
                cell[0] = clamp_finite(su / decay, VELOCITY_LIMIT);
                cell[1] = clamp_finite(sv / decay, VELOCITY_LIMIT);
            }
        });
        std::mem::swap(&mut self.vel, &mut self.vel_tmp);
    }

    /// Semi-Lagrangian advection of dye, using the already-advected velocity.
    fn advect_dye(&mut self, dt: f32, dissipation: f32) {
        let (w, h, dw, dh) = (self.w, self.h, self.dw, self.dh);
        let decay = 1.0 + dissipation * dt;
        let vel = &self.vel;
        let src = &self.dye;
        let dst = &mut self.dye_tmp;
        dst.par_chunks_mut(dw * 3).enumerate().for_each(|(j, row)| {
            for (i, px) in row.chunks_mut(3).enumerate() {
                // Sample the (coarser) velocity at this dye cell's position.
                let x = (i as f32 + 0.5) * w as f32 / dw as f32 - 0.5;
                let y = (j as f32 + 0.5) * h as f32 / dh as f32 - 0.5;
                let (u, v) = sample_vel(vel, w, h, x, y);
                let sx = i as f32 - dt * u * dw as f32;
                let sy = j as f32 - dt * v * dh as f32;
                let c = sample_dye(src, dw, dh, sx, sy);
                px[0] = clamp01_finite(c[0] / decay, DYE_LIMIT);
                px[1] = clamp01_finite(c[1] / decay, DYE_LIMIT);
                px[2] = clamp01_finite(c[2] / decay, DYE_LIMIT);
            }
        });
        std::mem::swap(&mut self.dye, &mut self.dye_tmp);
    }

    /// Gaussian splat of velocity + dye. `radius` is the raw UI parameter
    /// (0.25 == the original's SPLAT_RADIUS), `aspect` keeps it circular.
    pub fn splat(&mut self, x: f32, y: f32, dx: f32, dy: f32, color: [f32; 3], radius: f32) {
        let r = (radius / 100.0).max(1e-5);
        let reach = (r * 3.0).sqrt(); // e^-3 cutoff
        let a = self.aspect.clamp(0.2, 8.0);

        // --- dye (fine grid)
        let (dw, dh) = (self.dw, self.dh);
        let cx = x * dw as f32;
        let cy = y * dh as f32;
        let rx = (reach / a * dw as f32).ceil() as isize + 1;
        let ry = (reach * dh as f32).ceil() as isize + 1;
        let i0 = (cx as isize - rx).max(0) as usize;
        let i1 = ((cx as isize + rx) as usize).min(dw - 1);
        let j0 = (cy as isize - ry).max(0) as usize;
        let j1 = ((cy as isize + ry) as usize).min(dh - 1);
        for j in j0..=j1 {
            let ny = (j as f32 + 0.5 - cy) / dh as f32;
            let ny2 = ny * ny;
            for i in i0..=i1 {
                let nx = (i as f32 + 0.5 - cx) / dw as f32;
                let d = (nx * a) * (nx * a) + ny2;
                let g = (-d / r).exp();
                let o = (j * dw + i) * 3;
                self.dye[o] = clamp01_finite(self.dye[o] + color[0] * g, DYE_LIMIT);
                self.dye[o + 1] = clamp01_finite(self.dye[o + 1] + color[1] * g, DYE_LIMIT);
                self.dye[o + 2] = clamp01_finite(self.dye[o + 2] + color[2] * g, DYE_LIMIT);
            }
        }

        // --- velocity (coarse grid)
        let (w, h) = (self.w, self.h);
        let cx = x * w as f32;
        let cy = y * h as f32;
        let rx = (reach / a * w as f32).ceil() as isize + 1;
        let ry = (reach * h as f32).ceil() as isize + 1;
        let i0 = (cx as isize - rx).max(0) as usize;
        let i1 = ((cx as isize + rx) as usize).min(w - 1);
        let j0 = (cy as isize - ry).max(0) as usize;
        let j1 = ((cy as isize + ry) as usize).min(h - 1);
        for j in j0..=j1 {
            let ny = (j as f32 + 0.5 - cy) / h as f32;
            let ny2 = ny * ny;
            for i in i0..=i1 {
                let nx = (i as f32 + 0.5 - cx) / w as f32;
                let d = (nx * a) * (nx * a) + ny2;
                let g = (-d / r).exp();
                let o = (j * w + i) * 2;
                self.vel[o] = clamp_finite(self.vel[o] + dx * g, VELOCITY_LIMIT);
                self.vel[o + 1] = clamp_finite(self.vel[o + 1] + dy * g, VELOCITY_LIMIT);
            }
        }
    }

    /// A handful of random splats, used at startup and on `r`.
    pub fn multiple_splats(&mut self, count: usize, rng: &mut impl Rng, hue: f32) {
        for _ in 0..count {
            let x = rng.gen_range(0.15..0.85);
            let y = rng.gen_range(0.15..0.85);
            let ang = rng.gen_range(0.0..std::f32::consts::TAU);
            let s = rng.gen_range(0.6..2.6);
            let color = crate::color::splat_color(rng, hue);
            self.splat(x, y, ang.cos() * s, ang.sin() * s, color, 0.25);
        }
    }

    /// Resample the current state into a differently sized grid so a resolution
    /// change does not wipe the screen.
    pub fn adopt(&mut self, old: &Sim) {
        let (w, h, dw, dh) = (self.w, self.h, self.dw, self.dh);
        let (ow, oh, odw, odh) = (old.w, old.h, old.dw, old.dh);

        let src = &old.vel;
        self.vel
            .par_chunks_mut(w * 2)
            .enumerate()
            .for_each(|(j, row)| {
                let y = (j as f32 + 0.5) * oh as f32 / h as f32 - 0.5;
                for (i, cell) in row.chunks_mut(2).enumerate() {
                    let x = (i as f32 + 0.5) * ow as f32 / w as f32 - 0.5;
                    let (u, v) = sample_vel(src, ow, oh, x, y);
                    cell[0] = u;
                    cell[1] = v;
                }
            });

        let src = &old.dye;
        self.dye
            .par_chunks_mut(dw * 3)
            .enumerate()
            .for_each(|(j, row)| {
                let y = (j as f32 + 0.5) * odh as f32 / dh as f32 - 0.5;
                for (i, px) in row.chunks_mut(3).enumerate() {
                    let x = (i as f32 + 0.5) * odw as f32 / dw as f32 - 0.5;
                    let c = sample_dye(src, odw, odh, x, y);
                    px[0] = c[0];
                    px[1] = c[1];
                    px[2] = c[2];
                }
            });
    }

    /// Diagnostics for `--bench` and the sanity check after a res change.
    pub fn max_velocity(&self) -> f32 {
        self.vel
            .par_iter()
            .fold(|| 0.0f32, |a, &b| a.max(b.abs()))
            .reduce(|| 0.0, f32::max)
    }

    /// Count of non-finite samples in velocity + dye (should stay 0).
    pub fn non_finite(&self) -> usize {
        let v = self.vel.par_iter().filter(|x| !x.is_finite()).count();
        let d = self.dye.par_iter().filter(|x| !x.is_finite()).count();
        v + d
    }
}
