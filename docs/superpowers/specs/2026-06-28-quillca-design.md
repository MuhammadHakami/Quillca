# Quillca — design spec

**Date:** 2026-06-28
**Status:** approved (build in progress)
**License:** Apache-2.0

Quillca is a Linux, Rust reimplementation of [OnTopReplica](https://github.com/LorenzCK/OnTopReplica):
a live, always-on-top *replica* (picture-in-picture clone) of any other window. Windows gets this
cheaply from the DWM thumbnail API; Linux has no single equivalent, so the capture mechanism splits
by display server. Design philosophy: **minimal I/O (ideally zero at runtime), minimal footprint,
all-Rust, fewest dependencies that don't force reinventing system primitives.**

## Target environment (verified on dev machine)

- GNOME + **Wayland** session (Xwayland available at `DISPLAY=:0`).
- **NVIDIA RTX 4090, proprietary driver 610.43, OpenGL 4.6.** This is the hardest case for the X11
  `texture-from-pixmap` path — hence the hybrid capture design and the runtime `--probe`.
- Dev libs present: x11, xcb, xcomposite, xdamage, xfixes, egl 1.5, gl, glesv2, libpipewire 1.6.
- xdg-desktop-portal present (gnome.portal).

## Cross-platform stance (decided 2026-06-28)

Goal: native on Windows, macOS, Linux. **Tauri was evaluated and rejected** — it has no API to
capture another window, its IPC is message-passing with no zero-copy to the webview (a community
benchmark hit ~300 ms/frame piping frames to a canvas), and its own docs steer live-frame rendering
to egui-in-Rust anyway. A webview layer directly violates the zero-I/O / minimal-footprint / high-FPS
requirements. The chosen stack (`winit` + `glow` + `egui`) is *already* cross-platform (always-on-top,
transparency, borderless, click-through, multi-window on all three OSes) at ~30–60 MB RAM vs Tauri's ~150 MB.

The only OS-specific code is the capture backend, behind the `Capturer` trait:

| OS | native zero-copy capture |
|----|--------------------------|
| Linux X11 | XComposite + EGLImage → GL texture (M1) |
| Linux Wayland | xdg-desktop-portal + PipeWire dmabuf (M1, `portal` feature) |
| Windows | Windows.Graphics.Capture → D3D11 texture (M2) |
| macOS | ScreenCaptureKit → IOSurface → GL texture (M2) |

**Delivery = Linux-first.** Milestone 1: a polished, profiled, fully-working Linux app (verifiable on
the dev machine). Milestone 2: Windows + macOS backends drop into the trait, with GitHub Actions CI
building all three OSes. Module layout is cfg-gated from day one so M2 adds files, not rewrites.

## Core principles

1. **App window is always an X11/Xwayland client.** Forced X11 winit backend so `_NET_WM_STATE_ABOVE`
   (always-on-top) and input passthrough (click-through) work reliably even on GNOME/Wayland, where a
   native Wayland client cannot request always-on-top.
2. **Capture is a pluggable `Capturer` trait.** Two backends behind one interface:
   - **X11 (default, featherlight):** `XCompositeNameWindowPixmap` → `eglCreateImageKHR(EGL_NATIVE_PIXMAP_KHR)`
     → `glEGLImageTargetTexture2DOES` → GL texture. Zero buffer copies, no streaming, GPU composites.
   - **portal (opt-in cargo feature `portal`):** xdg-desktop-portal ScreenCast → PipeWire → GL texture.
     Captures native-Wayland-only windows; needed as a fallback where NVIDIA-Xwayland refuses the pixmap import.
3. **Near-zero idle CPU:** subscribe to **XDamage** on each source window; redraw only on damage,
   throttled to `--fps` (default 60). Static source → no events → no redraws → ~0% CPU.
4. **Zero runtime I/O:** no config file, no disk writes. Config via CLI flags + runtime hotkeys/menu,
   state in memory. Icon embedded via `include_bytes!`. Logging only with `--debug` (stderr).
5. **Flexibility over defaults:** smart auto-detection (`--backend auto`) but every choice is overridable
   (`--backend x11|portal`, `--fps`, `--opacity`, `--region`, `--grid`, etc.).

## Capture pipeline (X11 backend)

```
source window id
  └─ XCompositeRedirectWindow (only if no active compositor; on GNOME the compositor already redirects)
  └─ XCompositeNameWindowPixmap(source) ──► Pixmap (auto-updates as source redraws)
       └─ eglCreateImageKHR(dpy, NO_CONTEXT, EGL_NATIVE_PIXMAP_KHR, pixmap, NULL)
            └─ glEGLImageTargetTexture2DOES(GL_TEXTURE_2D, image)   # one texture, lives for source lifetime
  XDamage(source) ──► damage event ──► request_redraw ──► draw textured quad (crop + opacity) ──► swap
```

Pixmap/EGLImage are recreated only on source resize (ConfigureNotify) or remap, never per frame.

## Modules (small, focused files)

| file | responsibility |
|------|----------------|
| `main.rs` | wire CLI → app, run event loop |
| `cli.rs` | arg parsing (pico-args), `--probe`, `--list` |
| `config.rs` | in-memory config/options structs, defaults |
| `app.rs` | orchestration: multiple replicas, grid mode, global hotkeys, winit `ApplicationHandler` |
| `window.rs` | one replica window: winit window (borderless/transparent/always-on-top/click-through), per-window state |
| `render.rs` | EGL context (khronos-egl), glow, textured-quad shader, egui_glow painter |
| `ui.rs` | egui overlay: context menu, control panel, opacity slider, crop handles, stats |
| `region.rs` | crop rect + aspect-ratio math |
| `xconn.rs` | X11 connection, EWMH window list/titles, interactive click-to-pick, atoms, XGrabKey hotkeys |
| `capture/mod.rs` | `Capturer` trait + `Frame`/`SourceInfo`, backend selection + `probe()` |
| `capture/x11.rs` | XComposite + EGLImage + XDamage engine |
| `capture/portal.rs` | (feature `portal`) ashpd ScreenCast + pipewire stream → texture |

## Features

### v1 (this build)
Live always-on-top replica · free + aspect-locked resize · region crop with drag handles ·
opacity · click-through toggle · **multiple replicas as separate windows AND a tiled grid mode** ·
right-click context menu + hover control panel (warm-brown themed, better UX than OnTopReplica) ·
global hotkeys (XGrabKey) · interactive click-to-pick window · `--list` windows · CLI launch ·
`--probe` backend self-test · auto backend selection.

### Deferred / opt-in
- `portal` feature (PipeWire) — built only with `--features portal`.
- Click-forwarding (XTEST synthetic events to source) — phase 2, X11-only.
- Session restore — intentionally omitted (would require disk I/O against the zero-I/O principle;
  CLI flags reproduce any layout).

## Dependencies (lean, all-Rust bindings)

`winit` (window/loop), `glow` (GL), `egui` + `egui-winit` + `egui_glow` (UI), `x11rb`
(composite/damage/xfixes/EWMH — pure Rust), `khronos-egl` (EGL + EGLImage), `pico-args` (CLI),
`raw-window-handle` (handle glue). Optional `portal` feature: `ashpd`, `pipewire`.
Dropped vs. first draft: `glutin`/`glutin-winit` (EGL done directly via khronos-egl) and
`global-hotkey` (XGrabKey via x11rb) — fewer packages, no reinvention of anything non-trivial.

## Build / packaging

Release profile: `lto=true, opt-level=3, codegen-units=1, panic="abort", strip=true`.
AUR: `PKGBUILD` (source) + `.SRCINFO` + `quillca.desktop` + `assets/quillca.svg` (brown book + feather quill).
`paru -S quillca` / `yay -S quillca`. Binary `quillca` to `/usr/bin`; runs from terminal or `.desktop`.

## Profiling plan

`--stats` egui overlay (redraw rate, frame time). Baseline then optimize with `perf stat`,
`heaptrack`, `valgrind --tool=massif`. Targets: idle ~0% CPU (damage-driven), low single-digit MB
RSS per replica beyond shared GL/egui baseline.

## Implementation note (capture pivot, 2026-06-28)

The spec above planned zero-copy `GLX_EXT_texture_from_pixmap`. In practice it renders **black** for
composite window pixmaps under NVIDIA-Xwayland (the dev hardware). Shipped capture is therefore
**MIT-SHM**: `XCompositeNameWindowPixmap` → `shm_get_image` into a System V shared-memory segment →
`glTexSubImage2D`. Still damage-driven and shared-memory (no socket round-trip), works on every driver;
not literally zero-copy but ~0% idle CPU and `--fps`-bounded when busy (see docs/PERFORMANCE.md). GLX is
retained for hardware-accelerated *rendering*; EGL+dmabuf is reserved for the Wayland/portal backend.

## Known risks

- **NVIDIA-Xwayland EGLImage-from-pixmap** may fail → `--probe` detects it; portal feature is the
  documented fallback. Mesa (Intel/AMD) expected solid.
- A handful of native-Wayland-only apps are invisible to the X11 backend until the portal feature is used.
