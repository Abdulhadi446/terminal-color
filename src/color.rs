//! Colour helpers: splat colours (HSV -> RGB) and hand-rolled integer to
//! ASCII for the ANSI escape codes.
//!
//! Nothing in here allocates: `push_u8` writes decimal digits straight into the
//! frame buffer, so the hot render loop never touches `format!`.

use rand::Rng;

/// Peak intensity of a single dye splat. The original deposits `0.15` per
/// splat onto a ~1000 px canvas; a terminal cell is ~50x larger than one of
/// those pixels, so a faithful 0.15 reads as a barely visible smudge. 0.35
/// keeps single splats visible while two or three overlapping ones still
/// saturate to white.
pub const SPLAT_INTENSITY: f32 = 0.35;

/// Neutral splat used when `colorful` is off.
pub const WHITE_SPLAT: [f32; 3] = [SPLAT_INTENSITY; 3];

/// HSV -> RGB, all channels in `0..=1`. `h` wraps.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h.rem_euclid(1.0) * 6.0;
    let i = h.floor() as i32;
    let f = h - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i.rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// A splat colour: a fully random hue (the drifting `hue` offset keeps
/// successive splats from being identically distributed), scaled to splat
/// intensity.
pub fn splat_color(rng: &mut impl Rng, hue: f32) -> [f32; 3] {
    let h = hue + rng.gen_range(0.0..1.0);
    let c = hsv_to_rgb(h, 1.0, 1.0);
    [c[0] * SPLAT_INTENSITY, c[1] * SPLAT_INTENSITY, c[2] * SPLAT_INTENSITY]
}

/// Pick a splat colour honouring the `colorful` toggle.
pub fn pick_splat_color(rng: &mut impl Rng, hue: f32, colorful: bool) -> [f32; 3] {
    if colorful {
        splat_color(rng, hue)
    } else {
        WHITE_SPLAT
    }
}

/// Decimal ASCII for `0..=255`, no `format!`.
#[inline]
pub fn push_u8(out: &mut Vec<u8>, v: u8) {
    if v >= 100 {
        out.push(b'0' + v / 100);
        out.push(b'0' + (v / 10) % 10);
        out.push(b'0' + v % 10);
    } else if v >= 10 {
        out.push(b'0' + v / 10);
        out.push(b'0' + v % 10);
    } else {
        out.push(b'0' + v);
    }
}

/// Decimal ASCII for a small `usize` (cursor addressing / row numbers).
#[inline]
pub fn push_usize(out: &mut Vec<u8>, mut v: usize) {
    let mut buf = [0u8; 20];
    let mut n = 0;
    loop {
        buf[n] = b'0' + (v % 10) as u8;
        n += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    while n > 0 {
        n -= 1;
        out.push(buf[n]);
    }
}

/// `r;g;b` decimal triple.
#[inline]
pub fn push_rgb(out: &mut Vec<u8>, c: [u8; 3]) {
    push_u8(out, c[0]);
    out.push(b';');
    push_u8(out, c[1]);
    out.push(b';');
    push_u8(out, c[2]);
}

/// Emit only the escapes whose colour actually changed since the previous
/// cell. When both change they share one sequence, which is the common case.
#[inline]
pub fn push_colors(out: &mut Vec<u8>, fg: &mut [u8; 3], bg: &mut [u8; 3], nfg: [u8; 3], nbg: [u8; 3]) {
    let fg_changed = nfg != *fg;
    let bg_changed = nbg != *bg;
    if !fg_changed && !bg_changed {
        return;
    }
    if fg_changed && bg_changed {
        out.extend_from_slice(b"\x1b[38;2;");
        push_rgb(out, nfg);
        out.extend_from_slice(b";48;2;");
        push_rgb(out, nbg);
        out.push(b'm');
    } else if fg_changed {
        out.extend_from_slice(b"\x1b[38;2;");
        push_rgb(out, nfg);
        out.push(b'm');
    } else {
        out.extend_from_slice(b"\x1b[48;2;");
        push_rgb(out, nbg);
        out.push(b'm');
    }
    *fg = nfg;
    *bg = nbg;
}

/// `0..=1` float to a colour channel, saturating and NaN-safe.
#[inline]
pub fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Knee of the display tone map.
pub const TONEMAP_K: f32 = 3.5;

/// Filmic-ish tone map for the display. A plain `c * gain` clips every channel
/// above 1.0, which turns a scribble into a flat white blob and loses the
/// swirl structure; this compresses the top end instead, so heavy ink keeps
/// its gradients and its hue while a single fresh splat stays clearly visible.
#[inline]
pub fn tonemap(v: f32) -> f32 {
    let x = (v * TONEMAP_K).max(0.0);
    x / (1.0 + x)
}
