//! Minimal GLX layer for the Linux/X11 backend.
//!
//! Why GLX and not EGL here: on NVIDIA's proprietary driver, `eglGetDisplay(EGL_DEFAULT_DISPLAY)`
//! resolves to Mesa → llvmpipe (software). GLX routes to the NVIDIA vendor and gives true hardware
//! acceleration, and `GLX_EXT_texture_from_pixmap` (glXBindTexImageEXT) is the proven zero-copy
//! window-mirroring primitive. EGL is kept for the future Wayland/portal (dmabuf) backend.

use std::ffi::{CString, c_int, c_void};

pub type Display = *mut c_void;
pub type GLXFBConfig = *mut c_void;
pub type GLXContext = *mut c_void;
pub type GLXDrawable = std::ffi::c_ulong;
pub type XID = std::ffi::c_ulong;

#[repr(C)]
struct XVisualInfo {
    visual: *mut c_void,
    visualid: std::ffi::c_ulong,
    screen: c_int,
    depth: c_int,
    class: c_int,
    red_mask: std::ffi::c_ulong,
    green_mask: std::ffi::c_ulong,
    blue_mask: std::ffi::c_ulong,
    bits_per_rgb: c_int,
    colormap_size: c_int,
    map_entries: c_int,
}

// GLX constants (subset we use).
const GLX_X_RENDERABLE: c_int = 0x8012;
const GLX_DRAWABLE_TYPE: c_int = 0x8010;
const GLX_WINDOW_BIT: c_int = 0x01;
const GLX_PIXMAP_BIT: c_int = 0x02;
const GLX_RENDER_TYPE: c_int = 0x8011;
const GLX_RGBA_BIT: c_int = 0x01;
const GLX_RGBA_TYPE: c_int = 0x8014;
const GLX_DOUBLEBUFFER: c_int = 5;
const GLX_RED_SIZE: c_int = 8;
const GLX_GREEN_SIZE: c_int = 9;
const GLX_BLUE_SIZE: c_int = 10;
const GLX_ALPHA_SIZE: c_int = 11;
const GLX_DEPTH_SIZE: c_int = 12;
const GLX_BIND_TO_TEXTURE_RGBA_EXT: c_int = 0x20D1;
const GLX_BIND_TO_TEXTURE_RGB_EXT: c_int = 0x20D0;
const GLX_BIND_TO_TEXTURE_TARGETS_EXT: c_int = 0x20D3;
const GLX_TEXTURE_2D_BIT_EXT: c_int = 0x0002;
const GLX_TEXTURE_TARGET_EXT: c_int = 0x20D6;
const GLX_TEXTURE_2D_EXT: c_int = 0x20DC;
const GLX_TEXTURE_FORMAT_EXT: c_int = 0x20D5;
const GLX_TEXTURE_FORMAT_RGBA_EXT: c_int = 0x20DA;
const GLX_TEXTURE_FORMAT_RGB_EXT: c_int = 0x20D9;
const GLX_FRONT_LEFT_EXT: c_int = 0x20DE;
const GLX_Y_INVERTED_EXT: c_int = 0x20D4;
const GL_RENDERER: c_int = 0x1F01;
const TRUE: c_int = 1;
const NONE: c_int = 0;

type BindFn = unsafe extern "C" fn(Display, GLXDrawable, c_int, *const c_int);
type ReleaseFn = unsafe extern "C" fn(Display, GLXDrawable, c_int);
type GetStringFn = unsafe extern "C" fn(c_int) -> *const u8;

const GLX_VENDOR: c_int = 1;

#[link(name = "GL")]
unsafe extern "C" {
    fn glXQueryVersion(dpy: Display, maj: *mut c_int, min: *mut c_int) -> c_int;
    fn glXChooseFBConfig(dpy: Display, screen: c_int, attribs: *const c_int, n: *mut c_int) -> *mut GLXFBConfig;
    fn glXGetFBConfigAttrib(dpy: Display, cfg: GLXFBConfig, attr: c_int, val: *mut c_int) -> c_int;
    fn glXGetVisualFromFBConfig(dpy: Display, cfg: GLXFBConfig) -> *mut XVisualInfo;
    fn glXCreateNewContext(dpy: Display, cfg: GLXFBConfig, ty: c_int, share: GLXContext, direct: c_int) -> GLXContext;
    fn glXDestroyContext(dpy: Display, ctx: GLXContext);
    fn glXMakeCurrent(dpy: Display, drawable: GLXDrawable, ctx: GLXContext) -> c_int;
    fn glXSwapBuffers(dpy: Display, drawable: GLXDrawable);
    fn glXCreatePixmap(dpy: Display, cfg: GLXFBConfig, pixmap: XID, attribs: *const c_int) -> GLXDrawable;
    fn glXDestroyPixmap(dpy: Display, p: GLXDrawable);
    fn glXQueryServerString(dpy: Display, screen: c_int, name: c_int) -> *const u8;
    fn glXGetProcAddressARB(name: *const u8) -> Option<unsafe extern "C" fn()>;
}

type XErrorHandler = Option<unsafe extern "C" fn(Display, *mut c_void) -> c_int>;

#[link(name = "X11")]
unsafe extern "C" {
    fn XOpenDisplay(name: *const u8) -> Display;
    fn XDefaultScreen(dpy: Display) -> c_int;
    fn XSetErrorHandler(handler: XErrorHandler) -> XErrorHandler;
    fn XSync(dpy: Display, discard: c_int) -> c_int;
}

unsafe extern "C" fn quiet_error_handler(_dpy: Display, _ev: *mut c_void) -> c_int {
    0 // never abort the process on an X protocol error (e.g. a source window vanished)
}

/// Replace Xlib's default (process-aborting) error handler with a no-op. Safe to call repeatedly.
pub fn install_error_handler() {
    unsafe { XSetErrorHandler(Some(quiet_error_handler)) };
}

pub struct Glx {
    dpy: Display,
    screen: c_int,
    ctx: GLXContext,
    pub visual_id: u32,
    bind: BindFn,
    release: ReleaseFn,
    fbc_rgb: Option<GLXFBConfig>,
    fbc_rgba: Option<GLXFBConfig>,
}

// Single-threaded use (main loop only); raw pointers never cross threads.
impl Glx {
    /// Build a GLX context on an existing Xlib display (from winit).
    pub fn new(dpy: Display, screen: c_int) -> Result<Glx, String> {
        if dpy.is_null() {
            return Err("null X display".into());
        }
        unsafe {
            let (mut maj, mut min) = (0, 0);
            if glXQueryVersion(dpy, &mut maj, &mut min) == 0 || (maj, min) < (1, 3) {
                return Err("GLX 1.3+ required".into());
            }
            let (win_fbc, visual_id) = choose_window_fbconfig(dpy, screen)?;
            let ctx = glXCreateNewContext(dpy, win_fbc, GLX_RGBA_TYPE, std::ptr::null_mut(), TRUE);
            if ctx.is_null() {
                return Err("glXCreateNewContext failed".into());
            }
            let bind = load::<BindFn>("glXBindTexImageEXT")?;
            let release = load::<ReleaseFn>("glXReleaseTexImageEXT")?;
            Ok(Glx { dpy, screen, ctx, visual_id, bind, release, fbc_rgb: None, fbc_rgba: None })
        }
    }

    pub fn proc_address(&self, s: &str) -> *const c_void {
        let c = CString::new(s).unwrap();
        unsafe {
            match glXGetProcAddressARB(c.as_ptr() as *const u8) {
                Some(f) => f as usize as *const c_void,
                None => std::ptr::null(),
            }
        }
    }

    pub fn make_current(&self, window: u32) -> Result<(), String> {
        if unsafe { glXMakeCurrent(self.dpy, window as GLXDrawable, self.ctx) } == 0 {
            return Err("glXMakeCurrent failed".into());
        }
        Ok(())
    }

    pub fn swap(&self, window: u32) {
        unsafe { glXSwapBuffers(self.dpy, window as GLXDrawable) };
    }

    /// Wrap an X11 pixmap as a GLXPixmap suitable for texture binding. Returns (glxpixmap, y_inverted).
    pub fn create_pixmap(&mut self, pixmap: u32, has_alpha: bool) -> Result<(u64, bool), String> {
        let fbc = self.pixmap_fbconfig(has_alpha)?;
        let fmt = if has_alpha { GLX_TEXTURE_FORMAT_RGBA_EXT } else { GLX_TEXTURE_FORMAT_RGB_EXT };
        let attrs = [
            GLX_TEXTURE_TARGET_EXT, GLX_TEXTURE_2D_EXT,
            GLX_TEXTURE_FORMAT_EXT, fmt,
            NONE,
        ];
        let glxpix = unsafe { glXCreatePixmap(self.dpy, fbc, pixmap as XID, attrs.as_ptr()) };
        if glxpix == 0 {
            return Err("glXCreatePixmap failed".into());
        }
        let y_inv = unsafe { fbconfig_attr(self.dpy, fbc, GLX_Y_INVERTED_EXT) } != 0;
        Ok((glxpix, y_inv))
    }

    /// Bind the pixmap's current contents to the currently-bound GL_TEXTURE_2D.
    pub fn bind_tex(&self, glxpix: u64) {
        unsafe { (self.bind)(self.dpy, glxpix as GLXDrawable, GLX_FRONT_LEFT_EXT, std::ptr::null()) };
    }

    pub fn release_tex(&self, glxpix: u64) {
        unsafe { (self.release)(self.dpy, glxpix as GLXDrawable, GLX_FRONT_LEFT_EXT) };
    }

    pub fn destroy_pixmap(&self, glxpix: u64) {
        unsafe { glXDestroyPixmap(self.dpy, glxpix as GLXDrawable) };
    }

    pub fn server_vendor(&self) -> String {
        unsafe { cstr(glXQueryServerString(self.dpy, self.screen, GLX_VENDOR)) }
    }

    /// Functional test: can we actually obtain a bind-to-texture pixmap fbconfig? (More reliable than
    /// the GLX extension string, which under NVIDIA-Xwayland reports the indirect "SGI" server.)
    pub fn has_texture_from_pixmap(&mut self) -> bool {
        self.pixmap_fbconfig(false).is_ok() || self.pixmap_fbconfig(true).is_ok()
    }

    /// GL_RENDERER string. Uses a throwaway context built from the *pixmap* fbconfig so the drawable
    /// and context are compatible (mixing window-ctx with a pixmap drawable yields BadMatch).
    pub fn renderer(&mut self, probe_pixmap: u32) -> Option<String> {
        let fbc = self.pixmap_fbconfig(false).ok()?;
        let attrs = [
            GLX_TEXTURE_TARGET_EXT, GLX_TEXTURE_2D_EXT,
            GLX_TEXTURE_FORMAT_EXT, GLX_TEXTURE_FORMAT_RGB_EXT,
            NONE,
        ];
        unsafe {
            let glxpix = glXCreatePixmap(self.dpy, fbc, probe_pixmap as XID, attrs.as_ptr());
            if glxpix == 0 {
                return None;
            }
            let ctx = glXCreateNewContext(self.dpy, fbc, GLX_RGBA_TYPE, std::ptr::null_mut(), TRUE);
            let mut out = None;
            if !ctx.is_null() && glXMakeCurrent(self.dpy, glxpix, ctx) != 0 {
                let p = self.proc_address("glGetString");
                if !p.is_null() {
                    let get_string: GetStringFn = std::mem::transmute(p);
                    let s = cstr(get_string(GL_RENDERER));
                    if !s.is_empty() {
                        out = Some(s);
                    }
                }
                glXMakeCurrent(self.dpy, 0, std::ptr::null_mut());
            }
            if !ctx.is_null() {
                glXDestroyContext(self.dpy, ctx);
            }
            glXDestroyPixmap(self.dpy, glxpix);
            XSync(self.dpy, 0);
            out
        }
    }

    fn pixmap_fbconfig(&mut self, has_alpha: bool) -> Result<GLXFBConfig, String> {
        if let Some(c) = if has_alpha { self.fbc_rgba } else { self.fbc_rgb } {
            return Ok(c);
        }
        let bind_attr = if has_alpha { GLX_BIND_TO_TEXTURE_RGBA_EXT } else { GLX_BIND_TO_TEXTURE_RGB_EXT };
        let alpha = if has_alpha { 8 } else { 0 };
        let attribs = [
            GLX_DRAWABLE_TYPE, GLX_PIXMAP_BIT,
            GLX_BIND_TO_TEXTURE_TARGETS_EXT, GLX_TEXTURE_2D_BIT_EXT,
            bind_attr, TRUE,
            GLX_RED_SIZE, 8, GLX_GREEN_SIZE, 8, GLX_BLUE_SIZE, 8, GLX_ALPHA_SIZE, alpha,
            GLX_DEPTH_SIZE, 0,
            NONE,
        ];
        let cfg = unsafe { first_fbconfig(self.dpy, self.screen, &attribs) }
            .ok_or("no GLX fbconfig with GLX_EXT_texture_from_pixmap (driver lacks it?)")?;
        if has_alpha {
            self.fbc_rgba = Some(cfg);
        } else {
            self.fbc_rgb = Some(cfg);
        }
        Ok(cfg)
    }
}

/// Open the default display for the standalone `--probe` path (no winit).
pub fn open_default() -> Result<(Display, c_int), String> {
    install_error_handler();
    let dpy = unsafe { XOpenDisplay(std::ptr::null()) };
    if dpy.is_null() {
        return Err("XOpenDisplay failed (no X server / DISPLAY unset)".into());
    }
    let screen = unsafe { XDefaultScreen(dpy) };
    Ok((dpy, screen))
}

fn choose_window_fbconfig(dpy: Display, screen: c_int) -> Result<(GLXFBConfig, u32), String> {
    let attribs = [
        GLX_X_RENDERABLE, TRUE,
        GLX_DRAWABLE_TYPE, GLX_WINDOW_BIT,
        GLX_RENDER_TYPE, GLX_RGBA_BIT,
        GLX_DOUBLEBUFFER, TRUE,
        GLX_RED_SIZE, 8, GLX_GREEN_SIZE, 8, GLX_BLUE_SIZE, 8, GLX_ALPHA_SIZE, 8,
        GLX_DEPTH_SIZE, 0,
        NONE,
    ];
    unsafe {
        let mut n = 0;
        let list = glXChooseFBConfig(dpy, screen, attribs.as_ptr(), &mut n);
        if list.is_null() || n == 0 {
            return Err("no suitable GLX framebuffer config (need RGBA double-buffered)".into());
        }
        // Prefer a 32-bit (ARGB) visual so the window can be transparent.
        let configs = std::slice::from_raw_parts(list, n as usize);
        let mut chosen = configs[0];
        let mut chosen_vid = 0u32;
        for &cfg in configs {
            let vi = glXGetVisualFromFBConfig(dpy, cfg);
            if vi.is_null() {
                continue;
            }
            let depth = (*vi).depth;
            let vid = (*vi).visualid as u32;
            if chosen_vid == 0 {
                chosen = cfg;
                chosen_vid = vid;
            }
            if depth == 32 {
                // ponytail: XVisualInfo leaked (a few at startup); add XFree if it ever matters.
                return Ok((cfg, vid));
            }
        }
        Ok((chosen, chosen_vid))
    }
}

unsafe fn first_fbconfig(dpy: Display, screen: c_int, attribs: &[c_int]) -> Option<GLXFBConfig> {
    let mut n = 0;
    let list = unsafe { glXChooseFBConfig(dpy, screen, attribs.as_ptr(), &mut n) };
    if list.is_null() || n == 0 {
        return None;
    }
    Some(unsafe { *list })
}

unsafe fn fbconfig_attr(dpy: Display, cfg: GLXFBConfig, attr: c_int) -> c_int {
    let mut v = 0;
    unsafe { glXGetFBConfigAttrib(dpy, cfg, attr, &mut v) };
    v
}

unsafe fn load<T>(name: &str) -> Result<T, String> {
    let c = CString::new(name).unwrap();
    match unsafe { glXGetProcAddressARB(c.as_ptr() as *const u8) } {
        Some(f) => Ok(unsafe { std::mem::transmute_copy::<_, T>(&f) }),
        None => Err(format!("GLX missing {name} (GLX_EXT_texture_from_pixmap unsupported)")),
    }
}

unsafe fn cstr(p: *const u8) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(p as *const std::ffi::c_char).to_string_lossy().into_owned() }
}
