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
        _NET_CLIENT_LIST_STACKING,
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
}

impl Xconn {
    pub fn connect() -> R<Xconn> {
        let (conn, screen_num) = RustConnection::connect(None)?;
        let root = conn.setup().roots[screen_num].root;
        // Both extensions must be version-negotiated before use.
        conn.composite_query_version(0, 4)?.reply()?;
        conn.damage_query_version(1, 1)?.reply()?;
        let atoms = Atoms::new(&conn)?.reply()?;
        Ok(Xconn {
            conn: Arc::new(conn),
            root,
            atoms,
        })
    }

    /// All managed top-level windows (EWMH `_NET_CLIENT_LIST`).
    pub fn client_list(&self) -> R<Vec<Window>> {
        let r = self
            .conn
            .get_property(
                false,
                self.root,
                self.atoms._NET_CLIENT_LIST,
                AtomEnum::WINDOW,
                0,
                u32::MAX,
            )?
            .reply()?;
        Ok(r.value32().map(|it| it.collect()).unwrap_or_default())
    }

    /// Global pointer position (root coords) and button mask — for grab-free window move/resize.
    pub fn pointer(&self) -> Option<(i32, i32, u16)> {
        let p = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        Some((p.root_x as i32, p.root_y as i32, u16::from(p.mask)))
    }

    /// Print the capturable window list (id, size, title) to stdout.
    pub fn print_list(&self) -> R<()> {
        let mut wins = self.list()?;
        wins.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        println!("{:<12}  {:>9}  {}", "ID", "SIZE", "TITLE");
        for w in wins {
            let title = if w.title.is_empty() {
                "(untitled)"
            } else {
                &w.title
            };
            println!("0x{:08x}  {:>4}x{:<4}  {}", w.id, w.w, w.h, title);
        }
        Ok(())
    }

    pub fn list(&self) -> R<Vec<WinInfo>> {
        let mut out = Vec::new();
        for id in self.client_list()? {
            let (w, h) = self.geometry(id).unwrap_or((0, 0));
            out.push(WinInfo {
                id,
                title: self.title(id),
                w,
                h,
            });
        }
        Ok(out)
    }

    pub fn title(&self, w: Window) -> String {
        // Prefer _NET_WM_NAME (UTF-8), fall back to legacy WM_NAME.
        for (atom, ty) in [
            (self.atoms._NET_WM_NAME, self.atoms.UTF8_STRING),
            (self.atoms.WM_NAME, AtomEnum::STRING.into()),
        ] {
            if let Ok(reply) = self
                .conn
                .get_property(false, w, atom, ty, 0, 1024)
                .and_then(|c| Ok(c.reply()))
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

    /// Block until the user clicks a window; returns its managed top-level id (None if cancelled).
    pub fn pick(&self) -> R<Option<u32>> {
        use std::io::Write;
        println!("quillca: click the window to mirror  (right-click to cancel)");
        let _ = std::io::stdout().flush();

        let cursor = self.crosshair_cursor().unwrap_or(NONE);
        let grab = self
            .conn
            .grab_pointer(
                false,
                self.root,
                EventMask::BUTTON_PRESS,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                NONE,
                cursor,
                CURRENT_TIME,
            )?
            .reply()?;
        if grab.status != GrabStatus::SUCCESS {
            if cursor != NONE {
                let _ = self.conn.free_cursor(cursor);
            }
            return Err("could not grab the pointer to pick a window".into());
        }
        let picked = loop {
            if let x11rb::protocol::Event::ButtonPress(ev) = self.conn.wait_for_event()? {
                break match ev.detail {
                    1 => self.window_at(ev.root_x as i32, ev.root_y as i32), // left click picks
                    _ => None, // any other button cancels
                };
            }
        };
        self.conn.ungrab_pointer(CURRENT_TIME)?;
        if cursor != NONE {
            let _ = self.conn.free_cursor(cursor);
        }
        self.conn.flush()?;
        Ok(picked)
    }

    /// Topmost managed window whose geometry contains (x, y) in root coordinates. Only ever returns
    /// real, capturable client windows — never the InputOnly overlays games stack on the root.
    fn window_at(&self, x: i32, y: i32) -> Option<u32> {
        let mut wins = self.client_list_stacking();
        if wins.is_empty() {
            wins = self.client_list().unwrap_or_default();
        }
        wins.iter().rev().copied().find(|&w| {
            self.abs_geom(w)
                .map(|(wx, wy, ww, wh)| {
                    x >= wx && x < wx + ww as i32 && y >= wy && y < wy + wh as i32
                })
                .unwrap_or(false)
        })
    }

    /// Absolute (root-relative) position and size of a window.
    fn abs_geom(&self, w: Window) -> Option<(i32, i32, u16, u16)> {
        let g = self.conn.get_geometry(w).ok()?.reply().ok()?;
        let t = self
            .conn
            .translate_coordinates(w, self.root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        Some((t.dst_x as i32, t.dst_y as i32, g.width, g.height))
    }

    /// WM_CLASS "class" part, lowercased (e.g. "firefox", "brave-browser"). Empty if unset.
    pub fn wm_class(&self, w: Window) -> String {
        let reply = self
            .conn
            .get_property(false, w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok());
        match reply {
            Some(r) if !r.value.is_empty() => {
                // value is "instance\0class\0"; prefer the class (second field).
                let mut parts = r.value.split(|&b| b == 0).filter(|s| !s.is_empty());
                let instance = parts.next().unwrap_or(b"");
                let class = parts.next().unwrap_or(instance);
                String::from_utf8_lossy(class).to_lowercase()
            }
            _ => String::new(),
        }
    }

    /// Windows bottom-to-top (EWMH stacking). Empty if the WM doesn't publish it.
    pub fn client_list_stacking(&self) -> Vec<Window> {
        self.conn
            .get_property(
                false,
                self.root,
                self.atoms._NET_CLIENT_LIST_STACKING,
                AtomEnum::WINDOW,
                0,
                u32::MAX,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|it| it.collect()))
            .unwrap_or_default()
    }

    /// A crosshair pointer cursor (from the standard "cursor" font) so picking is visually obvious.
    fn crosshair_cursor(&self) -> Option<Cursor> {
        let font = self.conn.generate_id().ok()?;
        self.conn.open_font(font, b"cursor").ok()?;
        let cursor = self.conn.generate_id().ok()?;
        // XC_crosshair = 34 (glyph), 35 (mask); black on white.
        self.conn
            .create_glyph_cursor(cursor, font, font, 34, 35, 0, 0, 0, 0xffff, 0xffff, 0xffff)
            .ok()?;
        let _ = self.conn.close_font(font);
        Some(cursor)
    }
}

/// `--list` entry point.
pub fn print_window_list() -> R<()> {
    Xconn::connect()?.print_list()
}
