# terminal-color

**The WebGL Fluid Simulation, but it lives in your terminal.** Colourful, swirly,
mouse-driven ink and smoke — CPU only, fully multithreaded, no GPU, no GUI
libraries, ~3 ms per frame at the default settings.

![terminal-color demo — swirling truecolor ink in a terminal](demo.gif)

<p>
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2021-000000?logo=rust">
  <img alt="renderer" src="https://img.shields.io/badge/renderer-truecolor%20half%20blocks-4b8bbd">
  <img alt="cpu" src="https://img.shields.io/badge/CPU-only%2C%20rayon-2ea44f">
  <img alt="license" src="https://img.shields.io/badge/license-MIT-blue">
</p>

A port of [Pavel Dobryakov's WebGL Fluid Simulation](https://paveldogreat.github.io/WebGL-Fluid-Simulation/)
([source](https://github.com/PavelDoGreat/WebGL-Fluid-Simulation)) to the
character grid: same solver, same pass order, same tunables — Jos Stam's
*Stable Fluids* ([SIGGRAPH '99](https://doi.org/10.1145/311535.311548)) with
vorticity confinement, rendered as two vertical pixels per cell using the
`▀` (U+2580) half block, one truecolor escape per colour change.

Built with [`crossterm`](https://github.com/crossterm-rs/crossterm) (raw mode,
mouse, events), [`rayon`](https://github.com/rayon-rs/rayon) (row-parallel
passes), [`rand`](https://github.com/rust-random/rand) (splats) and
[`signal-hook`](https://github.com/vorner/signal-hook) (restore the terminal on
an external SIGINT/SIGTERM).

> The GIF above is a real capture of the binary: each frame was decoded from the
> app's own ANSI output and re-rendered as pixels, nothing is simulated twice.

## Install

Requires Rust stable (edition 2021) and any terminal with truecolor + UTF-8 +
mouse reporting. No system libraries, no build scripts.

### Linux / macOS (one line)

```sh
curl -fsSL https://raw.githubusercontent.com/Abdulhadi446/terminal-color/main/install.sh | bash
```

`install.sh` builds the release binary, installs `terminal-color` into
`~/.local/bin`, adds that directory to your `PATH` (`.bashrc`, `.zshrc`,
`.profile`) when it is missing, and drops a desktop entry so the app can be
launched from a menu.

### From a clone

```sh
git clone https://github.com/Abdulhadi446/terminal-color.git
cd terminal-color

./install.sh                    # ~/.local/bin
sudo ./install.sh --system      # /usr/local/bin
./install.sh --prefix "$HOME/.bin"
```

Add `--offline` if the crates.io index is unreachable but your local cargo
registry cache is warm.

### Manual

```sh
cargo build --release        # ~15 s with fat LTO
./target/release/terminal-color

# or put it on your PATH (no crate is published on crates.io)
cargo install --path .
terminal-color
```

`--demo` runs the app with a self-driving pen instead of waiting for input:

```sh
terminal-color --demo     # fills the screen on its own, q still quits
```

Headless benchmark of the exact same pipeline (no TTY needed):

```sh
terminal-color --bench                                  # 160x48 cells, 128 sim res
terminal-color --bench --res 256 --frames 300
terminal-color --bench --cols 200 --rows 60 --res 128
```

`--help` prints the flag list and the key map.

### Terminal support

| Terminal | Notes |
| --- | --- |
| [kitty](https://sw.kovidgoyal.net/kitty/) | best throughput, recommended |
| [wezterm](https://wezfurlong.org/wezterm/) | excellent |
| [iTerm2](https://iterm2.com/) | mouse reporting is on by default |
| [Windows Terminal](https://github.com/microsoft/terminal) | needs Windows 10 1903+ for truecolor |
| [alacritty](https://github.com/alacritty/alacritty) | excellent |
| foot / ghostty / Konsole / GNOME Terminal (VTE) | work; VTE is the slowest at large windows |

`tmux`/`screen` work but add a pipe between the app and the terminal: expect a
lower frame rate at large window sizes, since a frame is up to ~40 bytes per
cell. In tmux you need `set -g default-terminal "tmux-256color"` and
`set -as terminal-features ",*:RGB"`.

There is no hosted/deployed version — it is a local terminal application, and
it is meant to be one.

## Use it

Drag the mouse anywhere and ink follows you. Arrow keys move a virtual cursor
if you would rather not use a mouse.

`terminal-color --demo` hands the pen to the simulation instead: it draws smooth
strokes across the field, re-aimed every few seconds with a new colour every
second or so, so the screen fills up with no input at all. Mouse and keys keep
working, and `q` still quits. The capture above was recorded this way.

| Input | Action |
| --- | --- |
| mouse drag | inject velocity from the mouse delta + a coloured splat at the cursor |
| arrow keys | move the virtual cursor (leaves a streak) |
| space | splat at the virtual cursor |
| `r` | random splat burst |
| `p` | pause / resume |
| `s` | shading (fake lighting) on/off |
| `c` | colourful (random drifting hue) on/off |
| `b` | bloom on/off |
| `1`..`5` | sim resolution 32 / 64 / 128 / 256 / 512 |
| `[` `]` | select the parameter to edit |
| `-` `+` | decrease / increase it |
| `h` | toggle the params overlay |
| `q`, `Esc`, `Ctrl+C` | quit |

The overlay shows FPS, frame time, the per-stage timings, the sim grid and every
tunable with the original's defaults: density diffusion 1.0, velocity diffusion
0.2, pressure 0.8, vorticity 30, splat radius 0.25, shading on, colourful on,
bloom on, paused off.

The screen opens with a dozen random splats and keeps auto-splatting every
second or so while you are idle, so it never sits still.

## Architecture

```mermaid
flowchart LR
    subgraph input["input.rs"]
        K["keys → Action"] --> PTR["Pointer<br/>mouse delta / virtual cursor"]
    end

    PTR -->|"Splat { x, y, dx, dy, rgb }"| SIM

    subgraph sim["sim.rs · flat Vec of f32, ping-pong"]
        SIM["Sim<br/>vel u,v · dye r,g,b"]
        SIM --> STEP["step(dt = 0.016)"]
        STEP --> SIM
    end

    SIM -->|"dye field"| RS

    subgraph render["render.rs"]
        RS["resample<br/>cols × rows×2 px"] --> SH["shade + bloom<br/>(parallel)"]
        SH --> ENC["▀ + SGR encoder<br/>(serial)"]
    end

    ENC -->|"one write_all"| TERM(["terminal"])

    subgraph frame["main.rs"]
        LOOP["event::poll(remaining budget)"] --> STEP
        LOOP --> RS
        LOOP --> ENC
    end
```

| Module | Responsibility |
| --- | --- |
| `src/main.rs` | event loop, terminal lifecycle, overlay text, adaptive quality, `--bench` |
| `src/sim.rs` | curl, vorticity, divergence, Jacobi pressure, projection, advection, splats |
| `src/render.rs` | resample, bloom, shading, ANSI half-block encoder, text panels |
| `src/input.rs` | keys → actions, mouse/arrow → splats |
| `src/color.rs` | HSV splat colours, allocation-free decimal writers, escape emission |

### Per frame, in the solver

```mermaid
flowchart TD
    A["1 · curl of velocity"] --> B["2 · vorticity confinement<br/>strength = vorticity (30)"]
    B --> C["3 · divergence<br/>reflective walls"]
    C --> D["4 · pressure<br/>p *= 0.8, then 20 × Jacobi"]
    D --> E["5 · gradient subtract<br/>= projection"]
    E --> F["6a · advect velocity<br/>velocity diffusion 0.2"]
    F --> G["6b · advect dye<br/>density diffusion 1.0"]
    G --> H(["next frame"])
```

### Per frame, on the way to the screen

```mermaid
flowchart LR
    DYE["dye 256² RGB f32"] --> RS["resample<br/>bilinear, par_chunks_mut"]
    RS --> PIX["pixels 240×80<br/>RGB f32"]
    PIX --> BL["bloom<br/>threshold → 2× gaussian"]
    PIX --> SH["shade<br/>normal from dye gradient"]
    BL --> ADD["+ bloom × 0.65"]
    SH --> ADD
    ADD --> GAIN["× 2.2 gain → u8"]
    GAIN --> ENC["▀ encoder<br/>escape only when colour changes"]
    ENC --> BUF["one reusable Vec of u8"]
    BUF --> W(["write_all + flush"])
```

### A mouse drag, end to end

```mermaid
sequenceDiagram
    autonumber
    participant T as terminal
    participant M as main
    participant I as input.Pointer
    participant S as sim::Sim
    participant R as render::Render

    T->>M: MouseEvent::Drag(dx, dy)
    M->>I: mouse(event, cols, rows, 55)
    I-->>M: Splat { x, y, dx·55, dy·55, colour }
    M->>S: splat(...) — dye + velocity impulse

    loop every ~16.7 ms
        M->>S: step(0.016)
        M->>R: resample / bloom / shade / build
        M->>T: write_all(frame)
        T-->>M: Event::Resize? / keys?
    end
```

### Terminal lifecycle

```mermaid
stateDiagram-v2
    [*] --> RawMode
    RawMode --> AlternateScreen: hide cursor · capture mouse · clear
    AlternateScreen --> Running
    Running --> Running: keys · mouse · Event::Resize
    Running --> Restored: q · Esc · Ctrl+C · SIGINT/TERM/HUP · panic
    Restored --> [*]
```

## How it works

### Data layout that fits in cache

Every field is a flat, row-major `Vec<f32>`, double buffered and ping-ponged
with `std::mem::swap` — no `Vec<Vec<_>>`, no allocation inside the frame loop.

```mermaid
graph LR
    subgraph vel["velocity · 128×128 interleaved"]
        V["u0 v0 u1 v1 u2 v2 …"]
    end
    subgraph dye["dye · 256×256 interleaved"]
        D["r0 g0 b0 r1 g1 b1 …"]
    end
    subgraph aux["per-pass scratch (no alloc)"]
        A1["curl 128²"]
        A2["div 128²"]
        A3["pressure 128² ×2"]
    end
```

Velocity is interleaved (`[u, v]` per cell) and dye is interleaved
(`[r, g, b]`). Advection bilinearly reads all components at the same four taps,
so interleaving keeps each tap inside one cache line instead of touching two or
three separate planes; the single-component passes walk the buffer sequentially
anyway, so the doubled stride is bandwidth-neutral. (Separate planes were *not*
benchmarked side-by-side — this is the locality argument, and the advection
passes are the most expensive part of the solver.)

Velocity is stored in **normalised field widths per second** (`1.0` crosses the
whole field in a second), which keeps texel-size factors out of the solver so
the motion feels the same at 32 and at 512 resolution. Every pass clamps
velocity and replaces non-finite values with 0, so a pathological splat cannot
poison the field — verified: 0 non-finite samples after thousands of frames.

### Every pass is a rayon row pass

```mermaid
flowchart TB
    ROW["par_chunks_mut(w)"] --> T1["thread 1 · rows 0…15"]
    ROW --> T2["thread 2 · rows 16…31"]
    ROW --> T3["thread 3 · rows 32…47"]
    ROW --> T4["thread 4 · rows 48…63"]
    T1 --> JOIN["rayon join → next pass"]
    T2 --> JOIN
    T3 --> JOIN
    T4 --> JOIN
```

Batching rows into bands (fewer, larger jobs) was tried to cut fork/join
overhead and measured no reliable difference, so the simple one-row-per-task
form stayed. The one parallel split that *did* pay off is in the renderer:
shading + bloom + quantisation moved out of the serial encoder into a parallel
pass, 2.4x faster on that stage.

### Splats

Gaussians on both grids (`exp(-d²/r)`, `r = radius/100`), with `x` scaled by the
render aspect so drops stay round on a wide terminal. Two deliberate departures
from the original's numbers, both because a terminal cell is roughly 50x larger
than a pixel of the demo's canvas: a splat deposits `0.35` instead of `0.15`,
and the display applies a `2.2x` gain. Without them a single splat is a
two-cell, 12 %-brightness smudge; with them individual wisps read clearly and
overlapping ink still saturates to white.

### Rendering and the byte budget

```mermaid
flowchart LR
    subgraph glyph["one cell = two pixels"]
        TOP["fg color<br/>▀ upper half"]
        BOT["bg color<br/>lower half"]
    end
    ESC["SGR 38;2;r;g;b;48;2;r;g;bm"] --> glyph
    glyph --> BYTES["~3–40 bytes per cell"]
    BYTES --> NOTE["emitted only when the colour changed;<br/>rows addressed with CSI r;1H"]
```

The whole frame is encoded into one reusable `Vec<u8>` and written with a
single `write_all` + flush. Integers are written by hand
(`color::push_u8`) — there is no `format!` in the hot loop, and an escape is
only emitted when the colour actually changed since the previous cell.

## Performance

Measured with `--bench` (headless, 160x48 cells = 160x96 px, 8 threads on an
Intel i5-8350U, 4 cores / 8 threads). The `build` column predates the
parallel-shade change — it is ~2.4x faster in the final code.

| sim res | sim | resample | bloom | build | write | total | fps |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 128 | 1.89 ms | 0.11 ms | 0.06 ms | 1.03 ms | 0.00 ms | 3.09 ms | 323 |
| 256 | 5.98 ms | 0.19 ms | 0.07 ms | 0.98 ms | 0.00 ms | 7.23 ms | 138 |
| 512 | 22.5 ms | 0.36 ms | 0.08 ms | 0.94 ms | 0.00 ms | 23.9 ms | 42 |

In a real 140x45 terminal at 128 res the same machine (boosting) reported
**57.6 fps, 3.0 ms/frame** with the breakdown `sim 1.89 / build 0.78 (before
the parallel split) / write 0.28 / resample 0.10` — most of the 16.7 ms budget
is idle, because a frame is only 50–90 KiB and the tty `write_all` is cheap.
Later runs on the same laptop measured 55.6 fps at 110x36 with everything at
~0.8 GHz (`sim 11.7 / build 1.7 / write 0.6`): the limiter still holds close to
60 fps when the CPU is four times slower.

Notes from the tuning pass:

* **Sim is the slowest stage**, dominated by the 20 Jacobi sweeps and the dye
  advection. Band-batching rows to cut rayon fork/join overhead measured no
  reliable difference over 1500-frame A/B runs, so the simpler form stayed.
* **Build was second**, dominated by the per-pixel shading math (four `sqrt`s
  per pixel) inside the serial encode loop. Moving shading + bloom +
  quantisation into a parallel pass dropped it from 5.2 ms to 2.2 ms in a
  like-for-like A/B (2.4x) at the same terminal size.
* These Ultrabooks throttle: after minutes of 8-thread load the same binary
  measured ~4x slower (CPU pinned at 0.8 GHz), which is why every number above
  is labelled with the clock state it was taken at.

Targets: 60 FPS at 128 and 30+ at 256 — both met with a wide margin on a normal
laptop; `--res 512` is the "hurt me" setting.

## Tuning tips

* Start at 128. `--res 256` is noticeably sharper and still fast; 512 is heavy.
* The frame rate is set by the *terminal write* as much as by the maths: a
  200x60 window is 24 000 cells and up to ~1 MB per frame when every cell
  changes colour. Smaller windows are much cheaper than higher sim resolution,
  and kitty / alacritty / wezterm are several times faster than VTE terminals
  here.
* Adaptive quality drops the sim resolution one step when the average frame time
  has been over 20 ms for 2 s, and says so in the bottom-left status line. It
  cannot fix a terminal-bound frame — only a sim-bound one.
* Higher `vorticity` = tighter swirls, lower = smoother smoke. `pressure` below
  ~0.5 makes the projection soft and the fluid mushy; `splat radius` 0.05 is a
  thin pen, 1.0 is a firehose.

## Tests that were run

* `cargo clippy --all-targets -- -D warnings` clean, `cargo build --release`
  with no warnings.
* `--bench` at 128/256/512: no panics, velocity stays bounded (`max |v| ~0.8`
  of an 8.0 clamp), 0 non-finite samples.
* Live PTY: resize larger (24→35 rows) and smaller (35→18 rows) while running —
  the frame follows the new size, no panic.
* Quit paths `q`, `Esc`, `Ctrl+C`, external `SIGTERM`, and a forced panic
  (`TERMINAL_COLOR_PANIC_AFTER=3 terminal-color`) all leave the shell clean: alternate
  screen left, cursor shown, mouse reporting off. `SIGKILL` cannot be trapped by
  any process; that is the one case where `reset` is needed afterwards.
* Frame-level capture: the app's ANSI output was decoded back into colour cells
  and rendered as images (the GIF at the top), which is how the invisible-splat
  brightness bug was found.
* `--demo` for 6 s at 110x32, decoded from the PTY: 82% of cells lit, 52k
  distinct colours, 6 populated hue clusters (changing the ink every ~1 s is
  what keeps several hues on screen at once), and `h` sent mid-run still
  toggles the overlay — keys keep working in demo mode.

## Project layout

```
src/main.rs    event loop, terminal lifecycle, overlay, adaptive quality, --bench, --demo
src/sim.rs     curl → vorticity → divergence → Jacobi → projection → advect → splats
src/render.rs  resample, bloom, shading, ANSI half-block encoder, text panels
src/input.rs   keys → actions, mouse/arrow → splats, self-driving Demo pen
src/color.rs   HSV splat colours, allocation-free decimal writers, escapes
demo.gif       real capture of the binary, recorded with --demo
```

## Limitations

* The sim grid is square and displayed stretched to the terminal's wide aspect
  (splats are compensated, so drops are round): a 16:9 window shows 16:9 fluid,
  not a distorted field.
* No sunrays — deliberately, it is the original's optional extra.
* Output is not gamma corrected and each channel goes through a Reinhard tone
  map (`v*k/(1+v*k)`) so heavy ink keeps its gradients instead of clipping to
  flat white; the original writes the raw value and clips.

## Related

* [Pavel Dobryakov — WebGL Fluid Simulation](https://paveldogreat.github.io/WebGL-Fluid-Simulation/) ([source](https://github.com/PavelDoGreat/WebGL-Fluid-Simulation))
* Jos Stam, *Stable Fluids*, SIGGRAPH 1999 — [doi:10.1145/311535.311548](https://doi.org/10.1145/311535.311548)
* [crossterm](https://github.com/crossterm-rs/crossterm) · [rayon](https://github.com/rayon-rs/rayon) · [rand](https://github.com/rust-random/rand) · [signal-hook](https://github.com/vorner/signal-hook)

## License

MIT.
