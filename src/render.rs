//! Terminal renderer.
//!
//! Pipeline per frame:
//! 1. `resample`  - bilinear dye -> `cols x rows*2` pixel buffer (parallel rows)
//! 2. `bloom`     - downsample bright pixels, two separable gaussian blurs
//! 3. `shade`     - fake lighting + bloom + 8-bit conversion (parallel rows)
//! 4. `build`     - truecolor escapes + "▀" into one reusable `Vec<u8>`
//!
//! Steps 1-3 are pure float work and run on all cores; step 4 is the only
//! serial part (it writes a single ordered byte buffer) and it costs one
//! compare per cell for the colour-change detection.
//!
//! The escape writer only emits a colour when it actually changed, and it never
//! formats numbers with `format!` (see `color::push_u8`).

use rayon::prelude::*;

use crate::color::{push_colors, push_usize, to_u8, tonemap};
use crate::sim::Sim;

/// z component of the fake normal used for shading. Small value == the gradient
/// dominates, which is what gives the fluid its lit, glossy look.
const SHADING_Z: f32 = 0.02;
const BLOOM_THRESHOLD: f32 = 0.55;
const BLOOM_STRENGTH: f32 = 0.65;
/// 5-tap gaussian, applied horizontally then vertically.
const BLUR: [f32; 5] = [0.0625, 0.25, 0.375, 0.25, 0.0625];

/// U+2580 UPPER HALF BLOCK, fg = top pixel, bg = bottom pixel.
const HALF_BLOCK: &[u8] = b"\xE2\x96\x80";

/// Bilinear sample of an interleaved RGB plane (clamp-to-edge).
#[inline(always)]
fn sample_rgb(src: &[f32], w: usize, h: usize, x: f32, y: f32) -> [f32; 3] {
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

/// One line of a text overlay.
struct Line {
    text: String,
    color: [u8; 3],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Align {
    TopRight,
    BottomLeft,
}

/// A small text panel drawn on top of the fluid. Buffers are reused between
/// frames: `begin()` + `line()` + `write!` never reallocates after warm-up.
pub struct TextBlock {
    pub enabled: bool,
    align: Align,
    lines: Vec<Line>,
    count: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl TextBlock {
    fn new(align: Align) -> Self {
        Self {
            enabled: true,
            align,
            lines: Vec::new(),
            count: 0,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        }
    }

    pub fn begin(&mut self) {
        self.count = 0;
    }

    /// Start a new line with `color`; write the content into the returned String.
    pub fn line(&mut self, color: [u8; 3]) -> &mut String {
        if self.count == self.lines.len() {
            self.lines.push(Line {
                text: String::with_capacity(48),
                color,
            });
        }
        let l = &mut self.lines[self.count];
        l.text.clear();
        l.color = color;
        self.count += 1;
        &mut l.text
    }

    fn layout(&mut self, cols: usize, rows: usize) {
        if !self.enabled || self.count == 0 {
            self.w = 0;
            self.h = 0;
            return;
        }
        // one column of padding on each side
        let w = self.lines[..self.count]
            .iter()
            .map(|l| l.text.len())
            .max()
            .unwrap_or(0)
            + 2;
        let h = self.count;
        if w > cols || h > rows {
            self.w = 0;
            self.h = 0;
            return;
        }
        self.w = w;
        self.h = h;
        match self.align {
            Align::TopRight => {
                self.x = cols - w;
                self.y = 0;
            }
            Align::BottomLeft => {
                self.x = 0;
                self.y = rows - h;
            }
        }
    }

    /// Character (and its foreground colour) at a screen cell, if covered.
    #[inline]
    fn cell(&self, row: usize, col: usize) -> Option<(u8, [u8; 3])> {
        if self.w == 0
            || row < self.y
            || row >= self.y + self.h
            || col < self.x
            || col >= self.x + self.w
        {
            return None;
        }
        let line = &self.lines[row - self.y];
        let off = col - self.x;
        let ch = if off >= 1 && off - 1 < line.text.len() {
            line.text.as_bytes()[off - 1]
        } else {
            b' '
        };
        Some((ch, line.color))
    }
}

pub struct Render {
    pub cols: usize,
    pub rows: usize,
    pub pix_w: usize,
    pub pix_h: usize,
    /// Dye resampled to pixel resolution, interleaved RGB f32.
    pix: Vec<f32>,
    /// Shaded + bloomed pixels, interleaved RGB u8 (what actually gets drawn).
    shaded: Vec<u8>,
    bloom_a: Vec<f32>,
    bloom_b: Vec<f32>,
    bw: usize,
    bh: usize,
    out: Vec<u8>,
    pub overlay: TextBlock,
    pub status: TextBlock,
}

impl Render {
    pub fn new(cols: usize, rows: usize) -> Self {
        let mut r = Self {
            cols: 1,
            rows: 1,
            pix_w: 1,
            pix_h: 1,
            pix: Vec::new(),
            shaded: Vec::new(),
            bloom_a: Vec::new(),
            bloom_b: Vec::new(),
            bw: 1,
            bh: 1,
            out: Vec::new(),
            overlay: TextBlock::new(Align::TopRight),
            status: TextBlock::new(Align::BottomLeft),
        };
        r.resize(cols, rows);
        r
    }

    /// Reallocate the render buffers for a new terminal size.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        self.cols = cols;
        self.rows = rows;
        self.pix_w = cols;
        self.pix_h = rows * 2;
        self.pix.resize(cols * self.pix_h * 3, 0.0);
        self.shaded.resize(cols * self.pix_h * 3, 0);
        self.bw = (cols / 4).max(4);
        self.bh = (self.pix_h / 4).max(4);
        self.bloom_a.resize(self.bw * self.bh * 3, 0.0);
        self.bloom_b.resize(self.bw * self.bh * 3, 0.0);
        // Worst case per cell: combined fg+bg escape (~38 B) + 3 B glyph.
        self.out.clear();
        self.out.reserve(cols * rows * 40 + 64);
    }

    pub fn bytes(&self) -> &[u8] {
        &self.out
    }

    /// Bilinear dye resample to the pixel grid, one row per rayon task.
    pub fn resample(&mut self, sim: &Sim) {
        let (pw, ph) = (self.pix_w, self.pix_h);
        let (dw, dh) = (sim.dw, sim.dh);
        let dye = sim.dye();
        let sx = dw as f32 / pw as f32;
        let sy = dh as f32 / ph as f32;
        self.pix
            .par_chunks_mut(pw * 3)
            .enumerate()
            .for_each(|(py, row)| {
                let y = (py as f32 + 0.5) * sy - 0.5;
                for (px, cell) in row.chunks_mut(3).enumerate() {
                    let x = (px as f32 + 0.5) * sx - 0.5;
                    let c = sample_rgb(dye, dw, dh, x, y);
                    cell[0] = c[0];
                    cell[1] = c[1];
                    cell[2] = c[2];
                }
            });
    }

    /// Cheap bloom: threshold + downsample, then horizontal and vertical blur.
    pub fn bloom(&mut self) {
        let (bw, bh, pw, ph) = (self.bw, self.bh, self.pix_w, self.pix_h);

        {
            let pix = &self.pix;
            let dst = &mut self.bloom_a;
            dst.par_chunks_mut(bw * 3)
                .enumerate()
                .for_each(|(by, row)| {
                    let y = (by as f32 + 0.5) * ph as f32 / bh as f32 - 0.5;
                    for (bx, cell) in row.chunks_mut(3).enumerate() {
                        let x = (bx as f32 + 0.5) * pw as f32 / bw as f32 - 0.5;
                        let c = sample_rgb(pix, pw, ph, x, y);
                        let br = c[0].max(c[1]).max(c[2]);
                        let k = if br > BLOOM_THRESHOLD {
                            (br - BLOOM_THRESHOLD) / br
                        } else {
                            0.0
                        };
                        cell[0] = c[0] * k;
                        cell[1] = c[1] * k;
                        cell[2] = c[2] * k;
                    }
                });
        }

        {
            let src = &self.bloom_a;
            let dst = &mut self.bloom_b;
            dst.par_chunks_mut(bw * 3)
                .enumerate()
                .for_each(|(by, row)| {
                    for (bx, cell) in row.chunks_mut(3).enumerate() {
                        let mut acc = [0.0f32; 3];
                        for (k, &wt) in BLUR.iter().enumerate() {
                            let sx =
                                (bx as isize + k as isize - 2).clamp(0, bw as isize - 1) as usize;
                            let o = (by * bw + sx) * 3;
                            acc[0] += src[o] * wt;
                            acc[1] += src[o + 1] * wt;
                            acc[2] += src[o + 2] * wt;
                        }
                        cell[0] = acc[0];
                        cell[1] = acc[1];
                        cell[2] = acc[2];
                    }
                });
        }

        {
            let src = &self.bloom_b;
            let dst = &mut self.bloom_a;
            dst.par_chunks_mut(bw * 3)
                .enumerate()
                .for_each(|(by, row)| {
                    for (bx, cell) in row.chunks_mut(3).enumerate() {
                        let mut acc = [0.0f32; 3];
                        for (k, &wt) in BLUR.iter().enumerate() {
                            let sy =
                                (by as isize + k as isize - 2).clamp(0, bh as isize - 1) as usize;
                            let o = (sy * bw + bx) * 3;
                            acc[0] += src[o] * wt;
                            acc[1] += src[o + 1] * wt;
                            acc[2] += src[o + 2] * wt;
                        }
                        cell[0] = acc[0];
                        cell[1] = acc[1];
                        cell[2] = acc[2];
                    }
                });
        }
    }

    /// Shading + bloom + 8-bit conversion for every pixel, in parallel.
    /// This is the expensive half of the frame build; the serial `build` below
    /// only has to copy bytes and emit escapes.
    pub fn shade(&mut self, shading: bool, bloom: bool) {
        let (pw, ph, bw, bh) = (self.pix_w, self.pix_h, self.bw, self.bh);
        let Render {
            pix,
            shaded,
            bloom_a,
            ..
        } = self;
        shaded
            .par_chunks_mut(pw * 3)
            .enumerate()
            .for_each(|(py, row)| {
                let ctx = Ctx {
                    pix,
                    pw,
                    ph,
                    bloom: bloom_a,
                    bw,
                    bh,
                    bloom_on: bloom,
                    shading,
                };
                for (px, cell) in row.chunks_mut(3).enumerate() {
                    let c = ctx.pixel(px, py);
                    cell[0] = c[0];
                    cell[1] = c[1];
                    cell[2] = c[2];
                }
            });
    }

    /// Encode the shaded pixels + overlays into ANSI escape sequences.
    pub fn build(&mut self) {
        self.overlay.layout(self.cols, self.rows);
        self.status.layout(self.cols, self.rows);

        let (pw, cols, rows) = (self.pix_w, self.cols, self.rows);
        let Render {
            out,
            shaded,
            overlay,
            status,
            ..
        } = self;

        out.clear();
        // Known starting state so the change detection below is exact.
        out.extend_from_slice(b"\x1b[38;2;0;0;0;48;2;0;0;0m");
        let mut fg = [0u8; 3];
        let mut bg = [0u8; 3];

        for row in 0..rows {
            // Absolute cursor addressing avoids relying on autowrap at the
            // right edge (which can scroll on some terminals).
            out.extend_from_slice(b"\x1b[");
            push_usize(out, row + 1);
            out.extend_from_slice(b";1H");
            for col in 0..cols {
                if let Some((ch, c)) = status.cell(row, col).or_else(|| overlay.cell(row, col)) {
                    push_colors(out, &mut fg, &mut bg, c, [0, 0, 0]);
                    out.push(ch);
                } else {
                    let t = ((row * 2) * pw + col) * 3;
                    let b = t + pw * 3;
                    let top = [shaded[t], shaded[t + 1], shaded[t + 2]];
                    let bottom = [shaded[b], shaded[b + 1], shaded[b + 2]];
                    push_colors(out, &mut fg, &mut bg, top, bottom);
                    out.extend_from_slice(HALF_BLOCK);
                }
            }
        }
    }
}

/// Per-pixel shading/bloom view over the render buffers.
struct Ctx<'a> {
    pix: &'a [f32],
    pw: usize,
    ph: usize,
    bloom: &'a [f32],
    bw: usize,
    bh: usize,
    bloom_on: bool,
    shading: bool,
}

impl Ctx<'_> {
    #[inline(always)]
    fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.pw + x) * 3;
        let mut c = [self.pix[i], self.pix[i + 1], self.pix[i + 2]];
        if self.bloom_on {
            let bx = (x as f32 + 0.5) * self.bw as f32 / self.pw as f32 - 0.5;
            let by = (y as f32 + 0.5) * self.bh as f32 / self.ph as f32 - 0.5;
            let b = sample_rgb(self.bloom, self.bw, self.bh, bx, by);
            c[0] += b[0] * BLOOM_STRENGTH;
            c[1] += b[1] * BLOOM_STRENGTH;
            c[2] += b[2] * BLOOM_STRENGTH;
        }
        let f = if self.shading { self.shade(x, y) } else { 1.0 };
        [
            to_u8(tonemap(c[0] * f)),
            to_u8(tonemap(c[1] * f)),
            to_u8(tonemap(c[2] * f)),
        ]
    }

    /// Fake lighting: tilt the normal against the dye gradient and use its z
    /// component as a diffuse term, exactly like the original SHADING block.
    #[inline(always)]
    fn shade(&self, x: usize, y: usize) -> f32 {
        let (pw, ph) = (self.pw, self.ph);
        let xm = x.saturating_sub(1);
        let xp = (x + 1).min(pw - 1);
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(ph - 1);
        let len = |xx: usize, yy: usize| {
            let i = (yy * pw + xx) * 3;
            let (r, g, b) = (self.pix[i], self.pix[i + 1], self.pix[i + 2]);
            (r * r + g * g + b * b).sqrt()
        };
        let dx = len(xp, y) - len(xm, y);
        let dy = len(x, ym) - len(x, yp);
        let nz = SHADING_Z / (dx * dx + dy * dy + SHADING_Z * SHADING_Z).sqrt();
        (nz + 0.7).clamp(0.7, 1.0)
    }
}
