//! Orchestration: builds the shared EGL/GL + egui painter, creates replica windows, and drives
//! everything from one winit event loop. X11 damage/configure/destroy events arrive via an
//! `EventLoopProxy` from a reader thread, so the loop sleeps (≈0% CPU) until something actually changes.

use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::platform::x11::EventLoopBuilderExtX11;
use winit::window::WindowId;

use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::KeyButMask;

use crate::R;
use crate::capture::{self, x11::Source};
use crate::config::{Backend, Options, Region, Target};
use crate::gfx::Gfx;
use crate::ui::{self, UiAction};
use crate::window::Replica;
use crate::xconn::Xconn;

/// Events forwarded from the X11 reader thread into the winit loop.
pub enum UserEvent {
    X11(XEvent),
}

pub fn run(opts: Options) -> R<()> {
    if !opts.debug {
        crate::noise::filter_glx_spam();
    }
    let xconn = Xconn::connect()?;
    let _ = xconn.grab_hotkeys();

    // Resolve targets (including interactive click-to-pick) BEFORE spawning the reader thread.
    // Two threads waiting on one x11rb connection would race for the ButtonPress and the pick would
    // hang — so do all picking here, single-threaded, then hand concrete ids to the app.
    let targets = resolve_targets(&xconn, &opts)?;
    if targets.is_empty() {
        return Err("no window selected to replicate (try --list, or click one)".into());
    }

    let mut builder = EventLoop::<UserEvent>::with_user_event();
    builder.with_x11();
    let event_loop = builder.build()?;
    let proxy = event_loop.create_proxy();

    // Reader thread: block on X11 events, wake the loop. Idle source => no events => no wakeups.
    {
        let conn = xconn.conn.clone();
        std::thread::spawn(move || {
            loop {
                match conn.wait_for_event() {
                    Ok(ev) => {
                        if proxy.send_event(UserEvent::X11(ev)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
    }

    let mut app = App::new(xconn, opts, targets);
    event_loop.run_app(&mut app)?;
    Ok(())
}

/// Resolve CLI targets to concrete (id, title, size), de-duplicated. Runs before the event loop so
/// interactive picking owns the X connection alone.
fn resolve_targets(xconn: &Xconn, opts: &Options) -> R<Vec<(u32, String, (u32, u32))>> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for t in &opts.targets {
        let id = match t {
            Target::Id(id) => Some(*id),
            Target::Title(s) => xconn.resolve_title(s),
            Target::Pick => xconn.pick()?,
        };
        let Some(id) = id else { continue };
        if !seen.insert(id) {
            continue;
        }
        let (w, h) = xconn.geometry(id).unwrap_or((640, 400));
        out.push((id, xconn.title(id), (w as u32, h as u32)));
    }
    Ok(out)
}

struct App {
    xconn: Xconn,
    opts: Options,
    targets: Vec<(u32, String, (u32, u32))>,
    frame_interval: Duration,
    gfx: Option<Gfx>,
    painter: Option<egui_glow::Painter>,
    replicas: Vec<Replica>,
    compositor_active: bool,
    started: bool,
}

impl App {
    fn new(xconn: Xconn, opts: Options, targets: Vec<(u32, String, (u32, u32))>) -> App {
        let frame_interval = Duration::from_secs_f64(1.0 / opts.fps.max(1) as f64);
        App {
            xconn,
            opts,
            targets,
            frame_interval,
            gfx: None,
            painter: None,
            replicas: Vec::new(),
            compositor_active: true,
            started: false,
        }
    }

    fn boot(&mut self, el: &ActiveEventLoop) -> R<()> {
        // EGL on the default display; winit shares the same X server and we pin the window visual to
        // the EGL config's, so surfaces are always compatible (this is why transparency works).
        if capture::resolve(self.opts.backend) == Backend::Portal {
            return Err("portal backend not built — recompile with `--features portal`".into());
        }
        // Use winit's own Xlib display + screen so the GLX context and our windows share the connection.
        let (dpy, screen) = match el.display_handle()?.as_raw() {
            RawDisplayHandle::Xlib(h) => (
                h.display.map(|p| p.as_ptr()).unwrap_or(std::ptr::null_mut()),
                h.screen,
            ),
            _ => return Err("not running under X11/Xwayland (forced X11 backend)".into()),
        };
        let gfx = Gfx::new(dpy, screen)?;
        self.compositor_active = capture::x11::compositor_active(&self.xconn.conn);

        let targets = std::mem::take(&mut self.targets); // pre-resolved in run()

        // Window shells first (no sources yet — those need a current GL context).
        if self.opts.grid {
            let r = Replica::new(el, &gfx, &self.opts, (900, 600), "Quillca — grid".into())?;
            self.replicas.push(r);
        } else {
            for (_, title, (w, h)) in &targets {
                let size = scale_to_fit(*w, *h, 640, 420);
                let r = Replica::new(el, &gfx, &self.opts, size, title.clone())?;
                self.replicas.push(r);
            }
        }

        self.gfx = Some(gfx);
        {
            let gfx = self.gfx.as_mut().unwrap();
            gfx.make_current(self.replicas[0].window_xid)?;
            gfx.ensure_gl()?;
        }
        let gl = self.gfx.as_ref().unwrap().gl().ok_or("GL context init failed")?;
        let painter = egui_glow::Painter::new(gl, "", None, false).map_err(|e| format!("egui painter: {e}"))?;
        self.painter = Some(painter);

        // Now import the captures (needs a current GL context).
        let gfx = self.gfx.as_ref().unwrap();
        for (i, (id, _, _)) in targets.iter().enumerate() {
            let src = Source::new(self.xconn.conn.clone(), gfx, *id, self.compositor_active)?;
            let slot = if self.opts.grid { 0 } else { i };
            self.replicas[slot].sources.push(src);
        }
        // winit installs a fatal Xlib error handler; our zero-copy GLX pixmap traffic can raise
        // benign async errors (e.g. a source repainting/resizing mid-bind) that would otherwise crash
        // winit. Take over with a non-fatal handler for the app's runtime. (x11rb is unaffected —
        // it carries its own error path, not Xlib's.)
        crate::glx::install_error_handler();

        for r in &self.replicas {
            r.window.request_redraw();
        }
        Ok(())
    }

    fn index_of(&self, id: WindowId) -> Option<usize> {
        self.replicas.iter().position(|r| r.window.id() == id)
    }

    fn render(&mut self, idx: usize) -> UiAction {
        let gfx = match self.gfx.as_ref() {
            Some(g) => g,
            None => return UiAction::None,
        };
        if gfx.make_current(self.replicas[idx].window_xid).is_err() {
            return UiAction::None;
        }
        let size = self.replicas[idx].window.inner_size();
        let fb = (size.width.max(1) as i32, size.height.max(1) as i32);
        gfx.begin(fb);
        {
            let r = &mut self.replicas[idx];
            let (region, opacity) = (r.state.region, r.state.opacity);
            if r.sources.len() <= 1 {
                // Default path: one source fills the window — no per-frame Vec allocation.
                if let Some(s) = r.sources.first_mut() {
                    let _ = s.capture(gfx);
                    gfx.draw_tex((0, 0, fb.0, fb.1), s.texture, region, opacity, s.y_inverted);
                }
            } else {
                let cells = r.cells(fb); // grid mode (rare)
                for (s, vp) in r.sources.iter_mut().zip(cells.iter()) {
                    let _ = s.capture(gfx);
                    gfx.draw_tex(*vp, s.texture, region, opacity, s.y_inverted);
                }
            }
        }

        let painter = match self.painter.as_mut() {
            Some(p) => p,
            None => return UiAction::None,
        };
        let r = &mut self.replicas[idx];
        let raw = r.egui_state.take_egui_input(&r.window);
        let ctx = r.egui_ctx.clone();
        ctx.begin_pass(raw);
        let action = ui::build(&ctx, &mut r.state, r.title.as_str());
        let full = ctx.end_pass();
        r.egui_state.handle_platform_output(&r.window, full.platform_output);
        let prims = ctx.tessellate(full.shapes, full.pixels_per_point);
        painter.paint_and_update_textures(
            [fb.0 as u32, fb.1 as u32],
            full.pixels_per_point,
            &prims,
            &full.textures_delta,
        );
        gfx.swap(r.window_xid);
        let now = Instant::now();
        r.state.last_draw = now;
        r.state.pending = false;
        // egui asks for a repaint only when a widget is actually animating; idle returns MAX -> None,
        // so the loop sleeps. (Safe now that RedrawRequested is no longer fed back to egui.)
        r.state.repaint_at = full
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|vp| vp.repaint_delay)
            .filter(|d| *d != Duration::MAX)
            .map(|d| now + d);
        action
    }

    fn apply(&mut self, el: &ActiveEventLoop, idx: usize, action: UiAction) {
        match action {
            UiAction::Close => self.close(el, idx),
            UiAction::ResetCrop => {
                self.replicas[idx].state.region = Region::FULL;
                self.replicas[idx].window.request_redraw();
            }
            UiAction::None => {}
        }
    }

    fn close(&mut self, el: &ActiveEventLoop, idx: usize) {
        if idx >= self.replicas.len() {
            return;
        }
        if let Some(gfx) = self.gfx.as_ref() {
            let _ = gfx.make_current(self.replicas[idx].window_xid);
            self.replicas[idx].destroy(gfx);
        }
        self.replicas.remove(idx);
        if self.replicas.is_empty() {
            el.exit();
        }
    }

    fn source_gone(&mut self, el: &ActiveEventLoop, window: u32) {
        let mut empties = Vec::new();
        if let Some(gfx) = self.gfx.as_ref() {
            for (i, r) in self.replicas.iter_mut().enumerate() {
                if let Some(pos) = r.sources.iter().position(|s| s.window == window) {
                    let _ = gfx.make_current(r.window_xid);
                    r.sources[pos].destroy(gfx);
                    r.sources.remove(pos);
                    if r.sources.is_empty() {
                        empties.push(i);
                    } else {
                        r.window.request_redraw();
                    }
                }
            }
        }
        for &i in empties.iter().rev() {
            self.close(el, i);
        }
    }

    fn zoom(&mut self, idx: usize, delta: MouseScrollDelta) {
        let step = match delta {
            MouseScrollDelta::LineDelta(_, y) => y,
            MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
        };
        let factor = (1.0 + step * 0.1).clamp(0.5, 2.0);
        let r = &self.replicas[idx];
        let cur = r.window.inner_size();
        let nw = (cur.width as f32 * factor).clamp(80.0, 6000.0);
        let aspect = if r.state.aspect_lock && r.sources.len() == 1 {
            r.sources[0].aspect()
        } else {
            cur.width as f32 / cur.height.max(1) as f32
        };
        let nh = (nw / aspect).clamp(60.0, 6000.0);
        // inner_size() is physical; resize in physical to stay correct on HiDPI.
        let _ = r.window.request_inner_size(PhysicalSize::new(nw as u32, nh as u32));
        r.window.request_redraw();
    }

    fn enforce_aspect(&mut self, idx: usize) {
        let r = &mut self.replicas[idx];
        if !r.state.aspect_lock || r.sources.len() != 1 {
            return;
        }
        let cur = r.window.inner_size();
        let aspect = r.sources[0].aspect();
        let want_h = (cur.width as f32 / aspect).round().max(1.0) as u32;
        // Don't re-request a height the WM already refused (prevents resize oscillation).
        if (want_h as i32 - cur.height as i32).abs() > 2 && want_h != r.state.aspect_req_h {
            r.state.aspect_req_h = want_h;
            let _ = r.window.request_inner_size(PhysicalSize::new(cur.width, want_h));
        }
    }

    fn toggle_click_through(&mut self) {
        for r in &mut self.replicas {
            r.state.click_through = !r.state.click_through;
            let _ = r.window.set_cursor_hittest(!r.state.click_through);
        }
    }

    fn handle_x11(&mut self, el: &ActiveEventLoop, ev: XEvent) {
        match ev {
            XEvent::DamageNotify(d) => {
                if let Some(i) = self.replicas.iter().position(|r| r.has_source(d.drawable)) {
                    for s in self.replicas[i].sources.iter_mut() {
                        if s.window == d.drawable {
                            s.dirty = true; // re-copy on next render; damage re-armed there
                        }
                    }
                    // Throttle to --fps: redraw now if enough time has passed, else defer (the
                    // deferred redraw fires from about_to_wait via WaitUntil).
                    let r = &mut self.replicas[i];
                    if r.state.last_draw.elapsed() >= self.frame_interval {
                        r.window.request_redraw();
                        r.state.pending = false;
                    } else {
                        r.state.pending = true;
                    }
                }
            }
            XEvent::ConfigureNotify(c) => {
                if let Some(i) = self.replicas.iter().position(|r| r.has_source(c.window)) {
                    if let Some(gfx) = self.gfx.as_ref() {
                        let _ = gfx.make_current(self.replicas[i].window_xid);
                        for s in self.replicas[i].sources.iter_mut() {
                            if s.window == c.window && (s.width != c.width || s.height != c.height) {
                                let _ = s.on_resize(gfx);
                            }
                        }
                    }
                    self.replicas[i].window.request_redraw();
                }
            }
            XEvent::DestroyNotify(d) => self.source_gone(el, d.window),
            XEvent::KeyPress(k) => {
                let m = k.state.contains(KeyButMask::MOD4) && k.state.contains(KeyButMask::SHIFT);
                if m && k.detail == self.xconn.quit_keycode {
                    el.exit();
                } else if m && k.detail == self.xconn.ct_keycode {
                    self.toggle_click_through();
                }
            }
            _ => {}
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.started {
            return;
        }
        self.started = true;
        if let Err(e) = self.boot(el) {
            eprintln!("quillca: {e}");
            el.exit();
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, ev: UserEvent) {
        match ev {
            UserEvent::X11(x) => self.handle_x11(el, x),
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(idx) = self.index_of(id) else { return };

        // Feed input to egui, but NOT RedrawRequested — passing the redraw event back to egui makes it
        // ask for another repaint, which would spin the loop at vsync regardless of --fps.
        let consumed = if matches!(event, WindowEvent::RedrawRequested) {
            false
        } else {
            let r = &mut self.replicas[idx];
            let resp = r.egui_state.on_window_event(&r.window, &event);
            if resp.repaint {
                r.window.request_redraw();
            }
            resp.consumed
        };

        match event {
            WindowEvent::CloseRequested => self.close(el, idx),
            WindowEvent::RedrawRequested => {
                let action = self.render(idx);
                self.apply(el, idx, action);
            }
            WindowEvent::Resized(_) => {
                self.enforce_aspect(idx);
                if let Some(i) = self.index_of(id) {
                    self.replicas[i].window.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if !consumed {
                    self.zoom(idx, delta);
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                if !consumed {
                    let _ = self.replicas[idx].window.drag_window();
                }
            }
            WindowEvent::KeyboardInput { event: ke, .. } if ke.state == ElementState::Pressed => {
                if !consumed {
                    match ke.logical_key {
                        Key::Named(NamedKey::Escape) => self.close(el, idx),
                        Key::Character(ref c) if c.as_str() == "q" => self.close(el, idx),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        // Fire any deferred redraws whose deadline has passed (fps throttle + egui animations);
        // otherwise sleep until the soonest deadline, or indefinitely if nothing is pending (0% CPU).
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        for r in &mut self.replicas {
            if r.state.pending {
                let dl = r.state.last_draw + self.frame_interval;
                if now >= dl {
                    r.window.request_redraw();
                    r.state.pending = false;
                } else {
                    next = Some(next.map_or(dl, |n| n.min(dl)));
                }
            }
            if let Some(at) = r.state.repaint_at {
                if now >= at {
                    r.window.request_redraw();
                    r.state.repaint_at = None;
                } else {
                    next = Some(next.map_or(at, |n| n.min(at)));
                }
            }
        }
        match next {
            Some(t) => el.set_control_flow(ControlFlow::WaitUntil(t)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
    }
}

/// Scale (w,h) down to fit within (mw,mh), preserving aspect. Never scales up.
fn scale_to_fit(w: u32, h: u32, mw: u32, mh: u32) -> (u32, u32) {
    if w <= mw && h <= mh || w == 0 || h == 0 {
        return (w.max(160), h.max(120));
    }
    let s = (mw as f32 / w as f32).min(mh as f32 / h as f32);
    ((w as f32 * s) as u32, (h as f32 * s) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_to_fit_preserves_aspect_and_never_upscales() {
        assert_eq!(scale_to_fit(5120, 2880, 640, 420), (640, 360)); // 16:9 fit by width
        assert_eq!(scale_to_fit(300, 200, 640, 420), (300, 200)); // already fits -> unchanged
    }
}
