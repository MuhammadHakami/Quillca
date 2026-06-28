//! Orchestration: builds the shared EGL/GL + egui painter, creates replica windows, and drives
//! everything from one winit event loop. X11 damage/configure/destroy events arrive via an
//! `EventLoopProxy` from a reader thread, so the loop sleeps (≈0% CPU) until something actually changes.

use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::platform::x11::EventLoopBuilderExtX11;
use winit::window::{CursorIcon, WindowId};

use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;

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

/// Which part of a window the pointer grabbed: interior = move, edges/corners = resize.
#[derive(Clone, Copy, PartialEq)]
enum Edge {
    Move,
    N,
    S,
    E,
    W,
    Ne,
    Nw,
    Se,
    Sw,
}

/// An in-progress grab-free move/resize, driven by polling the real pointer (no `_NET_WM_MOVERESIZE`,
/// so GNOME/Wayland never spins up a RemoteDesktop session).
#[derive(Clone, Copy)]
struct Interact {
    idx: usize,
    edge: Edge,
    px0: i32,
    py0: i32,
    wx0: i32,
    wy0: i32,
    ww0: i32,
    wh0: i32,
}

/// After the last damage, keep redrawing on the --fps timer for this long, then idle (0% CPU).
const ACTIVE_GRACE: Duration = Duration::from_millis(300);
const EDGE_MARGIN: f64 = 14.0; // px from the border that starts a resize
const MIN_W: i32 = 80;
const MIN_H: i32 = 60;

fn hit_edge(x: f64, y: f64, w: f64, h: f64) -> Edge {
    let l = x < EDGE_MARGIN;
    let r = x > w - EDGE_MARGIN;
    let t = y < EDGE_MARGIN;
    let b = y > h - EDGE_MARGIN;
    match (t, b, l, r) {
        (true, _, true, _) => Edge::Nw,
        (true, _, _, true) => Edge::Ne,
        (_, true, true, _) => Edge::Sw,
        (_, true, _, true) => Edge::Se,
        (true, ..) => Edge::N,
        (_, true, ..) => Edge::S,
        (_, _, true, _) => Edge::W,
        (_, _, _, true) => Edge::E,
        _ => Edge::Move,
    }
}

fn cursor_for(edge: Edge) -> CursorIcon {
    match edge {
        Edge::Move => CursorIcon::Default,
        Edge::N | Edge::S => CursorIcon::NsResize,
        Edge::E | Edge::W => CursorIcon::EwResize,
        Edge::Nw | Edge::Se => CursorIcon::NwseResize,
        Edge::Ne | Edge::Sw => CursorIcon::NeswResize,
    }
}

pub fn run(opts: Options) -> R<()> {
    if !opts.debug {
        crate::noise::filter_glx_spam();
    }
    let xconn = Xconn::connect()?;

    // Resolve targets BEFORE spawning the reader thread (so any --pick owns the connection alone).
    // No target → auto-mirror the most-recently-active browser window (grab-free: just reads the
    // window list, so GNOME/Wayland never shows the Remote Desktop prompt).
    let targets = if opts.targets.is_empty() {
        match default_target(&xconn) {
            Some(w) => vec![target_info(&xconn, w)],
            None => {
                xconn.print_list()?;
                println!("\n(no window to mirror — open a browser, or pass --title/--id)");
                return Ok(());
            }
        }
    } else {
        let t = resolve_targets(&xconn, &opts)?;
        if t.is_empty() {
            return Err("no matching window found (try `quillca --list`)".into());
        }
        t
    };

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
    interact: Option<Interact>,
    dbg_frames: u64,
    dbg_at: Instant,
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
            interact: None,
            dbg_frames: 0,
            dbg_at: Instant::now(),
        }
    }

    fn boot(&mut self, el: &ActiveEventLoop) -> R<()> {
        // EGL on the default display; winit shares the same X server and we pin the window visual to
        // the EGL config's, so surfaces are always compatible (this is why transparency works).
        if capture::resolve(self.opts.backend) == Backend::Portal {
            return Err("portal backend not built — recompile with `--features portal`".into());
        }
        // winit's own Xlib display, so the EGL context + capture share the same X connection.
        let dpy = match el.display_handle()?.as_raw() {
            RawDisplayHandle::Xlib(h) => h.display.map(|p| p.as_ptr()).unwrap_or(std::ptr::null_mut()),
            _ => return Err("not running under X11/Xwayland (forced X11 backend)".into()),
        };
        let gfx = Gfx::new(dpy)?;
        self.compositor_active = capture::x11::compositor_active(&self.xconn.conn);

        let targets = std::mem::take(&mut self.targets); // pre-resolved in run()

        // Window shells first (no sources yet — those need a current GL context).
        if self.opts.grid {
            let r = Replica::new(el, &gfx, &self.opts, (900, 600), "Quillca — grid".into(), 0)?;
            self.replicas.push(r);
        } else {
            for (i, (_, title, (w, h))) in targets.iter().enumerate() {
                let size = scale_to_fit(*w, *h, 640, 420);
                let r = Replica::new(el, &gfx, &self.opts, size, title.clone(), i)?;
                self.replicas.push(r);
            }
        }

        self.gfx = Some(gfx);
        {
            let gfx = self.gfx.as_mut().unwrap();
            gfx.make_current(self.replicas[0].surface)?;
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
        if gfx.make_current(self.replicas[idx].surface).is_err() {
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

        // egui overlay only when there's actually UI to show (menu / crop). Plain mirroring skips the
        // whole egui pass — just the dma-buf blit — so per-frame cost stays near the GPU's own.
        let need_ui = {
            let st = &self.replicas[idx].state;
            st.show_menu || st.crop_mode
        };
        let mut action = UiAction::None;
        if need_ui {
            if let Some(painter) = self.painter.as_mut() {
                let r = &mut self.replicas[idx];
                let raw = r.egui_state.take_egui_input(&r.window);
                let ctx = r.egui_ctx.clone();
                ctx.begin_pass(raw);
                action = ui::build(&ctx, &mut r.state, r.title.as_str());
                let full = ctx.end_pass();
                r.egui_state.handle_platform_output(&r.window, full.platform_output);
                let prims = ctx.tessellate(full.shapes, full.pixels_per_point);
                painter.paint_and_update_textures(
                    [fb.0 as u32, fb.1 as u32],
                    full.pixels_per_point,
                    &prims,
                    &full.textures_delta,
                );
                let now = Instant::now();
                r.state.repaint_at = full
                    .viewport_output
                    .get(&egui::ViewportId::ROOT)
                    .map(|vp| vp.repaint_delay)
                    .filter(|d| *d != Duration::MAX)
                    .map(|d| now + d);
            }
        }
        let r = &self.replicas[idx];
        let _ = gfx.swap(r.surface);
        let now = Instant::now();
        if self.opts.debug {
            self.dbg_frames += 1;
            if self.dbg_at.elapsed() >= Duration::from_secs(1) {
                eprintln!("quillca: {} fps", self.dbg_frames);
                self.dbg_frames = 0;
                self.dbg_at = now;
            }
        }
        self.replicas[idx].state.last_draw = now;
        action
    }

    fn apply(&mut self, el: &ActiveEventLoop, idx: usize, action: UiAction) {
        match action {
            UiAction::Close => self.close(el, idx),
            UiAction::ResetCrop => {
                self.replicas[idx].state.region = Region::FULL;
                self.replicas[idx].window.request_redraw();
            }
            UiAction::Switch(id) => self.switch_to(idx, id),
            UiAction::None => {}
        }
    }

    fn close(&mut self, el: &ActiveEventLoop, idx: usize) {
        if idx >= self.replicas.len() {
            return;
        }
        if let Some(gfx) = self.gfx.as_ref() {
            let _ = gfx.make_current(self.replicas[idx].surface);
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
                    let _ = gfx.make_current(r.surface);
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

    /// Switch the mirrored source to the next/prev candidate window (browsers first). Grab-free —
    /// recomputes the live list each press so opened/closed windows are reflected.
    fn switch_source(&mut self, idx: usize, dir: i32) {
        if self.opts.grid {
            return;
        }
        let cands = candidates(&self.xconn);
        if cands.len() < 2 {
            return;
        }
        let cur = match self.replicas[idx].sources.first() {
            Some(s) => s.window,
            None => return,
        };
        let pos = cands.iter().position(|&w| w == cur).unwrap_or(0) as i32;
        let next = cands[(pos + dir).rem_euclid(cands.len() as i32) as usize];
        if next != cur {
            self.switch_to(idx, next);
        }
    }

    /// Rebuild the replica's source to mirror a specific window id.
    fn switch_to(&mut self, idx: usize, id: u32) {
        if self.opts.grid || self.replicas[idx].sources.first().map(|s| s.window) == Some(id) {
            return;
        }
        let info = target_info(&self.xconn, id);
        if let Some(gfx) = self.gfx.as_ref() {
            let _ = gfx.make_current(self.replicas[idx].surface);
            for s in &self.replicas[idx].sources {
                s.destroy(gfx);
            }
            self.replicas[idx].sources.clear();
            match Source::new(self.xconn.conn.clone(), gfx, id, self.compositor_active) {
                Ok(src) => self.replicas[idx].sources.push(src),
                Err(e) => {
                    eprintln!("quillca: switch failed: {e}");
                    return;
                }
            }
        }
        self.replicas[idx].title = info.1;
        self.replicas[idx].state.active_until = Instant::now() + ACTIVE_GRACE;
        let size = scale_to_fit(info.2.0, info.2.1, 640, 420);
        let _ = self.replicas[idx]
            .window
            .request_inner_size(LogicalSize::new(size.0 as f64, size.1 as f64));
        self.replicas[idx].window.request_redraw();
    }

    /// Start a grab-free move/resize from the current pointer position + window geometry.
    fn begin_interact(&mut self, idx: usize) {
        let r = &self.replicas[idx];
        let size = r.window.inner_size();
        let edge = hit_edge(r.state.cursor_px.0, r.state.cursor_px.1, size.width as f64, size.height as f64);
        let pos = r.window.outer_position().unwrap_or(PhysicalPosition::new(0, 0));
        if let Some((px, py, _)) = self.xconn.pointer() {
            self.interact = Some(Interact {
                idx,
                edge,
                px0: px,
                py0: py,
                wx0: pos.x,
                wy0: pos.y,
                ww0: size.width as i32,
                wh0: size.height as i32,
            });
        }
    }

    /// Apply the move/resize for the current pointer delta. Borderless windows have inner≈outer, so
    /// mixing inner-size + outer-position is correct.
    fn apply_interact(&self, it: Interact, px: i32, py: i32) {
        let (dx, dy) = (px - it.px0, py - it.py0);
        let w = &self.replicas[it.idx].window;
        if it.edge == Edge::Move {
            let _ = w.set_outer_position(PhysicalPosition::new(it.wx0 + dx, it.wy0 + dy));
            return;
        }
        let left = matches!(it.edge, Edge::W | Edge::Nw | Edge::Sw);
        let right = matches!(it.edge, Edge::E | Edge::Ne | Edge::Se);
        let top = matches!(it.edge, Edge::N | Edge::Nw | Edge::Ne);
        let bottom = matches!(it.edge, Edge::S | Edge::Sw | Edge::Se);
        let (mut x, mut y, mut ww, mut wh) = (it.wx0, it.wy0, it.ww0, it.wh0);
        if right {
            ww = (it.ww0 + dx).max(MIN_W);
        }
        if left {
            ww = (it.ww0 - dx).max(MIN_W);
            x = it.wx0 + it.ww0 - ww; // keep the opposite edge pinned
        }
        if bottom {
            wh = (it.wh0 + dy).max(MIN_H);
        }
        if top {
            wh = (it.wh0 - dy).max(MIN_H);
            y = it.wy0 + it.wh0 - wh;
        }
        let _ = w.request_inner_size(PhysicalSize::new(ww as u32, wh as u32));
        let _ = w.set_outer_position(PhysicalPosition::new(x, y));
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

    fn handle_x11(&mut self, el: &ActiveEventLoop, ev: XEvent) {
        match ev {
            XEvent::DamageNotify(d) => {
                // Source changed → mark it live; about_to_wait then redraws it on the --fps timer.
                if let Some(i) = self.replicas.iter().position(|r| r.has_source(d.drawable)) {
                    self.replicas[i].state.active_until = Instant::now() + ACTIVE_GRACE;
                }
            }
            XEvent::ConfigureNotify(c) => {
                if let Some(i) = self.replicas.iter().position(|r| r.has_source(c.window)) {
                    if let Some(gfx) = self.gfx.as_ref() {
                        let _ = gfx.make_current(self.replicas[i].surface);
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
                if self.interact.is_none() {
                    self.enforce_aspect(idx);
                }
                if let Some(i) = self.index_of(id) {
                    self.replicas[i].window.request_redraw();
                }
            }
            WindowEvent::Focused(focused) => {
                // Click-through "escape hatch": while the window is focused (alt-tabbed to), make it
                // interactive so you can use the menu; restore pass-through when focus leaves — so a
                // game underneath stays clickable without any global shortcut.
                let r = &self.replicas[idx];
                let hittest = focused || !r.state.click_through;
                let _ = r.window.set_cursor_hittest(hittest);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let r = &mut self.replicas[idx];
                r.state.cursor_px = (position.x, position.y);
                if self.interact.is_none() && !r.state.show_menu {
                    let size = r.window.inner_size();
                    let edge = hit_edge(position.x, position.y, size.width as f64, size.height as f64);
                    r.window.set_cursor(cursor_for(edge));
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if !consumed {
                    self.zoom(idx, delta);
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                // Start a grab-free move (interior) or resize (edge/corner). Driven by polling the
                // real pointer in about_to_wait — no WM interactive move, so no Remote Desktop prompt.
                // Gate only on menu/crop (which own the pointer); don't trust egui's wants-pointer flag,
                // which can spuriously block dragging.
                let st = &self.replicas[idx].state;
                if !st.show_menu && !st.crop_mode {
                    self.begin_interact(idx);
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } => {
                // Snapshot the window list for the source switcher (once, on open), browsers first.
                let mut tagged: Vec<(u32, String, bool)> = self
                    .xconn
                    .list()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|w| {
                        let is_b = is_browser(&self.xconn.wm_class(w.id));
                        (w.id, w.title, is_b)
                    })
                    .collect();
                tagged.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
                let wins: Vec<(u32, String)> = tagged.into_iter().map(|(id, t, _)| (id, t)).collect();
                let r = &mut self.replicas[idx];
                let ppp = r.window.scale_factor() as f32;
                r.state.menu_pos = (r.state.cursor_px.0 as f32 / ppp, r.state.cursor_px.1 as f32 / ppp);
                r.state.menu_windows = wins;
                r.state.show_menu = true;
                r.window.request_redraw();
            }
            WindowEvent::KeyboardInput { event: ke, .. } if ke.state == ElementState::Pressed => {
                if !consumed {
                    match ke.logical_key {
                        Key::Named(NamedKey::Escape) => self.close(el, idx),
                        Key::Character(ref c) if c.as_str() == "q" => self.close(el, idx),
                        // Cycle the mirrored source between browser windows (→/n next, ←/p prev).
                        Key::Named(NamedKey::ArrowRight) => self.switch_source(idx, 1),
                        Key::Named(NamedKey::ArrowLeft) => self.switch_source(idx, -1),
                        Key::Character(ref c) if c.as_str() == "n" => self.switch_source(idx, 1),
                        Key::Character(ref c) if c.as_str() == "p" => self.switch_source(idx, -1),
                        // Toggle click-through while focused (local key, no global grab).
                        Key::Character(ref c) if c.as_str() == "c" => {
                            let r = &mut self.replicas[idx];
                            r.state.click_through = !r.state.click_through;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        // Drive an in-progress grab-free move/resize by polling the real pointer (~120 Hz, only while
        // the button is held). No grab/_NET_WM_MOVERESIZE => no Remote Desktop prompt.
        if let Some(it) = self.interact {
            match self.xconn.pointer() {
                Some((px, py, mask)) if (mask & 0x0100) != 0 => {
                    self.apply_interact(it, px, py);
                    self.replicas[it.idx].window.request_redraw();
                    el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(8)));
                    return;
                }
                _ => self.interact = None, // button released (or query failed) -> done
            }
        }

        // Fire any deferred redraws whose deadline has passed (fps throttle + egui animations);
        // otherwise sleep until the soonest deadline, or indefinitely if nothing is pending (0% CPU).
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        for r in &mut self.replicas {
            // While the source is live, redraw on the --fps timer (re-importing its current buffer).
            if now < r.state.active_until {
                let due = r.state.last_draw + self.frame_interval;
                if now >= due {
                    r.window.request_redraw();
                } else {
                    next = Some(next.map_or(due, |n| n.min(due)));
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

/// WM_CLASS substrings that identify a web browser.
const BROWSERS: &[&str] = &[
    "firefox", "mozilla", "librewolf", "waterfox", "floorp", "zen",
    "chrome", "chromium", "brave", "vivaldi", "opera", "edge", "msedge",
    "tor browser", "palemoon", "qutebrowser", "epiphany", "midori", "falkon",
];

fn is_browser(class: &str) -> bool {
    !class.is_empty() && BROWSERS.iter().any(|b| class.contains(b))
}

fn target_info(xconn: &Xconn, w: u32) -> (u32, String, (u32, u32)) {
    let (gw, gh) = xconn.geometry(w).unwrap_or((640, 400));
    (w, xconn.title(w), (gw as u32, gh as u32))
}

/// Topmost browser window (≈ last active), else the topmost window, else none.
fn default_target(xconn: &Xconn) -> Option<u32> {
    let mut stack = xconn.client_list_stacking();
    if stack.is_empty() {
        stack = xconn.client_list().unwrap_or_default();
    }
    let topmost_first: Vec<u32> = stack.into_iter().rev().collect();
    topmost_first
        .iter()
        .copied()
        .find(|&w| is_browser(&xconn.wm_class(w)))
        .or_else(|| topmost_first.into_iter().next())
}

/// Windows to cycle through: browsers (if ≥2) else all, sorted by id for stable next/prev.
fn candidates(xconn: &Xconn) -> Vec<u32> {
    let all = xconn.client_list().unwrap_or_default();
    let browsers: Vec<u32> = all.iter().copied().filter(|&w| is_browser(&xconn.wm_class(w))).collect();
    let mut list = if browsers.len() >= 2 { browsers } else { all };
    list.sort_unstable();
    list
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
