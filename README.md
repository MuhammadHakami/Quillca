<div align="center">
  <img src="assets/quillca.svg" width="120" alt="Quillca logo">

  # Quillca

  **A live, always-on-top replica of any window — picture-in-picture for your desktop.**

  Linux · Rust · featherlight · damage-driven. A spiritual port of
  [OnTopReplica](https://github.com/LorenzCK/OnTopReplica) (Windows) to Linux.

  [Install](#install) · [Usage](#usage) · [How it works](#how-it-works) · [Performance](#performance) · [Build](#build-from-source)
</div>

---

Quillca mirrors another window into a small, borderless, **always-on-top** window you can park
anywhere — watch a render, a video, a build log, or a chat while you work in something else. The clone
updates live and costs almost nothing: it captures through **shared memory** (no socket round-trip) and
only repaints when the source actually changes (**0% CPU when idle**, capped by `--fps` when busy).

## Features

- **Live always-on-top replica** of any X11/Xwayland window.
- **Multiple replicas** — each in its own window, or **tiled together in one grid window**.
- **Region crop** — show just part of the source, drag-to-select.
- **Opacity**, **keep-aspect** (or free) resize, **click-through** (clicks pass to whatever's beneath).
- **Pick by click**, by title substring, or by window id; list windows from the terminal.
- **Global hotkeys**, a warm-themed hover control strip, and a `--probe` self-test.
- **Zero runtime disk I/O** — no config files; everything is CLI flags + live controls, state in memory.
- Tiny dependency set, no GTK/Qt, no webview. Runs from the terminal or your app menu.

## Install

### Arch Linux (AUR)

```sh
paru -S quillca      # or: yay -S quillca
```

(Packaging lives in [`packaging/`](packaging/): a source `PKGBUILD` + `.SRCINFO`, with notes for a
`quillca-git` VCS variant.)

### From source

```sh
cargo install --path .        # or: cargo build --release  →  target/release/quillca
```

## Usage

Run with no arguments and **click the window you want to mirror**:

```sh
quillca
```

Or name targets explicitly (repeatable):

```sh
quillca --list                          # list capturable windows (id, size, title)
quillca --title "Firefox"               # mirror first window whose title contains "Firefox"
quillca --id 0x04e00003 --opacity 0.85  # mirror by id, 85% opacity
quillca --title mpv --title Discord --grid     # two sources tiled in one window
quillca --title Logs --region 0,0,1,0.2 --click-through   # crop to the top strip, click through
```

### Options

| Flag | Meaning |
|------|---------|
| `--id <xid>` / `--title <substr>` / `--pick` | choose source(s); repeatable. Default: click-to-pick |
| `--backend auto\|x11\|portal` | capture backend (default `auto` → x11) |
| `--fps <n>` | max redraw rate (default 60); lower = lighter CPU on busy sources |
| `--opacity <0..1>` | window opacity |
| `--region x,y,w,h` | crop to a normalized sub-rectangle of the source |
| `--grid` | tile all targets inside one window |
| `--click-through` | clicks pass through to the window beneath |
| `--no-aspect` | allow free resize (default keeps the source's aspect ratio) |
| `--list` / `--probe` | list windows / test which backends work here, then exit |
| `--debug` | log to stderr (also disables the NV-GLX noise filter) |

### Controls (per replica window)

| Action | Result |
|--------|--------|
| hover | show the control strip (opacity, aspect, crop, reset, close) |
| drag | move the window |
| scroll | resize (keeps aspect unless `--no-aspect`) |
| `Esc` / `q` | close this replica |
| **Super+Shift+C** | toggle click-through (global) |
| **Super+Shift+Q** | quit all replicas (global) |

Check your machine before reporting issues:

```sh
quillca --probe
```

## How it works

Windows hands apps a free live thumbnail (the DWM API OnTopReplica uses). Linux has no single
equivalent, so Quillca uses the right native primitives, behind one `Capturer` seam:

- **X11 / Xwayland (now):** `XCompositeNameWindowPixmap` gives the source's offscreen pixmap;
  **MIT-SHM** (`shm_get_image`) copies it into a shared-memory segment — no socket round-trip — which we
  upload to a GL texture. **XDamage** tells us exactly when the source changed, and we only re-copy then
  (and re-arm damage at render time, so events collapse to the render rate). An idle source ⇒ no events
  ⇒ no redraws ⇒ **0% CPU**.
- **Wayland-native (opt-in `--features portal`):** xdg-desktop-portal ScreenCast + PipeWire, for windows
  the X11 path can't see.

Rendering is one shared **GLX** GL context (`glow`) with an `egui` overlay for the controls — no GTK,
no Qt, no webview. The app's own window is always an **X11/Xwayland client** (winit forced to X11) so
`_NET_WM_STATE_ABOVE` (always-on-top) and input pass-through work reliably even on GNOME/Wayland, where a
native Wayland client can't request always-on-top.

> **Why GLX, not EGL, on X11?** On NVIDIA's proprietary driver, `eglGetDisplay(EGL_DEFAULT_DISPLAY)`
> falls back to Mesa → **llvmpipe (software)**; GLX routes to the NVIDIA vendor for true hardware
> acceleration. **Why MIT-SHM, not `GLX_EXT_texture_from_pixmap`?** The zero-copy texture-from-pixmap
> path renders **black** for composite window pixmaps under NVIDIA-Xwayland, so the shared-memory copy is
> the portable path that actually works on every driver. (EGL+dmabuf is reserved for the Wayland backend.)

## Performance

Measured on the dev box (NVIDIA RTX 4090, GNOME/Xwayland, release build):

| Scenario | CPU | Notes |
|----------|-----|-------|
| Any source, **idle** (no change) | **0%** | damage-driven; the event loop sleeps |
| 1280×720 video @ 60 fps | ~2–4% | typical case |
| **5120×2880 (5K) game** @ `--fps 1` | **0.8%** | `--fps` directly bounds cost |
| 5K game @ `--fps 15` | ~12% | |
| 5K game @ `--fps 60` | ~19% | 14.7 MP re-uploaded 60×/s — worst case |

Binary ~5.9 MB (stripped, LTO). RSS is the NVIDIA GL driver baseline (~100 MB on this box) plus two
buffers (shm + texture) that scale with the **source** resolution — a few MB for normal windows, ~120 MB
for a 5K source. On Mesa (Intel/AMD) the baseline is much lower. Profiling notes: [docs/PERFORMANCE.md](docs/PERFORMANCE.md).

### Design philosophy

Minimal I/O (ideally zero at runtime), minimal footprint, all-Rust, and the fewest dependencies that
don't mean reinventing system primitives. The hot path does **no allocations and no disk access**; the
event loop sleeps until the source changes.

## Platforms

| Platform | Status |
|----------|--------|
| Linux X11 / Xwayland | ✅ supported (milestone 1) |
| Linux Wayland-native | ⏳ `--features portal` (PipeWire) |
| Windows | 🗺️ milestone 2 — `Windows.Graphics.Capture` behind the same `Capturer` trait |
| macOS | 🗺️ milestone 2 — `ScreenCaptureKit` |

The stack (`winit` + `glow` + `egui`) is already cross-platform; only the capture backend is
OS-specific, which is why the trait seam exists from day one.

## Build from source

```sh
git clone https://github.com/mohhakami/quillca && cd quillca
cargo build --release        # needs: rust, libGL (mesa or nvidia), libX11 + the usual X libs
cargo build --release --features portal   # also build the Wayland/PipeWire backend (when available)
```

The release profile is tuned for size and speed (`lto`, `opt-level=3`, `codegen-units=1`,
`panic=abort`, `strip`). The binary lands at `target/release/quillca`.

### Run it after building

Run the binary straight from the build tree — no install needed:

```sh
./target/release/quillca                      # click a window to mirror it
./target/release/quillca --probe              # check this machine works
./target/release/quillca --list               # list capturable windows
./target/release/quillca --title Firefox --opacity 0.85
./target/release/quillca --id 0x04e00003 --fps 30
./target/release/quillca --help               # all flags
```

(All flags and runtime controls are in [Usage](#usage) above — they're identical whether you run the
built binary, a `cargo install` copy, or the AUR package.)

For convenience, put it on your `PATH` so you can just type `quillca`:

```sh
cargo install --path .        # installs to ~/.cargo/bin/quillca  (ensure ~/.cargo/bin is on PATH)
# then:
quillca --title mpv
```

Optional — install system-wide with the desktop launcher + icon (so it shows in your app menu), the
same paths the AUR package uses:

```sh
sudo install -Dm755 target/release/quillca            /usr/bin/quillca
sudo install -Dm644 packaging/quillca.desktop         /usr/share/applications/quillca.desktop
sudo install -Dm644 assets/quillca.svg                /usr/share/icons/hicolor/scalable/apps/quillca.svg
```

## Known notes

- **NVIDIA + Xwayland** prints a harmless `Xlib: extension "NV-GLX" missing` flood; Quillca filters it
  out of normal runs (use `--debug` to see raw stderr). It does not occur on a native X11 session.
- A few **native-Wayland-only** windows aren't visible to the X11 backend until you build the `portal`
  feature.

## License

[Apache-2.0](LICENSE). Contributions welcome.
