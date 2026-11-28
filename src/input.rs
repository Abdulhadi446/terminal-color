//! Input mapping: crossterm key/mouse events -> high level actions + splats.
//!
//! All coordinates are normalised `0..1` field coordinates, with `y` growing
//! downwards (terminal rows and sim rows agree).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use rand::Rng;

use crate::color;

/// One injected splat: position plus a velocity impulse.
#[derive(Clone, Copy)]
pub struct Splat {
    pub x: f32,
    pub y: f32,
    pub dx: f32,
    pub dy: f32,
    pub color: [f32; 3],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    TogglePause,
    ToggleShading,
    ToggleColorful,
    ToggleBloom,
    ToggleOverlay,
    RandomSplats,
    /// Index into `RES_STEPS` (0..5), not the resolution itself.
    SetResolution(usize),
    NextParam,
    PrevParam,
    ParamUp,
    ParamDown,
    None,
}

/// Keyboard -> action. Arrow keys and space are handled by the caller because
/// they need the virtual cursor.
pub fn key_action(key: KeyEvent) -> Action {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => Action::Quit,
        KeyCode::Char('q') => Action::Quit,
        KeyCode::Char('c') if ctrl => Action::Quit,
        KeyCode::Char('p') => Action::TogglePause,
        KeyCode::Char('s') => Action::ToggleShading,
        KeyCode::Char('c') => Action::ToggleColorful,
        KeyCode::Char('b') => Action::ToggleBloom,
        KeyCode::Char('h') => Action::ToggleOverlay,
        KeyCode::Char('r') => Action::RandomSplats,
        KeyCode::Char('1') => Action::SetResolution(0),
        KeyCode::Char('2') => Action::SetResolution(1),
        KeyCode::Char('3') => Action::SetResolution(2),
        KeyCode::Char('4') => Action::SetResolution(3),
        KeyCode::Char('5') => Action::SetResolution(4),
        KeyCode::Char('[') => Action::PrevParam,
        KeyCode::Char(']') => Action::NextParam,
        KeyCode::Char('+') | KeyCode::Char('=') => Action::ParamUp,
        KeyCode::Char('-') | KeyCode::Char('_') => Action::ParamDown,
        _ => Action::None,
    }
}

/// Mouse drag state + the keyboard fallback cursor.
pub struct Pointer {
    pub x: f32,
    pub y: f32,
    pub color: [f32; 3],
    /// Set by the caller each frame; used to pick splat colours.
    pub hue: f32,
    pub colorful: bool,
    last_cell: Option<(u16, u16)>,
}

impl Pointer {
    pub fn new() -> Self {
        Self {
            x: 0.5,
            y: 0.5,
            color: color::WHITE_SPLAT,
            hue: 0.0,
            colorful: true,
            last_cell: None,
        }
    }

    fn new_color(&mut self, rng: &mut impl Rng) {
        self.color = color::pick_splat_color(rng, self.hue, self.colorful);
    }

    /// Mouse -> optional splat. Drag delta is measured from the previous event,
    /// so a fast drag produces a proportionally stronger impulse.
    pub fn mouse(
        &mut self,
        ev: MouseEvent,
        cols: u16,
        rows: u16,
        force: f32,
        rng: &mut impl Rng,
    ) -> Option<Splat> {
        let c = cols.max(1) as f32;
        let r = rows.max(1) as f32;
        let x = (ev.column as f32 + 0.5) / c;
        let y = (ev.row as f32 + 0.5) / r;
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.new_color(rng);
                self.x = x;
                self.y = y;
                self.last_cell = Some((ev.column, ev.row));
                Some(Splat {
                    x,
                    y,
                    dx: 0.0,
                    dy: 0.0,
                    color: self.color,
                })
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let (dx, dy) = match self.last_cell {
                    Some((lc, lr)) => (
                        (ev.column as f32 - lc as f32) / c,
                        (ev.row as f32 - lr as f32) / r,
                    ),
                    // Drag without a preceding press (started outside the app).
                    None => {
                        self.new_color(rng);
                        (0.0, 0.0)
                    }
                };
                self.last_cell = Some((ev.column, ev.row));
                self.x = x;
                self.y = y;
                Some(Splat {
                    x,
                    y,
                    dx: dx * force,
                    dy: dy * force,
                    color: self.color,
                })
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.last_cell = None;
                None
            }
            _ => None,
        }
    }

    /// Arrow key: move the virtual cursor and inject along the way.
    pub fn arrow(&mut self, dx: f32, dy: f32, force: f32, rng: &mut impl Rng) -> Splat {
        if rng.gen_bool(0.06) {
            self.new_color(rng);
        }
        self.x = (self.x + dx).clamp(0.02, 0.98);
        self.y = (self.y + dy).clamp(0.02, 0.98);
        Splat {
            x: self.x,
            y: self.y,
            dx: dx * force,
            dy: dy * force,
            color: self.color,
        }
    }

    /// Space: a fresh coloured dot under the virtual cursor.
    pub fn dot(&mut self, rng: &mut impl Rng) -> Splat {
        self.new_color(rng);
        Splat {
            x: self.x,
            y: self.y,
            dx: 0.0,
            dy: 0.0,
            color: self.color,
        }
    }
}

/// Self-driving pen for `--demo`: smooth Lissajous strokes that are re-aimed
/// every few seconds with a fresh colour, so the field fills up on its own.
/// Useful for screen recordings (and for the README capture) without touching
/// the mouse or keyboard.
pub struct Demo {
    x: f32,
    y: f32,
    color: [f32; 3],
    /// Set by the caller each frame, like `Pointer`.
    pub hue: f32,
    pub colorful: bool,
    t: f32,
    a: f32,
    b: f32,
    p1: f32,
    p2: f32,
    /// Seconds left on the current stroke.
    left: f32,
    /// Seconds left before the stroke picks a new colour; strokes are long, so
    /// rotating the ink keeps several hues on screen at once.
    ink: f32,
    started: bool,
}

impl Demo {
    pub fn new(rng: &mut impl Rng, hue: f32, colorful: bool) -> Self {
        let mut d = Self {
            x: 0.5,
            y: 0.5,
            color: color::WHITE_SPLAT,
            hue,
            colorful,
            t: 0.0,
            a: 0.4,
            b: 0.3,
            p1: 0.0,
            p2: 0.0,
            left: 0.0,
            ink: 0.0,
            started: false,
        };
        d.retarget(rng);
        d
    }

    fn new_ink(&mut self, rng: &mut impl Rng) {
        self.color = color::pick_splat_color(rng, self.hue, self.colorful);
        self.ink = rng.gen_range(0.7..1.4);
    }

    /// New path parameters and a new colour; jumps the pen to the path start so
    /// the change does not draw a straight line across the screen.
    fn retarget(&mut self, rng: &mut impl Rng) {
        self.a = rng.gen_range(0.22..0.62);
        self.b = rng.gen_range(0.22..0.62);
        self.p1 = rng.gen_range(0.0..std::f32::consts::TAU);
        self.p2 = rng.gen_range(0.0..std::f32::consts::TAU);
        self.new_ink(rng);
        self.left = rng.gen_range(2.5..5.5);
        self.t = 0.0;
        self.started = false;
    }

    /// Advance by one frame and return the splat to inject.
    pub fn step(&mut self, dt: f32, force: f32, rng: &mut impl Rng) -> Splat {
        self.left -= dt;
        self.ink -= dt;
        if self.left <= 0.0 {
            self.retarget(rng);
        } else if self.ink <= 0.0 {
            self.new_ink(rng);
        }
        self.t += dt;
        let tau = std::f32::consts::TAU;
        let nx = (0.5 + 0.40 * (self.a * tau * self.t + self.p1).sin()).clamp(0.03, 0.97);
        let ny = (0.5 + 0.38 * (self.b * tau * self.t + self.p2).sin()).clamp(0.03, 0.97);
        let (dx, dy) = if self.started {
            (nx - self.x, ny - self.y)
        } else {
            (0.0, 0.0)
        };
        self.x = nx;
        self.y = ny;
        self.started = true;
        Splat {
            x: nx,
            y: ny,
            dx: dx * force,
            dy: dy * force,
            color: self.color,
        }
    }
}
