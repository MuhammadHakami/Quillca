//! CLI parsing (pico-args). Zero config files — flags are the whole configuration surface.

use crate::R;
use crate::config::{Backend, Options, Region, Target};

pub enum Cli {
    Run(Options),
    List,
    Probe,
    Help,
    Version,
}

pub const HELP: &str = "\
quillca — live always-on-top window replica

USAGE:
    quillca [OPTIONS]                 with no target, auto-mirrors the last-active browser window

TARGETS (repeatable):
    --id <xid>                   replicate window by id (decimal or 0x-hex; see --list)
    --title <substr>             replicate first window whose title contains <substr>
    --pick                       click a window to pick it (Wayland sessions may show a portal prompt)

OPTIONS:
    --backend <auto|x11|portal>  capture backend (default: auto)
    --fps <n>                    max redraw rate; lower = lighter (default: 60)
    --opacity <0.0..1.0>         window opacity (default: 1.0)
    --region <x,y,w,h>           crop to a normalized sub-rectangle of the source (0..1)
    --grid                       tile all targets inside ONE window instead of separate windows
    --click-through              clicks pass through the replica to whatever is beneath (set at launch)
    --no-aspect                  allow free resize (default keeps the source aspect ratio)
    --no-restore                 portal: always show the screen picker; never read/write the restore token
    --debug                      log to stderr

ACTIONS:
    --list                       list capturable windows and exit
    --probe                      test which capture backends work on this machine and exit
    -h, --help                   show this help
    -V, --version                show version

RUNTIME (per replica window):
    right-click                  options menu (opacity, aspect, crop, close)
    drag interior                move the window      drag edge/corner: resize
    scroll                       resize        Esc / q: close      close all: quit
    arrow / n / p                switch source — cycle between windows
    right-click -> crop          then drag a rectangle over the source; release crops to it
    c                            toggle click-through (alt-tab to the window + c to turn it back off)
";

pub fn parse() -> R<Cli> {
    let mut a = pico_args::Arguments::from_env();

    if a.contains(["-h", "--help"]) {
        return Ok(Cli::Help);
    }
    if a.contains(["-V", "--version"]) {
        return Ok(Cli::Version);
    }
    if a.contains("--list") {
        return Ok(Cli::List);
    }
    if a.contains("--probe") {
        return Ok(Cli::Probe);
    }

    let mut o = Options::default();

    o.backend = match a.opt_value_from_str::<_, String>("--backend")?.as_deref() {
        None | Some("auto") => Backend::Auto,
        Some("x11") => Backend::X11,
        Some("portal") => Backend::Portal,
        Some(other) => return Err(format!("unknown backend '{other}' (auto|x11|portal)").into()),
    };
    if let Some(fps) = a.opt_value_from_str("--fps")? {
        o.fps = fps;
    }
    if let Some(op) = a.opt_value_from_str::<_, f32>("--opacity")? {
        o.opacity = op.clamp(0.05, 1.0);
    }
    o.region = a.opt_value_from_fn("--region", parse_region)?;
    o.grid = a.contains("--grid");
    o.click_through = a.contains("--click-through");
    o.aspect_lock = !a.contains("--no-aspect");
    o.debug = a.contains("--debug");
    o.restore_token = !a.contains("--no-restore");

    for id in a.values_from_fn("--id", parse_xid)? {
        o.targets.push(Target::Id(id));
    }
    for t in a.values_from_str::<_, String>("--title")? {
        o.targets.push(Target::Title(t));
    }
    let pick_count = a
        .values_from_fn("--pick", |_| Ok::<_, std::convert::Infallible>(()))?
        .len();
    for _ in 0..pick_count {
        o.targets.push(Target::Pick);
    }

    let rest = a.finish();
    if !rest.is_empty() {
        return Err(format!("unexpected arguments: {rest:?}").into());
    }

    // No target -> app prints the window list + how to choose (handled in app::run); we do NOT
    // default to click-pick, so a bare launch never grabs the pointer (no Remote Desktop prompt).
    Ok(Cli::Run(o))
}

/// Parse an X11 window id: `0x1c00007` (hex) or `29360135` (decimal).
fn parse_xid(s: &str) -> Result<u32, String> {
    let r = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
    } else {
        s.parse::<u32>()
    };
    r.map_err(|_| format!("invalid window id '{s}'"))
}

/// Parse `x,y,w,h` as four 0..1 floats.
fn parse_region(s: &str) -> Result<Region, String> {
    let p: Vec<f32> = s
        .split(',')
        .map(|t| {
            t.trim()
                .parse::<f32>()
                .map_err(|_| format!("invalid region number in '{s}'"))
        })
        .collect::<Result<_, _>>()?;
    if p.len() != 4 {
        return Err(format!("region must be x,y,w,h (got '{s}')"));
    }
    Ok(Region {
        x: p[0],
        y: p[1],
        w: p[2],
        h: p[3],
    }
    .sanitized())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xid_hex_and_decimal() {
        assert_eq!(parse_xid("0x1c00007").unwrap(), 0x1c00007);
        assert_eq!(parse_xid("29360135").unwrap(), 29360135);
        assert!(parse_xid("nope").is_err());
    }

    #[test]
    fn region_parse_and_validate() {
        let r = parse_region("0,0,0.5,0.5").unwrap();
        assert!((r.w - 0.5).abs() < 1e-6 && (r.h - 0.5).abs() < 1e-6);
        assert!(parse_region("1,2,3").is_err()); // wrong arity
        assert!(parse_region("a,b,c,d").is_err()); // non-numeric
    }
}
