//! EGL renderer (NVIDIA hardware via the X11 *platform* display — `eglGetDisplay(DEFAULT)` would fall
//! back to Mesa/llvmpipe) + zero-copy capture: a window's GPU buffer (DRI3 dma-buf) imported as an
//! `EGLImage` and bound to a texture — no GPU→CPU readback. A CPU upload path (`update_bgra`) is kept
//! as a fallback for windows whose dma-buf can't be imported.

use std::cell::Cell;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::Arc;

use glow::HasContext as _;
use khronos_egl as egl;

use crate::R;
use crate::config::Region;

const EGL_PLATFORM_X11: egl::Enum = 0x31D5;
const EGL_LINUX_DMA_BUF_EXT: egl::Enum = 0x3270;
const DRM_FOURCC: egl::Attrib = 0x3271;
const PLANE0_FD: egl::Attrib = 0x3272;
const PLANE0_OFFSET: egl::Attrib = 0x3273;
const PLANE0_PITCH: egl::Attrib = 0x3274;
const PLANE0_MOD_LO: egl::Attrib = 0x3443;
const PLANE0_MOD_HI: egl::Attrib = 0x3444;
const GL_TEXTURE_2D: u32 = 0x0DE1;
/// DRM modifier "invalid" sentinel — import without explicit modifier.
pub const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

type ImageTargetFn = unsafe extern "system" fn(u32, *const c_void);

pub struct Gfx {
    egl: egl::DynamicInstance<egl::EGL1_5>,
    display: egl::Display,
    config: egl::Config,
    context: egl::Context,
    pub visual_id: u32,
    dmabuf_ok: bool,
    gl: Option<Arc<glow::Context>>,
    image_target: Option<ImageTargetFn>,
    quad: Option<Quad>,
    current: Cell<usize>,
}

impl Gfx {
    pub fn new(display_ptr: *mut c_void) -> R<Gfx> {
        let egl = unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required() }
            .map_err(|e| format!("load libEGL: {e}"))?;
        let display =
            unsafe { egl.get_platform_display(EGL_PLATFORM_X11, display_ptr, &[egl::ATTRIB_NONE]) }
                .map_err(|e| format!("eglGetPlatformDisplay(X11): {e}"))?;
        egl.initialize(display)?;
        egl.bind_api(egl::OPENGL_API)?;

        let exts = egl
            .query_string(Some(display), egl::EXTENSIONS)
            .map(cstr)
            .unwrap_or_default();
        let dmabuf_ok = exts.contains("EGL_EXT_image_dma_buf_import");

        let attribs = [
            egl::SURFACE_TYPE,
            egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_BIT,
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::ALPHA_SIZE,
            8,
            egl::NONE,
        ];
        let mut configs = Vec::with_capacity(32);
        egl.choose_config(display, &attribs, &mut configs)?;
        let config = *configs.first().ok_or("no EGL config with alpha")?;
        let visual_id = egl.get_config_attrib(display, config, egl::NATIVE_VISUAL_ID)? as u32;
        let context = egl.create_context(display, config, None, &[egl::NONE])?;

        Ok(Gfx {
            egl,
            display,
            config,
            context,
            visual_id,
            dmabuf_ok,
            gl: None,
            image_target: None,
            quad: None,
            current: Cell::new(0),
        })
    }

    pub fn visual_id(&self) -> u32 {
        self.visual_id
    }

    pub fn dmabuf_supported(&self) -> bool {
        self.dmabuf_ok && self.image_target.is_some()
    }

    pub fn create_surface(&self, window_xid: u32) -> R<egl::Surface> {
        let attrs = [egl::NONE];
        let s = unsafe {
            self.egl.create_window_surface(
                self.display,
                self.config,
                window_xid as usize as egl::NativeWindowType,
                Some(&attrs),
            )?
        };
        Ok(s)
    }

    pub fn destroy_surface(&self, surface: egl::Surface) {
        let _ = self.egl.destroy_surface(self.display, surface);
    }

    pub fn make_current(&self, surface: egl::Surface) -> R<()> {
        let key = surface.as_ptr() as usize;
        if self.current.get() == key {
            return Ok(());
        }
        self.egl.make_current(
            self.display,
            Some(surface),
            Some(surface),
            Some(self.context),
        )?;
        self.current.set(key);
        Ok(())
    }

    pub fn ensure_gl(&mut self) -> R<()> {
        if self.gl.is_some() {
            return Ok(());
        }
        let egl = &self.egl;
        let gl = unsafe {
            glow::Context::from_loader_function(|s| match egl.get_proc_address(s) {
                Some(f) => f as usize as *const c_void,
                None => ptr::null(),
            })
        };
        self.image_target = self
            .egl
            .get_proc_address("glEGLImageTargetTexture2DOES")
            .map(|f| unsafe { std::mem::transmute::<extern "system" fn(), ImageTargetFn>(f) });
        let quad = Quad::new(&gl)?;
        self.gl = Some(Arc::new(gl));
        self.quad = Some(quad);
        // Don't block in eglSwapBuffers on the compositor's vblank — our --fps throttle governs the
        // rate, so a background/occluded source can't drag us down to its composite cadence.
        let _ = self.egl.swap_interval(self.display, 0);
        Ok(())
    }

    pub fn gl(&self) -> Option<Arc<glow::Context>> {
        self.gl.clone()
    }

    pub fn create_texture(&self) -> R<glow::Texture> {
        let gl = self.gl.as_ref().ok_or("gl not initialized")?;
        unsafe {
            let t = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
            Ok(t)
        }
    }

    /// Import a dma-buf plane as an EGLImage (zero-copy GPU). Caller binds it with `bind_image`.
    pub fn import_dmabuf(
        &self,
        fourcc: u32,
        w: i32,
        h: i32,
        fd: i32,
        offset: u32,
        stride: u32,
        modifier: u64,
    ) -> R<egl::Image> {
        let mut a: Vec<egl::Attrib> = vec![
            egl::WIDTH as egl::Attrib,
            w as egl::Attrib,
            egl::HEIGHT as egl::Attrib,
            h as egl::Attrib,
            DRM_FOURCC,
            fourcc as egl::Attrib,
            PLANE0_FD,
            fd as egl::Attrib,
            PLANE0_OFFSET,
            offset as egl::Attrib,
            PLANE0_PITCH,
            stride as egl::Attrib,
        ];
        if modifier != MOD_INVALID {
            a.push(PLANE0_MOD_LO);
            a.push((modifier & 0xffff_ffff) as egl::Attrib);
            a.push(PLANE0_MOD_HI);
            a.push((modifier >> 32) as egl::Attrib);
        }
        a.push(egl::ATTRIB_NONE);
        let no_ctx = unsafe { egl::Context::from_ptr(egl::NO_CONTEXT) };
        let no_buf = unsafe { egl::ClientBuffer::from_ptr(ptr::null_mut()) };
        let image =
            self.egl
                .create_image(self.display, no_ctx, EGL_LINUX_DMA_BUF_EXT, no_buf, &a)?;
        Ok(image)
    }

    /// Point a texture at an EGLImage (zero-copy). Cheap; do it each frame the source changes.
    pub fn bind_image(&self, tex: glow::Texture, image: egl::Image) -> R<()> {
        let gl = self.gl.as_ref().ok_or("gl")?;
        let it = self
            .image_target
            .ok_or("glEGLImageTargetTexture2DOES unavailable")?;
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            it(GL_TEXTURE_2D, image.as_ptr() as *const c_void);
        }
        Ok(())
    }

    pub fn destroy_image(&self, image: egl::Image) {
        let _ = self.egl.destroy_image(self.display, image);
    }

    /// Upload BGRA pixels into existing storage (XShm fallback path).
    pub fn alloc_texture(&self, tex: glow::Texture, w: i32, h: i32) {
        let Some(gl) = &self.gl else { return };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w,
                h,
                0,
                glow::BGRA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
        }
    }

    pub fn update_bgra(&self, tex: glow::Texture, w: i32, h: i32, data: &[u8]) {
        let Some(gl) = &self.gl else { return };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                w,
                h,
                glow::BGRA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(data)),
            );
        }
    }

    pub fn delete_texture(&self, tex: glow::Texture) {
        if let Some(gl) = &self.gl {
            unsafe { gl.delete_texture(tex) };
        }
    }

    pub fn begin(&self, fb: (i32, i32)) {
        if let Some(gl) = &self.gl {
            unsafe {
                gl.viewport(0, 0, fb.0, fb.1);
                gl.clear_color(0.0, 0.0, 0.0, 0.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
                gl.enable(glow::BLEND);
                gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            }
        }
    }

    pub fn draw_tex(
        &self,
        vp: (i32, i32, i32, i32),
        tex: glow::Texture,
        region: Region,
        opacity: f32,
        flip_y: bool,
    ) {
        let (Some(gl), Some(q)) = (&self.gl, &self.quad) else {
            return;
        };
        unsafe {
            gl.viewport(vp.0, vp.1, vp.2, vp.3);
            gl.use_program(Some(q.program));
            gl.bind_vertex_array(Some(q.vao));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.uniform_2_f32(q.u_off.as_ref(), region.x, region.y);
            gl.uniform_2_f32(q.u_scale.as_ref(), region.w, region.h);
            gl.uniform_1_i32(q.u_flip.as_ref(), flip_y as i32);
            gl.uniform_1_f32(q.u_opacity.as_ref(), opacity);
            gl.uniform_1_i32(q.u_tex.as_ref(), 0);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_vertex_array(None);
        }
    }

    pub fn swap(&self, surface: egl::Surface) -> R<()> {
        self.egl.swap_buffers(self.display, surface)?;
        Ok(())
    }
}

struct Quad {
    program: glow::Program,
    vao: glow::VertexArray,
    u_off: Option<glow::UniformLocation>,
    u_scale: Option<glow::UniformLocation>,
    u_flip: Option<glow::UniformLocation>,
    u_opacity: Option<glow::UniformLocation>,
    u_tex: Option<glow::UniformLocation>,
}

const VS_SRC: &str = r#"#version 330 core
out vec2 v_uv;
uniform vec2 u_off;
uniform vec2 u_scale;
uniform int u_flip;
void main() {
    vec2 p = vec2((gl_VertexID == 1) ? 3.0 : -1.0, (gl_VertexID == 2) ? 3.0 : -1.0);
    gl_Position = vec4(p, 0.0, 1.0);
    vec2 uv = p * 0.5 + 0.5;
    if (u_flip == 1) uv.y = 1.0 - uv.y;
    v_uv = u_off + uv * u_scale;
}
"#;

const FS_SRC: &str = r#"#version 330 core
in vec2 v_uv;
out vec4 frag;
uniform sampler2D u_tex;
uniform float u_opacity;
void main() {
    vec3 c = texture(u_tex, v_uv).rgb;
    frag = vec4(c, u_opacity);
}
"#;

impl Quad {
    fn new(gl: &glow::Context) -> R<Quad> {
        unsafe {
            let vao = gl.create_vertex_array()?;
            let program = gl.create_program()?;
            let vs = compile(gl, glow::VERTEX_SHADER, VS_SRC)?;
            let fs = compile(gl, glow::FRAGMENT_SHADER, FS_SRC)?;
            gl.attach_shader(program, vs);
            gl.attach_shader(program, fs);
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(
                    format!("link quad program: {}", gl.get_program_info_log(program)).into(),
                );
            }
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            Ok(Quad {
                u_off: gl.get_uniform_location(program, "u_off"),
                u_scale: gl.get_uniform_location(program, "u_scale"),
                u_flip: gl.get_uniform_location(program, "u_flip"),
                u_opacity: gl.get_uniform_location(program, "u_opacity"),
                u_tex: gl.get_uniform_location(program, "u_tex"),
                program,
                vao,
            })
        }
    }
}

fn compile(gl: &glow::Context, kind: u32, src: &str) -> R<glow::Shader> {
    unsafe {
        let s = gl.create_shader(kind)?;
        gl.shader_source(s, src);
        gl.compile_shader(s);
        if !gl.get_shader_compile_status(s) {
            return Err(format!("compile shader: {}", gl.get_shader_info_log(s)).into());
        }
        Ok(s)
    }
}

fn cstr(c: &CStr) -> String {
    c.to_string_lossy().into_owned()
}

/// Probe the NVIDIA/X11 EGL display for the capabilities `--probe` reports (no window needed).
pub struct EglCaps {
    pub vendor: String,
    pub version: String,
    pub renderer: Option<String>,
    pub dmabuf_import: bool,
}

pub fn egl_capability(display_ptr: *mut c_void) -> R<EglCaps> {
    let egl = unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required() }
        .map_err(|e| format!("load libEGL: {e}"))?;
    let display =
        unsafe { egl.get_platform_display(EGL_PLATFORM_X11, display_ptr, &[egl::ATTRIB_NONE]) }
            .map_err(|e| format!("eglGetPlatformDisplay: {e}"))?;
    egl.initialize(display)?;
    egl.bind_api(egl::OPENGL_API)?;
    let qs = |n| {
        egl.query_string(Some(display), n)
            .map(cstr)
            .unwrap_or_default()
    };
    let exts = qs(egl::EXTENSIONS);
    let dmabuf_import = exts.contains("EGL_EXT_image_dma_buf_import");

    let renderer = (|| {
        let attribs = [
            egl::SURFACE_TYPE,
            egl::PBUFFER_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_BIT,
            egl::NONE,
        ];
        let cfg = egl.choose_first_config(display, &attribs).ok()??;
        let ctx = egl.create_context(display, cfg, None, &[egl::NONE]).ok()?;
        egl.make_current(display, None, None, Some(ctx)).ok()?;
        let gl = unsafe {
            glow::Context::from_loader_function(|s| match egl.get_proc_address(s) {
                Some(f) => f as usize as *const c_void,
                None => ptr::null(),
            })
        };
        let r = unsafe { gl.get_parameter_string(glow::RENDERER) };
        let _ = egl.make_current(display, None, None, None);
        Some(r)
    })();

    Ok(EglCaps {
        vendor: qs(egl::VENDOR),
        version: qs(egl::VERSION),
        renderer,
        dmabuf_import,
    })
}
