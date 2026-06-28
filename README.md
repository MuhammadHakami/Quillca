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

Run with no arguments — it **auto-mirrors your last-active browser window** and you can cycle to
other browsers with the arrow keys:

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
| **right-click** | options menu (opacity, keep-aspect, crop, reset, close) — nothing covers the view otherwise |
| **drag interior** | move the window (grab-free — no "Remote Desktop" prompt) |
| **drag edge/corner** | resize (resize cursor shown; e.g. top-left corner) |
| scroll | resize (keeps aspect unless `--no-aspect`) |
| **`←` / `→`** (or `n` / `p`) | switch source — cycle between browser windows |
| `c` (while focused) | toggle click-through |
| `Esc` / `q` | close this replica (close all → quit) |

Move/resize are done by repositioning the window directly (a plain X `ConfigureWindow`), **not** the
WM interactive-move — so GNOME/Wayland never raises the "Remote Desktop / Allow Remote Interaction"
prompt, and no remote access is enabled. **Click-through escape:** with `--click-through` on, the window
ignores clicks (so a game underneath stays usable); the moment you *focus* the replica (alt-tab to it)
it becomes interactive again, and `c` toggles it off for good — no global shortcut, nothing that
interrupts a game session.

Check your machine before reporting issues:

```sh
quillca --probe
```

## How it works

Windows hands apps a free live thumbnail (the DWM API OnTopReplica uses). Linux has no single
equivalent, so Quillca uses the right native primitives, behind one `Capturer` seam:

- **X11 / Xwayland (now):** `XCompositeNameWindowPixmap` names the source's offscreen pixmap; **DRI3**
  (`buffers_from_pixmap`) hands us its **GPU dma-buf**, which we import as an `EGLImage` and bind to a
  texture — **zero-copy, no GPU→CPU readback**. **XDamage** tells us exactly when the source changed, and
  we re-import only then (re-arming damage at render time, so events collapse to the render rate). Idle
  source ⇒ no events ⇒ no redraws ⇒ **0% CPU**. (A CPU **MIT-SHM** readback path is the fallback for
  buffers that can't be imported.)
- **Wayland-native (opt-in `--features portal`):** xdg-desktop-portal ScreenCast + PipeWire, for windows
  the X11 path can't see.

Rendering is one shared **EGL** GL context (`glow`) with an `egui` overlay for the controls — no GTK,
no Qt, no webview. The app's own window is always an **X11/Xwayland client** (winit forced to X11) so
`_NET_WM_STATE_ABOVE` (always-on-top) and input pass-through work reliably even on GNOME/Wayland, where a
native Wayland client can't request always-on-top.

## Performance

Measured on the dev box (NVIDIA RTX 4090, GNOME/Xwayland, release build):

| Metric | Value |
|--------|-------|
| capture cost / frame (5K source) | **~0.2 ms** (zero-copy dma-buf; the CPU-readback fallback was ~14 ms) |
| idle (source not changing) | **0% CPU** — damage-driven, event loop sleeps |
| active mirror | tracks the source's update rate, bounded by `--fps` |
| binary | ~5.9 MB (stripped, LTO) |

RSS is the NVIDIA GL driver baseline (~100 MB on this box) plus the GL texture; on Mesa (Intel/AMD) the
baseline is far smaller. The mirror's frame rate follows how often the **source** actually repaints (an
occluded/background window updates slowly by design). Profiling notes: [docs/PERFORMANCE.md](docs/PERFORMANCE.md).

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

Run it straight from the build tree (same flags as [Usage](#usage)):

```sh
./target/release/quillca                 # list windows
./target/release/quillca --title Firefox --opacity 0.85
```

To type just `quillca` from anywhere: `cargo install --path .` (puts it on your `PATH`).

## License

[Apache-2.0](LICENSE). Contributions welcome.

## Notes & rationale

- **EGL must use the X11 *platform* display.** `eglGetDisplay(EGL_DEFAULT_DISPLAY)` falls back to Mesa →
  llvmpipe (software) on NVIDIA; `eglGetPlatformDisplay(EGL_PLATFORM_X11, …)` selects the NVIDIA vendor
  for true hardware acceleration.
- **`GLX_EXT_texture_from_pixmap` doesn't work here** (renders black for composite window pixmaps under
  NVIDIA-Xwayland), so capture uses **DRI3 dma-buf → EGLImage** instead — also zero-copy, and it works.
- **No portal prompt:** move/resize use a plain `ConfigureWindow` (not the WM interactive-move that
  Mutter drives through RemoteDesktop), and there are no global input grabs — so GNOME/Wayland never
  shows "Remote Desktop / Allow Remote Interaction".
- A few **native-Wayland-only** windows aren't visible to the X11 backend until you build the `portal`
  feature.
