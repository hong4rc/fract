//! The command-line side: sends one request to the daemon and prints the
//! answer, as a table for people or as JSON with `--json`.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

use fract_core::classify::Class;
use fract_core::ipc::{AppView, MonitorView, Request, WindowView, WorkspaceView, request_line};
use fract_core::model::AppState;
use serde_json::Value;

use crate::paths;

pub fn run(args: &[String]) -> i32 {
    let json = args.iter().any(|a| a == "--json");
    let request = match args[0].as_str() {
        "ping" => Request::Ping,
        "list-apps" => Request::ListApps,
        "list-windows" => Request::ListWindows,
        "tree" => Request::Tree,
        "subscribe" => Request::Subscribe,
        "list-workspaces" | "list-monitors" | "list-modes" => Request::Tree,
        "quit" => Request::Quit,
        "audit" => return audit(),
        "recover" => return crate::tools::recover(),
        "doctor" => return crate::tools::doctor(),
        "service" => return crate::tools::service(&args[1..]),
        "import-aerospace" => return crate::tools::import(&args[1..]),
        "tidy-config" => return crate::tools::tidy_config(&args[1..]),
        "debug-window" => {
            let id = args.iter().skip(1).find(|a| !a.starts_with("--")).and_then(|a| a.parse().ok());
            let Some(window_id) = id else {
                eprintln!("usage: fract debug-window <id> [--redact]   (ids come from fract list-windows)");
                return 2;
            };
            Request::DebugWindow { window_id }
        }
        _ => {
            let words: Vec<&str> = args.iter().map(String::as_str).collect();
            if let Err(e) = fract_core::command::parse_targeted(&words) {
                eprintln!("fract: {e}; see fract help");
                return 2;
            }
            Request::Run { args: args.to_vec() }
        }
    };
    let mut conn = match Connection::open() {
        Ok(c) => c,
        Err(code) => return code,
    };
    if request == Request::Subscribe {
        return conn.stream_lines();
    }
    let data = match conn.ask(&request) {
        Ok(d) => d,
        Err(code) => return code,
    };
    let data = if args.iter().any(|a| a == "--redact") { redact(data, "") } else { data };
    match request {
        Request::ListApps if !json => print_apps(&decode(data)),
        Request::ListWindows => return list_windows(&mut conn, data, args, json),
        Request::Run { .. } | Request::Quit => {}
        Request::Tree if args[0] == "list-workspaces" => print_workspaces(&data, args, json),
        Request::Tree if args[0] == "list-monitors" => print_monitors(&data, json),
        Request::Tree if args[0] == "list-modes" => {
            for m in data["modes"].as_array().into_iter().flatten().filter_map(|m| m.as_str()) {
                println!("{}{m}", if data["mode"] == m { "* " } else { "  " });
            }
        }
        _ => println!("{}", serde_json::to_string_pretty(&data).unwrap_or_default()),
    }
    0
}

pub struct Connection {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Connection {
    /// Connects without printing anything when the daemon is not running.
    pub fn open_quiet() -> Result<Connection, ()> {
        let stream = UnixStream::connect(paths::socket()).map_err(|_| ())?;
        let reader = BufReader::new(stream.try_clone().map_err(|_| ())?);
        Ok(Connection { writer: stream, reader })
    }

    fn open() -> Result<Connection, i32> {
        let path = paths::socket();
        let stream = UnixStream::connect(&path).map_err(|e| {
            eprintln!("fract: the daemon is not running ({}: {e})", path.display());
            match paths::app_bundle() {
                Some(bundle) => eprintln!("start it with: open -g '{}' --args daemon", bundle.display()),
                None => eprintln!("start it with: open -g dist/Fract.app --args daemon"),
            }
            1
        })?;
        let reader = BufReader::new(stream.try_clone().map_err(|_| 1)?);
        Ok(Connection { writer: stream, reader })
    }

    fn send(&mut self, request: &Request) -> Result<(), i32> {
        writeln!(self.writer, "{}", request_line(request)).map_err(|e| {
            eprintln!("fract: sending the request failed: {e}");
            1
        })
    }

    fn read_line(&mut self) -> Option<String> {
        let mut line = String::new();
        (self.reader.read_line(&mut line).ok()? > 0).then_some(line)
    }

    /// Sends a request and returns the `data` of a successful reply.
    pub fn ask(&mut self, request: &Request) -> Result<Value, i32> {
        self.send(request)?;
        let Some(line) = self.read_line() else {
            eprintln!("fract: the daemon closed the connection");
            return Err(1);
        };
        let mut reply: Value = serde_json::from_str(&line).map_err(|e| {
            eprintln!("fract: unreadable reply: {e}");
            1
        })?;
        if reply["ok"] != true {
            eprintln!("fract: {}", reply["error"].as_str().unwrap_or("request failed"));
            return Err(1);
        }
        Ok(reply["data"].take())
    }

    fn stream_lines(&mut self) -> i32 {
        if self.send(&Request::Subscribe).is_err() {
            return 1;
        }
        let stdout = std::io::stdout();
        while let Some(line) = self.read_line() {
            let mut out = stdout.lock();
            if out.write_all(line.as_bytes()).and_then(|_| out.flush()).is_err() {
                return 0; // the reader went away, for example `| head`
            }
        }
        0
    }
}

/// Keys whose text values describe structure, not content, and so survive
/// `--redact`. Everything else (titles, documents, addresses, values typed by
/// the user) is replaced.
const STRUCTURAL_KEYS: &[&str] = &[
    "AXRole",
    "AXSubrole",
    "AXRoleDescription",
    "AXIdentifier",
    "role",
    "subrole",
    "class",
    "rule",
    "bundle-id",
    "policy",
    "state",
    "app",
    "name",
];

/// Replaces every non-structural text with "<redacted>", so a dump can be
/// committed as a test fixture. Empty strings and "Window" stay as they are,
/// because classification rules look at exactly those titles.
fn redact(value: Value, key: &str) -> Value {
    match value {
        Value::String(s) if s.is_empty() || s == "Window" || STRUCTURAL_KEYS.contains(&key) => Value::String(s),
        Value::String(_) => Value::String("<redacted>".into()),
        Value::Array(items) => Value::Array(items.into_iter().map(|v| redact(v, key)).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    let v = redact(v, &k);
                    (k, v)
                })
                .collect(),
        ),
        other => other,
    }
}

/// Reads a list from a reply; a daemon of a different version may send a
/// shape this client does not know, which is reported, not hidden.
fn decode<T: serde::de::DeserializeOwned>(data: Value) -> Vec<T> {
    if data.is_null() {
        // A field an older daemon does not send: nothing to show.
        return Vec::new();
    }
    serde_json::from_value(data).unwrap_or_else(|e| {
        eprintln!("fract: the reply has an unexpected shape ({e}); try --json");
        Vec::new()
    })
}

fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_string()
    } else {
        text.chars().take(width - 1).collect::<String>() + "…"
    }
}

/// The value after `--name` in the arguments.
fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

/// Fills AeroSpace-style `%{name}` placeholders; `%{tab}` and `%{newline}`
/// give those characters.
fn format_line(format: &str, field: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = format;
    while let Some(start) = rest.find("%{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match name {
            "tab" => out.push('\t'),
            "newline" => out.push('\n'),
            _ => out.push_str(&field(name).unwrap_or_default()),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// `list-windows [--workspace <name>|focused] [--format <text>] [--json]`.
fn list_windows(conn: &mut Connection, data: Value, args: &[String], json: bool) -> i32 {
    let mut windows: Vec<WindowView> = decode(data);
    for flag in ["--workspace", "--format"] {
        if args.iter().any(|a| a == flag) && option(args, flag).is_none() {
            eprintln!("fract: {flag} needs a value");
            return 2;
        }
    }
    if let Some(ws) = option(args, "--workspace") {
        let wanted = if ws == "focused" {
            match conn.ask(&Request::Tree) {
                Ok(tree) => tree["focused-workspace"].as_str().map(String::from),
                Err(code) => return code,
            }
        } else {
            Some(ws.to_string())
        };
        windows.retain(|w| w.workspace.is_some() && w.workspace == wanted);
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&windows).unwrap_or_default());
    } else if let Some(format) = option(args, "--format") {
        for w in &windows {
            println!(
                "{}",
                format_line(format, |name| match name {
                    "window-id" => Some(w.id.0.to_string()),
                    "window-title" => Some(w.title.clone()),
                    "app-name" => Some(w.app.clone()),
                    "app-pid" => Some(w.pid.to_string()),
                    "workspace" => w.workspace.clone(),
                    "class" => Some(format!("{:?}", w.class).to_lowercase()),
                    _ => None,
                })
            );
        }
    } else {
        print_windows(&windows);
    }
    0
}

/// `list-workspaces [--focused] [--visible] [--empty yes|no] [--format <text>]
/// [--json]`: the focused one marked with *, shown ones with +.
fn print_workspaces(tree: &Value, args: &[String], json: bool) {
    let all: Vec<WorkspaceView> = decode(tree["workspaces"].clone());
    let focused_only = args.iter().any(|a| a == "--focused");
    let visible_only = args.iter().any(|a| a == "--visible");
    let empty = option(args, "--empty");
    let shown: Vec<&WorkspaceView> = all
        .iter()
        .filter(|w| !focused_only || w.focused)
        .filter(|w| !visible_only || w.visible)
        .filter(|w| {
            let n = w.floating.len() + count_windows(&w.layout);
            match empty {
                Some("yes") => n == 0,
                Some("no") => n > 0,
                _ => true,
            }
        })
        .collect();
    if let Some(format) = option(args, "--format") {
        for w in &shown {
            println!(
                "{}",
                format_line(format, |name| match name {
                    "workspace" => Some(w.name.clone()),
                    "workspace-is-focused" => Some(w.focused.to_string()),
                    "workspace-is-visible" => Some(w.visible.to_string()),
                    "window-count" => Some((w.floating.len() + count_windows(&w.layout)).to_string()),
                    _ => None,
                })
            );
        }
        return;
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&shown).unwrap_or_default());
        return;
    }
    if tree["enabled"] != true {
        eprintln!("fract: tiling is off, so there are no workspaces (fract enable on)");
    }
    for w in shown {
        let count = w.floating.len() + count_windows(&w.layout);
        let mark = if w.focused {
            "*"
        } else if w.visible {
            "+"
        } else {
            " "
        };
        println!("{mark} {:<12} {count} {}", w.name, if count == 1 { "window" } else { "windows" });
    }
}

fn count_windows(node: &fract_core::layout::NodeView) -> usize {
    match node {
        fract_core::layout::NodeView::Window { .. } => 1,
        fract_core::layout::NodeView::Container { children, .. } => children.iter().map(count_windows).sum(),
    }
}

fn print_monitors(tree: &Value, json: bool) {
    let monitors: Vec<MonitorView> = decode(tree["monitors"].clone());
    if json {
        println!("{}", serde_json::to_string_pretty(&monitors).unwrap_or_default());
        return;
    }
    for (i, m) in monitors.iter().enumerate() {
        let f = m.frame;
        println!(
            "{} {:<24} {}x{} at {},{}  workspace {}{}",
            i + 1,
            cut(&m.name, 24),
            f.width,
            f.height,
            f.x,
            f.y,
            m.workspace,
            if m.main { "  (main)" } else { "" }
        );
    }
}

fn print_apps(apps: &[AppView]) {
    println!("{:>6}  {:<22} {:<9} {:<12} {:>7} {:>5}  BUNDLE", "PID", "NAME", "POLICY", "STATE", "WINDOWS", "NO-ID");
    for a in apps {
        let state = match (a.state, a.hidden) {
            (AppState::Ready, true) => "hidden",
            (AppState::Ready, false) => "ready",
            (AppState::Scanning, _) => "scanning",
            (AppState::Unresponsive, _) => "NOT RESPONDING",
        };
        println!(
            "{:>6}  {:<22} {:<9} {:<12} {:>7} {:>5}  {}",
            a.pid,
            cut(&a.name, 22),
            format!("{:?}", a.policy).to_lowercase(),
            state,
            a.windows,
            a.without_id,
            a.bundle_id.as_deref().unwrap_or("-")
        );
    }
}

fn print_windows(windows: &[WindowView]) {
    println!("{:>5}  {:<18} {:>7}  {:<6} {:<38} {:<5}  TITLE", "ID", "APP", "NATIVE", "CLASS", "RULE", "STATE");
    for w in windows {
        let state = [(w.focused, "F"), (w.minimized, "m"), (w.fullscreen, "fs")]
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, s)| *s)
            .collect::<Vec<_>>()
            .join(",");
        println!(
            "{:>5}  {:<18} {:>7}  {:<6} {:<38} {:<5}  {}",
            w.id.0,
            cut(&w.app, 18),
            w.native_id,
            format!("{:?}", w.class).to_lowercase(),
            cut(&w.rule, 38),
            state,
            cut(&w.title, 50)
        );
    }
    let count = |c: Class| windows.iter().filter(|w| w.class == c).count();
    println!(
        "{} windows: {} tiled, {} floating, {} ignored. State: F focused, m minimized, fs fullscreen.",
        windows.len(),
        count(Class::Tile),
        count(Class::Float),
        count(Class::Ignore)
    );
}

/// Compares Fract's windows with the window server's list.
/// - A ghost is a window Fract tracks that no longer exists.
/// - A missed window is a normal-layer, visible, non-tiny window of a watched
///   app that Fract does not track.
///
/// Exit code 0 when both lists agree, 1 otherwise.
fn audit() -> i32 {
    let mut conn = match Connection::open() {
        Ok(c) => c,
        Err(code) => return code,
    };
    let (apps, windows): (Vec<AppView>, Vec<WindowView>) =
        match (conn.ask(&Request::ListApps), conn.ask(&Request::ListWindows)) {
            (Ok(a), Ok(w)) => (decode(a), decode(w)),
            _ => return 1,
        };
    let server = fract_macos::window_list::list();
    let existing: HashSet<u32> = server.iter().map(|w| w.native_id).collect();
    let tracked: HashSet<u32> = windows.iter().map(|w| w.native_id).collect();
    let ready: HashMap<i32, &AppView> =
        apps.iter().filter(|a| a.state == AppState::Ready).map(|a| (a.pid, a)).collect();

    let ghosts: Vec<&WindowView> = windows.iter().filter(|w| !existing.contains(&w.native_id)).collect();
    let missed: Vec<_> = server
        .iter()
        .filter(|s| s.layer == 0 && s.on_screen && s.alpha > 0.0 && s.bounds.width >= 60.0 && s.bounds.height >= 60.0)
        .filter(|s| ready.contains_key(&s.pid) && !tracked.contains(&s.native_id))
        .collect();

    println!(
        "Fract tracks {} windows in {} apps; the window server lists {} windows.",
        windows.len(),
        apps.len(),
        server.len()
    );
    println!("Ghost windows (tracked by Fract, gone from the window server): {}", ghosts.len());
    for w in &ghosts {
        println!("  {} {} native {} {:?}", w.id.0, w.app, w.native_id, cut(&w.title, 50));
    }
    println!("Missed windows (visible normal windows of watched apps, not tracked): {}", missed.len());
    for s in &missed {
        let b = s.bounds;
        println!(
            "  {} (pid {}) native {} at {:.0},{:.0} size {:.0}x{:.0}",
            ready[&s.pid].name, s.pid, s.native_id, b.x, b.y, b.width, b.height
        );
    }
    i32::from(!ghosts.is_empty() || !missed.is_empty())
}

#[cfg(test)]
mod format_tests {
    use super::format_line;

    #[test]
    fn placeholders_are_filled_like_aerospace() {
        let line = format_line("%{window-id}%{tab}%{window-title} %{nope}|%{unclosed", |n| match n {
            "window-id" => Some("7".into()),
            "window-title" => Some("Inbox".into()),
            _ => None,
        });
        assert_eq!(line, "7\tInbox |%{unclosed");
    }
}

#[cfg(test)]
mod tests {
    use super::redact;
    use serde_json::json;

    #[test]
    fn redact_hides_content_but_keeps_structure() {
        let dump = json!({
            "app": { "name": "Notes", "bundle-id": "com.apple.Notes", "policy": "regular" },
            "read": { "title": "Bank PIN 1234", "subrole": "AXStandardWindow", "close-button": true },
            "untitled": { "title": "" },
            "placeholder": { "title": "Window" },
            "attributes": {
                "AXDocument": "file:///Users/someone/secret.txt",
                "AXRole": "AXWindow",
                "AXChildren": { "count": 1, "items": [{ "role": "AXTextArea", "title": "draft text" }] },
                "AXSize": { "width": 800.0, "height": 600.0 }
            }
        });
        let out = redact(dump, "");
        let text = out.to_string();
        for secret in ["Bank PIN", "secret.txt", "draft text"] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        assert_eq!(out["read"]["subrole"], "AXStandardWindow");
        assert_eq!(out["attributes"]["AXRole"], "AXWindow");
        assert_eq!(out["attributes"]["AXChildren"]["items"][0]["role"], "AXTextArea");
        assert_eq!(out["app"]["bundle-id"], "com.apple.Notes");
        assert_eq!(out["untitled"]["title"], "");
        assert_eq!(out["placeholder"]["title"], "Window");
        assert_eq!(out["attributes"]["AXSize"]["width"], 800.0);
    }
}
