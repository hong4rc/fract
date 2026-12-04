//! Commands that work without the daemon: start at login (`service`),
//! checks of the Mac's settings (`doctor`), converting an AeroSpace config
//! (`import-aerospace`) and shortening a Fract one (`tidy-config`), and
//! bringing back windows a crash left off screen (`recover`).

use std::path::PathBuf;
use std::process::Command as Process;

use fract_core::classify::{Class, Facts, Rules};
use fract_core::config::{Config, import_aerospace};
use fract_core::ipc::Request;
use fract_core::keys::KeyMapping;
use fract_core::reactor::Input;
use fract_core::tidy::tidy;
use fract_macos::{ax, display, workspace};
use objc2::MainThreadMarker;

use crate::client::Connection;
use crate::paths::{self, LAUNCH_AGENT_LABEL};

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

fn launchctl(args: &[&str]) -> std::io::Result<std::process::Output> {
    Process::new("/bin/launchctl").args(args).output()
}

fn bundle_or_complain() -> Option<PathBuf> {
    let bundle = paths::app_bundle();
    if bundle.is_none() {
        eprintln!("fract: run this from Fract.app (dist/Fract.app/Contents/MacOS/fract), so macOS uses its permission");
    }
    bundle
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

fn launch_agent_plist(program: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{}</string>
    <key>ProgramArguments</key>
    <array><string>{}</string><string>daemon</string></array>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
    <key>ThrottleInterval</key><integer>2</integer>
    <key>AbandonProcessGroup</key><true/>
    <key>EnvironmentVariables</key>
    <dict><key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string></dict>
    <key>ProcessType</key><string>Interactive</string>
    <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
"#,
        xml_escape(LAUNCH_AGENT_LABEL),
        xml_escape(program)
    )
}

/// `fract service install|uninstall|status`: a launchd agent that starts
/// Fract at login and restarts it after a crash (not after a clean quit).
pub fn service(args: &[String]) -> i32 {
    let plist = paths::launch_agent();
    let target = format!("gui/{}", uid());
    let service = format!("{target}/{LAUNCH_AGENT_LABEL}");
    match args.first().map(String::as_str) {
        Some("install") => {
            let Some(bundle) = bundle_or_complain() else { return 1 };
            let program = bundle.join("Contents/MacOS/fract");
            let text = launch_agent_plist(&program.to_string_lossy());
            if let Some(dir) = plist.parent()
                && let Err(e) = std::fs::create_dir_all(dir)
            {
                eprintln!("fract: cannot create {}: {e}", dir.display());
                return 1;
            }
            if let Err(e) = std::fs::write(&plist, text) {
                eprintln!("fract: cannot write {}: {e}", plist.display());
                return 1;
            }
            // Replace a running instance started by hand, then hand over to
            // launchd once it has brought its windows back and let go of the socket.
            if let Ok(mut c) = Connection::open_quiet() {
                let _ = c.ask(&Request::Quit);
                for _ in 0..100 {
                    if Connection::open_quiet().is_err() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            let _ = launchctl(&["bootout", &service]);
            match launchctl(&["bootstrap", &target, &plist.to_string_lossy()]) {
                Ok(out) if out.status.success() => {
                    println!("Fract now starts at login and restarts after a crash ({}).", plist.display());
                    0
                }
                Ok(out) => {
                    eprintln!("fract: launchctl bootstrap failed: {}", String::from_utf8_lossy(&out.stderr).trim());
                    1
                }
                Err(e) => {
                    eprintln!("fract: cannot run launchctl: {e}");
                    1
                }
            }
        }
        Some("uninstall") => {
            let _ = launchctl(&["bootout", &service]);
            match std::fs::remove_file(&plist) {
                Ok(()) => println!("Fract no longer starts at login; it was stopped."),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("Fract was not set to start at login."),
                Err(e) => {
                    eprintln!("fract: cannot remove {}: {e}", plist.display());
                    return 1;
                }
            }
            0
        }
        Some("status") => {
            let loaded = launchctl(&["print", &service]).is_ok_and(|o| o.status.success());
            println!(
                "start at login: {}; launchd agent: {}",
                if plist.exists() { "on" } else { "off" },
                if loaded { "loaded" } else { "not loaded" }
            );
            0
        }
        _ => {
            eprintln!("usage: fract service install|uninstall|status");
            2
        }
    }
}

fn defaults(domain: &str, key: &str) -> Option<String> {
    let out = Process::new("/usr/bin/defaults").args(["read", domain, key]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The keyboard layout macOS types with, for `keyboard = "auto"`. An input
/// method (Vietnamese, Japanese) keeps the layout under it, which is the one
/// read here.
pub fn keyboard_layout() -> KeyMapping {
    match defaults("com.apple.HIToolbox", "AppleCurrentKeyboardLayoutInputSourceID") {
        Some(id) if id.to_lowercase().ends_with(".colemak") => KeyMapping::Colemak,
        _ => KeyMapping::Qwerty,
    }
}

/// An installed app's name from its bundle id, as Spotlight knows it.
fn app_name(bundle_id: &str) -> Option<String> {
    if !bundle_id.contains('.') || !bundle_id.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c)) {
        return None;
    }
    let query = format!("kMDItemCFBundleIdentifier == '{bundle_id}'");
    let out = Process::new("/usr/bin/mdfind").arg(query).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let path = std::path::Path::new(text.lines().find(|l| l.ends_with(".app"))?);
    Some(path.file_stem()?.to_string_lossy().into_owned())
}

unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}
#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {}

/// `fract doctor`: everything on this Mac that changes how Fract behaves.
pub fn doctor() -> i32 {
    let mut problems = 0;
    let mut line = |ok: bool, text: String| {
        if !ok {
            problems += 1;
        }
        println!("{} {text}", if ok { "ok  " } else { "WARN" });
    };
    let version = Process::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let list = match version.split('.').map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>()[..] {
        [27, minor, ..] if minor >= 3 => "System & App Protection Override",
        [27, ..] => "Device Control and Data Access",
        _ => "Accessibility",
    };
    println!("macOS {version}: Fract's switch is in System Settings > Privacy & Security > {list}");

    match Connection::open_quiet().and_then(|mut c| c.ask(&Request::Ping).map_err(|_| ())) {
        Ok(ping) => {
            line(true, "the daemon is running (so it has the Accessibility permission)".into());
            let enabled = ping["enabled"] == true;
            line(true, format!("tiling is {}", if enabled { "on" } else { "off (turn it on with: fract enable on)" }));
            if let Some(other) = ping["other-window-manager"].as_str() {
                line(false, format!("{other} is running; Fract will not tile until it quits"));
            }
        }
        Err(()) => line(
            false,
            "the daemon is not running (start it: open -g Fract.app --args daemon, or fract service install)".into(),
        ),
    }
    if let Ok(tree) = Connection::open_quiet().and_then(|mut c| c.ask(&Request::Tree).map_err(|_| ())) {
        let monitors: Vec<fract_core::ipc::MonitorView> =
            serde_json::from_value(tree["monitors"].clone()).unwrap_or_default();
        // Hidden windows wait just past a bottom corner; a monitor touching
        // both bottom corners of another would show them.
        let covered = |x: f64, y: f64, own: u32| {
            monitors
                .iter()
                .any(|m| m.id != own && x >= m.frame.x && x < m.frame.right() && y >= m.frame.y && y < m.frame.bottom())
        };
        let mut clash = false;
        for m in &monitors {
            let v = m.visible;
            if covered(v.right() + 1.0, v.bottom() + 1.0, m.id) && covered(v.x - 1.0, v.bottom() + 1.0, m.id) {
                line(
                    false,
                    format!(
                        "monitor {}: other monitors touch both its bottom corners, so hidden windows may peek out; \
                         move a monitor in System Settings > Displays > Arrange",
                        m.name
                    ),
                );
                clash = true;
            }
        }
        if monitors.len() > 1 && !clash {
            line(true, format!("{} monitors; hidden windows have a free corner on each", monitors.len()));
        }
    }
    line(
        paths::launch_agent().exists(),
        format!(
            "start at login: {}",
            if paths::launch_agent().exists() { "on" } else { "off (fract service install)" }
        ),
    );

    let layout = keyboard_layout();
    line(
        true,
        format!("keyboard layout: {} (what keyboard = \"auto\" binds keys by)", format!("{layout:?}").to_lowercase()),
    );
    match std::fs::read_to_string(paths::config()) {
        Ok(text) => match Config::parse_for(&text, layout) {
            Ok(_) => line(true, format!("config {} loads", paths::config().display())),
            Err(e) => line(false, format!("config {}: {e}", paths::config().display())),
        },
        Err(_) => {
            line(true, format!("no config file; using the built-in one ({} to make one)", paths::config().display()))
        }
    }

    let secure = unsafe { IsSecureEventInputEnabled() } != 0;
    line(
        !secure,
        if secure {
            "secure keyboard entry is on (a password field or a terminal setting): key bindings cannot work until it is off".into()
        } else {
            "secure keyboard entry is off".into()
        },
    );
    let stage_manager = defaults("com.apple.WindowManager", "GloballyEnabled").as_deref() == Some("1");
    line(
        !stage_manager,
        format!("Stage Manager is {}", if stage_manager { "on: turn it off, it fights tiling" } else { "off" }),
    );
    let grouped = defaults("com.apple.dock", "expose-group-apps").as_deref() == Some("1");
    line(
        grouped,
        format!(
            "Mission Control \"Group windows by application\" is {}",
            if grouped { "on" } else { "off: parked windows show as tiny thumbnails in Mission Control; turn it on" }
        ),
    );
    // spans-displays = 1 means "Displays have separate Spaces" is off.
    let separate = defaults("com.apple.spaces", "spans-displays").as_deref() != Some("1");
    line(
        true,
        format!(
            "\"Displays have separate Spaces\" is {}",
            if separate { "on (fine; with several monitors, keep one Space per display)" } else { "off" }
        ),
    );
    println!("{} warning{}", problems, if problems == 1 { "" } else { "s" });
    i32::from(problems > 0)
}

/// An AeroSpace config in Fract's short form, with notes: what was left
/// out, and what the short form does differently. Falls back to the long
/// form if the short one cannot be made.
fn convert(text: &str) -> Result<(String, Vec<String>), String> {
    let (long, mut notes) = import_aerospace(text)?;
    let mut notes: Vec<String> = notes.drain(..).map(|n| format!("left out: {n}")).collect();
    match tidy(&long, keyboard_layout(), &app_name) {
        Ok(t) => {
            notes.extend(t.notes);
            Ok((t.text, notes))
        }
        Err(e) => {
            notes.push(format!("kept in AeroSpace's syntax: {e}"));
            Ok((long, notes))
        }
    }
}

/// `fract import-aerospace [file]`: prints a Fract config made from an
/// AeroSpace config, with notes on what was left out.
pub fn import(args: &[String]) -> i32 {
    let Some((path, text)) = aerospace_config(args.first().map(PathBuf::from)) else {
        eprintln!("fract: no AeroSpace config found; give its path: fract import-aerospace <file>");
        return 1;
    };
    match convert(&text) {
        Ok((out, notes)) => {
            println!("# Converted by fract import-aerospace from {}\n{out}", path.display());
            for note in &notes {
                eprintln!("{note}");
            }
            eprintln!("Save it with: fract import-aerospace > {}", paths::config().display());
            0
        }
        Err(e) => {
            eprintln!("fract: {}: {e}", path.display());
            1
        }
    }
}

/// `fract tidy-config [file] [--write]`: prints the config (by default
/// Fract's own) in the short form; `--write` replaces the file, keeping the
/// old one beside it as `<file>.bak`.
pub fn tidy_config(args: &[String]) -> i32 {
    let write = args.iter().any(|a| a == "--write");
    let path = args.iter().find(|a| !a.starts_with("--")).map(PathBuf::from).unwrap_or_else(paths::config);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("fract: {}: {e}", path.display());
            return 1;
        }
    };
    let t = match tidy(&text, keyboard_layout(), &app_name) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("fract: {}: {e}", path.display());
            return 1;
        }
    };
    for note in &t.notes {
        eprintln!("note: {note}");
    }
    if !write {
        print!("{}", t.text);
        eprintln!(
            "{} lines, from {}; replace the file with: fract tidy-config --write",
            t.text.lines().count(),
            text.lines().count()
        );
        return 0;
    }
    if t.text == text {
        eprintln!("{} is short already", path.display());
        return 0;
    }
    let backup = PathBuf::from(format!("{}.bak", path.display()));
    if let Err(e) = std::fs::copy(&path, &backup).and_then(|_| std::fs::write(&path, &t.text)) {
        eprintln!("fract: {}: {e}", path.display());
        return 1;
    }
    eprintln!(
        "wrote {} ({} lines, from {}); the old file is {} (comments are not carried over)",
        path.display(),
        t.text.lines().count(),
        text.lines().count(),
        backup.display()
    );
    0
}

/// The AeroSpace config: `given`, else the places AeroSpace reads.
fn aerospace_config(given: Option<PathBuf>) -> Option<(PathBuf, String)> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let candidates = match given {
        Some(p) => vec![p],
        None => vec![home.join(".aerospace.toml"), home.join(".config/aerospace/aerospace.toml")],
    };
    candidates.into_iter().find_map(|p| std::fs::read_to_string(&p).ok().map(|t| (p, t)))
}

/// On the first start, with no Fract config yet, writes one converted from
/// the AeroSpace config, so an AeroSpace user's keys and rules work at once.
/// What the importer left out goes into the file as comments. Returns a line
/// for the log, or `None` when there was nothing to do.
pub fn first_run_import(target: &std::path::Path) -> Option<String> {
    if target.exists() {
        return None;
    }
    let (path, text) = aerospace_config(None)?;
    let (out, notes) = match convert(&text) {
        Ok(converted) => converted,
        Err(e) => return Some(format!("AeroSpace config {} not imported: {e}", path.display())),
    };
    let mut file = format!(
        "# Converted from {} on Fract's first start; edit freely.\n\
         # Settings left out keep Fract's built-in values.\n",
        path.display()
    );
    for note in &notes {
        file.push_str(&format!("# {note}\n"));
    }
    file.push_str(&out);
    if let Some(dir) = target.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    Some(match std::fs::write(target, file) {
        Ok(()) => format!("imported the AeroSpace config {} into {}", path.display(), target.display()),
        Err(e) => format!("could not write {}: {e}", target.display()),
    })
}

/// `fract recover`: brings back every window left off screen. Asks the
/// daemon when it runs; otherwise does it from Fract.app, which holds the
/// Accessibility permission.
pub fn recover() -> i32 {
    if let Ok(mut c) = Connection::open_quiet() {
        return match c.ask(&Request::Recover) {
            Ok(data) => {
                println!("windows of {} apps brought back", data["apps"]);
                0
            }
            Err(code) => code,
        };
    }
    if let Some(other) = fract_macos::processes::other_window_manager() {
        eprintln!("fract: {other} is running and keeps its hidden windows off screen on purpose; quit it first");
        return 1;
    }
    let Some(bundle) = bundle_or_complain() else { return 1 };
    match Process::new("/usr/bin/open").args(["-n", "-W", "-g"]).arg(&bundle).args(["--args", "recover-now"]).status() {
        Ok(s) if s.success() => {
            println!("done; see ~/Library/Logs/Fract/fract.log");
            0
        }
        _ => 1,
    }
}

/// Runs inside Fract.app when the daemon is not running: every window whose
/// middle is off every screen goes to the middle of the main screen.
pub fn recover_now() -> i32 {
    fract_macos::log::init(&paths::log());
    let Some(mtm) = MainThreadMarker::new() else { return 1 };
    if !fract_macos::is_trusted() {
        fract_macos::log!("recover: Fract has no Accessibility permission");
        return 1;
    }
    if let Some(other) = fract_macos::processes::other_window_manager() {
        fract_macos::log!("recover: {other} is running; leaving every window where it is");
        return 1;
    }
    let Input::Screens(screens) = display::screens(mtm) else { return 1 };
    let Some(main) = screens.first() else { return 1 };
    let rules = Rules::builtin();
    let mut moved = 0;
    for app in workspace::running_apps() {
        let element = ax::app(app.pid, 1.0);
        let focused = ax::focused_window_id(&element);
        for win in ax::windows(&element).unwrap_or_default() {
            let info = ax::read_window(&win, 0);
            let Some(f) = info.frame else { continue };
            if info.minimized || info.fullscreen || info.role.as_deref() != Some("AXWindow") {
                continue;
            }
            // Helper windows that apps keep off screen on purpose stay where they are.
            let facts = Facts {
                info: &info,
                bundle_id: app.bundle_id.as_deref(),
                policy: app.policy,
                focused: focused.is_some() && ax::window_id(&win) == focused,
            };
            if rules.classify(&facts).0 == Class::Ignore {
                continue;
            }
            let (cx, cy) = (f.x + f.width / 2.0, f.y + f.height / 2.0);
            if screens
                .iter()
                .any(|s| cx >= s.frame.x && cx < s.frame.right() && cy >= s.frame.y && cy < s.frame.bottom())
            {
                continue;
            }
            let area = main.visible;
            let (w, h) = (f.width.min(area.width), f.height.min(area.height));
            let target =
                fract_core::model::Rect::new(area.x + (area.width - w) / 2.0, area.y + (area.height - h) / 2.0, w, h);
            ax::set_frame(&win, target);
            moved += 1;
        }
    }
    let _ = std::fs::remove_file(paths::state());
    fract_macos::log!("recover: brought back {moved} windows");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_escapes_the_program_path() {
        let text = launch_agent_plist("/Users/a&b/<c>/\"d\"/it's/fract");
        assert!(text.contains(
            "<string>/Users/a&amp;b/&lt;c&gt;/&quot;d&quot;/it&apos;s/fract</string><string>daemon</string>"
        ));
        assert!(!text.contains("a&b"));
    }

    #[test]
    fn plain_path_is_unchanged() {
        assert!(
            launch_agent_plist("/Applications/Fract.app/Contents/MacOS/fract")
                .contains("<string>/Applications/Fract.app/Contents/MacOS/fract</string>")
        );
    }
}
