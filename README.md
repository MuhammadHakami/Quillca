<div align="center">
  <img src="assets/quillca.svg" width="110" alt="Quillca logo">

  # Quillca

  **A live, always-on-top picture-in-picture clone of any window — for Linux.**

  Featherlight · zero-copy · damage-driven · no "Remote Desktop" prompt.

  [Install](#install) · [Usage](#usage) · [Controls](#controls) · [Roadmap](#roadmap)
</div>

---

> ### *“Grinding an MMO game while studying NeuroScience? what a coincident, ME TOO.”*

Quillca mirrors another window into a small, borderless, **always-on-top** window you can park
anywhere — so you can keep a lecture, a stream, a chat, or a build log in view **while something else
is fullscreen**. The clone is live and costs almost nothing: **0% CPU when idle**, ~1% mirroring a
60 fps source.

<div align="center">
  <img src="docs/screenshots/gaming-pip.png" width="860" alt="Quillca mirroring a neuroscience lecture on top of a fullscreen game">
  <br><sub><i>Studying a neuroscience lecture (top-left, picture-in-picture) without leaving the raid.</i></sub>
</div>

## Use it for

- 🎮 **Game + watch** — a guide, video, Discord, or stream chat floating over your fullscreen game.
- 📺 **Stream** — keep chat, alerts, or notes on top while you play.
- 👩‍💻 **Work** — pin a log, doc, or video call over your editor.

## Install

### Arch Linux (AUR) — also adds it to your app menu

```sh
paru -S quillca      # or: yay -S quillca
```

### From source

```sh
git clone https://github.com/MuhammadHakami/Quillca && cd Quillca
cargo build --release            # → target/release/quillca
```

### Make it an app in your launcher

So **Quillca** shows up alongside your other apps (icon + click to launch):

```sh
cargo install --path .                                                    # quillca → your PATH
install -Dm644 packaging/quillca.desktop ~/.local/share/applications/quillca.desktop
install -Dm644 assets/quillca.svg ~/.local/share/icons/hicolor/scalable/apps/quillca.svg
```

The AUR package does this for you, system-wide.

## Usage

Run with no arguments — it **auto-mirrors your last-active browser window**:

```sh
quillca
```

Or choose a target:

```sh
quillca --list                          # list mirrorable windows
quillca --title "Firefox"               # mirror the first window matching a title
quillca --id 0x04e00003 --opacity 0.85  # by window id, at 85% opacity
quillca --title mpv --title Discord --grid    # tile several sources in one window
```

`quillca --probe` checks your machine · `quillca --help` lists every flag.

## Controls

Right-click the replica for the menu — opacity, keep-aspect, click-through, crop, **live source switch**, close:

<div align="center">
  <img src="docs/screenshots/control-menu.png" width="380" alt="Quillca right-click control menu">
</div>

| Action | Result |
|--------|--------|
| **drag** | move the window |
| **drag edge/corner** · scroll | resize |
| **right-click** | options menu (incl. switch to another window) |
| **right-click → crop**, then drag | crop to a region |
| **`←` / `→`** | switch source |
| `c` | click-through — clicks pass to the game beneath |
| `Esc` / `q` | close |

Move/resize use a plain X `ConfigureWindow` (no WM interactive-move, no input grabs), so GNOME/KDE
**never** raise the "Remote Desktop / Allow Remote Interaction" prompt.

## Mirroring a Wayland browser

A browser in **native-Wayland** mode is invisible to X11 capture (a hard Wayland rule). Run it under
**Xwayland** and it just works — appears in the list and mirrors with zero prompts:

```sh
echo '--ozone-platform=x11' >> ~/.config/microsoft-edge-stable-flags.conf   # Edge
echo '--ozone-platform=x11' >> ~/.config/chrome-flags.conf                  # Chrome
```

Then fully quit and reopen the browser. (A one-time-picker portal path also exists behind
`--features portal` — see [docs/](docs/).)

## Roadmap

- [x] **Linux · X11 / Xwayland** — any EWMH desktop (GNOME, KDE Plasma 6+, XFCE, wlroots). *Shipping now.*
- [ ] **Multi-window** — several sources tiled in one window, with richer resizable layouts *(basic `--grid` works today)*.
- [ ] **Wayland-native capture** — mirror native-Wayland windows directly, via xdg-desktop-portal + PipeWire *(opt-in preview: `--features portal`)*.
- [ ] **Windows** — capture via `Windows.Graphics.Capture`, behind the same `Capturer` seam.
- [ ] **macOS** — capture via `ScreenCaptureKit`.

Only the capture backend is OS-specific — the rest of the stack (`winit` + `glow` + `egui`) is already
cross-platform, so each new platform is additive.

## How it stays light

Zero-copy GPU capture (XComposite + DRI3 dma-buf → EGLImage, no readback), repaints only when the
source actually changes, and sleeps at 0% CPU when idle. No GTK/Qt, no webview, tiny dependency set,
zero runtime disk I/O. Profiling notes: [docs/PERFORMANCE.md](docs/PERFORMANCE.md).

## License

[Apache-2.0](LICENSE). Contributions welcome.
