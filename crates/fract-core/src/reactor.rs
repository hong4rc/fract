//! Events in, effects out. The reactor owns the model and is the only code
//! that changes it. It never calls macOS: it returns [`Effect`]s, and the
//! daemon carries them out. That keeps every rule below testable with plain
//! data (see the tests at the end of this file).

use std::collections::{HashMap, HashSet};

use crate::classify::{Class, Facts, Rules};
use crate::ipc::{Event, Request, ok_line};
use crate::model::{App, AppInfo, AppPolicy, AppSnapshot, AppState, Model, Window, WindowInfo};

#[derive(Clone, Debug, PartialEq)]
pub enum ScanError {
    /// The app did not answer within the messaging timeout (busy or frozen).
    Timeout,
    /// The process is gone.
    AppGone,
    Other(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    AppLaunched(AppInfo),
    AppTerminated(i32),
    /// The app became frontmost.
    AppActivated(i32),
    /// One app thread finished a scan of its app.
    Snapshot {
        pid: i32,
        result: Result<AppSnapshot, ScanError>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Start a thread that watches this app.
    StartApp(AppInfo),
    /// Stop the app's thread.
    StopApp(i32),
    /// Send to `subscribe` clients.
    Publish(Event),
    /// Write a line to the daemon log.
    Log(String),
}

pub struct Reactor {
    pub model: Model,
    rules: Rules,
    /// Menu bar agents that are running but not watched yet. Fract starts
    /// watching one the first time it becomes frontmost; most never do.
    dormant: HashMap<i32, AppInfo>,
}

impl Reactor {
    pub fn new(rules: Rules) -> Reactor {
        Reactor { model: Model::default(), rules, dormant: HashMap::new() }
    }

    pub fn handle(&mut self, input: Input) -> Vec<Effect> {
        let focus_before = (self.model.focused_window(), self.model.frontmost);
        let mut fx = Vec::new();
        match input {
            Input::AppLaunched(info) => self.launched(info, &mut fx),
            Input::AppActivated(pid) => {
                self.model.frontmost = Some(pid);
                if let Some(info) = self.dormant.remove(&pid) {
                    self.start(info, &mut fx);
                }
            }
            Input::AppTerminated(pid) => self.terminated(pid, &mut fx),
            Input::Snapshot { pid, result: Ok(snapshot) } => self.snapshot(pid, snapshot, &mut fx),
            Input::Snapshot { pid, result: Err(ScanError::AppGone) } => self.terminated(pid, &mut fx),
            Input::Snapshot { pid, result: Err(ScanError::Timeout) } => {
                if let Some(app) = self.model.apps.get_mut(&pid)
                    && app.state != AppState::Unresponsive
                {
                    app.state = AppState::Unresponsive;
                    fx.push(Effect::Log(format!("{} ({pid}) is not responding; keeping its windows", app.info.name)));
                    let view = self.model.app_view(&self.model.apps[&pid]);
                    fx.push(Effect::Publish(Event::AppChanged { app: view }));
                }
            }
            Input::Snapshot { pid, result: Err(ScanError::Other(e)) } => {
                fx.push(Effect::Log(format!("scan of pid {pid} failed: {e}")));
            }
        }
        let focus_after = (self.model.focused_window(), self.model.frontmost);
        if focus_after != focus_before {
            fx.push(Effect::Publish(Event::FocusChanged { window: focus_after.0, pid: focus_after.1 }));
        }
        fx
    }

    /// Answers the requests that only need the model. Returns `None` for the
    /// ones the daemon handles itself (`debug-window`, `subscribe`).
    pub fn answer(&self, request: &Request) -> Option<String> {
        Some(match request {
            Request::Ping => ok_line(serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "protocol": crate::ipc::PROTOCOL_VERSION,
            })),
            Request::ListApps => ok_line(self.model.app_views()),
            Request::ListWindows => ok_line(self.model.window_views()),
            Request::Tree => ok_line(self.model.tree()),
            Request::DebugWindow { .. } | Request::Subscribe => return None,
        })
    }

    fn launched(&mut self, info: AppInfo, fx: &mut Vec<Effect>) {
        let pid = info.pid;
        if self.model.apps.contains_key(&pid) || self.dormant.contains_key(&pid) {
            return; // seen twice: the startup listing and the launch notification can overlap
        }
        if info.policy == AppPolicy::Regular || self.model.frontmost == Some(pid) {
            self.start(info, fx);
        } else {
            self.dormant.insert(pid, info);
        }
    }

    fn start(&mut self, info: AppInfo, fx: &mut Vec<Effect>) {
        let pid = info.pid;
        fx.push(Effect::Log(format!("watching {} ({pid})", info.name)));
        let app = App { info: info.clone(), state: AppState::Scanning, hidden: false, focused: None, without_id: 0 };
        self.model.apps.insert(pid, app);
        fx.push(Effect::StartApp(info));
        fx.push(Effect::Publish(Event::AppLaunched { app: self.model.app_view(&self.model.apps[&pid]) }));
    }

    fn terminated(&mut self, pid: i32, fx: &mut Vec<Effect>) {
        self.dormant.remove(&pid);
        let Some(app) = self.model.apps.remove(&pid) else { return };
        let gone: Vec<_> = self.model.windows_of(pid).map(|w| (w.id, w.info.native_id)).collect();
        for (id, native) in gone {
            self.model.windows.remove(&id);
            self.model.by_native.remove(&(pid, native));
            fx.push(Effect::Publish(Event::WindowDestroyed { id, pid }));
        }
        if self.model.frontmost == Some(pid) {
            self.model.frontmost = None;
        }
        fx.push(Effect::Log(format!("{} ({pid}) quit", app.info.name)));
        fx.push(Effect::StopApp(pid));
        fx.push(Effect::Publish(Event::AppTerminated { pid }));
    }

    fn snapshot(&mut self, pid: i32, snap: AppSnapshot, fx: &mut Vec<Effect>) {
        let Some(app) = self.model.apps.get_mut(&pid) else { return }; // already quit
        let app_changed =
            app.state != AppState::Ready || app.hidden != snap.hidden || app.without_id != snap.without_id;
        if app.state == AppState::Unresponsive {
            fx.push(Effect::Log(format!("{} ({pid}) is responding again", app.info.name)));
        }
        app.state = AppState::Ready;
        app.hidden = snap.hidden;
        app.focused = snap.focused;
        app.without_id = snap.without_id;
        let (name, bundle_id, policy, hidden) =
            (app.info.name.clone(), app.info.bundle_id.clone(), app.info.policy, app.hidden);
        if app_changed {
            let view = self.model.app_view(&self.model.apps[&pid]);
            fx.push(Effect::Publish(Event::AppChanged { app: view }));
        }

        let mut seen = HashSet::new();
        for info in snap.windows {
            let native = info.native_id;
            if !seen.insert(native) {
                continue; // an app listed the same window twice
            }
            let facts =
                Facts { info: &info, bundle_id: bundle_id.as_deref(), policy, focused: snap.focused == Some(native) };
            let settles = |class: Class, info: &WindowInfo| class != Class::Ignore && !info.minimized && !hidden;
            if let Some(&id) = self.model.by_native.get(&(pid, native)) {
                let window = self.model.windows.get_mut(&id).expect("index and windows agree");
                let mut changed = window.info != info;
                if !window.settled {
                    let (class, rule) = self.rules.classify(&facts);
                    changed |= class != window.class || rule != window.rule;
                    window.class = class;
                    window.rule = rule.to_string();
                    window.settled = settles(class, &info);
                }
                window.info = info;
                if changed {
                    let view = self.model.window_view(&self.model.windows[&id]);
                    fx.push(Effect::Publish(Event::WindowChanged { window: view }));
                }
            } else {
                let (class, rule) = self.rules.classify(&facts);
                let id = self.model.new_window_id();
                fx.push(Effect::Log(format!("window {} of {name}: {class:?} by rule {rule}", id.0)));
                let settled = settles(class, &info);
                let window = Window { id, pid, info, class, rule: rule.to_string(), settled };
                self.model.by_native.insert((pid, native), id);
                self.model.windows.insert(id, window);
                let view = self.model.window_view(&self.model.windows[&id]);
                fx.push(Effect::Publish(Event::WindowCreated { window: view }));
            }
        }

        let gone: Vec<_> = self
            .model
            .windows_of(pid)
            .filter(|w| !seen.contains(&w.info.native_id))
            .map(|w| (w.id, w.info.native_id))
            .collect();
        for (id, native) in gone {
            self.model.windows.remove(&id);
            self.model.by_native.remove(&(pid, native));
            fx.push(Effect::Log(format!("window {} of {name} closed", id.0)));
            fx.push(Effect::Publish(Event::WindowDestroyed { id, pid }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::WindowId;

    fn app(pid: i32, policy: AppPolicy) -> AppInfo {
        AppInfo { pid, name: format!("app{pid}"), bundle_id: Some(format!("com.example.app{pid}")), policy }
    }

    fn win(native_id: u32) -> WindowInfo {
        WindowInfo {
            native_id,
            role: Some("AXWindow".into()),
            subrole: Some("AXStandardWindow".into()),
            title: format!("window {native_id}"),
            close_button: true,
            fullscreen_button: true,
            minimize_button: true,
            zoom_button: true,
            ..Default::default()
        }
    }

    fn snap(windows: Vec<WindowInfo>) -> Input {
        Input::Snapshot { pid: 1, result: Ok(AppSnapshot { windows, ..Default::default() }) }
    }

    fn published(fx: &[Effect]) -> Vec<&Event> {
        fx.iter().filter_map(|e| if let Effect::Publish(ev) = e { Some(ev) } else { None }).collect()
    }

    fn started() -> Reactor {
        let mut r = Reactor::new(Rules::builtin());
        let fx = r.handle(Input::AppLaunched(app(1, AppPolicy::Regular)));
        assert!(fx.contains(&Effect::StartApp(app(1, AppPolicy::Regular))));
        r
    }

    #[test]
    fn snapshots_create_change_and_destroy_windows() {
        let mut r = started();
        let fx = r.handle(snap(vec![win(10), win(11)]));
        assert_eq!(published(&fx).iter().filter(|e| matches!(e, Event::WindowCreated { .. })).count(), 2);
        assert_eq!(r.model.windows.len(), 2);

        // Same snapshot again: nothing to report.
        assert!(published(&r.handle(snap(vec![win(10), win(11)]))).is_empty());

        let mut moved = win(10);
        moved.title = "renamed".into();
        let fx = r.handle(snap(vec![moved]));
        let events = published(&fx);
        assert!(matches!(events[0], Event::WindowChanged { window } if window.title == "renamed"));
        assert!(matches!(events[1], Event::WindowDestroyed { id: WindowId(2), pid: 1 }));
    }

    #[test]
    fn a_reused_native_id_gets_a_new_fract_id() {
        let mut r = started();
        r.handle(snap(vec![win(10)]));
        r.handle(snap(vec![]));
        r.handle(snap(vec![win(10)]));
        assert_eq!(r.model.windows.keys().copied().collect::<Vec<_>>(), vec![WindowId(2)]);
    }

    #[test]
    fn a_timeout_keeps_windows_and_marks_the_app_unresponsive() {
        let mut r = started();
        r.handle(snap(vec![win(10)]));
        let fx = r.handle(Input::Snapshot { pid: 1, result: Err(ScanError::Timeout) });
        assert_eq!(r.model.apps[&1].state, AppState::Unresponsive);
        assert_eq!(r.model.windows.len(), 1);
        assert!(matches!(published(&fx)[0], Event::AppChanged { .. }));
        // A second timeout is not news.
        assert!(published(&r.handle(Input::Snapshot { pid: 1, result: Err(ScanError::Timeout) })).is_empty());
        r.handle(snap(vec![win(10)]));
        assert_eq!(r.model.apps[&1].state, AppState::Ready);
    }

    #[test]
    fn quitting_removes_every_window_even_without_destroy_notifications() {
        let mut r = started();
        r.handle(snap(vec![win(10), win(11)]));
        let fx = r.handle(Input::AppTerminated(1));
        assert!(fx.contains(&Effect::StopApp(1)));
        assert!(r.model.windows.is_empty() && r.model.by_native.is_empty() && r.model.apps.is_empty());
        // A late snapshot from the dying thread is ignored.
        assert!(r.handle(snap(vec![win(10)])).is_empty());
    }

    #[test]
    fn a_vanished_process_counts_as_quit() {
        let mut r = started();
        r.handle(snap(vec![win(10)]));
        let fx = r.handle(Input::Snapshot { pid: 1, result: Err(ScanError::AppGone) });
        assert!(fx.contains(&Effect::StopApp(1)));
        assert!(r.model.windows.is_empty());
    }

    #[test]
    fn menu_bar_agents_are_watched_only_once_activated() {
        let mut r = Reactor::new(Rules::builtin());
        assert!(r.handle(Input::AppLaunched(app(5, AppPolicy::Accessory))).is_empty());
        assert!(r.model.apps.is_empty());
        let fx = r.handle(Input::AppActivated(5));
        assert!(fx.contains(&Effect::StartApp(app(5, AppPolicy::Accessory))));
        // Launching twice does not start twice.
        assert!(
            !r.handle(Input::AppLaunched(app(5, AppPolicy::Accessory)))
                .iter()
                .any(|e| matches!(e, Effect::StartApp(_)))
        );
    }

    #[test]
    fn class_settles_only_once_the_window_is_seen_visible() {
        let mut r = started();
        // macOS reports a minimized window as a dialog.
        let minimized = WindowInfo { minimized: true, subrole: Some("AXDialog".into()), ..win(10) };
        r.handle(snap(vec![minimized.clone()]));
        assert_eq!(r.model.windows[&WindowId(1)].class, Class::Float);
        r.handle(snap(vec![win(10)]));
        assert_eq!(r.model.windows[&WindowId(1)].class, Class::Tile);
        // Minimized again: it stays a tiled window.
        r.handle(snap(vec![minimized]));
        assert_eq!(r.model.windows[&WindowId(1)].class, Class::Tile);
    }

    #[test]
    fn ignored_windows_are_checked_again_on_every_scan() {
        let mut r = started();
        let bare = WindowInfo {
            title: String::new(),
            close_button: false,
            fullscreen_button: false,
            minimize_button: false,
            zoom_button: false,
            ..win(10)
        };
        r.handle(snap(vec![bare]));
        assert_eq!(r.model.windows[&WindowId(1)].class, Class::Ignore);
        let fx = r.handle(snap(vec![win(10)]));
        assert!(matches!(published(&fx)[0], Event::WindowChanged { window } if window.class == Class::Tile));
    }

    #[test]
    fn focus_follows_the_frontmost_app_and_its_focused_window() {
        let mut r = started();
        r.handle(Input::Snapshot {
            pid: 1,
            result: Ok(AppSnapshot { windows: vec![win(10), win(11)], focused: Some(11), ..Default::default() }),
        });
        let fx = r.handle(Input::AppActivated(1));
        assert!(published(&fx).contains(&&Event::FocusChanged { window: Some(WindowId(2)), pid: Some(1) }));
        assert_eq!(r.model.window_views().iter().filter(|w| w.focused).count(), 1);
    }

    #[test]
    fn duplicate_windows_in_one_snapshot_count_once() {
        let mut r = started();
        r.handle(snap(vec![win(10), win(10)]));
        assert_eq!(r.model.windows.len(), 1);
    }

    #[test]
    fn queries_answer_from_the_model() {
        let mut r = started();
        r.handle(snap(vec![win(10)]));
        let line = r.answer(&Request::ListWindows).unwrap();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"][0]["native-id"], 10);
        assert_eq!(v["data"][0]["class"], "tile");
        assert!(r.answer(&Request::Subscribe).is_none());
    }
}
