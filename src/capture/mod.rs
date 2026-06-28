//! Capture backends. v1 ships the X11 engine (EGL + DRI3 dma-buf, XShm fallback); portal/PipeWire is
//! an opt-in feature and Windows/macOS land in milestone 2 — all behind this module.

pub mod x11;

use crate::R;
use crate::config::Backend;
use crate::gfx;
use crate::glx;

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
    match glx::open_default().map_err(Into::into).and_then(gfx::egl_capability) {
        Ok(c) => {
            let hw = c.renderer.as_deref().map(|r| !r.to_lowercase().contains("llvmpipe")).unwrap_or(false);
            println!("  EGL                 : {} ({})", c.version, c.vendor);
            println!("  GL renderer         : {}", c.renderer.as_deref().unwrap_or("(unavailable)"));
            println!("  hardware accel      : {}", yn(hw));
            println!("  dma_buf import      : {}", yn(c.dmabuf_import));
            let zero_copy = hw && c.dmabuf_import && dri3_available();
            println!(
                "  => capture          : {}",
                if zero_copy { "ZERO-COPY dma-buf (fast, hardware)" } else { "XShm readback (works, slower)" }
            );
        }
        Err(e) => println!("  EGL init failed: {e}"),
    }

    println!("\nportal backend (xdg-desktop-portal + PipeWire):");
    println!("  compiled in : {}", if cfg!(feature = "portal") { "yes" } else { "no  (rebuild with --features portal)" });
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
