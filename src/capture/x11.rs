//! X11 capture. Preferred path: **DRI3 dma-buf** — the source window's GPU buffer is imported as an
//! `EGLImage` and bound to a texture with no GPU→CPU readback (fast, ~0 footprint, what makes the
//! mirror smooth). Fallback: **MIT-SHM** readback for windows whose buffer can't be imported.
//! Either way, XDamage marks the source dirty so we only refresh when it actually changes.

use std::ffi::c_void;
use std::os::fd::AsRawFd;
use std::sync::Arc;

use khronos_egl as egl;
use x11rb::connection::Connection;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::dri3::ConnectionExt as _;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::utils::RawFdContainer;

use crate::R;
use crate::config::Region;
use crate::gfx::Gfx;

// System V shared memory (XShm fallback path).
unsafe extern "C" {
    fn shmget(key: i32, size: usize, shmflg: i32) -> i32;
    fn shmat(shmid: i32, shmaddr: *const c_void, shmflg: i32) -> *mut c_void;
    fn shmdt(shmaddr: *const c_void) -> i32;
    fn shmctl(shmid: i32, cmd: i32, buf: *mut c_void) -> i32;
    fn dup(oldfd: i32) -> i32;
}

/// dma-buf identity = its DRM object inode (same across the dup'd fds DRI3 hands out each frame).
fn fd_inode(fd: i32) -> u64 {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::MetadataExt;
    let d = unsafe { dup(fd) };
    if d < 0 {
        return 0;
    }
    let f = unsafe { std::fs::File::from_raw_fd(d) };
    f.metadata().map(|m| m.ino()).unwrap_or(0)
}
const IPC_PRIVATE: i32 = 0;
const IPC_CREAT: i32 = 0o1000;
const IPC_RMID: i32 = 0;
const BPP: usize = 4;

const DRM_XRGB8888: u32 = 0x3432_5258; // 'XR24'
const DRM_ARGB8888: u32 = 0x3432_5241; // 'AR24'

struct Shm {
    seg: u32,
    id: i32,
    addr: *mut u8,
    cap: usize,
}

enum Mode {
    /// EGLImages cached by dma-buf inode — a flipping source reuses 2-3 imports instead of creating a
    /// new EGLImage every frame, so cost is ~flat regardless of fps.
    Dmabuf {
        cache: Vec<(u64, egl::Image, RawFdContainer)>,
    },
    Shm(Shm),
}

pub struct Source {
    conn: Arc<RustConnection>,
    pub window: u32,
    pixmap: u32,
    damage: u32,
    pub texture: glow::Texture,
    pub width: u16,
    pub height: u16,
    pub y_inverted: bool,
    /// Sub-rectangle of the pixmap that is actual content — excludes client-side-decoration shadow
    /// margins (`_GTK_FRAME_EXTENTS`), which are part of the pixmap and would otherwise show as a black
    /// border in the mirror. `Region::FULL` when the window has no CSD margins.
    content: Region,
    fourcc: u32,
    mode: Mode,
    redirected_by_us: bool,
}

impl Source {
    pub fn new(
        conn: Arc<RustConnection>,
        gfx: &Gfx,
        window: u32,
        compositor_active: bool,
    ) -> R<Source> {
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
            return Err(format!("unsupported source depth {depth}").into());
        }
        let fourcc = if depth == 32 {
            DRM_ARGB8888
        } else {
            DRM_XRGB8888
        };
        let content = content_region(&conn, window, width, height);
        let pixmap = name_pixmap(&conn, window)?;
        let texture = gfx.create_texture()?;

        let mode = if gfx.dmabuf_supported() {
            Mode::Dmabuf { cache: Vec::new() }
        } else {
            new_shm_mode(&conn, gfx, texture, width, height)?
        };

        let mut src = Source {
            conn,
            window,
            pixmap,
            damage,
            texture,
            width,
            height,
            y_inverted: true,
            content,
            fourcc,
            mode,
            redirected_by_us,
        };
        // First frame proves the path works; if dma-buf import fails, fall back to shm readback.
        if src.capture(gfx).is_err() {
            if matches!(src.mode, Mode::Dmabuf { .. }) {
                src.mode = new_shm_mode(&src.conn, gfx, texture, width, height)?;
            }
            if let Err(e) = src.capture(gfx) {
                src.destroy(gfx);
                return Err(e);
            }
        }
        Ok(src)
    }

    /// Re-import the source's current GPU buffer (zero-copy) into the texture. Called each rendered
    /// frame while the source is live — cheap (~0.2 ms), so the mirror tracks the source's own rate.
    /// If the import fails (the source reallocated its backing pixmap), re-sync once and retry, so a
    /// stale named-pixmap self-heals instead of freezing the mirror.
    pub fn capture(&mut self, gfx: &Gfx) -> R<()> {
        let _ = self.ack_damage(); // re-arm so we keep getting "source changed" signals
        // Re-name to the window's CURRENT backing buffer every frame. A NameWindowPixmap handle is a
        // *snapshot*: it goes stale the moment the source flips/reallocs its buffer (after a video
        // starts, a minimize/restore, a workspace move...), which silently freezes the mirror with no X
        // error. The re-name is cheap — composite_name + free are void requests that piggyback on the
        // dri3 round-trip we already make, and an in-place source yields the same dma-buf (same inode →
        // the EGLImage cache is reused, so no extra GPU work).
        let _ = self.refresh_pixmap();
        if self.capture_once(gfx).is_err() {
            self.resync(gfx)?; // last resort: full re-name (with geometry) + capture
        }
        Ok(())
    }

    fn capture_once(&mut self, gfx: &Gfx) -> R<()> {
        if matches!(self.mode, Mode::Dmabuf { .. }) {
            self.capture_dmabuf(gfx)
        } else {
            self.capture_shm(gfx)
        }
    }

    /// Point `pixmap` at the window's current backing buffer (cheap; no round-trip — ordered after on
    /// the same connection, and dri3/shm will surface any error so `capture` can fall back to `resync`).
    fn refresh_pixmap(&mut self) -> R<()> {
        let new = self.conn.generate_id()?;
        self.conn.composite_name_window_pixmap(self.window, new)?;
        let old = std::mem::replace(&mut self.pixmap, new);
        let _ = self.conn.free_pixmap(old);
        Ok(())
    }

    fn capture_dmabuf(&mut self, gfx: &Gfx) -> R<()> {
        let mut r = self.conn.dri3_buffers_from_pixmap(self.pixmap)?.reply()?;
        if r.buffers.is_empty() {
            return Err("dri3: no buffers".into());
        }
        let buf = r.buffers.swap_remove(0); // plane 0 fd (we own it now)
        let ino = fd_inode(buf.as_raw_fd());
        let stride = r.strides.first().copied().unwrap_or(0);
        let offset = r.offsets.first().copied().unwrap_or(0);
        let (fourcc, tex) = (self.fourcc, self.texture);
        let Mode::Dmabuf { cache } = &mut self.mode else {
            return Ok(());
        };

        if let Some((_, img, _)) = cache.iter().find(|(i, _, _)| *i == ino && ino != 0) {
            // Same buffer as a previous frame — reuse its EGLImage; the fresh fd in `buf` just drops.
            gfx.bind_image(tex, *img)?;
        } else {
            let image = gfx.import_dmabuf(
                fourcc,
                r.width as i32,
                r.height as i32,
                buf.as_raw_fd(),
                offset,
                stride,
                r.modifier,
            )?;
            gfx.bind_image(tex, image)?;
            cache.push((ino, image, buf)); // keep the fd alive while the image references it
            while cache.len() > 8 {
                let (_, old, _) = cache.remove(0);
                gfx.destroy_image(old);
            }
        }
        Ok(())
    }

    fn capture_shm(&mut self, gfx: &Gfx) -> R<()> {
        let (w, h) = (self.width, self.height);
        let Mode::Shm(shm) = &self.mode else {
            return Ok(());
        };
        self.conn
            .shm_get_image(
                self.pixmap,
                0,
                0,
                w,
                h,
                !0u32,
                ImageFormat::Z_PIXMAP.into(),
                shm.seg,
                0,
            )?
            .reply()?;
        let len = (w as usize) * (h as usize) * BPP;
        debug_assert!(len <= shm.cap);
        let data = unsafe { std::slice::from_raw_parts(shm.addr, len) };
        gfx.update_bgra(self.texture, w as i32, h as i32, data);
        Ok(())
    }

    /// Re-name against the window's *current* backing pixmap and re-capture. Called on resize AND on
    /// remap (MapNotify): an unmap/remap (minimize/restore, workspace move, the app recreating its
    /// surface) gives the window a brand-new pixmap, leaving our old `NameWindowPixmap` handle pointing
    /// at orphaned, frozen content. Failure-safe: name the new pixmap *before* freeing the old, so a
    /// transient failure (e.g. the window not yet viewable) leaves the existing handle intact.
    pub fn resync(&mut self, gfx: &Gfx) -> R<()> {
        let (w, h, _d) = geom(&self.conn, self.window)?;
        let new_pixmap = name_pixmap(&self.conn, self.window)?;
        let _ = self.conn.free_pixmap(self.pixmap);
        self.pixmap = new_pixmap;
        self.width = w;
        self.height = h;
        self.content = content_region(&self.conn, self.window, w, h);
        match &mut self.mode {
            // Old buffers belong to the old pixmap — drop their cached images.
            Mode::Dmabuf { cache } => {
                for (_, img, _) in cache.drain(..) {
                    gfx.destroy_image(img);
                }
            }
            Mode::Shm(shm) => {
                let need = (w as usize) * (h as usize) * BPP;
                if need > shm.cap {
                    detach_shm(&self.conn, shm);
                    *shm = attach_shm(&self.conn, need)?;
                }
                gfx.alloc_texture(self.texture, w as i32, h as i32);
            }
        }
        self.capture_once(gfx)
    }

    pub fn ack_damage(&self) -> R<()> {
        self.conn.damage_subtract(self.damage, 0u32, 0u32)?;
        Ok(())
    }

    /// Content sub-rectangle (excludes CSD shadow margins).
    pub fn content_rect(&self) -> Region {
        self.content
    }

    pub fn aspect(&self) -> f32 {
        // Aspect of the *content*, so keep-aspect resize doesn't distort by counting shadow margins.
        let cw = (self.width as f32 * self.content.w).max(1.0);
        let ch = (self.height as f32 * self.content.h).max(1.0);
        cw / ch
    }

    pub fn destroy(&self, gfx: &Gfx) {
        match &self.mode {
            Mode::Dmabuf { cache } => {
                for (_, img, _) in cache {
                    gfx.destroy_image(*img);
                }
            }
            Mode::Shm(shm) => detach_shm(&self.conn, shm),
        }
        gfx.delete_texture(self.texture);
        let _ = self.conn.damage_destroy(self.damage);
        let _ = self.conn.free_pixmap(self.pixmap);
        if self.redirected_by_us {
            let _ = self
                .conn
                .composite_unredirect_window(self.window, Redirect::AUTOMATIC);
        }
        let _ = self.conn.flush();
    }
}

/// Fetch the pixmap's dma-buf (plane 0), import as EGLImage, bind to `texture`. Returns (image, fds).
fn new_shm_mode(
    conn: &RustConnection,
    gfx: &Gfx,
    texture: glow::Texture,
    w: u16,
    h: u16,
) -> R<Mode> {
    conn.shm_query_version()?.reply()?;
    let shm = attach_shm(conn, (w as usize) * (h as usize) * BPP)?;
    gfx.alloc_texture(texture, w as i32, h as i32);
    Ok(Mode::Shm(shm))
}

fn name_pixmap(conn: &RustConnection, window: u32) -> R<u32> {
    let pixmap = conn.generate_id()?;
    conn.composite_name_window_pixmap(window, pixmap)?;
    conn.get_geometry(pixmap)?.reply()?; // round-trip so it exists before we reference it
    Ok(pixmap)
}

fn geom(conn: &RustConnection, window: u32) -> R<(u16, u16, u8)> {
    let g = conn.get_geometry(window)?.reply()?;
    Ok((g.width.max(1), g.height.max(1), g.depth))
}

/// Content rect inside the pixmap, excluding client-side-decoration shadow margins. GTK/Chromium apps
/// publish these invisible margins in `_GTK_FRAME_EXTENTS` (left, right, top, bottom) and bake them into
/// the window pixmap — so without this they'd mirror as a black border. (`_NET_FRAME_EXTENTS` is the
/// WM's own decoration, drawn *outside* the pixmap, so it must NOT be cropped.)
fn content_region(conn: &RustConnection, window: u32, w: u16, h: u16) -> Region {
    let extents = (|| -> Option<(u32, u32, u32, u32)> {
        let atom = conn
            .intern_atom(false, b"_GTK_FRAME_EXTENTS")
            .ok()?
            .reply()
            .ok()?
            .atom;
        if atom == x11rb::NONE {
            return None;
        }
        let r = conn
            .get_property(false, window, atom, AtomEnum::CARDINAL, 0, 4)
            .ok()?
            .reply()
            .ok()?;
        let v: Vec<u32> = r.value32()?.collect();
        match v[..] {
            [l, ri, t, b] => Some((l, ri, t, b)),
            _ => None,
        }
    })();
    match extents {
        Some((l, ri, t, b)) if (w as u32) > l + ri && (h as u32) > t + b => {
            let (wf, hf) = (w as f32, h as f32);
            Region {
                x: l as f32 / wf,
                y: t as f32 / hf,
                w: (w as u32 - l - ri) as f32 / wf,
                h: (h as u32 - t - b) as f32 / hf,
            }
        }
        _ => Region::FULL,
    }
}

fn attach_shm(conn: &RustConnection, size: usize) -> R<Shm> {
    let size = size.max(BPP);
    let id = unsafe { shmget(IPC_PRIVATE, size, IPC_CREAT | 0o600) };
    if id < 0 {
        return Err("shmget failed".into());
    }
    let addr = unsafe { shmat(id, std::ptr::null(), 0) };
    if addr as isize == -1 {
        unsafe { shmctl(id, IPC_RMID, std::ptr::null_mut()) };
        return Err("shmat failed".into());
    }
    let seg = conn.generate_id()?;
    conn.shm_attach(seg, id as u32, false)?;
    conn.flush()?;
    unsafe { shmctl(id, IPC_RMID, std::ptr::null_mut()) };
    Ok(Shm {
        seg,
        id,
        addr: addr as *mut u8,
        cap: size,
    })
}

fn detach_shm(conn: &RustConnection, shm: &Shm) {
    let _ = conn.shm_detach(shm.seg);
    unsafe { shmdt(shm.addr as *const c_void) };
    let _ = conn.flush();
    let _ = shm.id;
}

/// Is a compositing manager owning `_NET_WM_CM_S0`? If so, top-levels are already redirected.
pub fn compositor_active(conn: &RustConnection) -> bool {
    (|| -> R<bool> {
        let atom = conn.intern_atom(false, b"_NET_WM_CM_S0")?.reply()?.atom;
        Ok(conn.get_selection_owner(atom)?.reply()?.owner != x11rb::NONE)
    })()
    .unwrap_or(true)
}
