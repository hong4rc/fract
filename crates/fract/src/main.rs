//! `fract`: one binary that is both the window manager daemon and the tool
//! that talks to it.
//!
//!   fract daemon                    run the daemon (normally from Fract.app)
//!   fract ping                      is the daemon running?
//!   fract list-apps [--json]        watched apps
//!   fract list-windows [--json]     tracked windows and how each is classified
//!   fract tree                      apps and their windows, as JSON
//!   fract debug-window <id> [--redact]   every Accessibility attribute of one window
//!   fract subscribe                 print changes as they happen, one JSON line each
//!   fract audit                     compare Fract's windows with the window server's list
//!   fract <window command>          for example: fract enable on, fract focus left

mod client;
mod config_watch;
mod daemon;
mod paths;
mod server;
mod tools;

const USAGE: &str = "\
usage: fract <command>

  daemon [--timing] [--config <file>] [--only-pid <pid>]
                           run the daemon (start it with: open -g Fract.app --args daemon);
                           --timing logs how long each command takes;
                           --only-pid <pid> (for tests) manages only that process's windows
  ping                     check that the daemon is running
  list-apps [--json]       apps Fract watches
  list-windows [--workspace <name>|focused] [--format <text>] [--json]
                           windows Fract tracks, how each is classified, and
                           their workspace; --format takes AeroSpace's placeholders
                           such as '%{window-id}%{tab}%{app-name}%{tab}%{window-title}'
  tree                     apps and their windows as JSON
  debug-window <id> [--redact]
                           every Accessibility attribute of one window, as JSON;
                           --redact hides titles and contents (for test fixtures)
  subscribe                print every change as one JSON line until interrupted
  audit                    compare Fract's windows with the window server's own list
  list-workspaces [--focused] [--visible] [--empty yes|no] [--format <text>] [--json]
                           workspaces: * focused, + shown on a monitor
  list-modes               binding modes, the active one marked
  list-monitors [--json]   monitors, left to right, with the workspace each shows
  recover                  bring back every window left off screen (after a crash)
  quit                     bring every window back on screen and stop the daemon
  service install|uninstall|status
                           start Fract at login and restart it after a crash
  doctor                   check this Mac's settings that matter to Fract
  import-aerospace [file]  print a Fract config made from an AeroSpace config
  tidy-config [file] [--write]
                           print the config (Fract's own by default) in the short
                           form: only what differs from the built-in config, one
                           line per app; --write replaces it, keeping <file>.bak
  version                  print the version
";

fn main() {
    // Old macOS versions pass a process serial number to apps opened from the Finder.
    let mut args: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with("-psn_")).collect();
    if args.is_empty() && opened_as_app() {
        args.push("daemon".into());
    }
    let code = match args.first().map(String::as_str) {
        Some("daemon") => daemon::run(&args[1..]),
        Some("recover-now") => tools::recover_now(),
        Some("version" | "--version" | "-V") => {
            println!("fract {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("help" | "--help" | "-h") | None => {
            println!("{USAGE}\n{}", fract_core::command::HELP);
            0
        }
        Some(_) => client::run(&args),
    };
    std::process::exit(code);
}

/// Whether Fract.app was opened from the Finder, Launchpad or `open`, with
/// no terminal: then it runs the daemon. Typed in a terminal, with no
/// arguments, `fract` prints its help instead.
fn opened_as_app() -> bool {
    let terminal = unsafe { libc::isatty(0) == 1 || libc::isatty(1) == 1 };
    !terminal && paths::app_bundle().is_some()
}
