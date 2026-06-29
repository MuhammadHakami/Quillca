//! Capture backends. v1 ships the X11 engine (EGL + DRI3 dma-buf, XShm fallback); portal/PipeWire is
//! an opt-in feature and Windows/macOS land in milestone 2 — all behind this module.

#[cfg(feature = "portal")]
pub mod portal;
#[cfg(feature = "portal")]
pub mod session;
pub mod x11;

use crate::R;
use crate::config::{Backend, Region};
use crate::gfx;
use crate::glx;

/// A live capture source, dispatched by backend. The `Portal` variant only exists with `--features
/// portal`; without it this is a one-variant newtype around the X11 source (identical codegen).
pub enum Source {
    X11(x11::Source),
    #[cfg(feature = "portal")]
    Portal(portal::Source),
}

impl Source {
    pub fn texture(&self) -> glow::Texture {
        match self {
            Source::X11(s) => s.texture,
            #[cfg(feature = "portal")]
            Source::Portal(s) => s.texture,
        }
    }
    pub fn y_inverted(&self) -> bool {
        match self {
            Source::X11(s) => s.y_inverted,
            #[cfg(feature = "portal")]
            Source::Portal(s) => s.y_inverted,
        }
    }
    pub fn aspect(&self) -> f32 {
        match self {
            Source::X11(s) => s.aspect(),
            #[cfg(feature = "portal")]
            Source::Portal(s) => s.aspect(),
        }
    }
    /// Sub-rectangle of the texture that is real content (X11: minus CSD shadow margins). The user's
    /// crop region composes on top of this.
    pub fn content_rect(&self) -> Region {
        match self {
            Source::X11(s) => s.content_rect(),
            #[cfg(feature = "portal")]
            Source::Portal(_) => Region::FULL,
        }
    }
    pub fn capture(&mut self, gfx: &gfx::Gfx) -> R<()> {
        match self {
            Source::X11(s) => s.capture(gfx),
            #[cfg(feature = "portal")]
            Source::Portal(s) => s.capture(gfx),
        }
    }
    /// Re-name/re-capture against the source's current backing pixmap (after resize or remap).
    pub fn resync(&mut self, gfx: &gfx::Gfx) -> R<()> {
        match self {
            Source::X11(s) => s.resync(gfx),
            #[cfg(feature = "portal")]
            Source::Portal(s) => s.resync(gfx),
        }
    }
    pub fn destroy(&self, gfx: &gfx::Gfx) {
        match self {
            Source::X11(s) => s.destroy(gfx),
            #[cfg(feature = "portal")]
            Source::Portal(s) => s.destroy(gfx),
        }
    }
    /// X11 sources are keyed by their X window id; portal sources have none. X11 event dispatch
    /// (Damage/Configure/Destroy) matches on this, so it structurally never touches a portal source.
    pub fn x11_window(&self) -> Option<u32> {
        match self {
            Source::X11(s) => Some(s.window),
            #[cfg(feature = "portal")]
            Source::Portal(_) => None,
        }
    }
}

/// Resolve `Backend::Auto` to a concrete choice. Today the only built-in backend is X11;
/// `portal` becomes selectable when that feature is compiled in.
pub fn resolve(requested: Backend) -> Backend {
    match requested {
        Backend::Auto => Backend::X11,
        other => other,
    }
}

/// `--probe`: report the environment and whether the X11 (EGL + DRI3 dma-buf) path works here.
pub fn probe() -> R<()> {
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| "(unset)".into());
    println!("quillca probe");
    println!(
        "  session  : XDG_SESSION_TYPE={}  WAYLAND_DISPLAY={}  DISPLAY={}",
        env("XDG_SESSION_TYPE"),
        env("WAYLAND_DISPLAY"),
        env("DISPLAY")
    );

    println!("\nX11 backend (EGL render + DRI3 dma-buf capture):");
    println!("  MIT-SHM (fallback)  : {}", yn(shm_available()));
    println!("  DRI3 (dma-buf)      : {}", yn(dri3_available()));
    match glx::open_default()
        .map_err(Into::into)
        .and_then(gfx::egl_capability)
    {
        Ok(c) => {
            let hw = c
                .renderer
                .as_deref()
                .map(|r| !r.to_lowercase().contains("llvmpipe"))
                .unwrap_or(false);
            println!("  EGL                 : {} ({})", c.version, c.vendor);
            println!(
                "  GL renderer         : {}",
                c.renderer.as_deref().unwrap_or("(unavailable)")
            );
            println!("  hardware accel      : {}", yn(hw));
            println!("  dma_buf import      : {}", yn(c.dmabuf_import));
            let zero_copy = hw && c.dmabuf_import && dri3_available();
            println!(
                "  => capture          : {}",
                if zero_copy {
                    "ZERO-COPY dma-buf (fast, hardware)"
                } else {
                    "XShm readback (works, slower)"
                }
            );
        }
        Err(e) => println!("  EGL init failed: {e}"),
    }

    println!("\nportal backend (xdg-desktop-portal + PipeWire):");
    println!(
        "  compiled in : {}",
        if cfg!(feature = "portal") {
            "yes"
        } else {
            "no  (rebuild with --features portal)"
        }
    );
    Ok(())
}

fn shm_available() -> bool {
    use x11rb::protocol::shm::ConnectionExt as _;
    (|| -> R<bool> {
        let (conn, _) = x11rb::rust_connection::RustConnection::connect(None)?;
        conn.shm_query_version()?.reply()?;
        Ok(true)
    })()
    .unwrap_or(false)
}

fn dri3_available() -> bool {
    use x11rb::protocol::dri3::ConnectionExt as _;
    (|| -> R<bool> {
        let (conn, _) = x11rb::rust_connection::RustConnection::connect(None)?;
        conn.dri3_query_version(1, 2)?.reply()?;
        Ok(true)
    })()
    .unwrap_or(false)
}

fn yn(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}
