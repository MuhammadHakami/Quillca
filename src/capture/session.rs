//! xdg-desktop-portal ScreenCast handshake. Runs once, synchronously (pollster::block_on), before the
//! event loop: SelectSources → Start shows the desktop's "choose what to share" picker (first run) →
//! OpenPipeWireRemote. The portal Session must outlive the PipeWire fd, so `PortalCapture` retains the
//! proxy + session for the process lifetime. Desktop-agnostic: works on GNOME, KDE Plasma, wlroots.

use std::os::fd::OwnedFd;
use std::path::PathBuf;

use ashpd::desktop::screencast::{
    CursorMode, Screencast, SelectSourcesOptions, SourceType, StartCastOptions,
};
use ashpd::desktop::{PersistMode, Session};

use crate::R;

/// A negotiated portal capture: the PipeWire fd + node id to stream, plus the proxy/session kept alive
/// for the cast's lifetime. `fd` is an `Option` so `app::boot` can hand it to the PipeWire thread once.
pub struct PortalCapture {
    pub fd: Option<OwnedFd>,
    pub node_id: u32,
    pub size: (u16, u16),
    _proxy: Screencast,
    _session: Session<Screencast>,
}

/// Block on the portal handshake (and the picker, first run). `use_restore` gates ALL token I/O.
pub fn open(use_restore: bool) -> R<PortalCapture> {
    pollster::block_on(handshake(use_restore))
}

async fn handshake(use_restore: bool) -> R<PortalCapture> {
    let prev = if use_restore { read_token() } else { None };

    let proxy = Screencast::new().await?;
    let session = proxy.create_session(Default::default()).await?;

    let mut opts = SelectSourcesOptions::default()
        .set_sources(SourceType::Window | SourceType::Monitor)
        .set_multiple(false)
        .set_cursor_mode(CursorMode::Embedded)
        .set_persist_mode(if use_restore {
            PersistMode::ExplicitlyRevoked
        } else {
            PersistMode::DoNot
        });
    if let Some(t) = prev.as_deref() {
        opts = opts.set_restore_token(t);
    }
    proxy.select_sources(&session, opts).await?.response()?;

    let streams = proxy
        .start(&session, None, StartCastOptions::default())
        .await?
        .response()?;
    if use_restore {
        if let Some(tok) = streams.restore_token() {
            write_token(tok);
        }
    }
    let stream = streams
        .streams()
        .first()
        .ok_or("portal returned no streams")?;
    let node_id = stream.pipe_wire_node_id();
    let size = stream
        .size()
        .map(|(w, h)| (w.max(0) as u16, h.max(0) as u16))
        .unwrap_or((0, 0));

    let fd = proxy
        .open_pipe_wire_remote(&session, Default::default())
        .await?;

    Ok(PortalCapture {
        fd: Some(fd),
        node_id,
        size,
        _proxy: proxy,
        _session: session,
    })
}

fn token_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("quillca/restore-token"))
}

fn read_token() -> Option<String> {
    std::fs::read_to_string(token_path()?)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn write_token(tok: &str) {
    let Some(p) = token_path() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, tok); // best-effort: failure just means the picker shows next launch
}
