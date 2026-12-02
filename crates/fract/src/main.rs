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

mod client;
mod daemon;
mod paths;
mod server;

const USAGE: &str = "\
usage: fract <command>

  daemon                   run the daemon (start it with: open -g Fract.app --args daemon)
  ping                     check that the daemon is running
  list-apps [--json]       apps Fract watches
  list-windows [--json]    windows Fract tracks and how each is classified
  tree                     apps and their windows as JSON
  debug-window <id> [--redact]
                           every Accessibility attribute of one window, as JSON;
                           --redact hides titles and contents (for test fixtures)
  subscribe                print every change as one JSON line until interrupted
  audit                    compare Fract's windows with the window server's own list
  version                  print the version";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("daemon") => daemon::run(),
        Some("version" | "--version" | "-V") => {
            println!("fract {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("help" | "--help" | "-h") | None => {
            println!("{USAGE}");
            0
        }
        Some(_) => client::run(&args),
    };
    std::process::exit(code);
}
