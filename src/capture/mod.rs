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

    println!("\nX11 backend (GLX + texture-from-pixmap):");
    match glx::open_default() {
        Ok((dpy, screen)) => match Glx::new(dpy, screen) {
            Ok(mut g) => {
                println!("  GLX server vendor   : {}", g.server_vendor());
                let renderer = probe_renderer(&mut g).ok();
                let tfp = g.has_texture_from_pixmap();
                println!("  texture_from_pixmap : {}", yn(tfp));
                match &renderer {
                    Some(r) => {
                        let hw = !r.to_lowercase().contains("llvmpipe") && !r.to_lowercase().contains("softpipe");
                        println!("  GL renderer         : {r}");
                        println!("  hardware accel      : {}", yn(hw));
                        println!("  => zero-copy capture: {}", if tfp && hw { "SUPPORTED (hardware)" }
                            else if tfp { "works but SOFTWARE (slow)" } else { "NOT supported" });
                    }
                    None => {
                        println!("  GL renderer         : (could not create a GL context)");
                        println!("  => zero-copy capture: {}", if tfp { "fbconfig present, renderer unknown" } else { "NOT supported" });
                    }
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

fn yn(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}
