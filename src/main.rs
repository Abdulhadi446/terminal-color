//! terminal-color - a Pavel Dobryakov style "WebGL Fluid Simulation" in the terminal.
//!
//! The screen is a `cols x rows*2` pixel grid rendered with the upper half block
//! glyph ("▀"): foreground colour = top pixel, background colour = bottom pixel.
//! Each frame is encoded into one reusable `Vec<u8>` and written with a single
//! `write_all` + flush.

use std::fmt::Write as _;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::cursor;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal;
use rand::rngs::ThreadRng;
use rand::Rng;

mod color;
mod input;
mod render;
mod sim;

use input::{Action, Pointer, Splat};
use render::Render;
use sim::{Params, Sim};

/// 60 FPS frame budget.
const FRAME_BUDGET: Duration = Duration::from_micros(16_667);
/// Fixed simulation timestep (~1/60 s), as specified.
const DT: f32 = 0.016;
const RES_STEPS: [usize; 5] = [32, 64, 128, 256, 512];
const DEFAULT_RES_IDX: usize = 2;
/// Mouse delta -> velocity impulse (normalised field widths per second).
const SPLAT_FORCE: f32 = 55.0;
/// Hue revolutions per second for the drifting palette.
const HUE_DRIFT: f32 = 0.04;
const ARROW_STEP: f32 = 0.02;
/// Auto-splat when the user has been idle for this long...
const AUTO_IDLE: Duration = Duration::from_millis(2500);
/// ...at most this often.
const AUTO_PERIOD: Duration = Duration::from_millis(1100);
/// Adaptive quality: window over which the average frame time is judged.
const ADAPT_WINDOW: Duration = Duration::from_secs(2);
const ADAPT_MS: f32 = 20.0;
const PARAM_COUNT: usize = 5;

const C_TITLE: [u8; 3] = [120, 200, 255];
const C_TEXT: [u8; 3] = [190, 195, 205];
const C_SEL: [u8; 3] = [255, 215, 90];
const C_WARN: [u8; 3] = [255, 170, 90];

/// Set while the terminal is in raw mode / the alternate screen, so the panic
/// hook knows whether it has to clean up.
static TERM_ACTIVE: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// Terminal lifecycle
// ---------------------------------------------------------------------------

/// Restores raw mode, the cursor and the main screen. Idempotent.
fn restore_terminal() {
    if TERM_ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = terminal::disable_raw_mode();
        let mut out = io::stdout();
        let _ = execute!(
            out,
            DisableMouseCapture,
            cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = out.flush();
    }
}

/// RAII guard: any normal return path restores the terminal.
struct TermGuard;

impl TermGuard {
    fn init() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let mut out = io::stdout();
        execute!(
            out,
            terminal::EnterAlternateScreen,
            cursor::Hide,
            EnableMouseCapture,
            terminal::Clear(terminal::ClearType::All)
        )?;
        TERM_ACTIVE.store(true, Ordering::SeqCst);
        Ok(Self)
    }
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Panics must not leave the user with an invisible cursor on a blank screen.
fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        default(info);
    }));
}

// ---------------------------------------------------------------------------
// Frame timings
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Timings {
    sim: f32,
    resample: f32,
    build: f32,
    write: f32,
    total: f32,
}

impl Timings {
    /// Exponential moving average, in milliseconds.
    fn push(
        &mut self,
        sim: Duration,
        resample: Duration,
        build: Duration,
        write: Duration,
        total: Duration,
    ) {
        const A: f32 = 0.12;
        let ms = |d: Duration| d.as_secs_f32() * 1000.0;
        self.sim += (ms(sim) - self.sim) * A;
        self.resample += (ms(resample) - self.resample) * A;
        self.build += (ms(build) - self.build) * A;
        self.write += (ms(write) - self.write) * A;
        self.total += (ms(total) - self.total) * A;
    }
}

fn on_off(v: bool) -> &'static str {
    if v {
        "on"
    } else {
        "off"
    }
}

fn aspect_of(cols: usize, rows: usize) -> f32 {
    cols as f32 / (rows.max(1) * 2) as f32
}

// ---------------------------------------------------------------------------
// Application state
// ---------------------------------------------------------------------------

struct App {
    sim: Sim,
    render: Render,
    params: Params,
    pointer: Pointer,
    hue: f32,
    rng: ThreadRng,
    quit: bool,
    res_idx: usize,
    param_idx: usize,
    /// `--demo`: a self-driving pen instead of the mouse/keys.
    demo: Option<input::Demo>,
    status: Option<(String, Instant)>,
    t: Timings,
    fps: f32,
    fps_frames: u32,
    fps_at: Instant,
    last_input: Instant,
    last_auto: Instant,
    adapt_acc: f32,
    adapt_n: u32,
    adapt_at: Instant,
    frames: u64,
}

impl App {
    fn new(cols: usize, rows: usize, demo: bool) -> Self {
        let mut rng = rand::thread_rng();
        let mut sim = Sim::new(RES_STEPS[DEFAULT_RES_IDX], aspect_of(cols, rows));
        sim.multiple_splats(12, &mut rng, 0.0);
        let mut pointer = Pointer::new();
        pointer.color = color::pick_splat_color(&mut rng, 0.0, true);
        let demo_pen = if demo {
            Some(input::Demo::new(&mut rng, 0.0, true))
        } else {
            None
        };
        Self {
            sim,
            render: Render::new(cols, rows),
            params: Params::default(),
            pointer,
            hue: 0.0,
            rng,
            quit: false,
            res_idx: DEFAULT_RES_IDX,
            param_idx: 0,
            demo: demo_pen,
            status: None,
            t: Timings::default(),
            fps: 0.0,
            fps_frames: 0,
            fps_at: Instant::now(),
            last_input: Instant::now(),
            last_auto: Instant::now(),
            adapt_acc: 0.0,
            adapt_n: 0,
            adapt_at: Instant::now(),
            frames: 0,
        }
    }

    fn splat(&mut self, s: Splat) {
        let r = self.params.splat_radius;
        self.sim.splat(s.x, s.y, s.dx, s.dy, s.color, r);
    }

    fn set_status(&mut self, text: String) {
        self.status = Some((text, Instant::now() + Duration::from_secs(4)));
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        self.render.resize(cols, rows);
        self.sim.aspect = aspect_of(cols, rows);
    }

    fn set_resolution(&mut self, idx: usize) {
        if idx == self.res_idx || idx >= RES_STEPS.len() {
            return;
        }
        self.res_idx = idx;
        let mut next = Sim::new(RES_STEPS[idx], self.sim.aspect);
        next.adopt(&self.sim); // keep the current image
        self.sim = next;
        self.set_status(format!("sim resolution {}", RES_STEPS[idx]));
    }

    fn adjust_param(&mut self, dir: f32) {
        let step = [0.1, 0.05, 0.05, 1.0, 0.05][self.param_idx];
        let p = &mut self.params;
        match self.param_idx {
            0 => p.density_diffusion = (p.density_diffusion + step * dir).clamp(0.0, 4.0),
            1 => p.velocity_diffusion = (p.velocity_diffusion + step * dir).clamp(0.0, 4.0),
            2 => p.pressure = (p.pressure + step * dir).clamp(0.0, 1.0),
            3 => p.vorticity = (p.vorticity + step * dir).clamp(0.0, 60.0),
            _ => p.splat_radius = (p.splat_radius + step * dir).clamp(0.05, 1.0),
        }
    }

    fn apply(&mut self, a: Action) {
        match a {
            Action::Quit => self.quit = true,
            Action::TogglePause => self.params.paused = !self.params.paused,
            Action::ToggleShading => self.params.shading = !self.params.shading,
            Action::ToggleColorful => self.params.colorful = !self.params.colorful,
            Action::ToggleBloom => self.params.bloom = !self.params.bloom,
            Action::ToggleOverlay => self.render.overlay.enabled = !self.render.overlay.enabled,
            Action::RandomSplats => {
                let hue = self.hue;
                self.sim.multiple_splats(8, &mut self.rng, hue);
            }
            Action::SetResolution(i) => self.set_resolution(i),
            Action::NextParam => self.param_idx = (self.param_idx + 1) % PARAM_COUNT,
            Action::PrevParam => {
                self.param_idx = (self.param_idx + PARAM_COUNT - 1) % PARAM_COUNT
            }
            Action::ParamUp => self.adjust_param(1.0),
            Action::ParamDown => self.adjust_param(-1.0),
            Action::None => {}
        }
    }

    /// Fill the top-right params overlay. Everything is written into reused
    /// `String`s, so this does not allocate after the first few frames.
    fn fill_overlay(&mut self) {
        let (t, fps) = (self.t, self.fps);
        let p = self.params;
        let sel = self.param_idx;
        let res = RES_STEPS[self.res_idx];
        let (gw, gh) = (self.sim.w, self.sim.h);

        let overlay = &mut self.render.overlay;
        overlay.begin();

        {
            let s = overlay.line(C_TITLE);
            let _ = write!(s, "fps {:5.1} {:6.2}ms", fps, t.total);
        }
        {
            let s = overlay.line(C_TEXT);
            let _ = write!(s, "sim {:5.2} rs {:5.2}", t.sim, t.resample);
        }
        {
            let s = overlay.line(C_TEXT);
            let _ = write!(s, "bld {:5.2} wr {:5.2}", t.build, t.write);
        }
        {
            let s = overlay.line(C_TEXT);
            let _ = write!(s, "res {}  grid {}x{}", res, gw, gh);
        }

        let names = [
            "density diffusion",
            "velocity diffusion",
            "pressure",
            "vorticity",
            "splat radius",
        ];
        let vals = [
            p.density_diffusion,
            p.velocity_diffusion,
            p.pressure,
            p.vorticity,
            p.splat_radius,
        ];
        for i in 0..PARAM_COUNT {
            let selected = i == sel;
            let s = overlay.line(if selected { C_SEL } else { C_TEXT });
            let _ = write!(
                s,
                "{} {:<18} {:5.2}",
                if selected { ">" } else { " " },
                names[i],
                vals[i]
            );
        }
        {
            let s = overlay.line(C_TEXT);
            let _ = write!(
                s,
                "shading {}  colorful {}",
                on_off(p.shading),
                on_off(p.colorful)
            );
        }
        {
            let s = overlay.line(C_TEXT);
            let _ = write!(s, "bloom {}  paused {}", on_off(p.bloom), on_off(p.paused));
        }
        {
            let s = overlay.line(C_TITLE);
            let _ = write!(s, "[ ] param  - + adjust  h hide");
        }
    }

    /// Bottom-left transient message (adaptive quality notices etc.).
    fn fill_status(&mut self) {
        let now = Instant::now();
        let Render {
            status: block, ..
        } = &mut self.render;
        block.begin();
        if let Some((text, until)) = &self.status {
            if *until > now {
                block.line(C_WARN).push_str(text);
            }
        }
    }

    /// Drop one resolution step when the average frame time has been over
    /// budget for a full window.
    fn maybe_adapt(&mut self, frame_ms: f32) {
        // Never judge quality from startup jank (cold caches, rayon spin-up):
        // the first ~3 s only reset the window.
        if self.params.paused || self.frames < 180 {
            self.adapt_acc = 0.0;
            self.adapt_n = 0;
            self.adapt_at = Instant::now();
            return;
        }
        self.adapt_acc += frame_ms;
        self.adapt_n += 1;
        if self.adapt_at.elapsed() < ADAPT_WINDOW {
            return;
        }
        let avg = self.adapt_acc / self.adapt_n.max(1) as f32;
        self.adapt_acc = 0.0;
        self.adapt_n = 0;
        self.adapt_at = Instant::now();
        if avg > ADAPT_MS && self.res_idx > 0 {
            let idx = self.res_idx - 1;
            self.set_resolution(idx);
            self.set_status(format!(
                "quality: sim {} (avg {:.1} ms/frame)",
                RES_STEPS[idx], avg
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// Interactive loop
// ---------------------------------------------------------------------------

fn run_tui(demo: bool) -> io::Result<()> {
    install_panic_hook();

    // Raw mode disables ISIG, so ^C arrives as a key event. Signals sent from
    // outside (kill -INT/-TERM/-HUP, timeout(1), process supervisors) are
    // trapped into this flag so the terminal is still restored.
    let stop = Arc::new(AtomicBool::new(false));
    for sig in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        let _ = signal_hook::flag::register(sig, Arc::clone(&stop));
    }

    let _guard = TermGuard::init()?;
    let (c, r) = terminal::size()?;
    let mut app = App::new(c as usize, r as usize, demo);
    // Test hook for the panic-restore path (see README).
    let panic_after: Option<u64> = std::env::var("TERMINAL_COLOR_PANIC_AFTER")
        .ok()
        .and_then(|v| v.parse().ok());
    let mut frame_no: u64 = 0;
    let stdout = io::stdout();

    loop {
        let t0 = Instant::now();

        // ---- input: drain everything that is pending, then one blocking poll
        // at the end of the frame (frame limiter).
        let mut drained = 0;
        while event::poll(Duration::from_millis(0))? {
            drained += 1;
            if drained > 256 {
                break; // don't starve the sim on mouse floods
            }
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    app.last_input = Instant::now();
                    match k.code {
                        KeyCode::Up => {
                            let s = app.pointer.arrow(0.0, -ARROW_STEP, SPLAT_FORCE, &mut app.rng);
                            app.splat(s);
                        }
                        KeyCode::Down => {
                            let s = app.pointer.arrow(0.0, ARROW_STEP, SPLAT_FORCE, &mut app.rng);
                            app.splat(s);
                        }
                        KeyCode::Left => {
                            let s = app.pointer.arrow(-ARROW_STEP, 0.0, SPLAT_FORCE, &mut app.rng);
                            app.splat(s);
                        }
                        KeyCode::Right => {
                            let s = app.pointer.arrow(ARROW_STEP, 0.0, SPLAT_FORCE, &mut app.rng);
                            app.splat(s);
                        }
                        KeyCode::Char(' ') => {
                            let s = app.pointer.dot(&mut app.rng);
                            app.splat(s);
                        }
                        _ => {
                            let a = input::key_action(k);
                            app.apply(a);
                        }
                    }
                }
                Event::Mouse(m) => {
                    app.last_input = Instant::now();
                    let (cols, rows) = (app.render.cols as u16, app.render.rows as u16);
                    if let Some(s) =
                        app.pointer
                            .mouse(m, cols, rows, SPLAT_FORCE, &mut app.rng)
                    {
                        app.splat(s);
                    }
                }
                Event::Resize(c, r) => app.resize(c as usize, r as usize),
                _ => {}
            }
        }

        if app.quit || stop.load(Ordering::Relaxed) {
            break;
        }

        // ---- keep the palette drifting and the screen alive while idle
        app.hue = (app.hue + HUE_DRIFT * DT).rem_euclid(1.0);
        app.pointer.hue = app.hue;
        app.pointer.colorful = app.params.colorful;

        // ---- --demo: the pen drives itself, so nothing has to be typed
        let mut demo_splat: Option<Splat> = None;
        if let Some(d) = app.demo.as_mut() {
            d.hue = app.hue;
            d.colorful = app.params.colorful;
            demo_splat = Some(d.step(DT, SPLAT_FORCE, &mut app.rng));
        }
        if let Some(s) = demo_splat {
            app.splat(s);
        }

        let now = Instant::now();
        if app.demo.is_none()
            && now.duration_since(app.last_input) > AUTO_IDLE
            && now.duration_since(app.last_auto) > AUTO_PERIOD
        {
            app.last_auto = now;
            // A small spread-out cluster rather than one puff: a single splat
            // fades to a smudge within about a second, three keep the idle
            // field alive.
            for _ in 0..3 {
                let x = app.rng.gen_range(0.12..0.88);
                let y = app.rng.gen_range(0.12..0.88);
                let ang = app.rng.gen_range(0.0..std::f32::consts::TAU);
                let s = app.rng.gen_range(0.8..2.0);
                let c = color::pick_splat_color(&mut app.rng, app.hue, app.params.colorful);
                app.sim
                    .splat(x, y, ang.cos() * s, ang.sin() * s, c, app.params.splat_radius);
            }
        }

        // ---- simulate
        let ts = Instant::now();
        if !app.params.paused {
            app.sim.step(DT, &app.params);
        }
        let d_sim = ts.elapsed();

        // ---- resample dye -> pixel grid
        let tr = Instant::now();
        app.render.resample(&app.sim);
        let d_resample = tr.elapsed();

        // ---- bloom + encode escapes (both are "build" in the stats)
        let tb = Instant::now();
        if app.params.bloom {
            app.render.bloom();
        }
        app.fill_overlay();
        app.fill_status();
        app.render.shade(app.params.shading, app.params.bloom);
        app.render.build();
        let d_build = tb.elapsed();

        // ---- one write, one flush
        let tw = Instant::now();
        {
            let mut out = stdout.lock();
            out.write_all(app.render.bytes())?;
            out.flush()?;
        }
        let d_write = tw.elapsed();

        let total = t0.elapsed();
        app.t.push(d_sim, d_resample, d_build, d_write, total);
        app.fps_frames += 1;
        let since = app.fps_at.elapsed();
        if since >= Duration::from_millis(500) {
            app.fps = app.fps_frames as f32 / since.as_secs_f32();
            app.fps_frames = 0;
            app.fps_at = Instant::now();
        }
        app.frames += 1;
        app.maybe_adapt(total.as_secs_f32() * 1000.0);

        frame_no += 1;
        if let Some(n) = panic_after {
            if frame_no >= n {
                panic!("intentional panic: testing the terminal restore hook");
            }
        }

        // ---- frame limiter: sleep in `poll` so input stays responsive
        let used = t0.elapsed();
        if used < FRAME_BUDGET {
            let _ = event::poll(FRAME_BUDGET - used)?;
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Headless benchmark: same pipeline, no terminal, per-stage timings
// ---------------------------------------------------------------------------

fn arg_num<T: std::str::FromStr>(args: &[String], name: &str) -> Option<T> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

fn run_bench(args: &[String]) -> io::Result<()> {
    let frames: usize = arg_num(args, "--frames").unwrap_or(300);
    let res: usize = arg_num(args, "--res").unwrap_or(128);
    let cols: usize = arg_num(args, "--cols").unwrap_or(160);
    let rows: usize = arg_num(args, "--rows").unwrap_or(48);

    let mut sim = Sim::new(res, aspect_of(cols, rows));
    let mut render = Render::new(cols, rows);
    let params = Params::default();
    let mut rng = rand::thread_rng();
    let mut sink = std::fs::OpenOptions::new().write(true).open("/dev/null")?;

    sim.multiple_splats(8, &mut rng, 0.0);
    // Warm up caches / rayon before measuring.
    for _ in 0..20 {
        sim.step(DT, &params);
        render.resample(&sim);
        render.bloom();
        render.shade(params.shading, params.bloom);
        render.build();
    }

    let mut acc = [0f64; 5];
    let mut bytes = 0usize;
    for f in 0..frames {
        if f % 15 == 0 {
            let x = rng.gen_range(0.2..0.8);
            let y = rng.gen_range(0.2..0.8);
            let ang = rng.gen_range(0.0..std::f32::consts::TAU);
            let c = color::pick_splat_color(&mut rng, 0.0, true);
            sim.splat(x, y, ang.cos() * 1.5, ang.sin() * 1.5, c, params.splat_radius);
        }
        let t0 = Instant::now();
        sim.step(DT, &params);
        let t1 = Instant::now();
        render.resample(&sim);
        let t2 = Instant::now();
        if params.bloom {
            render.bloom();
        }
        let t3 = Instant::now();
        render.shade(params.shading, params.bloom);
        render.build();
        let t4 = Instant::now();
        sink.write_all(render.bytes())?;
        let t5 = Instant::now();

        let ms = |a: Instant, b: Instant| (b - a).as_secs_f64() * 1000.0;
        acc[0] += ms(t0, t1);
        acc[1] += ms(t1, t2);
        acc[2] += ms(t2, t3);
        acc[3] += ms(t3, t4);
        acc[4] += ms(t4, t5);
        bytes += render.bytes().len();
    }

    let n = frames.max(1) as f64;
    let total: f64 = acc.iter().sum::<f64>() / n;
    println!("terminal-color bench");
    println!(
        "  sim {}x{}  dye {}x{}  render {}x{} cells ({}x{} px)  {} frames",
        sim.w, sim.h, sim.dw, sim.dh, cols, rows, render.pix_w, render.pix_h, frames
    );
    println!("  sim        {:7.3} ms", acc[0] / n);
    println!("  resample   {:7.3} ms", acc[1] / n);
    println!("  bloom      {:7.3} ms", acc[2] / n);
    println!("  build      {:7.3} ms  (shade + escapes)", acc[3] / n);
    println!(
        "  write      {:7.3} ms  ({:.1} KiB/frame -> /dev/null)",
        acc[4] / n,
        bytes as f64 / n / 1024.0
    );
    println!("  total      {:7.3} ms  -> {:.1} fps", total, 1000.0 / total);
    println!(
        "  max |v| {:.3}   non-finite samples {}",
        sim.max_velocity(),
        sim.non_finite()
    );
    Ok(())
}

fn print_help() {
    println!(
        "terminal-color - fluid simulation in the terminal

USAGE:
  terminal-color [--demo] [--help]
  terminal-color --bench [--frames N] [--res R] [--cols C] [--rows R]

KEYS:
  mouse drag        inject velocity + colour
  arrows / space    move the virtual cursor / splat at it
  r                 random splat burst
  p                 pause / resume
  s c b             shading / colorful / bloom
  1..5              sim resolution 32 / 64 / 128 / 256 / 512
  [ ]               select parameter, - + change it
  h                 toggle the params overlay
  q / Esc / Ctrl+C  quit

DEMO:
  --demo draws with a self-driving pen (smooth strokes in random colours)
  instead of waiting for the mouse, so it fills the screen on its own.
  Keys still work, including q. Handy for screen recordings.

BENCH:
  Runs the whole pipeline headless at the given render size and prints
  per-stage timings (sim, resample, bloom, build, write)."
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let result = if args.iter().any(|a| a == "--bench") {
        run_bench(&args)
    } else if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        Ok(())
    } else {
        run_tui(args.iter().any(|a| a == "--demo"))
    };
    if let Err(e) = result {
        eprintln!("terminal-color: {e}");
        std::process::exit(1);
    }
}
