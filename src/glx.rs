//! Small Xlib helpers: a non-fatal X error handler (winit's default aborts the process on any X
//! error, which our zero-copy traffic can occasionally provoke) and a standalone display opener for
//! `--probe`. Rendering/capture use EGL + DRI3 (see `gfx`).

use std::ffi::{c_int, c_void};

pub type Display = *mut c_void;

type XErrorHandler = Option<unsafe extern "C" fn(Display, *mut c_void) -> c_int>;

#[link(name = "X11")]
unsafe extern "C" {
    fn XOpenDisplay(name: *const u8) -> Display;
    fn XSetErrorHandler(handler: XErrorHandler) -> XErrorHandler;
}

unsafe extern "C" fn quiet_error_handler(_dpy: Display, _ev: *mut c_void) -> c_int {
    0 // never abort on an X protocol error (e.g. a source window vanished mid-call)
}

/// Replace Xlib's default (process-aborting) error handler with a no-op.
pub fn install_error_handler() {
    unsafe { XSetErrorHandler(Some(quiet_error_handler)) };
}

/// Open the default X display for the standalone `--probe` path (no winit).
pub fn open_default() -> Result<Display, String> {
    install_error_handler();
    let dpy = unsafe { XOpenDisplay(std::ptr::null()) };
    if dpy.is_null() {
        return Err("XOpenDisplay failed (no X server / DISPLAY unset)".into());
    }
    Ok(dpy)
}
