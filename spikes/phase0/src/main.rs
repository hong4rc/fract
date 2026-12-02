//! Phase 0 spike binary. Each subcommand answers one platform question.
//!
//!   fract trust [--prompt] [--loop SECS]      is this process trusted for Accessibility?
//!   fract watch [--secs N] [--rescan S] [--only NAME]   per-app threads + observers
//!   fract frame --pid P [--rounds N]          frame-write latency on one app's windows
//!   fract park --pid P [--hold S] [--inset PX]   park one app's windows in the corner
//!   fract tap [--secs N] [--self-test] [--secure] [--slow]   event tap behaviour
//!
//! Output goes to stdout and is appended to ~/Library/Logs/fract-spike.log,
//! because a bundle started with `open` has no terminal.

mod ax;
mod frame;
mod tap;
mod watch;

use std::io::Write;
use std::sync::OnceLock;
use std::time::Instant;

use objc2_application_services::{kAXTrustedCheckOptionPrompt, AXIsProcessTrusted, AXIsProcessTrustedWithOptions};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};

pub static START: OnceLock<Instant> = OnceLock::new();

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::write_log(&format!($($arg)*)) };
}

pub fn write_log(msg: &str) {
    let ms = START.get().map(|s| s.elapsed().as_secs_f64() * 1000.0).unwrap_or(0.0);
    let line = format!("[{ms:9.1} ms pid {}] {msg}\n", std::process::id());
    print!("{line}");
    let path = std::env::var("HOME").unwrap_or_default() + "/Library/Logs/fract-spike.log";
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn value<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn trust(prompt: bool, loop_secs: u64) {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let trusted = if prompt {
        let options = CFDictionary::<CFString, CFBoolean>::from_slices(
            &[unsafe { kAXTrustedCheckOptionPrompt }],
            &[CFBoolean::new(true)],
        );
        unsafe { AXIsProcessTrustedWithOptions(Some(options.as_opaque())) }
    } else {
        unsafe { AXIsProcessTrusted() }
    };
    log!("trust: trusted={trusted} prompt={prompt} exe={exe}");
    let until = Instant::now() + std::time::Duration::from_secs(loop_secs);
    while Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_secs(2));
        log!("trust: still running, trusted={}", unsafe { AXIsProcessTrusted() });
    }
}

fn main() {
    START.get_or_init(Instant::now);
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("trust") => trust(flag(&args, "--prompt"), value(&args, "--loop", 0)),
        Some("watch") => watch::run(
            value(&args, "--secs", 20),
            value(&args, "--rescan", 2.0),
            args.iter().position(|a| a == "--only").and_then(|i| args.get(i + 1)).map(String::as_str),
        ),
        Some("frame") => frame::latency(value(&args, "--pid", 0), value(&args, "--rounds", 10)),
        Some("park") => frame::park(value(&args, "--pid", 0), value(&args, "--hold", 3), value(&args, "--inset", 1.0)),
        Some("tap") => tap::run(
            value(&args, "--secs", 10),
            flag(&args, "--self-test"),
            flag(&args, "--secure"),
            flag(&args, "--slow"),
        ),
        _ => eprintln!("usage: fract trust|watch|frame|park|tap (see src/main.rs)"),
    }
}
