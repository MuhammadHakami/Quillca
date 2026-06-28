# Performance notes

Quillca's design target: **~0% CPU when the source is idle**, controllable cost when it's busy, and a
small, predictable memory footprint. This documents what was measured and the optimizations applied.

## How capture stays cheap

- **Zero-copy GPU capture (DRI3 dma-buf).** The source window's GPU buffer is imported as an `EGLImage`
  and bound to a texture — **no GPU→CPU readback**. Measured capture cost: **~0.2 ms/frame for a 5K
  source** (the earlier MIT-SHM CPU-readback fallback was ~14 ms — that's the difference between a smooth
  mirror and ~18 fps). EGL uses the X11 *platform* display so it runs on the NVIDIA GPU, not llvmpipe.
- **Damage-driven, not polled.** An X11 reader thread blocks on `wait_for_event`; the winit loop sleeps
  on `ControlFlow::Wait` until a real event arrives. No source change ⇒ no wakeups ⇒ 0% CPU.
- **Damage re-armed at render time.** We call `XDamageSubtract` when we render, not on every
  `DamageNotify`. Because the source can't emit another damage event until the region is emptied, event
  traffic collapses from the source's frame rate to *our* render rate.
- **`--fps` cap.** Damage that arrives sooner than `1/fps` since the last frame is deferred; the loop
  schedules a single `WaitUntil` wakeup. So `--fps` is a real CPU lever.
- **Texture storage reuse.** `glTexImage2D` allocates once (and on resize); per-frame uploads use
  `glTexSubImage2D` into existing storage.
- **No per-frame heap churn on the hot path.** Single-source replicas skip the grid `Vec`; the window
  title is borrowed, not cloned.

## Measured (NVIDIA RTX 4090, GNOME/Xwayland, `--release`)

| Scenario | CPU | RSS |
|----------|-----|-----|
| Static source, idle | **0.0%** | — |
| 5K (5120×2880) game @ `--fps 1` | **0.8%** | ~210 MB |
| 5K game @ `--fps 15` | ~12% | ~210 MB |
| 5K game @ `--fps 60` | ~19% | ~210 MB |
| Static source @ `--fps 60` | 0.0% | ~177 MB |

The 5K @ 60 fps figure is a deliberate stress case (re-uploading a 14.7-megapixel frame 60×/s). Typical
windows (≤1080p) sit in the low single digits. RSS ≈ NVIDIA GL driver baseline (~100 MB here) + two
buffers (shared-memory image + GL texture) that scale with the **source** size; on Mesa the baseline is
far smaller.

### The bug that mattered most

Early profiling showed flat ~19% CPU regardless of `--fps`. Cause: `WindowEvent::RedrawRequested` was
being fed back into `egui_winit::State::on_window_event`, which then requested *another* repaint —
spinning the loop at the monitor's refresh rate (165 Hz) and ignoring the cap. Fix: don't route the
redraw event back into egui. Result: 5K @ `--fps 1` dropped from 18.8% → 0.8%.

## Profiling it yourself

```sh
cargo build --release
./target/release/quillca --id <xid> --fps 30 --debug   # --debug prints frames/s
# CPU/RSS over an interval (pid P):
awk '{print $14+$15}' /proc/$P/stat   # utime+stime (clock ticks); sample twice, divide by CLK_TCK
awk '/VmRSS/{print $2}' /proc/$P/status
```

Heavier tools: `perf stat -p <pid>`, `heaptrack ./target/release/quillca ...`,
`valgrind --tool=massif`.

## Measured (NVIDIA RTX 4090, GNOME/Xwayland, release)

| Source | fps | CPU |
|--------|-----|-----|
| 5120×2880 (5K) game @ `--fps 60` | 60 | **~1.0%** |
| static source (no change) | — | **0.0%** (idle) |

Earlier iterations for contrast: XShm CPU-readback was 18fps @ ~19%; naïve dma-buf (re-import every
frame) was 60fps @ 2.7%.

## How fps stays decoupled from cost

- **Timer-paced redraw while live.** Rendering runs on the `--fps` timer whenever the source recently
  damaged, re-blitting its current GPU buffer — so the mirror tracks the source's rate instead of being
  capped by damage-event delivery latency (which had pinned it to ~18fps).
- **EGLImages cached by dma-buf inode.** A double/triple-buffered (flipping) source reuses its 2-3
  imports instead of `eglCreateImage`/destroy every frame, so utilization barely scales with fps.
- **egui pass skipped during plain mirroring** — only run when the menu/crop overlay is visible.

The residual ~1% is the per-frame DRI3 "which buffer is current?" round-trip + bind + blit + swap.
