//! Quillca — live always-on-top window replica for Linux.
//!
//! Architecture (see docs/superpowers/specs): the app window is always an X11/Xwayland client so
//! always-on-top + click-through work reliably; capture is a pluggable `Capturer` (X11 zero-copy now,
//! portal/PipeWire opt-in). Rendering is winit + EGL + glow + egui, fully event-driven (damage-wakes)
//! for near-zero idle CPU and zero runtime disk I/O.

mod app;
mod capture;
mod cli;
mod config;
mod gfx;
mod glx;
mod noise;
mod ui;
mod window;
mod xconn;

/// One error type to rule them all. Keeps deps at zero (no anyhow/thiserror).
pub type R<T> = Result<T, Box<dyn std::error::Error>>;

fn main() {
    if let Err(e) = run() {
        eprintln!("quillca: {e}");
        std::process::exit(1);
    }
}

fn run() -> R<()> {
    match cli::parse()? {
        cli::Cli::Help => {
            print!("{}", cli::HELP);
            Ok(())
        }
        cli::Cli::Version => {
            println!("quillca {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        cli::Cli::List => xconn::print_window_list(),
        cli::Cli::Probe => capture::probe(),
        cli::Cli::Run(opts) => app::run(opts),
    }
}
