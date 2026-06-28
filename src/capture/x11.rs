//! X11 capture via MIT-SHM: the X server copies the source window's composite pixmap into a shared
//! memory segment (no socket round-trip for the pixels), which we upload to a GL texture. XDamage
//! marks the source dirty so we only copy when it actually changes. This works on every X11/Xwayland
//! regardless of GPU driver (GLX texture-from-pixmap does not deliver content on NVIDIA-Xwayland).

use std::ffi::c_void;
use std::sync::Arc;

use x11rb::connection::Connection;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;

use crate::R;
use crate::gfx::Gfx;

// System V shared memory (the segment X writes the image into).
unsafe extern "C" {
    fn shmget(key: i32, size: usize, shmflg: i32) -> i32;
    fn shmat(shmid: i32, shmaddr: *const c_void, shmflg: i32) -> *mut c_void;
    fn shmdt(shmaddr: *const c_void) -> i32;
    fn shmctl(shmid: i32, cmd: i32, buf: *mut c_void) -> i32;
}
const IPC_PRIVATE: i32 = 0;
const IPC_CREAT: i32 = 0o1000;
const IPC_RMID: i32 = 0;
const BYTES_PER_PIXEL: usize = 4; // X pads depth 24/32 to 32bpp ZPixmap

struct Shm {
    seg: u32,
    id: i32,
    addr: *mut u8,
    cap: usize,
}

pub struct Source {
    conn: Arc<RustConnection>,
    pub window: u32,
    pixmap: u32,
    damage: u32,
    shm: Shm,
    pub texture: glow::Texture,
    pub width: u16,
    pub height: u16,
    /// XShm-uploaded data is top-down, so the shader flips Y. Constant for this backend.
    pub y_inverted: bool,
    /// Source changed since last upload; only then do we re-copy.
    pub dirty: bool,
    redirected_by_us: bool,
}

impl Source {
    pub fn new(conn: Arc<RustConnection>, gfx: &Gfx, window: u32, compositor_active: bool) -> R<Source> {
        conn.shm_query_version()?.reply()?;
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
        if depth != 24 && depth != 32 {
            return Err(format!("unsupported source depth {depth} (need 24/32-bit TrueColor)").into());
        }
        let pixmap = name_pixmap(&conn, window)?;
        let shm = attach_shm(&conn, (width as usize) * (height as usize) * BYTES_PER_PIXEL)?;
        let texture = gfx.create_texture()?;
        gfx.alloc_texture(texture, width as i32, height as i32);

        let mut src = Source {
            conn,
            window,
            pixmap,
            damage,
            shm,
            texture,
            width,
            height,
            y_inverted: true,
            dirty: true,
            redirected_by_us,
        };
        // First frame now so content shows immediately; tear down on failure (no Drop impl).
        if let Err(e) = src.capture(gfx) {
            src.destroy(gfx);
            return Err(e);
        }
        Ok(src)
    }

    /// Copy the source into shared memory and upload to the texture — only if dirty.
    pub fn capture(&mut self, gfx: &Gfx) -> R<()> {
        if !self.dirty {
            return Ok(());
        }
        // Re-arm damage now (not on every DamageNotify): the source won't emit another event until
        // this empties the region, so event traffic collapses to our render rate, not the source's.
        let _ = self.ack_damage();
        let (w, h) = (self.width, self.height);
        self.conn
            .shm_get_image(
                self.pixmap,
                0,
                0,
                w,
                h,
                !0u32,
                ImageFormat::Z_PIXMAP.into(),
                self.shm.seg,
                0,
            )?
            .reply()?;
        let len = (w as usize) * (h as usize) * BYTES_PER_PIXEL;
        // Invariant: width/height/cap are mutated together (new + on_resize), so the segment always
        // fits the requested rect. Assert it so a future multi-threaded refactor can't silently overflow.
        debug_assert!(len <= self.shm.cap, "shm segment undersized: {len} > {}", self.shm.cap);
        let data = unsafe { std::slice::from_raw_parts(self.shm.addr, len) };
        gfx.update_bgra(self.texture, w as i32, h as i32, data);
        self.dirty = false;
        Ok(())
    }

    /// Source resized: re-name the pixmap, grow the shm segment if needed, re-capture.
    pub fn on_resize(&mut self, gfx: &Gfx) -> R<()> {
        let _ = self.conn.free_pixmap(self.pixmap);
        let (w, h, _depth) = geom(&self.conn, self.window)?;
        self.width = w;
        self.height = h;
        self.pixmap = name_pixmap(&self.conn, self.window)?;
        let need = (w as usize) * (h as usize) * BYTES_PER_PIXEL;
        if need > self.shm.cap {
            detach_shm(&self.conn, &self.shm);
            self.shm = attach_shm(&self.conn, need)?;
        }
        gfx.alloc_texture(self.texture, w as i32, h as i32); // resize texture storage
        self.dirty = true;
        self.capture(gfx)?;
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
        gfx.delete_texture(self.texture);
        detach_shm(&self.conn, &self.shm);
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
    conn.get_geometry(pixmap)?.reply()?; // round-trip so the pixmap exists before we image it
    Ok(pixmap)
}

fn geom(conn: &RustConnection, window: u32) -> R<(u16, u16, u8)> {
    let g = conn.get_geometry(window)?.reply()?;
    Ok((g.width.max(1), g.height.max(1), g.depth))
}

fn attach_shm(conn: &RustConnection, size: usize) -> R<Shm> {
    let size = size.max(BYTES_PER_PIXEL);
    let id = unsafe { shmget(IPC_PRIVATE, size, IPC_CREAT | 0o600) };
    if id < 0 {
        return Err("shmget failed (System V shared memory unavailable)".into());
    }
    let addr = unsafe { shmat(id, std::ptr::null(), 0) };
    if addr as isize == -1 {
        unsafe { shmctl(id, IPC_RMID, std::ptr::null_mut()) };
        return Err("shmat failed".into());
    }
    let seg = conn.generate_id()?;
    conn.shm_attach(seg, id as u32, false)?;
    conn.flush()?;
    // Mark for removal now; the segment lives until both we and the server detach.
    unsafe { shmctl(id, IPC_RMID, std::ptr::null_mut()) };
    Ok(Shm { seg, id, addr: addr as *mut u8, cap: size })
}

fn detach_shm(conn: &RustConnection, shm: &Shm) {
    let _ = conn.shm_detach(shm.seg);
    unsafe { shmdt(shm.addr as *const c_void) };
    let _ = conn.flush();
    let _ = shm.id; // RMID already issued at attach time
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
