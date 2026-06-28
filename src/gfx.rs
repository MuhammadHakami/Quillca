//! glow renderer over a GLX context (see `glx` for why GLX on Linux/X11). One shared GL context for
//! the whole app; we render directly to each window's XID. Captured textures come from GLXPixmaps
//! (zero-copy `GLX_EXT_texture_from_pixmap`), rebound each frame so animated sources stay live.

use std::sync::Arc;

use glow::HasContext as _;

use crate::R;
use crate::config::Region;
use crate::glx::Glx;

pub struct Gfx {
    glx: Glx,
    gl: Option<Arc<glow::Context>>,
    quad: Option<Quad>,
    current: std::cell::Cell<u32>,
}

impl Gfx {
    pub fn new(display_ptr: *mut std::ffi::c_void, screen: i32) -> R<Gfx> {
        let glx = Glx::new(display_ptr, screen)?;
        Ok(Gfx { glx, gl: None, quad: None, current: std::cell::Cell::new(0) })
    }

    pub fn visual_id(&self) -> u32 {
        self.glx.visual_id
    }

    pub fn make_current(&self, window_xid: u32) -> R<()> {
        if self.current.get() == window_xid {
            return Ok(()); // already current — skip the redundant context switch
        }
        self.glx.make_current(window_xid)?;
        self.current.set(window_xid);
        Ok(())
    }

    pub fn swap(&self, window_xid: u32) {
        self.glx.swap(window_xid);
    }

    /// Build glow + the quad program. Call once, after a window is current.
    pub fn ensure_gl(&mut self) -> R<()> {
        if self.gl.is_some() {
            return Ok(());
        }
        let glx = &self.glx;
        let gl = unsafe { glow::Context::from_loader_function(|s| glx.proc_address(s)) };
        let quad = Quad::new(&gl)?;
        self.gl = Some(Arc::new(gl));
        self.quad = Some(quad);
        Ok(())
    }

    pub fn gl(&self) -> Option<Arc<glow::Context>> {
        self.gl.clone()
    }

    /// Create an empty GL texture for a captured source.
    pub fn create_texture(&self) -> R<glow::Texture> {
        let gl = self.gl.as_ref().ok_or("gl not initialized")?;
        unsafe {
            let t = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.bind_texture(glow::TEXTURE_2D, None);
            Ok(t)
        }
    }

    /// Allocate texture storage for a given size (call on create + resize, not per frame).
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

    /// Upload BGRA pixels into existing storage (X11 ZPixmap byte order on little-endian).
    /// Cheaper than re-allocating each frame.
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

    /// Clear the framebuffer to transparent and enable blending. Call once per frame.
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

    /// Draw one texture into a viewport (GL bottom-left origin), cropped + dimmed + optionally flipped.
    pub fn draw_tex(&self, vp: (i32, i32, i32, i32), tex: glow::Texture, region: Region, opacity: f32, flip_y: bool) {
        let (Some(gl), Some(q)) = (&self.gl, &self.quad) else { return };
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
}

/// A fullscreen-triangle textured-quad program. No vertex buffer (positions from gl_VertexID).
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
                return Err(format!("link quad program: {}", gl.get_program_info_log(program)).into());
            }
            gl.detach_shader(program, vs);
            gl.detach_shader(program, fs);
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
