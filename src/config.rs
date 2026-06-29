//! In-memory configuration. No disk I/O — everything comes from CLI flags and runtime actions.

/// Which capture backend to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Pick the best available at runtime.
    Auto,
    /// X11 XComposite + EGLImage (featherlight, zero-copy).
    X11,
    /// xdg-desktop-portal + PipeWire (opt-in `portal` feature).
    Portal,
}

/// A window the user wants to replicate, named at launch.
#[derive(Clone, Debug)]
pub enum Target {
    /// X11 window id (resolved against the live window list).
    Id(u32),
    /// First window whose title contains this substring (case-insensitive).
    Title(String),
    /// Interactive click-to-pick.
    Pick,
}

/// Normalized crop region inside the source (0.0..=1.0). `None` = whole window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Region {
    pub const FULL: Region = Region {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };

    /// Clamp to the unit square and keep width/height positive.
    pub fn sanitized(self) -> Region {
        let x = self.x.clamp(0.0, 1.0);
        let y = self.y.clamp(0.0, 1.0);
        let w = self.w.clamp(0.0, 1.0 - x).max(0.001);
        let h = self.h.clamp(0.0, 1.0 - y).max(0.001);
        Region { x, y, w, h }
    }
}

/// Everything needed to launch the app. Built by `cli`, consumed by `app`.
#[derive(Clone, Debug)]
pub struct Options {
    pub targets: Vec<Target>,
    pub backend: Backend,
    pub fps: u32,
    pub opacity: f32,
    pub grid: bool,
    pub click_through: bool,
    pub aspect_lock: bool,
    pub region: Option<Region>,
    pub debug: bool,
    /// Persist the portal restore token so the screen-share picker only appears once (the app's only
    /// disk write). `--no-restore` turns it off → no token read/write, picker every launch.
    pub restore_token: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            targets: Vec::new(),
            backend: Backend::Auto,
            fps: 60,
            opacity: 0.8, // YouTube-popup-ish: slightly translucent by default
            grid: false,
            click_through: false,
            aspect_lock: true,
            region: None,
            debug: false,
            restore_token: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_sanitized_stays_in_unit_square() {
        let r = Region {
            x: -0.5,
            y: 0.5,
            w: 5.0,
            h: 0.1,
        }
        .sanitized();
        assert!(r.x >= 0.0 && r.x <= 1.0);
        assert!(r.y >= 0.0 && r.y <= 1.0);
        assert!(r.x + r.w <= 1.0 + 1e-6, "{} + {} > 1", r.x, r.w);
        assert!(r.y + r.h <= 1.0 + 1e-6);
        assert!(r.w > 0.0 && r.h > 0.0); // never zero/negative
        let full = Region::FULL.sanitized();
        assert!((full.w - 1.0).abs() < 1e-6 && (full.h - 1.0).abs() < 1e-6);
    }
}
