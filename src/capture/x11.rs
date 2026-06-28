//! X11 zero-copy capture: XComposite offscreen pixmap → GLXPixmap → live GL texture
//! (GLX_EXT_texture_from_pixmap), with XDamage telling us exactly when to redraw.

use std::sync::Arc;

use x11rb::connection::Connection;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;

use crate::R;
use crate::gfx::Gfx;

pub struct Source {
    conn: Arc<RustConnection>,
    pub window: u32,
    pixmap: u32,
    glxpix: u64,
    damage: u32,
    pub texture: glow::Texture,
    pub width: u16,
    pub height: u16,
    pub y_inverted: bool,
    has_alpha: bool,
    bound: bool,
    redirected_by_us: bool,
}

impl Source {
    pub fn new(conn: Arc<RustConnection>, gfx: &mut Gfx, window: u32, compositor_active: bool) -> R<Source> {
        conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
        )?;

        let damage = conn.generate_id()?;
        conn.damage_create(damage, window, damage::ReportLevel::NON_EMPTY)?;

        let mut redirected_by_us = false;
        if !compositor_active {
            conn.composite_redirect_window(window, Redirect::AUTOMATIC)?;
            redirected_by_us = true;
        }

        let (width, height, depth) = geom(&conn, window)?;
        let has_alpha = depth == 32;
        let pixmap = name_pixmap(&conn, window)?;
        let (glxpix, texture, y_inverted) = gfx.import(pixmap, has_alpha)?;
        conn.flush()?;

        Ok(Source {
            conn,
            window,
            pixmap,
            glxpix,
            damage,
            texture,
            width,
            height,
            y_inverted,
            has_alpha,
            bound: false,
            redirected_by_us,
        })
    }

    /// Rebind the live pixmap contents before drawing (cheap, no copy).
    pub fn refresh(&mut self, gfx: &Gfx) {
        gfx.refresh(self.glxpix, self.texture, self.bound);
        self.bound = true;
    }

    /// Source resized: the old pixmap/GLXPixmap are stale — rebuild.
    pub fn on_resize(&mut self, gfx: &mut Gfx) -> R<()> {
        gfx.destroy_capture(self.glxpix, self.texture);
        let _ = self.conn.free_pixmap(self.pixmap);
        let (w, h, depth) = geom(&self.conn, self.window)?;
        self.width = w;
        self.height = h;
        self.has_alpha = depth == 32;
        self.pixmap = name_pixmap(&self.conn, self.window)?;
        let (glxpix, texture, y_inv) = gfx.import(self.pixmap, self.has_alpha)?;
        self.glxpix = glxpix;
        self.texture = texture;
        self.y_inverted = y_inv;
        self.bound = false;
        self.conn.flush()?;
        Ok(())
    }

    pub fn ack_damage(&self) -> R<()> {
        self.conn.damage_subtract(self.damage, 0u32, 0u32)?;
        Ok(())
    }

    pub fn aspect(&self) -> f32 {
        self.width.max(1) as f32 / self.height.max(1) as f32
    }

    pub fn destroy(&self, gfx: &Gfx) {
        if self.bound {
            gfx.release(self.glxpix);
        }
        gfx.destroy_capture(self.glxpix, self.texture);
        let _ = self.conn.damage_destroy(self.damage);
        let _ = self.conn.free_pixmap(self.pixmap);
        if self.redirected_by_us {
            let _ = self.conn.composite_unredirect_window(self.window, Redirect::AUTOMATIC);
        }
        let _ = self.conn.flush();
    }
}

fn name_pixmap(conn: &RustConnection, window: u32) -> R<u32> {
    let pixmap = conn.generate_id()?;
    conn.composite_name_window_pixmap(window, pixmap)?;
    // Round-trip so the server has actually created the pixmap before GLX (on winit's separate Xlib
    // connection) references the XID — otherwise glXBindTexImageEXT raises GLXBadPixmap.
    conn.get_geometry(pixmap)?.reply()?;
    Ok(pixmap)
}

fn geom(conn: &RustConnection, window: u32) -> R<(u16, u16, u8)> {
    let g = conn.get_geometry(window)?.reply()?;
    Ok((g.width.max(1), g.height.max(1), g.depth))
}

/// Is a compositing manager owning `_NET_WM_CM_S0`? If so, top-levels are already redirected and we
/// must not redirect again.
pub fn compositor_active(conn: &RustConnection) -> bool {
    (|| -> R<bool> {
        let atom = conn.intern_atom(false, b"_NET_WM_CM_S0")?.reply()?.atom;
        Ok(conn.get_selection_owner(atom)?.reply()?.owner != x11rb::NONE)
    })()
    .unwrap_or(true)
}
