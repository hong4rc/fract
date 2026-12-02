//! The control protocol: one JSON object per line over a Unix socket.
//!
//! Request:  `{"v":1,"cmd":"list-windows"}` (`v` may be left out)
//! Reply:    `{"ok":true,"data":...}` or `{"ok":false,"error":"..."}`
//! `subscribe` replies with the full tree, then sends one event per line, for
//! example `{"event":"window-created","window":{...}}`, until the client hangs up.
//!
//! These types are the single definition of the protocol; the daemon and the
//! command-line client both use them.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::classify::Class;
use crate::model::{AppPolicy, AppState, Rect, WindowId};

pub const PROTOCOL_VERSION: u64 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    Ping,
    ListApps,
    ListWindows,
    Tree,
    DebugWindow {
        #[serde(rename = "window-id")]
        window_id: u64,
    },
    Subscribe,
}

/// Reads one request line. Rejects other protocol versions by name.
pub fn parse_request(line: &str) -> Result<Request, String> {
    let mut value: Value = serde_json::from_str(line).map_err(|e| format!("not JSON: {e}"))?;
    if let Some(obj) = value.as_object_mut()
        && let Some(v) = obj.remove("v")
        && v.as_u64() != Some(PROTOCOL_VERSION)
    {
        return Err(format!("protocol version {v} is not supported; this daemon speaks {PROTOCOL_VERSION}"));
    }
    serde_json::from_value(value).map_err(|e| format!("bad request: {e}"))
}

pub fn request_line(request: &Request) -> String {
    let mut value = serde_json::to_value(request).expect("requests serialize");
    value.as_object_mut().expect("requests are objects").insert("v".into(), PROTOCOL_VERSION.into());
    value.to_string()
}

pub fn ok_line(data: impl Serialize) -> String {
    json!({ "ok": true, "data": data }).to_string()
}

pub fn error_line(message: &str) -> String {
    json!({ "ok": false, "error": message }).to_string()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct AppView {
    pub pid: i32,
    pub name: String,
    pub bundle_id: Option<String>,
    pub policy: AppPolicy,
    pub state: AppState,
    pub hidden: bool,
    pub windows: usize,
    pub without_id: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct WindowView {
    pub id: WindowId,
    pub pid: i32,
    pub app: String,
    pub native_id: u32,
    pub title: String,
    pub class: Class,
    pub rule: String,
    pub frame: Option<Rect>,
    pub minimized: bool,
    pub fullscreen: bool,
    pub focused: bool,
    pub role: Option<String>,
    pub subrole: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct AppWindows {
    #[serde(flatten)]
    pub app: AppView,
    #[serde(rename = "window-list")]
    pub windows: Vec<WindowView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Tree {
    pub focused: Option<WindowId>,
    pub frontmost: Option<i32>,
    pub apps: Vec<AppWindows>,
}

/// Something that changed, as sent to `subscribe` clients.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Event {
    AppLaunched { app: AppView },
    AppChanged { app: AppView },
    AppTerminated { pid: i32 },
    WindowCreated { window: WindowView },
    WindowChanged { window: WindowView },
    WindowDestroyed { id: WindowId, pid: i32 },
    FocusChanged { window: Option<WindowId>, pid: Option<i32> },
}

pub fn event_line(event: &Event) -> String {
    serde_json::to_string(event).expect("events serialize")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_with_version() {
        for r in [Request::Ping, Request::ListWindows, Request::DebugWindow { window_id: 42 }, Request::Subscribe] {
            let line = request_line(&r);
            assert!(line.contains("\"v\":1"), "{line}");
            assert_eq!(parse_request(&line).unwrap(), r);
        }
    }

    #[test]
    fn version_is_optional_but_checked() {
        assert_eq!(parse_request(r#"{"cmd":"tree"}"#).unwrap(), Request::Tree);
        assert!(parse_request(r#"{"v":2,"cmd":"tree"}"#).unwrap_err().contains("version 2"));
    }

    #[test]
    fn bad_requests_explain_themselves() {
        assert!(parse_request("list-windows").unwrap_err().starts_with("not JSON"));
        assert!(parse_request(r#"{"cmd":"explode"}"#).unwrap_err().contains("explode"));
        assert!(parse_request(r#"{"cmd":"debug-window"}"#).unwrap_err().contains("window-id"));
    }

    #[test]
    fn event_lines_are_tagged() {
        let line = event_line(&Event::WindowDestroyed { id: WindowId(3), pid: 9 });
        assert_eq!(line, r#"{"event":"window-destroyed","id":3,"pid":9}"#);
    }
}
