//! The X11 connection used for capture, window enumeration, click-to-pick, and global hotkeys.
//! Separate from winit's own xlib connection — both talk to the same server; XIDs are shared.

use std::sync::Arc;

use x11rb::connection::Connection;
use x11rb::protocol::composite::ConnectionExt as _;
use x11rb::protocol::damage::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::{CURRENT_TIME, NONE};

use crate::R;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        _NET_CLIENT_LIST,
        _NET_WM_NAME,
        UTF8_STRING,
        WM_NAME,
    }
}

/// A capturable top-level window.
pub struct WinInfo {
    pub id: u32,
    pub title: String,
    pub w: u16,
    pub h: u16,
}

pub struct Xconn {
    pub conn: Arc<RustConnection>,
    pub root: Window,
    atoms: Atoms,
    /// Keycode for 'q' (Super+Shift+Q = quit all).
    pub quit_keycode: u8,
    /// Keycode for 'c' (Super+Shift+C = toggle click-through).
    pub ct_keycode: u8,
}

impl Xconn {
    pub fn connect() -> R<Xconn> {
        let (conn, screen_num) = RustConnection::connect(None)?;
        let root = conn.setup().roots[screen_num].root;
        // Both extensions must be version-negotiated before use.
        conn.composite_query_version(0, 4)?.reply()?;
        conn.damage_query_version(1, 1)?.reply()?;
        let atoms = Atoms::new(&conn)?.reply()?;
        let quit_keycode = keysym_to_keycode(&conn, 0x0071).unwrap_or(0); // XK_q
        let ct_keycode = keysym_to_keycode(&conn, 0x0063).unwrap_or(0); // XK_c
        Ok(Xconn { conn: Arc::new(conn), root, atoms, quit_keycode, ct_keycode })
    }

    /// All managed top-level windows (EWMH `_NET_CLIENT_LIST`).
    pub fn client_list(&self) -> R<Vec<Window>> {
        let r = self
            .conn
            .get_property(false, self.root, self.atoms._NET_CLIENT_LIST, AtomEnum::WINDOW, 0, u32::MAX)?
            .reply()?;
        Ok(r.value32().map(|it| it.collect()).unwrap_or_default())
    }

    pub fn list(&self) -> R<Vec<WinInfo>> {
        let mut out = Vec::new();
        for id in self.client_list()? {
            let (w, h) = self.geometry(id).unwrap_or((0, 0));
            out.push(WinInfo { id, title: self.title(id), w, h });
        }
        Ok(out)
    }

    pub fn title(&self, w: Window) -> String {
        // Prefer _NET_WM_NAME (UTF-8), fall back to legacy WM_NAME.
        for (atom, ty) in [
            (self.atoms._NET_WM_NAME, self.atoms.UTF8_STRING),
            (self.atoms.WM_NAME, AtomEnum::STRING.into()),
        ] {
            if let Ok(reply) = self.conn.get_property(false, w, atom, ty, 0, 1024).and_then(|c| Ok(c.reply()))
            {
                if let Ok(p) = reply {
                    if !p.value.is_empty() {
                        return String::from_utf8_lossy(&p.value).into_owned();
                    }
                }
            }
        }
        String::new()
    }

    pub fn geometry(&self, w: Window) -> Option<(u16, u16)> {
        let g = self.conn.get_geometry(w).ok()?.reply().ok()?;
        Some((g.width, g.height))
    }

    /// Resolve a window id from a CLI target spec.
    pub fn resolve_title(&self, substr: &str) -> Option<u32> {
        let needle = substr.to_lowercase();
        self.list()
            .ok()?
            .into_iter()
            .find(|w| w.title.to_lowercase().contains(&needle))
            .map(|w| w.id)
    }

    /// Block until the user clicks a window; returns its managed top-level id.
    pub fn pick(&self) -> R<Option<u32>> {
        // ponytail: default arrow cursor, no custom crosshair. Add a font cursor if users want it.
        self.conn
            .grab_pointer(false, self.root, EventMask::BUTTON_PRESS, GrabMode::ASYNC, GrabMode::ASYNC, NONE, NONE, CURRENT_TIME)?
            .reply()?;
        let picked = loop {
            match self.conn.wait_for_event()? {
                x11rb::protocol::Event::ButtonPress(_) => break self.window_under_pointer()?,
                _ => {}
            }
        };
        self.conn.ungrab_pointer(CURRENT_TIME)?;
        self.conn.flush()?;
        Ok(picked.map(|leaf| self.to_toplevel(leaf)))
    }

    fn window_under_pointer(&self) -> R<Option<Window>> {
        let mut win = self.root;
        loop {
            let p = self.conn.query_pointer(win)?.reply()?;
            if p.child == NONE {
                return Ok(if win == self.root { None } else { Some(win) });
            }
            win = p.child;
        }
    }

    /// Walk up from a leaf to the managed top-level (the one in the client list).
    fn to_toplevel(&self, leaf: Window) -> Window {
        let clients = self.client_list().unwrap_or_default();
        let mut w = leaf;
        loop {
            if clients.contains(&w) {
                return w;
            }
            match self.conn.query_tree(w).and_then(|c| Ok(c.reply())) {
                Ok(Ok(t)) if t.parent != NONE && t.parent != self.root => w = t.parent,
                _ => return w,
            }
        }
    }

    /// Grab Super+Shift+Q (quit) and Super+Shift+C (toggle click-through) on the root.
    pub fn grab_hotkeys(&self) -> R<()> {
        let m = ModMask::M4 | ModMask::SHIFT;
        // ponytail: base combo only; add LOCK/NumLock variants if a user reports the hotkey dead.
        for kc in [self.quit_keycode, self.ct_keycode] {
            if kc != 0 {
                self.conn.grab_key(true, self.root, m, kc, GrabMode::ASYNC, GrabMode::ASYNC)?;
            }
        }
        self.conn.flush()?;
        Ok(())
    }
}

/// Find the keycode that produces `keysym` (scans the keyboard mapping).
fn keysym_to_keycode(conn: &RustConnection, keysym: u32) -> Option<u8> {
    let setup = conn.setup();
    let min = setup.min_keycode;
    let max = setup.max_keycode;
    let map = conn.get_keyboard_mapping(min, max - min + 1).ok()?.reply().ok()?;
    let per = map.keysyms_per_keycode as usize;
    for (i, chunk) in map.keysyms.chunks(per).enumerate() {
        if chunk.iter().any(|&k| k == keysym) {
            return Some(min + i as u8);
        }
    }
    None
}

/// `--list` entry point.
pub fn print_window_list() -> R<()> {
    let x = Xconn::connect()?;
    let mut wins = x.list()?;
    wins.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    println!("{:<12}  {:>9}  {}", "ID", "SIZE", "TITLE");
    for w in wins {
        let title = if w.title.is_empty() { "(untitled)" } else { &w.title };
        println!("0x{:08x}  {:>4}x{:<4}  {}", w.id, w.w, w.h, title);
    }
    Ok(())
}
