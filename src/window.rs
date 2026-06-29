//! A replica window: a borderless, transparent, always-on-top winit window holding one or more
//! captured sources (one normally; several when tiled in grid mode), plus its egui overlay.

use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowLevel};

use crate::R;
use crate::capture::Source;
use crate::config::{Options, Region};
use crate::gfx::Gfx;

/// Per-replica mutable view state (everything tweakable at runtime).
pub struct ReplicaState {
    pub opacity: f32,
    pub region: Region,
    pub aspect_lock: bool,
    pub crop_mode: bool,
    pub crop_anchor: Option<(f32, f32)>,
    /// Right-click options menu: shown on demand at `menu_pos`, never covering the window otherwise.
    pub show_menu: bool,
    pub menu_pos: (f32, f32),
    /// Window list (id, title) snapshotted when the menu opens — the source switcher.
    pub menu_windows: Vec<(u32, String)>,
    /// Last cursor position in physical pixels (for edge hit-testing + menu placement).
    pub cursor_px: (f64, f64),
    /// Whether clicks pass through the window to whatever is beneath.
    pub click_through: bool,
    /// Hittest state currently applied to the window (to detect menu-checkbox toggles).
    pub ct_applied: bool,
    pub last_draw: Instant,
    /// Source is considered "live" until this instant (refreshed on each damage). While live we redraw
    /// on the --fps timer, re-importing the source's current GPU buffer; after it lapses we idle at 0%.
    pub active_until: Instant,
    /// egui asked to repaint at this instant (widget animations); folded into the wakeup schedule.
    pub repaint_at: Option<Instant>,
    /// Last height enforce_aspect requested, to avoid fighting a WM that refuses it.
    pub aspect_req_h: u32,
}

impl ReplicaState {
    fn from(opts: &Options) -> Self {
        ReplicaState {
            opacity: opts.opacity,
            region: opts.region.unwrap_or(Region::FULL),
            aspect_lock: opts.aspect_lock,
            crop_mode: false,
            crop_anchor: None,
            show_menu: false,
            menu_pos: (0.0, 0.0),
            menu_windows: Vec::new(),
            cursor_px: (0.0, 0.0),
            click_through: opts.click_through,
            ct_applied: opts.click_through,
            last_draw: Instant::now(),
            active_until: Instant::now() + Duration::from_millis(500), // render briefly at startup
            repaint_at: None,
            aspect_req_h: 0,
        }
    }
}

pub struct Replica {
    pub window: Window,
    pub surface: khronos_egl::Surface,
    pub sources: Vec<Source>,
    pub egui_ctx: egui::Context,
    pub egui_state: egui_winit::State,
    pub state: ReplicaState,
    pub title: String,
}

impl Replica {
    /// Create the window shell (no sources yet — those are imported once the GL context is current).
    pub fn new(
        el: &ActiveEventLoop,
        gfx: &Gfx,
        opts: &Options,
        init_size: (u32, u32),
        title: String,
        index: usize,
    ) -> R<Replica> {
        use winit::dpi::LogicalSize;
        use winit::platform::x11::WindowAttributesExtX11;

        let attrs = Window::default_attributes()
            .with_title("Quillca")
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(true)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_inner_size(LogicalSize::new(init_size.0 as f64, init_size.1 as f64))
            .with_position(bottom_right(el, init_size, index))
            .with_x11_visual(gfx.visual_id() as _);

        let window = el.create_window(attrs)?;
        window.set_cursor_hittest(!opts.click_through)?;

        let window_xid = match window.window_handle()?.as_raw() {
            RawWindowHandle::Xlib(h) => h.window as u32,
            RawWindowHandle::Xcb(h) => h.window.get(),
            _ => return Err("replica window is not an X11 window".into()),
        };
        let surface = gfx.create_surface(window_xid)?;

        let egui_ctx = egui::Context::default();
        apply_theme(&egui_ctx);
        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );

        Ok(Replica {
            window,
            surface,
            sources: Vec::new(),
            egui_ctx,
            egui_state,
            state: ReplicaState::from(opts),
            title,
        })
    }

    /// Does this replica hold a source for the given X11 window?
    pub fn has_source(&self, window: u32) -> bool {
        self.sources.iter().any(|s| s.x11_window() == Some(window))
    }

    /// GL viewport rectangles (bottom-left origin) for each source in the current framebuffer.
    pub fn cells(&self, fb: (i32, i32)) -> Vec<(i32, i32, i32, i32)> {
        let n = self.sources.len().max(1) as i32;
        if n == 1 {
            return vec![(0, 0, fb.0, fb.1)];
        }
        let cols = (n as f64).sqrt().ceil() as i32;
        let rows = (n + cols - 1) / cols;
        let cw = fb.0 / cols;
        let ch = fb.1 / rows;
        (0..n)
            .map(|i| {
                let col = i % cols;
                let row = i / cols;
                (col * cw, (rows - 1 - row) * ch, cw, ch) // flip row: GL y is bottom-up
            })
            .collect()
    }

    pub fn destroy(&self, gfx: &Gfx) {
        for s in &self.sources {
            s.destroy(gfx);
        }
        gfx.destroy_surface(self.surface);
    }
}

/// Initial position: bottom-right of the primary monitor (YouTube-popup style), cascaded per window.
fn bottom_right(
    el: &ActiveEventLoop,
    size: (u32, u32),
    index: usize,
) -> winit::dpi::PhysicalPosition<i32> {
    use winit::dpi::PhysicalPosition;
    if let Some(mon) = el.primary_monitor() {
        let ms = mon.size();
        let sf = mon.scale_factor();
        let ww = (size.0 as f64 * sf) as i32;
        let wh = (size.1 as f64 * sf) as i32;
        let margin = (24.0 * sf) as i32;
        let casc = index as i32 * (36.0 * sf) as i32;
        let x = (ms.width as i32 - ww - margin - casc).max(0);
        let y = (ms.height as i32 - wh - margin - casc).max(0);
        PhysicalPosition::new(x, y)
    } else {
        PhysicalPosition::new(80, 80)
    }
}

/// Warm-brown theme to match the book + feather identity — calmer than egui's default.
fn apply_theme(ctx: &egui::Context) {
    use egui::Color32;
    let mut v = egui::Visuals::dark();
    let parchment = Color32::from_rgb(0xF5, 0xEC, 0xD9);
    let coffee = Color32::from_rgb(0x6F, 0x4E, 0x37);
    let bark = Color32::from_rgb(0x3A, 0x2A, 0x1E);
    v.override_text_color = Some(parchment);
    v.window_fill = Color32::from_rgba_unmultiplied(0x2A, 0x1E, 0x14, 220);
    v.panel_fill = Color32::from_rgba_unmultiplied(0x2A, 0x1E, 0x14, 220);
    v.widgets.inactive.bg_fill = bark;
    v.widgets.hovered.bg_fill = coffee;
    v.widgets.active.bg_fill = coffee;
    v.selection.bg_fill = coffee;
    ctx.all_styles_mut(move |style| style.visuals = v.clone());
}
