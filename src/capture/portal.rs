//! Wayland capture via PipeWire. Consumes the ScreenCast node (fd + node id from `session.rs`) on a
//! dedicated thread, copies each BGRx/BGRA frame (MAP_BUFFERS, CPU) into a shared slot, and wakes the
//! winit loop. The main thread uploads the latest frame with `gfx.update_bgra` (the existing XShm path)
//! — no GL on this thread, since the EGL context is main-thread-only.
//!
//! ponytail: CPU frames via MAP_BUFFERS; add SPA_DATA_DmaBuf + import_dmabuf if the copy ever shows in
//! profiles. For a browser window the copy is a few ms and idle stays at 0% (no frames ⇒ no wakeups).

use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use spa::param::ParamType;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::format_utils;
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::pod::serialize::PodSerializer;
use spa::pod::{Pod, Value};
use spa::utils::{Direction, Fraction, Rectangle, SpaTypes};
use winit::event_loop::EventLoopProxy;

use crate::R;
use crate::app::UserEvent;
use crate::gfx::Gfx;

/// Latest frame, written by the PW thread, drained by `capture()`. Newest-wins (correct for a mirror).
struct Frame {
    bytes: Vec<u8>, // tightly-packed BGRA, width*4 per row (de-strided on copy)
    width: u16,
    height: u16,
    dirty: bool,
}

struct UserData {
    format: VideoInfoRaw,
    latest: Arc<Mutex<Frame>>,
    proxy: EventLoopProxy<UserEvent>,
}

/// Owns the PW thread + its stop channel; `Drop` stops capture cleanly.
struct PwHandle {
    stop: pw::channel::Sender<()>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Drop for PwHandle {
    fn drop(&mut self) {
        let _ = self.stop.send(()); // wakes the loop → quit()
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub struct Source {
    pub texture: glow::Texture,
    pub width: u16,
    pub height: u16,
    /// PipeWire frames are top-left origin → no flip (X11 dma-buf uses true).
    pub y_inverted: bool,
    latest: Arc<Mutex<Frame>>,
    _pw: PwHandle, // dropping this tears down the stream + thread
}

impl Source {
    pub fn new(
        fd: OwnedFd,
        node_id: u32,
        gfx: &Gfx,
        proxy: EventLoopProxy<UserEvent>,
    ) -> R<Source> {
        let texture = gfx.create_texture()?;
        let latest = Arc::new(Mutex::new(Frame {
            bytes: Vec::new(),
            width: 0,
            height: 0,
            dirty: false,
        }));
        let (stop_tx, stop_rx) = pw::channel::channel::<()>();

        let latest_thread = latest.clone();
        let join = std::thread::Builder::new()
            .name("quillca-pipewire".into())
            .spawn(move || {
                if let Err(e) = run_stream(fd, node_id, latest_thread, proxy, stop_rx) {
                    eprintln!("quillca: pipewire stream ended: {e}");
                }
            })?;

        Ok(Source {
            texture,
            width: 0,
            height: 0,
            y_inverted: false,
            latest,
            _pw: PwHandle {
                stop: stop_tx,
                join: Some(join),
            },
        })
    }

    /// Upload the latest frame (if changed) into the texture. Runs on the main/GL thread from render().
    pub fn capture(&mut self, gfx: &Gfx) -> R<()> {
        let mut f = self.latest.lock().unwrap();
        if !f.dirty || f.bytes.is_empty() {
            return Ok(());
        }
        if f.width != self.width || f.height != self.height {
            self.width = f.width;
            self.height = f.height;
            gfx.alloc_texture(self.texture, f.width as i32, f.height as i32);
        }
        gfx.update_bgra(self.texture, f.width as i32, f.height as i32, &f.bytes);
        f.dirty = false;
        Ok(())
    }

    /// Size follows PipeWire stream negotiation, not X resize/remap — nothing to re-sync.
    pub fn resync(&mut self, _gfx: &Gfx) -> R<()> {
        Ok(())
    }

    pub fn aspect(&self) -> f32 {
        self.width.max(1) as f32 / self.height.max(1) as f32
    }

    pub fn destroy(&self, gfx: &Gfx) {
        gfx.delete_texture(self.texture); // PW teardown happens via _pw Drop when the Source drops
    }
}

fn run_stream(
    fd: OwnedFd,
    node_id: u32,
    latest: Arc<Mutex<Frame>>,
    proxy: EventLoopProxy<UserEvent>,
    stop_rx: pw::channel::Receiver<()>,
) -> R<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_fd_rc(fd, None)?; // consumes OwnedFd

    let _stop = stop_rx.attach(mainloop.loop_(), {
        let ml = mainloop.clone();
        move |_| ml.quit()
    });

    let stream = pw::stream::StreamRc::new(
        core,
        "quillca-mirror",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let data = UserData {
        format: VideoInfoRaw::new(),
        latest,
        proxy,
    };

    let _listener = stream
        .add_local_listener_with_user_data(data)
        .state_changed(|_, _, old, new| {
            eprintln!("quillca: pw stream {old:?} -> {new:?}");
        })
        .param_changed(|_, ud, id, param| {
            let Some(param) = param else { return };
            if id != ParamType::Format.as_raw() {
                return;
            }
            let Ok((mt, ms)) = format_utils::parse_format(param) else {
                return;
            };
            if mt != MediaType::Video || ms != MediaSubtype::Raw {
                return;
            }
            let _ = ud.format.parse(param);
        })
        .process(|stream, ud| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let d = &mut datas[0];
            // chunk() borrows &self, data() borrows &mut self → read chunk values first.
            let chunk = d.chunk();
            let offset = chunk.offset() as usize;
            let size = chunk.size() as usize;
            let stride = chunk.stride().max(0) as usize;
            if size == 0 || stride == 0 {
                return;
            }
            let w = ud.format.size().width as usize;
            let h = ud.format.size().height as usize;
            if w == 0 || h == 0 {
                return;
            }
            let swap = matches!(ud.format.format(), VideoFormat::RGBx | VideoFormat::RGBA);
            let Some(mapped) = d.data() else { return }; // None if producer handed a dma-buf
            let row = w * 4;
            let mut out = vec![0u8; row * h];
            for y in 0..h {
                let src = offset + y * stride;
                if src + row > mapped.len() {
                    break;
                }
                let dst = &mut out[y * row..y * row + row];
                dst.copy_from_slice(&mapped[src..src + row]);
                if swap {
                    // RGBx/RGBA → BGRA byte order for gfx.update_bgra.
                    for px in dst.chunks_exact_mut(4) {
                        px.swap(0, 2);
                    }
                }
            }
            {
                let mut f = ud.latest.lock().unwrap();
                f.bytes = out;
                f.width = w as u16;
                f.height = h as u16;
                f.dirty = true;
            }
            // The winit loop coalesces these via active_until + the --fps gate (newest frame wins).
            let _ = ud.proxy.send_event(UserEvent::PortalFrame);
        })
        .register()?;

    let values = build_format_pod();
    let mut params = [Pod::from_bytes(&values).ok_or("invalid format POD")?];
    stream.connect(
        Direction::Input,
        Some(node_id),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;

    mainloop.run(); // blocks until quit()
    Ok(())
}

/// Request raw video: prefer BGRx (maps byte-for-byte onto update_bgra), accept RGBx/BGRA/RGBA.
fn build_format_pod() -> Vec<u8> {
    let obj = spa::pod::object! {
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice, Enum, Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::RGBx,
            VideoFormat::BGRA,
            VideoFormat::RGBA
        ),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Choice, Range, Rectangle,
            Rectangle { width: 1280, height: 720 },
            Rectangle { width: 1, height: 1 },
            Rectangle { width: 8192, height: 8192 }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice, Range, Fraction,
            Fraction { num: 30, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 1000, denom: 1 }
        ),
    };
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .unwrap()
        .0
        .into_inner()
}
