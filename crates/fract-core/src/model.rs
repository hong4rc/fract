//! What Fract knows about running apps and their windows.
//!
//! The model is only ever changed by the reactor, on one thread. App threads
//! never touch it: they send whole snapshots of their app, and the reactor
//! compares each snapshot with what it already has.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::classify::Class;
use crate::ipc::{AppView, AppWindows, Tree, WindowView};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect { x, y, width, height }
    }

    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }

    /// Shrinks the rectangle by `by` on every side (never below zero size).
    pub fn inset(&self, by: f64) -> Rect {
        Rect {
            x: self.x + by,
            y: self.y + by,
            width: (self.width - 2.0 * by).max(0.0),
            height: (self.height - 2.0 * by).max(0.0),
        }
    }

    /// Equal within one point, which is how precisely apps report frames.
    pub fn approx_eq(&self, other: &Rect) -> bool {
        (self.x - other.x).abs() <= 1.0
            && (self.y - other.y).abs() <= 1.0
            && (self.width - other.width).abs() <= 1.0
            && (self.height - other.height).abs() <= 1.0
    }
}

/// Fract's own window id. It is never reused while the daemon runs, so an old
/// id held by a script can never point at a different window. macOS window
/// numbers, by contrast, do get reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WindowId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppPolicy {
    /// A normal app with a Dock icon.
    Regular,
    /// A menu bar or background agent that can still show windows.
    Accessory,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct AppInfo {
    pub pid: i32,
    pub name: String,
    pub bundle_id: Option<String>,
    pub policy: AppPolicy,
}

/// Everything one scan reads about one window. Plain data, read on the app's
/// own thread.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct WindowInfo {
    /// The macOS window number (`CGWindowID`). Never 0: windows without one
    /// are only counted, see [`AppSnapshot::without_id`].
    pub native_id: u32,
    pub role: Option<String>,
    pub subrole: Option<String>,
    pub title: String,
    pub frame: Option<Rect>,
    pub minimized: bool,
    pub fullscreen: bool,
    /// The app's main window (usually the one in front).
    pub main: bool,
    pub close_button: bool,
    /// Present and enabled.
    pub fullscreen_button: bool,
    pub minimize_button: bool,
    pub zoom_button: bool,
}

/// One complete scan of one app.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct AppSnapshot {
    pub windows: Vec<WindowInfo>,
    /// The native id of the app's focused window, if any.
    pub focused: Option<u32>,
    /// The app is hidden (Command-H).
    pub hidden: bool,
    /// Windows the app listed that have no macOS window number. Fract cannot
    /// manage those; the count is kept for `debug` output.
    pub without_id: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppState {
    /// Tracked, first scan not back yet.
    Scanning,
    Ready,
    /// The last scan timed out. Its windows are kept as they were.
    Unresponsive,
}

#[derive(Clone, Debug)]
pub struct App {
    pub info: AppInfo,
    pub state: AppState,
    pub hidden: bool,
    pub focused: Option<u32>,
    pub without_id: usize,
}

#[derive(Clone, Debug)]
pub struct Window {
    pub id: WindowId,
    pub pid: i32,
    pub info: WindowInfo,
    pub class: Class,
    /// Name of the classification rule that decided `class`.
    pub rule: String,
    /// The class is final: it was decided (tile or float) while the window
    /// was visible. Until then it is decided again on every scan.
    pub settled: bool,
    /// Set by `layout floating` or `layout tiling`; wins over `class`.
    pub forced: Option<Class>,
    /// When Fract first saw the window.
    pub first_seen: std::time::Instant,
}

impl Window {
    pub fn effective_class(&self) -> Class {
        self.forced.unwrap_or(self.class)
    }
}

#[derive(Default)]
pub struct Model {
    pub apps: BTreeMap<i32, App>,
    pub windows: BTreeMap<WindowId, Window>,
    /// (pid, native id) to Fract id.
    pub by_native: HashMap<(i32, u32), WindowId>,
    /// The frontmost app, as macOS reports it.
    pub frontmost: Option<i32>,
    /// Leave window titles out of everything sent to clients
    /// (`command-line-titles = false`).
    pub hide_titles: bool,
    next_id: u64,
}

impl Model {
    pub fn new_window_id(&mut self) -> WindowId {
        self.next_id += 1;
        WindowId(self.next_id)
    }

    /// The window that has keyboard focus: the frontmost app's focused window.
    pub fn focused_window(&self) -> Option<WindowId> {
        let app = self.apps.get(&self.frontmost?)?;
        self.by_native.get(&(app.info.pid, app.focused?)).copied()
    }

    pub fn windows_of(&self, pid: i32) -> impl Iterator<Item = &Window> {
        self.windows.values().filter(move |w| w.pid == pid)
    }

    pub fn app_view(&self, app: &App) -> AppView {
        AppView {
            pid: app.info.pid,
            name: app.info.name.clone(),
            bundle_id: app.info.bundle_id.clone(),
            policy: app.info.policy,
            state: app.state,
            hidden: app.hidden,
            windows: self.windows_of(app.info.pid).count(),
            without_id: app.without_id,
        }
    }

    pub fn window_view(&self, w: &Window) -> WindowView {
        WindowView {
            id: w.id,
            pid: w.pid,
            app: self.apps.get(&w.pid).map(|a| a.info.name.clone()).unwrap_or_default(),
            native_id: w.info.native_id,
            title: if self.hide_titles { String::new() } else { w.info.title.clone() },
            class: w.effective_class(),
            rule: if w.forced.is_some() { "layout-command".into() } else { w.rule.clone() },
            frame: w.info.frame,
            minimized: w.info.minimized,
            fullscreen: w.info.fullscreen,
            focused: self.focused_window() == Some(w.id),
            role: w.info.role.clone(),
            subrole: w.info.subrole.clone(),
            workspace: None,
        }
    }

    pub fn app_views(&self) -> Vec<AppView> {
        self.apps.values().map(|a| self.app_view(a)).collect()
    }

    pub fn window_views(&self) -> Vec<WindowView> {
        self.windows.values().map(|w| self.window_view(w)).collect()
    }

    /// Apps with their windows. Becomes monitors, workspaces and containers
    /// once Fract lays windows out.
    pub fn tree(&self) -> Tree {
        Tree {
            enabled: false,
            mode: "main".into(),
            modes: Vec::new(),
            focused_workspace: None,
            monitors: Vec::new(),
            workspaces: Vec::new(),
            other_window_manager: None,
            focused: self.focused_window(),
            frontmost: self.frontmost,
            apps: self
                .apps
                .values()
                .map(|a| AppWindows {
                    app: self.app_view(a),
                    windows: self.windows_of(a.info.pid).map(|w| self.window_view(w)).collect(),
                })
                .collect(),
        }
    }
}
