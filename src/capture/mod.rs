//! Capture backends. v1 ships the X11 zero-copy engine (GLX); portal/PipeWire is an opt-in feature
//! and Windows/macOS land in milestone 2 — all behind this module so `app` stays backend-agnostic.

pub mod x11;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::ConnectionExt as _;

use crate::R;
use crate::config::Backend;
use crate::glx::{self, Glx};

/// Resolve `Backend::Auto` to a concrete choice. Today the only built-in backend is X11;
/// `portal` becomes selectable when that feature is compiled in.
pub fn resolve(requested: Backend) -> Backend {
    match requested {
        Backend::Auto => Backend::X11,
        other => other,
    }
}

/// `--probe`: report the environment and whether the X11 (GLX) zero-copy path works here.
pub fn probe() -> R<()> {
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| "(unset)".into());
    println!("quillca probe");
    println!(
        "  session  : XDG_SESSION_TYPE={}  WAYLAND_DISPLAY={}  DISPLAY={}",
        env("XDG_SESSION_TYPE"),
        env("WAYLAND_DISPLAY"),
        env("DISPLAY")
    );

    println!("\nX11 backend (GLX render + MIT-SHM capture):");
    println!("  MIT-SHM (capture)   : {}", yn(shm_available()));
    match glx::open_default() {
        Ok((dpy, screen)) => match Glx::new(dpy, screen) {
            Ok(mut g) => {
                println!("  GLX server vendor   : {}", g.server_vendor());
                match probe_renderer(&mut g) {
                    Ok(r) => {
                        let hw = !r.to_lowercase().contains("llvmpipe") && !r.to_lowercase().contains("softpipe");
                        println!("  GL renderer         : {r}");
                        println!("  hardware accel      : {}", yn(hw));
                        println!("  => X11 capture      : {}", if hw { "WORKS (hardware compositing)" } else { "WORKS (software GL)" });
                    }
                    Err(e) => println!("  GL renderer         : (could not create a GL context: {e})"),
                }
            }
            Err(e) => println!("  GLX init failed: {e}"),
        },
        Err(e) => println!("  {e}"),
    }

    println!("\nportal backend (xdg-desktop-portal + PipeWire):");
    println!("  compiled in : {}", if cfg!(feature = "portal") { "yes" } else { "no  (rebuild with --features portal)" });
    Ok(())
}

/// Create a throwaway 1x1 X pixmap and read GL_RENDERER through it.
fn probe_renderer(g: &mut Glx) -> R<String> {
    let (conn, screen_num) = x11rb::rust_connection::RustConnection::connect(None)?;
    let root = conn.setup().roots[screen_num].root;
    let depth = conn.setup().roots[screen_num].root_depth;
    let pixmap = conn.generate_id()?;
    conn.create_pixmap(depth, pixmap, root, 1, 1)?;
    conn.flush()?;
    let r = g.renderer(pixmap).ok_or("could not make a GL context current")?;
    let _ = conn.free_pixmap(pixmap);
    let _ = conn.flush();
    Ok(r)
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

fn yn(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}
