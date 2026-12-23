//! Events in, effects out. The reactor owns the model and is the only code
//! that changes it. It never calls macOS: it returns [`Effect`]s, and the
//! daemon carries them out. That keeps every rule below testable with plain
//! data (see the tests at the end of this file).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use crate::classify::{Class, Facts, Rules};
use crate::command::Command;
use crate::config::Config;
use crate::ipc::{Event, Request, Tree, ok_line};
use crate::keys::Bindings;
use crate::model::{App, AppInfo, AppPolicy, AppSnapshot, AppState, Model, Rect, Window, WindowInfo};
use crate::tiling::{Journal, Screen, Tiling};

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
    /// The screens changed (or became known); the main one (with the menu
    /// bar) first.
    Screens(Vec<Screen>),
    /// Another window manager is running (its name), or none is. Two managers
    /// moving the same windows fight, so Fract does not tile while one runs.
    OtherManager(Option<String>),
    /// The left mouse button went down.
    MouseDown,
    /// The left mouse button was released: a drag of a tiled window may
    /// have ended, so frames are checked again.
    MouseUp,
    /// macOS announced that the screen was locked (true) or unlocked.
    ScreenLocked(bool),
    /// A wake-up asked for with `Effect::WakeAfter` is due.
    Tick,
    /// Whether Fract still has the Accessibility permission (checked while
    /// tiling is on). Without it nothing can be moved and the key listener
    /// could hold up typing, so tiling stops.
    Trusted(bool),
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
    /// Move and resize windows of one app: (native id, frame).
    SetFrames { pid: i32, frames: Vec<(u32, Rect)> },
    /// Give a window keyboard focus and bring its app to the front.
    Focus { pid: i32, native_id: u32 },
    /// Bring a window above the others without focusing it or its app.
    Raise { pid: i32, native_id: u32 },
    /// Press a window's close button.
    Close { pid: i32, native_id: u32 },
    /// The key bindings to listen for; `None` stops listening.
    Hotkeys(Option<Arc<Bindings>>),
    /// Rescan every watched app now.
    RescanAll,
    /// Write the state file (`None`: delete it, nothing is parked).
    SaveState(Option<Journal>),
    /// Put the mouse pointer here, unless it is already inside `unless_inside`.
    MoveMouse { x: f64, y: f64, unless_inside: Rect },
    /// Start a program and do not wait for it.
    Spawn { args: Vec<String>, env: Vec<(String, String)> },
    /// Set a true-or-false Accessibility attribute of a window (macOS
    /// fullscreen, minimized).
    SetWindowFlag { pid: i32, native_id: u32, attribute: String, value: bool },
    /// What the menu bar shows (`None`: no menu bar item).
    MenuBar(Option<crate::tiling::MenuState>),
    /// Let every key through (an app listed in exclude-bindings-for-apps is
    /// in front), or listen again.
    BindingsPaused(bool),
    /// Send `Input::Tick` after this long.
    WakeAfter(std::time::Duration),
    /// Write the hints file (workspaces by app and title hash).
    SaveHints(crate::tiling::HintStore),
    /// Run this command through the daemon (from a binding run by
    /// trigger-binding or a callback: reload-config, enable).
    RunCommand(Command),
}

pub struct Reactor {
    pub model: Model,
    pub tiling: Tiling,
    rules: Rules,
    /// Menu bar agents that are running but not watched yet. Fract starts
    /// watching one the first time it becomes frontmost; most never do.
    dormant: HashMap<i32, AppInfo>,
    /// The login window is in front: the screen is locked, or the user is
    /// logging out or switching users.
    login_window_in_front: bool,
    /// macOS said the screen is locked.
    lock_announced: bool,
    other_manager: Option<String>,
    bindings_paused: bool,
    /// The menu bar state last sent (`None` until the first).
    last_menu: Option<Option<crate::tiling::MenuState>>,
    /// Things the owner should know that would otherwise reach only the log
    /// (a broken config, no key bindings, an automatic stop), by kind.
    problems: std::collections::BTreeMap<&'static str, String>,
    /// Windows that closed lately, in case the screen was locking.
    vanished: Vec<Vanished>,
    /// When the screen came back (unlocked, a fullscreen window left);
    /// `None` while it is away.
    back_at: Option<Instant>,
    /// Every app is still to be asked again once the screen has settled.
    settle_scan_due: bool,
    /// The apps that have not answered that scan yet.
    settle_answers_due: HashSet<i32>,
    /// The apps whose last list had a window in native fullscreen.
    lists_fullscreen: HashSet<i32>,
    /// The apps whose focused window was not in their last list: it is on a
    /// Space that is not on screen.
    focus_off_screen: HashSet<i32>,
}

/// A managed window that disappeared from its app's list. Apps list only the
/// windows of the Space on screen, so windows "close" when the screen locks or
/// a window goes fullscreen (its own Space), and a window can look closed just
/// before Fract knows: macOS starts answering with empty lists a little before
/// it announces the lock (measured on 27.2: 0.05 to 0.6 s). Such a window
/// comes back afterwards as a new one, and would land on the focused workspace
/// instead of its own.
#[derive(Debug)]
struct Vanished {
    pid: i32,
    native_id: u32,
    title: String,
    workspace: String,
    /// It was in native fullscreen: its Space may only be off screen
    /// (Command-Tab to another app), so it is remembered until its app quits.
    fullscreen: bool,
    /// The screen went away soon after: the window probably did not close.
    went_with_screen: bool,
    /// Forgotten after this; `None` while the screen stays away.
    until: Option<Instant>,
}

impl Vanished {
    fn remembered(&self, now: Instant) -> bool {
        self.fullscreen || self.until.is_none_or(|until| now < until)
    }
}

/// How long a closed window is remembered in case the screen is going away.
const VANISH_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// How long after the screen is back a window lost with it may still come
/// back. Apps can take a few seconds to answer the rescan.
const RETURN_AFTER_UNLOCK: std::time::Duration = std::time::Duration::from_secs(15);

/// How long after the screen is back a window missing from its app's list is
/// still kept. macOS animates the change of Space, and lists nothing until it
/// is done (measured on 27.2: lists empty from 6 ms after a fullscreen video
/// ended, the browser's own windows back after 0.4 to 0.6 s). Then every app
/// is asked again, and that answer is believed.
const SCREEN_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a start waits for the apps to answer that last question; an app
/// that hangs must not hold it back.
const SETTLE_ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// How many windows that disappeared are remembered; the oldest go first.
const MAX_VANISHED: usize = 200;

/// The rule that floats a standard window without a fullscreen button.
const FIXED_SIZE_RULE: &str = "fixed-size-window";

/// How long a new window that looks fixed-size is judged again on every scan.
const NEW_WINDOW_SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

/// While the screen is locked, macOS answers every app's window list with
/// nothing (measured on 27.2: all windows "closed" 16 ms after the login
/// window came to the front). Believing that would empty the layout on every
/// lock, so windows that vanish while locked are kept until a rescan after
/// unlocking.
fn is_login_window(info: &AppInfo) -> bool {
    info.name == "loginwindow" || info.bundle_id.as_deref() == Some("com.apple.loginwindow")
}

impl Reactor {
    pub fn new(rules: Rules) -> Reactor {
        Reactor {
            model: Model::default(),
            tiling: Tiling::new(Config::builtin()),
            rules,
            dormant: HashMap::new(),
            login_window_in_front: false,
            lock_announced: false,
            other_manager: None,
            bindings_paused: false,
            last_menu: None,
            problems: Default::default(),
            vanished: Vec::new(),
            back_at: None,
            settle_scan_due: false,
            settle_answers_due: HashSet::new(),
            lists_fullscreen: HashSet::new(),
            focus_off_screen: HashSet::new(),
        }
    }

    /// The session is locked or not in use: window lists cannot be trusted.
    pub fn locked(&self) -> bool {
        self.login_window_in_front || self.lock_announced
    }

    /// A window in native fullscreen, on a Space of its own, covers the
    /// managed one: the focused window, or, while the app in front has no
    /// tiled window on screen (a launcher or a password prompt over a video),
    /// any window that is listed as fullscreen. With several displays that
    /// one may cover another display, so only the focused window counts there.
    fn fullscreen_in_front(&self) -> bool {
        match self.model.focused_window().and_then(|id| self.model.windows.get(&id)) {
            Some(w) if w.info.fullscreen => true,
            Some(w) if w.class == Class::Tile && !self.focus_off_screen.contains(&w.pid) => false,
            _ => self.tiling.monitors.len() == 1 && !self.lists_fullscreen.is_empty(),
        }
    }

    /// The Space Fract manages is not on screen (locked, or a fullscreen
    /// window in front). Apps list only the windows of the Space on screen,
    /// so a window missing from a list may still be there.
    fn away(&self) -> bool {
        self.locked() || self.fullscreen_in_front()
    }

    /// Whether the screen came back less than `span` ago.
    fn back_within(&self, span: std::time::Duration, now: Instant) -> bool {
        self.back_at.is_some_and(|at| now.saturating_duration_since(at) < span)
    }

    /// Whether the apps' window lists can be believed: the screen is not
    /// away, has settled since it came back, and every app has been asked
    /// again. A start before that would find no window to put back on its
    /// workspace.
    pub fn lists_are_true(&self, now: Instant) -> bool {
        let settled = !self.settle_scan_due && !self.back_within(SCREEN_SETTLE, now);
        let answered = self.settle_answers_due.is_empty() || !self.back_within(SCREEN_SETTLE + SETTLE_ANSWER_WAIT, now);
        !self.away() && settled && answered
    }

    pub fn handle(&mut self, input: Input) -> Vec<Effect> {
        self.handle_at(input, Instant::now())
    }

    /// `handle` at a given time (tests use made-up times).
    pub fn handle_at(&mut self, input: Input, now: Instant) -> Vec<Effect> {
        let focus_before = (self.model.focused_window(), self.model.frontmost);
        let mut fx = Vec::new();
        let mut repair = false;
        let was_locked = self.locked();
        let was_away = self.away();
        if let Input::Snapshot { pid, .. } | Input::AppTerminated(pid) = &input {
            self.settle_answers_due.remove(pid);
        }
        match input {
            Input::ScreenLocked(locked) => self.lock_announced = locked,
            Input::Screens(screens) if screens.is_empty() && !self.tiling.monitors.is_empty() => {
                // Displays asleep: nothing to place windows on, and each
                // display should keep its workspace for when it wakes.
                fx.push(Effect::Log("no display reported; keeping the monitors as they were".into()));
            }
            Input::Screens(screens) => {
                let known: Vec<&Screen> = self.tiling.monitors.iter().map(|m| &m.screen).collect();
                if known != screens.iter().collect::<Vec<_>>() {
                    self.tiling.set_screens(screens);
                    repair = true;
                }
            }
            Input::OtherManager(name) => self.other_manager = name,
            Input::Tick => {}
            Input::Trusted(true) => {
                self.problems.remove("access");
            }
            Input::Trusted(false) => {
                self.problems.insert(
                    "access",
                    "The Accessibility permission for Fract was switched off; switch it on, then pick Manage windows"
                        .into(),
                );
                if self.tiling.enabled {
                    // Parked windows cannot be moved back without the
                    // permission; the state file keeps them for later.
                    self.set_enabled(false, "the Accessibility permission was switched off", &mut fx);
                }
            }
            Input::MouseDown => {
                if self.tiling.enabled {
                    self.tiling.now = now;
                    self.tiling.mouse_down(&self.model);
                }
            }
            Input::MouseUp => {
                self.tiling.now = now;
                // After a press on a window, the repair waits for the drag to
                // be judged (process_drag); otherwise it happens now.
                if !(self.tiling.enabled && self.tiling.mouse_released()) {
                    repair = true;
                }
            }
            Input::AppLaunched(info) => {
                // Also sent each time an app comes to the front.
                let known = self.model.apps.contains_key(&info.pid) || self.dormant.contains_key(&info.pid);
                self.tiling.app_launched(info.pid, !known, now);
                self.launched(info, &mut fx)
            }
            Input::AppActivated(pid) => {
                self.model.frontmost = Some(pid);
                let info = self.dormant.get(&pid).or_else(|| self.model.apps.get(&pid).map(|a| &a.info));
                self.login_window_in_front = info.is_some_and(is_login_window);
                if !self.login_window_in_front {
                    // An ordinary app in front means the session is in use,
                    // even if the unlock announcement went missing.
                    self.lock_announced = false;
                }
                if let Some(info) = self.dormant.remove(&pid) {
                    self.start(info, &mut fx);
                }
            }
            Input::AppTerminated(pid) => self.terminated(pid, &mut fx),
            Input::Snapshot { pid, result: Ok(snapshot) } => self.snapshot(pid, snapshot, now, &mut fx),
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
                // A first scan that fails must not hold up the start, which
                // waits until no app is still being scanned.
                if let Some(app) = self.model.apps.get_mut(&pid)
                    && app.state == AppState::Scanning
                {
                    app.state = AppState::Unresponsive;
                }
            }
        }
        let focus_after = (self.model.focused_window(), self.model.frontmost);
        if focus_after != focus_before {
            fx.push(Effect::Publish(Event::FocusChanged { window: focus_after.0, pid: focus_after.1 }));
        }
        match (was_locked, self.locked()) {
            (false, true) => fx.push(Effect::Log("screen locked; keeping every window until it is unlocked".into())),
            (true, false) => {
                fx.push(Effect::Log("screen unlocked; rescanning every app".into()));
                fx.push(Effect::RescanAll);
                repair = true; // the screens may have changed while locked
            }
            _ => {}
        }
        match (was_away, self.away()) {
            (false, true) => {
                if !self.locked() {
                    fx.push(Effect::Log(
                        "a fullscreen window is in front; keeping the windows apps stop listing".into(),
                    ));
                }
                self.back_at = None;
                self.settle_scan_due = false;
                self.settle_answers_due.clear();
                // Windows that "closed" just before went with the screen.
                self.vanished.retain(|v| v.remembered(now));
                for v in self.vanished.iter_mut().filter(|v| v.until.is_some_and(|until| now < until)) {
                    v.went_with_screen = true;
                    v.until = None;
                }
            }
            (true, false) => {
                if !fx.contains(&Effect::RescanAll) {
                    fx.push(Effect::Log("no fullscreen window in front; rescanning every app".into()));
                    fx.push(Effect::RescanAll);
                }
                self.back_at = Some(now);
                self.settle_scan_due = true;
                fx.push(Effect::WakeAfter(SCREEN_SETTLE + std::time::Duration::from_millis(10)));
                for v in self.vanished.iter_mut().filter(|v| v.until.is_none()) {
                    v.until = Some(now + RETURN_AFTER_UNLOCK);
                }
            }
            _ => self.vanished.retain(|v| v.remembered(now)),
        }
        if self.settle_scan_due && !self.back_within(SCREEN_SETTLE, now) {
            self.settle_scan_due = false;
            self.settle_answers_due = self.model.apps.keys().copied().collect();
            fx.push(Effect::RescanAll);
            fx.push(Effect::WakeAfter(SETTLE_ANSWER_WAIT + std::time::Duration::from_millis(10)));
            // Moves asked for meanwhile missed the windows apps did not list.
            repair = true;
        }
        let too_many = self.vanished.len().saturating_sub(MAX_VANISHED);
        self.vanished.drain(..too_many);
        self.tiling.lost = self.vanished.iter().map(|v| (v.pid, v.native_id, v.workspace.clone())).collect();
        if self.locked() {
            return fx; // nothing on screen can be trusted or moved
        }
        if self.tiling.enabled
            && let Some(name) = self.other_manager.clone()
        {
            self.set_enabled(false, &format!("{name} is running"), &mut fx);
            self.problems.insert("stopped", format!("Stopped managing windows: {name} is running"));
        }
        self.tiling.now = now;
        if self.tiling.enabled {
            let mut changed = self.tiling.expire_focus(&self.model, now, &mut fx);
            self.tiling.mac_focus_before = focus_before.0;
            changed |= self.tiling.sync(&mut self.model);
            fx.extend(self.tiling.take_notes().into_iter().map(Effect::Log));
            // Before follow_focus: macOS's own reaction to a close is ignored.
            changed |= self.tiling.after_close(&self.model, now, &mut fx);
            changed |= self.tiling.follow_focus(&self.model, focus_before.0, &mut fx);
            changed |= self.tiling.process_deferred_show(&self.model, &mut fx);
            if let Some(dragged) = self.tiling.process_drag(&self.model, &mut fx) {
                changed |= dragged;
                repair = true;
            }
            if changed || repair {
                self.tiling.apply(&self.model, repair, &mut fx);
            }
            self.update_bindings_pause(&mut fx);
            if let Some(after) = self.tiling.wake_needed() {
                fx.push(Effect::WakeAfter(after));
            }
            self.run_callbacks(now, &mut fx);
        }
        self.update_menu(&mut fx);
        fx
    }

    /// Runs the commands callbacks queued (on-focus-changed,
    /// after-startup-command). Bounded, in case callbacks queue more.
    fn run_callbacks(&mut self, now: Instant, fx: &mut Vec<Effect>) {
        for _ in 0..32 {
            if self.tiling.callbacks.is_empty() {
                return;
            }
            let queued = std::mem::take(&mut self.tiling.callbacks);
            for c in queued {
                // reload-config needs the file system, enable the other-manager
                // check: the daemon runs those.
                if matches!(c, Command::ReloadConfig | Command::Enable(_)) {
                    fx.push(Effect::RunCommand(c));
                } else if let Err(e) = self.tiling.run(&mut self.model, &c, fx, now, None) {
                    fx.push(Effect::Log(format!("callback {c:?}: {e}")));
                }
            }
        }
        self.tiling.callbacks.clear();
    }

    /// Records a problem of this kind (`None`: it is solved) and shows it in
    /// the menu bar and in `fract ping`.
    pub fn set_problem(&mut self, kind: &'static str, problem: Option<String>) -> Vec<Effect> {
        let mut fx = Vec::new();
        match problem {
            Some(p) => {
                if self.problems.get(kind) != Some(&p) {
                    fx.push(Effect::Log(p.clone()));
                    self.problems.insert(kind, p);
                }
            }
            None => {
                self.problems.remove(kind);
            }
        }
        self.update_menu(&mut fx);
        fx
    }

    pub fn problems(&self) -> Vec<String> {
        self.problems.values().cloned().collect()
    }

    /// Sends the menu bar its new state when it changed.
    fn update_menu(&mut self, fx: &mut Vec<Effect>) {
        let problems = self.problems();
        let state = self
            .tiling
            .config
            .menu_bar
            .then(|| crate::tiling::MenuState { problems, ..self.tiling.menu_state(&self.model) });
        if self.last_menu.as_ref() != Some(&state) {
            self.last_menu = Some(state.clone());
            fx.push(Effect::MenuBar(state));
        }
    }

    /// Lets every key through while an app from exclude-bindings-for-apps
    /// is in front.
    fn update_bindings_pause(&mut self, fx: &mut Vec<Effect>) {
        let front =
            self.model.frontmost.and_then(|pid| self.model.apps.get(&pid)).and_then(|a| a.info.bundle_id.as_deref());
        let paused = front.is_some_and(|b| self.tiling.config.exclude_bindings_for_apps.iter().any(|e| e == b));
        if paused != self.bindings_paused {
            self.bindings_paused = paused;
            fx.push(Effect::BindingsPaused(paused));
        }
    }

    /// At a start without tiling: brings back every window a previous run
    /// left parked off screen (after a crash or `kill -9`), to its saved frame
    /// or the middle of the main monitor.
    ///
    /// Automatic recovery (`explicit` false) moves only the windows the state
    /// file says Fract parked, never anything else. `fract recover`
    /// (`explicit`) moves every window off screen, because the owner asked.
    /// Neither moves anything while another window manager runs: its hidden
    /// windows sit in the same corner on purpose.
    pub fn recover(&self, journal: Option<&Journal>, explicit: bool) -> Vec<Effect> {
        if let Some(name) = &self.other_manager {
            return vec![Effect::Log(format!("{name} is running; leaving every window where it is"))];
        }
        let parked = journal.map(Journal::parked_windows).unwrap_or_default();
        let monitors = &self.tiling.monitors;
        let Some(main) = monitors.iter().find(|m| m.main).or(monitors.first()) else { return Vec::new() };
        let saved: HashMap<(i32, u32), Rect> = journal
            .map(|j| j.saved_frames.iter().map(|s| ((s.pid, s.native_id), s.frame)).collect())
            .unwrap_or_default();
        let mut writes: std::collections::BTreeMap<i32, Vec<(u32, Rect)>> = Default::default();
        for w in self.model.windows.values() {
            if w.effective_class() == Class::Ignore || w.info.minimized || w.info.fullscreen {
                continue;
            }
            if self.tiling.only_pids.as_ref().is_some_and(|p| !p.contains(&w.pid)) {
                continue; // test mode: only the test windows
            }
            let Some(f) = w.info.frame else { continue };
            // Exactly where Fract parks windows: left by a run that ended
            // without bringing them back (a logout, a restart of the Mac).
            let at_park_position = monitors.iter().any(|m| {
                let v = m.screen.visible;
                let near = |a: f64, b: f64| (a - b).abs() <= 2.0;
                near(f.y, v.bottom() - 1.0) && (near(f.x, v.right() - 1.0) || near(f.right(), v.x + 1.0))
            });
            if !explicit && !at_park_position && !parked.contains(&(w.pid, w.info.native_id)) {
                continue;
            }
            let (cx, cy) = (f.x + f.width / 2.0, f.y + f.height / 2.0);
            let on_screen = monitors.iter().any(|m| {
                let r = m.screen.frame;
                cx >= r.x && cx < r.right() && cy >= r.y && cy < r.bottom()
            });
            if on_screen {
                continue;
            }
            let area = main.screen.visible;
            let frame = saved.get(&(w.pid, w.info.native_id)).copied().unwrap_or_else(|| {
                let (wd, ht) = (f.width.min(area.width), f.height.min(area.height));
                Rect::new(
                    (area.x + (area.width - wd) / 2.0).round(),
                    (area.y + (area.height - ht) / 2.0).round(),
                    wd,
                    ht,
                )
            });
            writes.entry(w.pid).or_default().push((w.info.native_id, frame));
        }
        let count: usize = writes.values().map(Vec::len).sum();
        let mut fx: Vec<Effect> = Vec::new();
        if count > 0 {
            fx.push(Effect::Log(format!("brought back {count} windows left off screen")));
        }
        fx.extend(writes.into_iter().map(|(pid, frames)| Effect::SetFrames { pid, frames }));
        fx.push(Effect::SaveState(None));
        fx
    }

    /// Runs a command from the command line or a key binding.
    /// `reload-config` needs the file system and is handled by the daemon.
    pub fn run(&mut self, command: &Command) -> (Result<(), String>, Vec<Effect>) {
        self.run_at(command, Instant::now())
    }

    /// `run` at a given time (tests use made-up times).
    pub fn run_at(&mut self, command: &Command, now: Instant) -> (Result<(), String>, Vec<Effect>) {
        self.run_on(command, now, None)
    }

    /// Runs a command on a given window (`--window-id`) instead of the
    /// focused one.
    pub fn run_on(
        &mut self,
        command: &Command,
        now: Instant,
        target: Option<crate::model::WindowId>,
    ) -> (Result<(), String>, Vec<Effect>) {
        let mut fx = Vec::new();
        self.tiling.now = now;
        let turning_off = matches!(command, Command::Enable(t) if !t.apply(self.tiling.enabled));
        if self.locked() && !turning_off {
            return (Err("the screen is locked".into()), fx);
        }
        let result = match command {
            Command::Enable(toggle) => {
                let on = toggle.apply(self.tiling.enabled);
                match self.other_manager.clone() {
                    Some(name) if on => Err(format!("{name} is running; quit it first, then run: fract enable on")),
                    _ => {
                        self.set_enabled(on, "enable command", &mut fx);
                        Ok(())
                    }
                }
            }
            Command::ReloadConfig => Err("reload-config is handled by the daemon".into()),
            _ => self.tiling.run(&mut self.model, command, &mut fx, now, target),
        };
        if self.tiling.enabled {
            self.run_callbacks(now, &mut fx);
        }
        self.update_menu(&mut fx);
        (result, fx)
    }

    /// Uses a new config: gaps take effect at once, bindings when listening.
    pub fn set_config(&mut self, config: Config) -> Vec<Effect> {
        let mut fx = Vec::new();
        self.model.hide_titles = !config.command_line_titles;
        let old_rules = std::mem::replace(&mut self.tiling.config, config).rules;
        if !self.tiling.config.modes.contains_key(&self.tiling.mode) {
            self.tiling.mode = "main".into();
        }
        if self.tiling.enabled {
            self.tiling.reclassify(&mut self.model, &old_rules);
            fx.push(self.tiling.hotkeys());
            self.tiling.apply(&self.model, false, &mut fx);
        }
        self.update_menu(&mut fx);
        fx
    }

    fn set_enabled(&mut self, on: bool, reason: &str, fx: &mut Vec<Effect>) {
        if on == self.tiling.enabled {
            return;
        }
        if on {
            self.problems.remove("stopped");
            self.tiling.start(&mut self.model, fx);
        } else {
            self.tiling.stop(&self.model, fx);
        }
        let state = if on { "managing windows" } else { "stopped managing windows" };
        fx.push(Effect::Log(format!("{state} ({reason})")));
        fx.push(Effect::Publish(Event::EnabledChanged { enabled: on, reason: reason.into() }));
    }

    /// The name of another running window manager, as last reported.
    pub fn other_manager(&self) -> Option<&str> {
        self.other_manager.as_deref()
    }

    pub fn tree(&self) -> Tree {
        let enabled = self.tiling.enabled;
        Tree {
            enabled,
            mode: self.tiling.mode.clone(),
            modes: self.tiling.config.modes.keys().cloned().collect(),
            focused_workspace: enabled.then(|| self.tiling.focused_workspace.clone()),
            monitors: self.tiling.monitor_views(),
            workspaces: if enabled { self.tiling.workspace_views(&self.model) } else { Vec::new() },
            other_window_manager: self.other_manager().map(String::from),
            ..self.model.tree()
        }
    }

    /// Answers the requests that only need the model. Returns `None` for the
    /// ones the daemon handles itself (`debug-window`, `subscribe`).
    pub fn answer(&self, request: &Request) -> Option<String> {
        Some(match request {
            Request::Ping => ok_line(serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "protocol": crate::ipc::PROTOCOL_VERSION,
                "enabled": self.tiling.enabled,
                "other-window-manager": self.other_manager(),
                "problems": self.problems(),
            })),
            Request::ListApps => ok_line(self.model.app_views()),
            Request::ListWindows => {
                let mut views = self.model.window_views();
                for v in &mut views {
                    v.workspace = self.tiling.workspace_of(v.id).map(String::from);
                }
                ok_line(views)
            }
            Request::Tree => ok_line(self.tree()),
            Request::DebugWindow { .. }
            | Request::Subscribe
            | Request::Run { .. }
            | Request::Recover
            | Request::Quit => return None,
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
        self.vanished.retain(|v| v.pid != pid);
        self.lists_fullscreen.remove(&pid);
        self.focus_off_screen.remove(&pid);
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

    /// The workspace of the vanished window that a new window of this app is,
    /// if any: the same window number, which names one window for as long as
    /// its app runs, else the same title if it was lost with the screen.
    fn returning(&mut self, pid: i32, info: &WindowInfo, now: Instant) -> Option<String> {
        let by_number = |v: &Vanished| v.pid == pid && v.native_id == info.native_id && v.remembered(now);
        let by_title = |v: &Vanished| {
            v.pid == pid && v.went_with_screen && v.until.is_some_and(|until| now < until) && v.title == info.title
        };
        let i = (self.vanished.iter().position(by_number)).or_else(|| self.vanished.iter().position(by_title))?;
        Some(self.vanished.remove(i).workspace)
    }

    fn snapshot(&mut self, pid: i32, snap: AppSnapshot, now: Instant, fx: &mut Vec<Effect>) {
        // Before this list is taken in: it can be the one that ends fullscreen.
        let was_away = self.away();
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
        if snap.focused.is_some_and(|focused| snap.windows.iter().all(|w| w.native_id != focused)) {
            self.focus_off_screen.insert(pid);
        } else {
            self.focus_off_screen.remove(&pid);
        }
        if snap.windows.iter().any(|w| w.fullscreen) {
            self.lists_fullscreen.insert(pid);
        } else {
            self.lists_fullscreen.remove(&pid);
        }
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
            // A window found fixed-size while it is new may still be getting
            // its title-bar buttons (Chromium browsers add them after the
            // window appears): it is judged again until it is a few seconds old.
            let settles = |class: Class, rule: &str, info: &WindowInfo, seen: Instant| {
                let still_new = rule == FIXED_SIZE_RULE && now.saturating_duration_since(seen) < NEW_WINDOW_SETTLE;
                class != Class::Ignore && !info.minimized && !hidden && !still_new
            };
            if let Some(&id) = self.model.by_native.get(&(pid, native)) {
                let window = self.model.windows.get_mut(&id).expect("index and windows agree");
                let mut changed = window.info != info;
                if !window.settled {
                    let (class, rule) = self.rules.classify(&facts);
                    changed |= class != window.class || rule != window.rule;
                    if class != window.class {
                        fx.push(Effect::Log(format!("window {} of {name}: now {class:?} by rule {rule}", id.0)));
                    }
                    window.class = class;
                    window.rule = rule.to_string();
                    window.settled = settles(class, rule, &info, window.first_seen);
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
                let settled = settles(class, rule, &info, now);
                let window =
                    Window { id, pid, info, class, rule: rule.to_string(), settled, forced: None, first_seen: now };
                self.model.by_native.insert((pid, native), id);
                if let Some(workspace) = self.returning(pid, &window.info, now) {
                    self.tiling.place_returning(id, workspace);
                }
                self.model.windows.insert(id, window);
                let view = self.model.window_view(&self.model.windows[&id]);
                fx.push(Effect::Publish(Event::WindowCreated { window: view }));
            }
        }

        if was_away || self.away() || self.back_within(SCREEN_SETTLE, now) {
            return;
        }
        // Lost soon after the screen came back: a slow Mac may still list it.
        let grace = if self.back_within(RETURN_AFTER_UNLOCK, now) { RETURN_AFTER_UNLOCK } else { VANISH_GRACE };
        let gone: Vec<_> = self
            .model
            .windows_of(pid)
            .filter(|w| !seen.contains(&w.info.native_id))
            .map(|w| (w.id, w.info.native_id))
            .collect();
        for (id, native) in gone {
            if let Some(w) = self.model.windows.remove(&id)
                && let Some(workspace) = self.tiling.workspace_of(id)
            {
                self.vanished.push(Vanished {
                    pid,
                    native_id: native,
                    title: w.info.title,
                    workspace: workspace.to_string(),
                    fullscreen: w.info.fullscreen,
                    went_with_screen: false,
                    until: Some(now + grace),
                });
            }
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
    use std::time::Instant;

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
        let fx = r.handle(Input::AppLaunched(app(5, AppPolicy::Accessory)));
        assert!(fx.iter().all(|e| matches!(e, Effect::MenuBar(_))), "{fx:?}");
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

    const SCREEN: Rect = Rect::new(0.0, 0.0, 1200.0, 800.0);

    fn at(native_id: u32, x: f64) -> WindowInfo {
        WindowInfo { frame: Some(Rect::new(x, 100.0, 300.0, 300.0)), ..win(native_id) }
    }

    fn writes(fx: &[Effect]) -> Vec<(u32, Rect)> {
        fx.iter()
            .filter_map(|e| if let Effect::SetFrames { frames, .. } = e { Some(frames.clone()) } else { None })
            .flatten()
            .collect()
    }

    /// One app with windows 10 (right) and 11 (left), tiling switched on.
    fn tiling() -> Reactor {
        let mut r = started();
        r.handle(Input::Screens(vec![screen(1, SCREEN)]));
        r.handle(Input::Snapshot {
            pid: 1,
            result: Ok(AppSnapshot {
                windows: vec![at(10, 500.0), at(11, 50.0)],
                focused: Some(11),
                ..Default::default()
            }),
        });
        r.handle(Input::AppActivated(1));
        let (result, fx) = r.run(&Command::Enable(crate::command::Toggle::On));
        result.unwrap();
        // Screen order: 11 is further left, so it gets the left half.
        assert_eq!(
            writes(&fx),
            vec![(11, Rect::new(0.0, 0.0, 600.0, 800.0)), (10, Rect::new(600.0, 0.0, 600.0, 800.0))]
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::Hotkeys(Some(_)))));
        r
    }

    fn screen(id: u32, frame: Rect) -> Screen {
        Screen { id, name: format!("screen {id}"), frame, visible: frame }
    }

    /// The tiled windows of the focused workspace.
    fn tiled(r: &Reactor) -> Vec<WindowId> {
        r.tiling.workspaces.get(&r.tiling.focused_workspace).map(|w| w.layout.windows()).unwrap_or_default()
    }

    fn snap_frames(r: &mut Reactor, frames: &[(u32, Rect)], focused: u32) -> Vec<Effect> {
        let windows = frames.iter().map(|(n, f)| WindowInfo { frame: Some(*f), ..win(*n) }).collect();
        r.handle(Input::Snapshot {
            pid: 1,
            result: Ok(AppSnapshot { windows, focused: Some(focused), ..Default::default() }),
        })
    }

    #[test]
    fn a_window_that_refuses_its_frame_is_retried_a_bounded_number_of_times() {
        let mut r = tiling();
        let left = Rect::new(0.0, 0.0, 600.0, 800.0);
        // The app keeps window 10 narrower than asked (a minimum or a grid).
        let clamped = Rect::new(600.0, 0.0, 580.0, 800.0);
        let fx = snap_frames(&mut r, &[(11, left), (10, clamped)], 11);
        assert!(writes(&fx).is_empty(), "a reported frame never causes a write by itself");
        let retries: usize = (0..10).map(|_| writes(&r.handle(Input::MouseUp)).len()).sum();
        assert_eq!(retries, 2, "three writes in all, the first one included");
        // Once the window takes its frame, it may be repaired again later.
        snap_frames(&mut r, &[(11, left), (10, Rect::new(600.0, 0.0, 600.0, 800.0))], 11);
        snap_frames(&mut r, &[(11, left), (10, clamped)], 11);
        assert_eq!(writes(&r.handle(Input::MouseUp)).len(), 1);
    }

    #[test]
    fn new_windows_split_the_space_and_closed_ones_give_it_back() {
        let mut r = tiling();
        let left = Rect::new(0.0, 0.0, 600.0, 800.0);
        let right = Rect::new(600.0, 0.0, 600.0, 800.0);
        let fx = snap_frames(&mut r, &[(11, left), (10, right), (12, right)], 11);
        // 12 goes right after the focused window 11.
        assert_eq!(
            writes(&fx),
            vec![
                (11, Rect::new(0.0, 0.0, 400.0, 800.0)),
                (12, Rect::new(400.0, 0.0, 400.0, 800.0)),
                (10, Rect::new(800.0, 0.0, 400.0, 800.0))
            ]
        );
        let fx = snap_frames(
            &mut r,
            &[(11, Rect::new(0.0, 0.0, 400.0, 800.0)), (10, Rect::new(800.0, 0.0, 400.0, 800.0))],
            11,
        );
        assert_eq!(writes(&fx), vec![(11, left), (10, right)]);
    }

    #[test]
    fn minimized_and_floating_windows_leave_the_tree() {
        let mut r = tiling();
        let left = Rect::new(0.0, 0.0, 600.0, 800.0);
        let right = Rect::new(600.0, 0.0, 600.0, 800.0);
        let minimized = WindowInfo { minimized: true, frame: Some(right), ..win(10) };
        r.handle(Input::Snapshot {
            pid: 1,
            result: Ok(AppSnapshot {
                windows: vec![WindowInfo { frame: Some(left), ..win(11) }, minimized],
                focused: Some(11),
                ..Default::default()
            }),
        });
        assert_eq!(tiled(&r), vec![WindowId(2)]);
        snap_frames(&mut r, &[(11, SCREEN), (10, right)], 11);
        assert_eq!(tiled(&r).len(), 2);

        let (result, fx) = r.run(&crate::command::parse("layout floating tiling").unwrap());
        result.unwrap();
        assert_eq!(tiled(&r), vec![WindowId(1)], "the focused window 11 floats");
        assert_eq!(writes(&fx), vec![(10, SCREEN)]);
        assert_eq!(r.model.window_views().iter().find(|w| w.native_id == 11).unwrap().class, Class::Float);
        // A rescan does not undo it.
        snap_frames(&mut r, &[(11, left), (10, SCREEN)], 11);
        assert_eq!(tiled(&r), vec![WindowId(1)]);
        let (result, _) = r.run(&crate::command::parse("layout floating tiling").unwrap());
        result.unwrap();
        assert_eq!(tiled(&r).len(), 2);
    }

    #[test]
    fn focus_commands_name_the_neighbour_and_survive_a_stale_report() {
        let mut r = tiling();
        let (result, fx) = r.run(&crate::command::parse("focus right").unwrap());
        result.unwrap();
        assert!(fx.contains(&Effect::Focus { pid: 1, native_id: 10 }));
        // macOS still reports the old window once before the new one.
        let left = Rect::new(0.0, 0.0, 600.0, 800.0);
        let right = Rect::new(600.0, 0.0, 600.0, 800.0);
        snap_frames(&mut r, &[(11, left), (10, right)], 11);
        assert!(
            r.run(&crate::command::parse("focus right").unwrap()).0.unwrap_err().contains("no window to the right")
        );
        let (result, fx) = r.run(&crate::command::parse("focus left").unwrap());
        result.unwrap();
        assert!(fx.contains(&Effect::Focus { pid: 1, native_id: 11 }));
    }

    #[test]
    fn another_window_manager_keeps_tiling_off() {
        let mut r = tiling();
        let fx = r.handle(Input::OtherManager(Some("AeroSpace".into())));
        assert!(!r.tiling.enabled);
        assert!(fx.contains(&Effect::Hotkeys(None)));
        assert!(published(&fx).iter().any(|e| matches!(e, Event::EnabledChanged { enabled: false, .. })));
        let (result, fx) = r.run(&Command::Enable(crate::command::Toggle::On));
        assert!(result.unwrap_err().contains("AeroSpace is running"));
        assert!(fx.is_empty());
        assert_eq!(r.tree().other_window_manager.as_deref(), Some("AeroSpace"));
        r.handle(Input::OtherManager(None));
        r.run(&Command::Enable(crate::command::Toggle::On)).0.unwrap();
    }

    #[test]
    fn a_focus_change_macos_never_confirms_expires() {
        let mut r = tiling();
        let t0 = Instant::now();
        let (result, fx) = r.run_at(&crate::command::parse("focus right").unwrap(), t0);
        result.unwrap();
        assert!(fx.contains(&Effect::Focus { pid: 1, native_id: 10 }));
        // The app never comes round: after the timeout macOS's focus (11) counts again.
        let later = t0 + std::time::Duration::from_secs(1);
        let (_, fx) = r.run_at(&Command::Close, later);
        assert!(fx.contains(&Effect::Close { pid: 1, native_id: 11 }));
    }

    #[test]
    fn an_app_quitting_while_locked_cannot_break_commands() {
        let mut r = tiling();
        r.handle(Input::ScreenLocked(true));
        r.handle(Input::AppTerminated(1));
        let (result, fx) = r.run(&crate::command::parse("focus right").unwrap());
        assert!(result.unwrap_err().contains("locked"));
        assert!(fx.is_empty());
        let (result, fx) = r.run(&Command::Enable(crate::command::Toggle::Off));
        result.unwrap();
        assert!(fx.contains(&Effect::Hotkeys(None)), "switching off works even while locked");
    }

    #[test]
    fn a_screen_change_while_locked_applies_on_unlock() {
        let mut r = tiling();
        r.handle(Input::ScreenLocked(true));
        let smaller = Rect::new(0.0, 0.0, 1000.0, 800.0);
        assert!(writes(&r.handle(Input::Screens(vec![screen(1, smaller)]))).is_empty());
        let fx = r.handle(Input::ScreenLocked(false));
        assert_eq!(
            writes(&fx),
            vec![(11, Rect::new(0.0, 0.0, 500.0, 800.0)), (10, Rect::new(500.0, 0.0, 500.0, 800.0))]
        );
    }

    #[test]
    fn windows_on_a_second_screen_tile_there_and_turning_a_container_does_not_pin_the_class() {
        let mut r = tiling();
        let external = Rect::new(1200.0, 0.0, 1920.0, 1080.0);
        r.handle(Input::Screens(vec![screen(1, SCREEN), screen(2, external)]));
        // A new window on the external screen goes to the workspace focused
        // (it was not there when tiling started).
        snap_frames(&mut r, &[(11, SCREEN), (10, Rect::new(1500.0, 100.0, 800.0, 600.0))], 11);
        assert_eq!(r.tiling.monitors.len(), 2);
        assert_eq!(r.tiling.monitors[1].workspace, "2");
        let (result, fx) = r.run(&crate::command::parse("move-node-to-monitor right").unwrap());
        result.unwrap();
        assert!(writes(&fx).contains(&(11, external)), "{fx:?}");
        // Focus stays on the left monitor; the window waits on the right one.
        assert_eq!(r.tiling.focused_workspace, "1");
        r.run(&crate::command::parse("focus-monitor right").unwrap()).0.unwrap();
        assert_eq!(r.tiling.focused_workspace, "2");
        r.run(&crate::command::parse("layout vertical").unwrap()).0.unwrap();
        assert_eq!(r.model.windows[&WindowId(2)].forced, None);
    }

    #[test]
    fn commands_need_tiling_on_and_new_gaps_apply_at_once() {
        let mut r = started();
        assert!(r.run(&crate::command::parse("focus left").unwrap()).0.unwrap_err().contains("enable on"));
        let mut r = tiling();
        let fx = r.set_config(Config::parse("[gaps]\nouter = 10\ninner = 20").unwrap());
        assert_eq!(
            writes(&fx),
            vec![(11, Rect::new(10.0, 10.0, 580.0, 780.0)), (10, Rect::new(610.0, 10.0, 580.0, 780.0))]
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::Hotkeys(Some(_)))));
        let v: serde_json::Value = serde_json::from_str(&r.answer(&Request::Tree).unwrap()).unwrap();
        assert_eq!(v["data"]["enabled"], true);
        assert_eq!(v["data"]["workspaces"][0]["layout"]["children"][0]["id"], 2);
        let (_, fx) = r.run(&Command::Enable(crate::command::Toggle::Off));
        assert!(fx.contains(&Effect::Hotkeys(None)));
        assert!(writes(&fx).is_empty(), "switching off leaves windows where they are");
    }

    #[test]
    fn locking_the_screen_keeps_windows_and_unlocking_rescans() {
        let mut r = tiling();
        let login = AppInfo { pid: 624, name: "loginwindow".into(), bundle_id: None, policy: AppPolicy::Accessory };
        r.handle(Input::AppLaunched(login));
        let fx = r.handle(Input::AppActivated(624));
        assert!(r.locked());
        assert!(fx.iter().all(|e| !matches!(e, Effect::SetFrames { .. })));
        // Every app now reports no windows.
        let fx = r.handle(snap(vec![]));
        assert_eq!(r.model.windows.len(), 2);
        assert_eq!(tiled(&r).len(), 2);
        assert!(published(&fx).is_empty());
        // An ordinary app coming to the front ends it.
        let fx = r.handle(Input::AppActivated(1));
        assert!(fx.contains(&Effect::RescanAll));
        // The announcement alone also counts.
        r.handle(Input::ScreenLocked(true));
        assert!(r.locked());
        let fx = r.handle(Input::ScreenLocked(false));
        assert!(fx.contains(&Effect::RescanAll));
        // A window really closed while locked goes once the screen has settled.
        let settled = Instant::now() + std::time::Duration::from_secs(3);
        assert!(r.handle_at(Input::Tick, settled).contains(&Effect::RescanAll));
        r.handle_at(snap(vec![at(10, 600.0)]), settled);
        assert_eq!(r.model.windows.len(), 1);
        assert_eq!(tiled(&r).len(), 1);
    }

    /// Window 11 on workspace T, window 10 shown on workspace 1, as before
    /// the lock in the log of 2026-12-09 15:47.
    fn one_window_elsewhere() -> Reactor {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace T");
        assert_eq!(r.tiling.workspace_of(WindowId(2)), Some("T"));
        assert_eq!(r.tiling.focused_workspace, "1");
        r
    }

    fn list_at(r: &mut Reactor, windows: Vec<WindowInfo>, now: Instant) -> Vec<Effect> {
        r.handle_at(Input::Snapshot { pid: 1, result: Ok(AppSnapshot { windows, ..Default::default() }) }, now)
    }

    /// The new window of app 1 with this native id.
    fn window_with(r: &Reactor, native: u32) -> WindowId {
        r.model.by_native[&(1, native)]
    }

    #[test]
    fn a_window_lost_just_before_the_lock_comes_back_to_its_workspace() {
        use std::time::Duration;
        let mut r = one_window_elsewhere();
        let t0 = Instant::now();
        // macOS stops listing window 11 a moment before it announces the lock.
        list_at(&mut r, vec![win(10)], t0);
        assert!(r.tiling.workspace_of(WindowId(2)).is_none(), "taken for closed");
        r.handle_at(Input::ScreenLocked(true), t0 + Duration::from_millis(400));
        list_at(&mut r, vec![], t0 + Duration::from_secs(1));
        let unlocked = t0 + Duration::from_secs(300);
        assert!(r.handle_at(Input::ScreenLocked(false), unlocked).contains(&Effect::RescanAll));
        // The rescan finds it again, as a new window.
        let fx = list_at(&mut r, vec![win(10), win(11)], unlocked + Duration::from_secs(2));
        let back = window_with(&r, 11);
        assert_ne!(back, WindowId(2));
        assert_eq!(r.tiling.workspace_of(back), Some("T"));
        assert_eq!(r.tiling.focused_workspace, "1", "the workspace shown does not change");
        assert!(fx.iter().any(|e| matches!(e, Effect::Log(l) if l.contains("before the screen went away"))), "{fx:?}");
        // Taken once: a later new window with that title opens where you are.
        list_at(&mut r, vec![win(10), win(12)], unlocked + Duration::from_secs(3));
        let same_title = WindowInfo { title: "window 11".into(), ..win(13) };
        list_at(&mut r, vec![win(10), same_title, win(12)], unlocked + Duration::from_secs(4));
        assert_eq!(r.tiling.workspace_of(window_with(&r, 13)), Some("1"));
    }

    #[test]
    fn a_window_lost_to_the_lock_is_found_again_by_title() {
        use std::time::Duration;
        let mut r = one_window_elsewhere();
        let t0 = Instant::now();
        list_at(&mut r, vec![win(10)], t0);
        r.handle_at(Input::ScreenLocked(true), t0 + Duration::from_millis(400));
        let unlocked = t0 + Duration::from_secs(60);
        r.handle_at(Input::ScreenLocked(false), unlocked);
        // The app gave the window a new number; its title is the same.
        let renumbered = WindowInfo { title: "window 11".into(), ..win(21) };
        list_at(&mut r, vec![win(10), renumbered], unlocked + Duration::from_secs(1));
        assert_eq!(r.tiling.workspace_of(window_with(&r, 21)), Some("T"));
    }

    #[test]
    fn a_window_closed_well_before_the_lock_stays_closed() {
        use std::time::Duration;
        let mut r = one_window_elsewhere();
        let t0 = Instant::now();
        // Closed by hand, then the screen locks later.
        list_at(&mut r, vec![win(10)], t0);
        r.handle_at(Input::ScreenLocked(true), t0 + Duration::from_secs(30));
        let unlocked = t0 + Duration::from_secs(60);
        r.handle_at(Input::ScreenLocked(false), unlocked);
        list_at(&mut r, vec![win(10), win(11)], unlocked + Duration::from_secs(1));
        assert_eq!(r.tiling.workspace_of(window_with(&r, 11)), Some("1"));

        // Lost to a lock, but it shows up long after the unlock.
        let mut r = one_window_elsewhere();
        list_at(&mut r, vec![win(10)], t0);
        r.handle_at(Input::ScreenLocked(true), t0 + Duration::from_millis(400));
        r.handle_at(Input::ScreenLocked(false), unlocked);
        list_at(&mut r, vec![win(10), win(11)], unlocked + Duration::from_secs(60));
        assert_eq!(r.tiling.workspace_of(window_with(&r, 11)), Some("1"));
    }

    /// `one_window_elsewhere`, plus a browser (app 2) with window 20 in front.
    fn browser_in_front() -> Reactor {
        let mut r = one_window_elsewhere();
        r.handle(Input::AppLaunched(app(2, AppPolicy::Regular)));
        browser(&mut r, vec![win(20)], 20, Instant::now());
        r.handle(Input::AppActivated(2));
        r
    }

    fn browser(r: &mut Reactor, windows: Vec<WindowInfo>, focused: u32, now: Instant) -> Vec<Effect> {
        let snapshot = AppSnapshot { windows, focused: Some(focused), ..Default::default() };
        r.handle_at(Input::Snapshot { pid: 2, result: Ok(snapshot) }, now)
    }

    #[test]
    fn windows_stay_on_their_workspaces_through_a_fullscreen_video() {
        use std::time::Duration;
        let mut r = browser_in_front();
        let home = |r: &Reactor, id| r.tiling.workspace_of(WindowId(id)).map(str::to_string);
        let homes = |r: &Reactor| (home(r, 1), home(r, 2));
        let (one, t) = (Some("1".to_string()), Some("T".to_string()));
        assert_eq!(homes(&r), (one.clone(), t.clone()));
        let t0 = Instant::now();
        // The video goes fullscreen: the browser lists only its fullscreen
        // window (a new one), on a Space of its own.
        let fx = browser(&mut r, vec![WindowInfo { fullscreen: true, ..win(21) }], 21, t0);
        assert!(fx.iter().any(|e| matches!(e, Effect::Log(l) if l.contains("fullscreen window is in front"))));
        assert!(r.model.by_native.contains_key(&(2, 20)), "the browser's own window is kept");
        // The other apps now list nothing.
        list_at(&mut r, vec![], t0 + Duration::from_secs(1));
        assert_eq!(homes(&r), (one.clone(), t.clone()));
        // Leaving fullscreen: the browser window is back, the rest is rescanned.
        let fx = browser(&mut r, vec![win(20)], 20, t0 + Duration::from_secs(60));
        assert!(fx.contains(&Effect::RescanAll));
        list_at(&mut r, vec![win(10), win(11)], t0 + Duration::from_secs(61));
        assert_eq!(homes(&r), (one, t), "the same windows, where they were");
        assert_eq!(r.tiling.focused_workspace, "1");
        // A window really closed meanwhile goes on that rescan.
        list_at(&mut r, vec![win(10)], t0 + Duration::from_secs(62));
        assert!(r.tiling.workspace_of(WindowId(2)).is_none());
    }

    #[test]
    fn a_window_lost_just_before_a_fullscreen_video_comes_back_to_its_workspace() {
        use std::time::Duration;
        let mut r = browser_in_front();
        let t0 = Instant::now();
        // App 1 stops listing window 11 a moment before the browser reports
        // its fullscreen window.
        list_at(&mut r, vec![win(10)], t0);
        browser(&mut r, vec![WindowInfo { fullscreen: true, ..win(21) }], 21, t0 + Duration::from_millis(300));
        browser(&mut r, vec![win(20)], 20, t0 + Duration::from_secs(60));
        list_at(&mut r, vec![win(10), win(11)], t0 + Duration::from_secs(61));
        assert_eq!(r.tiling.workspace_of(window_with(&r, 11)), Some("T"));
    }

    /// Where windows 10 (WindowId 1) and 11 (WindowId 2) of app 1 are.
    fn homes(r: &Reactor) -> (Option<&str>, Option<&str>) {
        let of = |n| r.model.by_native.get(&(1, n)).and_then(|id| r.tiling.workspace_of(*id));
        (of(10), of(11))
    }

    fn secs(s: f64) -> std::time::Duration {
        std::time::Duration::from_secs_f64(s)
    }

    /// `browser_in_front` watching a fullscreen video since `t0`.
    fn watching_a_video(t0: Instant) -> Reactor {
        let mut r = browser_in_front();
        browser(&mut r, vec![WindowInfo { fullscreen: true, ..win(20) }], 20, t0);
        assert!(r.away());
        r
    }

    /// The log of 2026-12-20 17:58:35: Ghostty, Slack and Finder "closed" 6 ms
    /// after a video left fullscreen, and came back 5 s later, all on the
    /// focused workspace.
    #[test]
    fn empty_lists_right_after_a_fullscreen_video_close_nothing() {
        let t0 = Instant::now();
        let mut r = watching_a_video(t0);
        let left = t0 + secs(60.0);
        let fx = browser(&mut r, vec![win(20)], 20, left);
        assert!(fx.iter().any(|e| matches!(e, Effect::WakeAfter(_))), "{fx:?}");
        // The Space is still changing: nobody lists anything.
        list_at(&mut r, vec![], left + secs(0.006));
        r.handle_at(Input::Snapshot { pid: 2, result: Ok(AppSnapshot::default()) }, left + secs(0.007));
        assert_eq!(homes(&r), (Some("1"), Some("T")));
        assert_eq!(r.tiling.focused_workspace, "1");
        browser(&mut r, vec![win(20)], 20, left + secs(0.5));
        // Settled: every app is asked again, and frames are repaired.
        assert!(r.handle_at(Input::Tick, left + secs(2.1)).contains(&Effect::RescanAll));
        assert!(!r.handle_at(Input::Tick, left + secs(2.2)).contains(&Effect::RescanAll), "asked once");
        list_at(&mut r, vec![win(10), win(11)], left + secs(2.3));
        assert_eq!(homes(&r), (Some("1"), Some("T")));
        assert_eq!(r.model.by_native[&(1, 11)], WindowId(2), "the same window all along");
    }

    /// In that log the list that ended fullscreen already missed the browser's
    /// other window.
    #[test]
    fn the_list_that_ends_a_fullscreen_video_closes_nothing() {
        let mut r = browser_in_front();
        let t0 = Instant::now();
        browser(&mut r, vec![win(20), win(21)], 20, t0);
        let other = r.model.by_native[&(2, 21)];
        browser(&mut r, vec![WindowInfo { fullscreen: true, ..win(20) }], 20, t0 + secs(1.0));
        browser(&mut r, vec![win(20)], 20, t0 + secs(60.0));
        assert_eq!(r.model.by_native.get(&(2, 21)), Some(&other));
    }

    /// Switching workspaces while macOS still changes Space: the app does not
    /// list the window to move, so the move is asked for again.
    #[test]
    fn a_move_missed_while_the_screen_settles_is_made_afterwards() {
        let t0 = Instant::now();
        let mut r = watching_a_video(t0);
        let left = t0 + secs(60.0);
        browser(&mut r, vec![win(20)], 20, left);
        let (_, fx) = r.run_at(&crate::command::parse("workspace T").unwrap(), left + secs(0.2));
        let shown = *writes(&fx).iter().find(|(n, _)| *n == 11).expect("asked to come on screen");
        // Focus arrives there; the app lists no window yet.
        r.handle_at(Input::AppActivated(1), left + secs(0.3));
        let unlisted = AppSnapshot { focused: Some(11), ..Default::default() };
        r.handle_at(Input::Snapshot { pid: 1, result: Ok(unlisted) }, left + secs(0.4));
        assert!(writes(&r.handle_at(Input::Tick, left + secs(1.0))).is_empty());
        assert_eq!(r.tiling.focused_workspace, "T");
        let fx = r.handle_at(Input::Tick, left + secs(2.1));
        assert!(writes(&fx).contains(&shown), "{fx:?}");
    }

    #[test]
    fn a_window_closed_while_the_screen_settles_goes_once_it_has() {
        let t0 = Instant::now();
        let mut r = watching_a_video(t0);
        let left = t0 + secs(60.0);
        browser(&mut r, vec![win(20)], 20, left);
        list_at(&mut r, vec![win(10)], left + secs(1.0));
        assert_eq!(homes(&r), (Some("1"), Some("T")), "not believed yet");
        assert!(r.handle_at(Input::Tick, left + secs(2.1)).contains(&Effect::RescanAll));
        list_at(&mut r, vec![win(10)], left + secs(2.2));
        assert_eq!(homes(&r), (Some("1"), None));
    }

    #[test]
    fn a_mac_slower_than_the_settle_time_still_gets_its_windows_back() {
        let t0 = Instant::now();
        let mut r = watching_a_video(t0);
        let left = t0 + secs(60.0);
        browser(&mut r, vec![win(20)], 20, left);
        r.handle_at(Input::Tick, left + secs(2.1));
        // Still nothing listed: now the windows are taken for closed.
        list_at(&mut r, vec![], left + secs(2.2));
        assert_eq!(homes(&r), (None, None));
        list_at(&mut r, vec![win(10), win(11)], left + secs(7.0));
        assert_eq!(homes(&r), (Some("1"), Some("T")));
    }

    /// Closed for real soon after the video, then a new window with the same
    /// title ("New Tab"): that one opens where you are.
    #[test]
    fn a_new_window_with_the_title_of_one_just_closed_opens_where_you_are() {
        let t0 = Instant::now();
        let mut r = watching_a_video(t0);
        let left = t0 + secs(60.0);
        browser(&mut r, vec![win(20)], 20, left);
        r.handle_at(Input::Tick, left + secs(2.1));
        list_at(&mut r, vec![win(10)], left + secs(3.0));
        assert_eq!(homes(&r), (Some("1"), None));
        list_at(&mut r, vec![win(10), WindowInfo { title: "window 11".into(), ..win(31) }], left + secs(4.0));
        assert_eq!(r.tiling.workspace_of(window_with(&r, 31)), Some("1"));
    }

    /// The log of 2026-12-22 00:23:45: the browser stopped listing its window
    /// for 8 ms as the video went fullscreen, and Fract had moved to another
    /// workspace by the time it was back.
    #[test]
    fn a_window_that_blinks_as_it_goes_fullscreen_keeps_its_workspace() {
        let mut r = browser_in_front();
        cmd(&mut r, "workspace T");
        cmd(&mut r, "workspace 1");
        let id = r.model.by_native[&(2, 20)];
        r.run_on(&crate::command::parse("move-node-to-workspace 2").unwrap(), Instant::now(), Some(id)).0.unwrap();
        assert_eq!(r.tiling.focused_workspace, "1");
        let t0 = Instant::now();
        r.handle_at(Input::Snapshot { pid: 2, result: Ok(AppSnapshot::default()) }, t0);
        assert!(!r.model.by_native.contains_key(&(2, 20)));
        browser(&mut r, vec![WindowInfo { fullscreen: true, ..win(20) }], 20, t0 + secs(0.008));
        assert_eq!(r.tiling.workspace_of(r.model.by_native[&(2, 20)]), Some("2"));
    }

    /// Command-Tab from a fullscreen video to another app and back: the video
    /// stays in its own Space, unlisted, for as long as you are away.
    #[test]
    fn a_fullscreen_window_left_in_its_space_keeps_its_workspace() {
        let mut r = browser_in_front();
        let id = r.model.by_native[&(2, 20)];
        r.run_on(&crate::command::parse("move-node-to-workspace 2").unwrap(), Instant::now(), Some(id)).0.unwrap();
        let t0 = Instant::now();
        browser(&mut r, vec![WindowInfo { fullscreen: true, ..win(20) }], 20, t0);
        r.handle_at(Input::AppActivated(1), t0 + secs(10.0));
        assert!(!r.away());
        r.handle_at(Input::Tick, t0 + secs(12.1));
        r.handle_at(Input::Snapshot { pid: 2, result: Ok(AppSnapshot::default()) }, t0 + secs(12.2));
        assert!(!r.model.by_native.contains_key(&(2, 20)));
        // Ten minutes later, back to the video, then out of fullscreen.
        r.handle_at(Input::AppActivated(2), t0 + secs(600.0));
        browser(&mut r, vec![WindowInfo { fullscreen: true, ..win(20) }], 20, t0 + secs(600.1));
        browser(&mut r, vec![win(20)], 20, t0 + secs(700.0));
        assert_eq!(r.tiling.workspace_of(r.model.by_native[&(2, 20)]), Some("2"));
        // Left in its Space again: remembered until the app quits.
        browser(&mut r, vec![WindowInfo { fullscreen: true, ..win(20) }], 20, t0 + secs(800.0));
        r.handle_at(Input::AppActivated(1), t0 + secs(801.0));
        r.handle_at(Input::Snapshot { pid: 2, result: Ok(AppSnapshot::default()) }, t0 + secs(804.0));
        r.handle_at(Input::Tick, t0 + secs(900.0));
        assert!(r.vanished.iter().any(|v| v.pid == 2));
        r.handle_at(Input::AppTerminated(2), t0 + secs(901.0));
        assert!(r.vanished.iter().all(|v| v.pid != 2));
    }

    /// The log of 2026-12-21 18:05:14: Ghostty listed its window 90 ms before
    /// macOS announced the unlock, and it landed on the focused workspace.
    #[test]
    fn a_window_back_just_before_the_unlock_keeps_its_workspace() {
        let mut r = one_window_elsewhere();
        let t0 = Instant::now();
        list_at(&mut r, vec![win(10)], t0);
        r.handle_at(Input::ScreenLocked(true), t0 + secs(0.1));
        list_at(&mut r, vec![win(10), win(11)], t0 + secs(1800.0));
        r.handle_at(Input::ScreenLocked(false), t0 + secs(1800.09));
        assert_eq!(homes(&r), (Some("1"), Some("T")));
    }

    /// The log of 2026-12-22 05:35:47: Ghostty listed nothing 60 ms after the
    /// unlock.
    #[test]
    fn empty_lists_right_after_the_unlock_close_nothing() {
        let mut r = one_window_elsewhere();
        let t0 = Instant::now();
        r.handle_at(Input::ScreenLocked(true), t0);
        let unlocked = t0 + secs(60.0);
        r.handle_at(Input::ScreenLocked(false), unlocked);
        list_at(&mut r, vec![], unlocked + secs(0.06));
        list_at(&mut r, vec![win(10), win(11)], unlocked + secs(0.08));
        assert_eq!(homes(&r), (Some("1"), Some("T")));
        assert_eq!(r.model.by_native[&(1, 11)], WindowId(2));
    }

    /// App 1, last used on workspace 4, running before Fract starts.
    fn before_the_start() -> Reactor {
        let mut r = Reactor::new(Rules::builtin());
        r.tiling.hint_store.apps.insert("com.example.app1".into(), "4".into());
        r.handle(Input::Screens(vec![screen(1, SCREEN)]));
        r
    }

    /// The log of 2026-12-23 21:14:04: Fract had started while the screen was
    /// locked and tiled the moment it was unlocked, 0.2 s before the apps
    /// listed a window: all of them landed on workspace 1.
    #[test]
    fn a_start_while_locked_waits_until_the_apps_list_their_windows() {
        let mut r = before_the_start();
        let t0 = Instant::now();
        assert!(r.lists_are_true(t0), "an ordinary start does not wait");
        r.handle_at(Input::AppLaunched(app(1, AppPolicy::Regular)), t0);
        r.handle_at(Input::ScreenLocked(true), t0);
        list_at(&mut r, vec![], t0 + secs(0.1));
        assert!(!r.lists_are_true(t0 + secs(500.0)));
        let unlocked = t0 + secs(600.0);
        r.handle_at(Input::ScreenLocked(false), unlocked);
        assert!(!r.lists_are_true(unlocked), "no app has answered yet");
        list_at(&mut r, vec![at(10, 0.0)], unlocked + secs(0.5));
        let settled = unlocked + secs(2.1);
        assert!(!r.lists_are_true(settled), "the apps are still to be asked again");
        let fx = r.handle_at(Input::Tick, settled);
        assert!(fx.contains(&Effect::RescanAll));
        assert!(!r.lists_are_true(settled), "asked again, not answered yet");
        list_at(&mut r, vec![at(10, 0.0)], settled + secs(0.1));
        let settled = settled + secs(0.1);
        assert!(r.lists_are_true(settled));
        r.run_at(&Command::Enable(crate::command::Toggle::On), settled).0.unwrap();
        assert_eq!(homes(&r).0, Some("4"));
    }

    /// An app that hangs must not hold the start back for good.
    #[test]
    fn a_start_after_unlocking_does_not_wait_for_an_app_that_never_answers() {
        let mut r = before_the_start();
        let t0 = Instant::now();
        r.handle_at(Input::AppLaunched(app(1, AppPolicy::Regular)), t0);
        r.handle_at(Input::ScreenLocked(true), t0);
        r.handle_at(Input::ScreenLocked(false), t0 + secs(1.0));
        let fx = r.handle_at(Input::Tick, t0 + secs(3.1));
        assert!(!r.lists_are_true(t0 + secs(3.2)));
        assert!(fx.iter().any(|e| matches!(e, Effect::WakeAfter(d) if *d >= secs(3.0))), "looks again by itself");
        assert!(r.lists_are_true(t0 + secs(6.2)));
    }

    /// App 1 has windows 10 and 11, and shows 10 in fullscreen. App 2, in
    /// front, has `front` on screen.
    fn fullscreen_behind(front: Vec<WindowInfo>, t0: Instant) -> Reactor {
        let mut r = before_the_start();
        r.handle_at(Input::AppLaunched(app(1, AppPolicy::Regular)), t0);
        r.handle_at(Input::AppLaunched(app(2, AppPolicy::Regular)), t0);
        list_at(&mut r, vec![at(10, 0.0), at(11, 0.0)], t0);
        r.run_at(&Command::Enable(crate::command::Toggle::On), t0).0.unwrap();
        r.handle_at(Input::AppActivated(2), t0);
        list_at(&mut r, vec![WindowInfo { fullscreen: true, ..at(10, 0.0) }, at(11, 0.0)], t0 + secs(1.0));
        let focused = front.first().map(|w| w.native_id);
        let result = Ok(AppSnapshot { windows: front, focused, ..Default::default() });
        r.handle_at(Input::Snapshot { pid: 2, result }, t0 + secs(1.1));
        r
    }

    /// The live test of 2026-12-23 21:46:41: the window in fullscreen was not
    /// the focused one, and Fract started with that window alone.
    #[test]
    fn a_start_behind_a_fullscreen_window_waits_also_when_another_app_is_in_front() {
        let mut r = before_the_start();
        let t0 = Instant::now();
        r.handle_at(Input::AppLaunched(app(1, AppPolicy::Regular)), t0);
        r.handle_at(Input::AppLaunched(app(2, AppPolicy::Regular)), t0);
        r.handle_at(Input::AppActivated(2), t0);
        r.handle_at(Input::Snapshot { pid: 2, result: Ok(AppSnapshot::default()) }, t0);
        list_at(&mut r, vec![WindowInfo { fullscreen: true, ..at(10, 0.0) }], t0);
        assert!(!r.lists_are_true(t0 + secs(60.0)));
        list_at(&mut r, vec![at(10, 0.0), at(11, 0.0)], t0 + secs(61.0));
        assert!(!r.lists_are_true(t0 + secs(61.0)), "the change of Space is not over");
    }

    #[test]
    fn an_app_that_quits_in_fullscreen_does_not_hold_the_start_back() {
        let t0 = Instant::now();
        let mut r = fullscreen_behind(vec![], t0);
        assert!(!r.lists_are_true(t0 + secs(60.0)));
        r.handle_at(Input::AppTerminated(1), t0 + secs(60.0));
        r.handle_at(Input::Tick, t0 + secs(62.1));
        r.handle_at(Input::Snapshot { pid: 2, result: Ok(AppSnapshot::default()) }, t0 + secs(62.2));
        assert!(r.lists_are_true(t0 + secs(62.2)));
    }

    /// The live test of 2026-12-23 22:01:43: the app still named a window it
    /// no longer listed as the focused one.
    #[test]
    fn a_focused_window_that_is_not_listed_does_not_hide_a_fullscreen_one() {
        let mut r = one_window_elsewhere();
        let snapshot = AppSnapshot {
            windows: vec![WindowInfo { fullscreen: true, ..win(12) }],
            focused: Some(10),
            ..Default::default()
        };
        r.handle(Input::Snapshot { pid: 1, result: Ok(snapshot) });
        assert_eq!(homes(&r), (Some("1"), Some("T")), "the others are only off screen");
    }

    /// Each fullscreen video is a window of its own, remembered until its
    /// browser quits, which can take weeks.
    #[test]
    fn the_windows_remembered_after_many_fullscreen_videos_are_bounded() {
        let t0 = Instant::now();
        let mut r = browser_in_front();
        for i in 0..300 {
            let t = t0 + secs(100.0 * f64::from(i));
            let video = 1000 + i;
            browser(&mut r, vec![WindowInfo { fullscreen: true, ..win(video) }], video, t);
            browser(&mut r, vec![win(20)], 20, t + secs(50.0));
            browser(&mut r, vec![win(20)], 20, t + secs(60.0));
        }
        assert_eq!(r.vanished.len(), MAX_VANISHED);
        assert_eq!(r.vanished.last().map(|v| v.native_id), Some(1299), "the latest are kept");
    }

    #[test]
    fn a_launcher_opened_over_a_fullscreen_video_closes_nothing() {
        let t0 = Instant::now();
        let floating = WindowInfo { subrole: Some("AXDialog".into()), ..at(30, 0.0) };
        let ignored = WindowInfo { frame: at(30, 0.0).frame, native_id: 30, ..Default::default() };
        for (front, class) in
            [(vec![], None), (vec![floating], Some(Class::Float)), (vec![ignored], Some(Class::Ignore))]
        {
            let mut r = fullscreen_behind(front, t0);
            assert_eq!(r.model.focused_window().map(|id| r.model.windows[&id].class), class);
            for s in [5.0, 30.0, 60.0] {
                list_at(&mut r, vec![WindowInfo { fullscreen: true, ..at(10, 0.0) }], t0 + secs(s));
            }
            assert!(homes(&r).1.is_some(), "window 11 is only off screen");
        }
    }

    #[test]
    fn a_window_closed_on_the_ordinary_space_closes_although_another_is_in_fullscreen() {
        let t0 = Instant::now();
        let mut r = fullscreen_behind(vec![at(20, 0.0)], t0);
        list_at(&mut r, vec![], t0 + secs(5.0));
        assert_eq!(homes(&r), (None, None));
    }

    /// A fullscreen video on one display hides nothing on the other.
    #[test]
    fn with_two_displays_a_fullscreen_window_does_not_keep_closed_windows() {
        let t0 = Instant::now();
        let mut r = fullscreen_behind(vec![], t0);
        let right = Rect { x: SCREEN.width, ..SCREEN };
        r.handle_at(Input::Screens(vec![screen(1, SCREEN), screen(2, right)]), t0 + secs(2.0));
        r.handle_at(Input::Tick, t0 + secs(5.0));
        list_at(&mut r, vec![WindowInfo { fullscreen: true, ..at(10, 0.0) }], t0 + secs(5.1));
        assert_eq!(homes(&r).1, None);
    }

    #[test]
    fn a_window_listed_late_after_the_start_goes_where_its_app_was() {
        let mut r = before_the_start();
        let t0 = Instant::now();
        r.handle_at(Input::AppLaunched(app(1, AppPolicy::Regular)), t0);
        list_at(&mut r, vec![], t0);
        // Running for long: this start is not the app's launch.
        let start = t0 + secs(600.0);
        r.run_at(&Command::Enable(crate::command::Toggle::On), start).0.unwrap();
        assert_eq!(r.tiling.focused_workspace, "1");
        list_at(&mut r, vec![at(10, 0.0)], start + secs(3.0));
        list_at(&mut r, vec![at(10, 0.0), at(11, 0.0)], start + secs(5.0));
        assert_eq!(homes(&r), (Some("4"), Some("4")));
        list_at(&mut r, vec![at(10, 0.0), at(11, 0.0), at(12, 0.0)], start + secs(60.0));
        assert_eq!(r.tiling.workspace_of(window_with(&r, 12)), Some("1"), "opened later: where you are");
    }

    /// The log of 2026-12-23 12:00: Edge restarted with two windows. The first
    /// went to its workspace, the second to S, where Slack was in use.
    #[test]
    fn every_window_of_a_launching_app_goes_where_the_app_was() {
        let t0 = Instant::now();
        let start = |t0: Instant| {
            let mut r = tiling();
            r.tiling.hint_store.apps.insert("com.example.app2".into(), "4".into());
            cmd(&mut r, "workspace 1");
            r.handle_at(Input::AppLaunched(app(2, AppPolicy::Regular)), t0);
            r
        };
        let list2 = |r: &mut Reactor, natives: &[u32], now| {
            let windows = natives.iter().map(|n| at(*n, 0.0)).collect();
            r.handle_at(Input::Snapshot { pid: 2, result: Ok(AppSnapshot { windows, ..Default::default() }) }, now);
        };
        let ws = |r: &Reactor, n| r.tiling.workspace_of(r.model.by_native[&(2, n)]).map(String::from);
        let mut r = start(t0);
        list2(&mut r, &[20], t0 + secs(5.0));
        list2(&mut r, &[20, 21], t0 + secs(10.4));
        assert_eq!((ws(&r, 20).as_deref(), ws(&r, 21).as_deref()), (Some("4"), Some("4")));
        // A dialog opens where you are, not on the app's rule workspace.
        r.set_config(Config::parse("[apps]\n'com.example.app2' = 6\n").unwrap());
        let dialog = WindowInfo { subrole: Some("AXDialog".into()), ..at(29, 0.0) };
        let windows = vec![at(20, 0.0), at(21, 0.0), dialog];
        r.handle_at(
            Input::Snapshot { pid: 2, result: Ok(AppSnapshot { windows, ..Default::default() }) },
            t0 + secs(11.0),
        );
        assert_eq!(r.model.windows[&r.model.by_native[&(2, 29)]].effective_class(), Class::Float);
        assert_eq!(ws(&r, 29).as_deref(), Some("1"));
        // Coming to the front again is not a launch: Cmd-N opens where you are.
        r.handle_at(Input::AppLaunched(app(2, AppPolicy::Regular)), t0 + secs(60.0));
        r.handle_at(Input::AppActivated(2), t0 + secs(60.0));
        list2(&mut r, &[20, 21, 22], t0 + secs(61.0));
        assert_eq!(ws(&r, 22).as_deref(), Some("1"));

        // Just launched, but you left its window for an empty workspace and
        // press Cmd-N there: the window opens there.
        let mut r = start(t0);
        list2(&mut r, &[20], t0 + secs(1.0));
        r.handle_at(Input::AppActivated(2), t0 + secs(1.1));
        browser(&mut r, vec![at(20, 0.0)], 20, t0 + secs(1.2));
        r.handle_at(Input::Tick, t0 + secs(1.4));
        assert_eq!(r.tiling.focused_workspace, "4");
        r.run_at(&crate::command::parse("workspace 7").unwrap(), t0 + secs(3.0)).0.unwrap();
        browser(&mut r, vec![at(20, 0.0), at(21, 0.0)], 21, t0 + secs(4.0));
        assert_eq!(ws(&r, 21).as_deref(), Some("7"));

        // Launched from an empty workspace, two windows 50 ms apart: Fract has
        // not shown their workspace yet, and both still go there.
        let mut r = start(t0);
        r.run_at(&crate::command::parse("workspace 7").unwrap(), t0).0.unwrap();
        r.handle_at(Input::AppActivated(2), t0 + secs(0.9));
        browser(&mut r, vec![at(20, 0.0)], 20, t0 + secs(1.0));
        browser(&mut r, vec![at(20, 0.0), at(21, 0.0)], 21, t0 + secs(1.05));
        assert_eq!((ws(&r, 20).as_deref(), ws(&r, 21).as_deref()), (Some("4"), Some("4")));
    }

    /// Fract's own time per command with 30 windows in 5 apps, from command
    /// to the list of frames to write. Run with:
    /// cargo test --release -p fract-core -- --ignored --nocapture command_time
    #[test]
    #[ignore]
    fn command_time() {
        let mut r = Reactor::new(Rules::builtin());
        r.handle(Input::Screens(vec![screen(1, SCREEN)]));
        for pid in 1..=5 {
            r.handle(Input::AppLaunched(app(pid, AppPolicy::Regular)));
            let windows = (0..6).map(|i| at(pid as u32 * 100 + i, (pid * 6 + i as i32) as f64 * 10.0)).collect();
            r.handle(Input::Snapshot {
                pid,
                result: Ok(AppSnapshot { windows, focused: Some(pid as u32 * 100), ..Default::default() }),
            });
        }
        r.handle(Input::AppActivated(1));
        r.run(&Command::Enable(crate::command::Toggle::On)).0.unwrap();
        let commands: Vec<Command> = [
            "focus right",
            "move right",
            "resize smart +20",
            "layout tiles horizontal vertical",
            "join-with left",
            "focus left",
            "move up",
            "swap down",
        ]
        .iter()
        .map(|c| crate::command::parse(c).unwrap())
        .collect();
        let mut times = Vec::new();
        for i in 0..4000 {
            let t = std::time::Instant::now();
            let _ = r.run(&commands[i % commands.len()]);
            times.push(t.elapsed().as_secs_f64() * 1e6);
            if i % 400 == 399 {
                r.run(&Command::FlattenWorkspaceTree).0.unwrap();
            }
        }
        times.sort_by(f64::total_cmp);
        let pick = |q: f64| times[((times.len() as f64 * q) as usize).min(times.len() - 1)];
        println!("30 windows: p50 {:.1} us, p99 {:.1} us, max {:.1} us", pick(0.5), pick(0.99), pick(1.0));
        assert!(pick(0.99) < 10_000.0, "Fract's own time must stay under 10 ms");
    }

    fn cmd(r: &mut Reactor, line: &str) -> Vec<Effect> {
        let (result, fx) = r.run(&crate::command::parse(line).unwrap());
        result.unwrap_or_else(|e| panic!("{line}: {e}"));
        fx
    }

    /// Bottom-right parking spot on SCREEN for a window of this size.
    fn parked(width: f64, height: f64) -> Rect {
        Rect::new(SCREEN.right() - 1.0, SCREEN.bottom() - 1.0, width, height)
    }

    #[test]
    fn switching_workspaces_shows_the_new_windows_before_parking_the_old() {
        let mut r = tiling();
        // 11 (focused) goes to workspace 2; 10 fills workspace 1.
        let fx = cmd(&mut r, "move-node-to-workspace 2");
        // Parked at the size the app last reported (no rescan yet).
        assert_eq!(writes(&fx), vec![(10, SCREEN), (11, parked(300.0, 300.0))]);
        assert!(fx.contains(&Effect::Focus { pid: 1, native_id: 10 }));
        snap_frames(&mut r, &[(10, SCREEN), (11, parked(600.0, 800.0))], 10);
        let fx = cmd(&mut r, "workspace 2");
        let w = writes(&fx);
        assert_eq!(w, vec![(11, SCREEN), (10, parked(1200.0, 800.0))], "shown first, then parked");
        assert!(fx.contains(&Effect::Focus { pid: 1, native_id: 11 }));
        assert!(
            published(&fx).iter().any(|e| matches!(e, Event::WorkspaceChanged { workspace, .. } if workspace == "2"))
        );
        snap_frames(&mut r, &[(10, parked(1200.0, 800.0)), (11, SCREEN)], 11);
        let fx = cmd(&mut r, "workspace-back-and-forth");
        assert_eq!(writes(&fx), vec![(10, SCREEN), (11, parked(1200.0, 800.0))]);
        assert!(r.run(&crate::command::parse("workspace next").unwrap()).0.is_ok());
    }

    #[test]
    fn focusing_a_window_on_a_hidden_workspace_shows_that_workspace() {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace 2");
        snap_frames(&mut r, &[(10, SCREEN), (11, parked(600.0, 800.0))], 10);
        // Later, Command-Tab brings window 11 to the front.
        let mut later = Instant::now() + std::time::Duration::from_secs(1);
        r.tiling.expire_focus(&r.model, later, &mut Vec::new());
        later += std::time::Duration::from_millis(1);
        let fx = r.handle_at(
            Input::Snapshot {
                pid: 1,
                result: Ok(AppSnapshot {
                    windows: vec![
                        WindowInfo { frame: Some(SCREEN), ..win(10) },
                        WindowInfo { frame: Some(parked(600.0, 800.0)), ..win(11) },
                    ],
                    focused: Some(11),
                    ..Default::default()
                }),
            },
            later,
        );
        assert!(writes(&fx).is_empty(), "not yet: a quit may explain it");
        let fx = r.handle_at(Input::Tick, later + std::time::Duration::from_millis(150));
        assert_eq!(r.tiling.focused_workspace, "2");
        assert_eq!(writes(&fx), vec![(11, SCREEN), (10, parked(1200.0, 800.0))]);
    }

    #[test]
    fn the_state_file_restores_workspaces_after_a_crash_and_recovers_without_tiling() {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace 7");
        let fx = snap_frames(&mut r, &[(10, SCREEN), (11, parked(600.0, 800.0))], 10);
        let journal = r.tiling.journal(&r.model);
        assert!(fx.iter().any(|e| matches!(e, Effect::SaveState(Some(_)))) || journal.workspaces.contains_key("7"));
        let text = serde_json::to_string(&journal).unwrap();

        // A fresh daemon, as after kill -9: the same windows, new Fract ids.
        let mut fresh = started();
        fresh.handle(Input::Screens(vec![screen(1, SCREEN)]));
        snap_frames(&mut fresh, &[(10, SCREEN), (11, parked(600.0, 800.0))], 10);
        fresh.tiling.restore_from = Some(serde_json::from_str(&text).unwrap());
        let (result, fx) = fresh.run(&Command::Enable(crate::command::Toggle::On));
        result.unwrap();
        assert!(writes(&fx).is_empty(), "everything is already where it belongs: {fx:?}");
        assert_eq!(fresh.tiling.workspace_of(WindowId(2)), Some("7"));

        // Without tiling, the parked window is brought back instead.
        let mut plain = started();
        plain.handle(Input::Screens(vec![screen(1, SCREEN)]));
        snap_frames(&mut plain, &[(10, SCREEN), (11, parked(600.0, 800.0))], 10);
        let journal: Journal = serde_json::from_str(&text).unwrap();
        let fx = plain.recover(Some(&journal), false);
        assert_eq!(writes(&fx), vec![(11, Rect::new(300.0, 0.0, 600.0, 800.0))]);
        assert!(fx.contains(&Effect::SaveState(None)));

        // A window off screen that Fract never parked (the file is about
        // other windows) is left alone...
        let mut stranger = started();
        stranger.handle(Input::Screens(vec![screen(1, SCREEN)]));
        let elsewhere = Rect::new(SCREEN.right() + 300.0, 100.0, 600.0, 800.0);
        snap_frames(&mut stranger, &[(10, SCREEN), (21, elsewhere)], 10);
        assert!(writes(&stranger.recover(Some(&journal), false)).is_empty());
        // ...unless it sits exactly where Fract parks windows: a logout or a
        // restart of the Mac ended a run without bringing it back.
        let mut after_logout = started();
        after_logout.handle(Input::Screens(vec![screen(1, SCREEN)]));
        snap_frames(&mut after_logout, &[(10, SCREEN), (21, parked(600.0, 800.0))], 10);
        assert_eq!(writes(&after_logout.recover(None, false)).len(), 1);
        // ...unless the owner asks with fract recover.
        assert_eq!(writes(&stranger.recover(None, true)).len(), 1);
        // And nothing moves at all while another window manager runs.
        stranger.handle(Input::OtherManager(Some("AeroSpace".into())));
        let fx = stranger.recover(None, true);
        assert!(writes(&fx).is_empty());
        assert!(!fx.contains(&Effect::SaveState(None)), "the state file stays for later");
    }

    #[test]
    fn switching_off_brings_parked_windows_back() {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace 2");
        snap_frames(&mut r, &[(10, SCREEN), (11, parked(600.0, 800.0))], 10);
        let (_, fx) = r.run(&Command::Enable(crate::command::Toggle::Off));
        // Where it was when tiling started, not the middle of the screen.
        assert_eq!(writes(&fx), vec![(11, Rect::new(50.0, 100.0, 300.0, 300.0))]);
        assert!(fx.contains(&Effect::SaveState(None)));
    }

    /// A snapshot of app 1 at a later time, with the app hidden or not.
    fn snap_at(r: &mut Reactor, frames: &[(u32, Rect)], focused: u32, hidden: bool, at: Instant) -> Vec<Effect> {
        let windows = frames.iter().map(|(n, f)| WindowInfo { frame: Some(*f), ..win(*n) }).collect();
        r.handle_at(
            Input::Snapshot {
                pid: 1,
                result: Ok(AppSnapshot { windows, focused: Some(focused), hidden, ..Default::default() }),
            },
            at,
        )
    }

    #[test]
    fn switching_off_brings_back_windows_of_hidden_apps_too() {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace 2");
        let later = Instant::now() + std::time::Duration::from_secs(1);
        // Command-H on the app while window 11 is parked.
        snap_at(&mut r, &[(10, SCREEN), (11, parked(600.0, 800.0))], 10, true, later);
        let (_, fx) = r.run_at(&Command::Enable(crate::command::Toggle::Off), later);
        assert_eq!(writes(&fx), vec![(11, Rect::new(50.0, 100.0, 300.0, 300.0))]);
    }

    #[test]
    fn a_floating_window_brought_back_does_not_snap_back_when_dragged() {
        let mut r = tiling();
        cmd(&mut r, "layout floating");
        let spot = Rect::new(100.0, 100.0, 300.0, 300.0);
        let t = |s| Instant::now() + std::time::Duration::from_secs(s);
        snap_at(&mut r, &[(10, SCREEN), (11, spot)], 11, false, t(1));
        r.run_at(&crate::command::parse("move-node-to-workspace 2").unwrap(), t(2)).0.unwrap();
        snap_at(&mut r, &[(10, SCREEN), (11, parked(300.0, 300.0))], 10, false, t(3));
        let (_, fx) = r.run_at(&crate::command::parse("workspace 2").unwrap(), t(4));
        assert!(writes(&fx).contains(&(11, spot)), "back where it was: {fx:?}");
        // The user drags it elsewhere and lets go: it stays there.
        let dragged = Rect::new(500.0, 200.0, 300.0, 300.0);
        snap_at(&mut r, &[(10, parked(1200.0, 800.0)), (11, dragged)], 11, false, t(5));
        let fx = r.handle_at(Input::MouseUp, t(6));
        assert!(writes(&fx).iter().all(|(n, _)| *n != 11), "{fx:?}");
    }

    #[test]
    fn command_tab_to_a_scratchpad_window_summons_it() {
        let mut r = tiling();
        cmd(&mut r, "scratchpad");
        let later = Instant::now() + std::time::Duration::from_secs(1);
        snap_at(&mut r, &[(10, SCREEN), (11, parked(600.0, 800.0))], 11, false, later);
        assert_eq!(r.tiling.focused_workspace, "1");
        assert_eq!(r.tiling.workspace_of(WindowId(2)), Some("1"));
        assert!(r.tiling.monitors.iter().all(|m| m.workspace != crate::tiling::SCRATCHPAD));
    }

    /// A second app (pid 2) with one window, on workspace 2, focused there.
    fn with_second_app_on_workspace_2(r: &mut Reactor) {
        r.handle(Input::AppLaunched(app(2, AppPolicy::Regular)));
        r.handle(Input::Snapshot {
            pid: 2,
            result: Ok(AppSnapshot {
                windows: vec![WindowInfo { frame: Some(SCREEN), ..win(20) }],
                focused: Some(20),
                ..Default::default()
            }),
        });
        let id = r.model.by_native[&(2, 20)];
        let (result, _) =
            r.run_on(&crate::command::parse("move-node-to-workspace 2").unwrap(), Instant::now(), Some(id));
        result.unwrap();
    }

    #[test]
    fn closing_the_last_window_of_a_workspace_goes_back_to_the_previous_one() {
        let mut r = tiling();
        with_second_app_on_workspace_2(&mut r);
        let t = |ms| Instant::now() + std::time::Duration::from_millis(ms);
        // Command-Tab to app 2: its workspace is shown.
        r.handle_at(Input::AppActivated(2), t(1000));
        r.handle_at(Input::Tick, t(1150)); // shown after the short wait for a quit
        assert_eq!(r.tiling.focused_workspace, "2");
        // Quit app 2: workspace 2 is empty, so back to workspace 1, whatever
        // app macOS brings forward by itself.
        let fx = r.handle_at(Input::AppTerminated(2), t(2000));
        assert_eq!(r.tiling.focused_workspace, "1");
        assert!(fx.iter().any(|e| matches!(e, Effect::Focus { pid: 1, .. })), "{fx:?}");
    }

    #[test]
    fn quitting_an_app_keeps_focus_on_its_workspace_despite_macos() {
        let mut r = tiling();
        with_second_app_on_workspace_2(&mut r);
        let t = |ms| Instant::now() + std::time::Duration::from_millis(ms);
        // App 3 has one window on workspace 1, and it has focus.
        r.handle_at(Input::AppLaunched(app(3, AppPolicy::Regular)), t(1000));
        r.handle_at(
            Input::Snapshot {
                pid: 3,
                result: Ok(AppSnapshot {
                    windows: vec![WindowInfo { frame: Some(SCREEN), ..win(30) }],
                    focused: Some(30),
                    ..Default::default()
                }),
            },
            t(1000),
        );
        r.handle_at(Input::AppActivated(3), t(1100));
        assert_eq!(r.tiling.focused_workspace, "1");
        // Command-Q on app 3; macOS then brings app 2 forward on its own,
        // whose window is on hidden workspace 2.
        let fx = r.handle_at(Input::AppTerminated(3), t(2000));
        assert!(fx.iter().any(|e| matches!(e, Effect::Focus { pid: 1, .. })), "{fx:?}");
        r.handle_at(Input::AppActivated(2), t(2050));
        r.handle_at(Input::Tick, t(2200));
        assert_eq!(r.tiling.focused_workspace, "1", "macOS's own pick is ignored");
        // Fract's focus lands on app 1, as it does on a real Mac.
        r.handle_at(Input::AppActivated(1), t(2250));
        r.handle_at(Input::Tick, t(3000));
        assert_eq!(r.tiling.focused_workspace, "1", "also after the wait");
    }

    #[test]
    fn focus_back_and_forth_summon_and_auto_back_and_forth() {
        let mut r = tiling();
        with_second_app_on_workspace_2(&mut r);
        let t = |ms| Instant::now() + std::time::Duration::from_millis(ms);
        r.handle_at(Input::AppActivated(2), t(1000));
        r.handle_at(Input::Tick, t(1150)); // shown after the short wait for a quit
        assert_eq!(r.tiling.focused_workspace, "2");
        let (result, fx) = r.run_at(&crate::command::parse("focus-back-and-forth").unwrap(), t(1100));
        result.unwrap();
        assert_eq!(r.tiling.focused_workspace, "1");
        assert!(fx.iter().any(|e| matches!(e, Effect::Focus { pid: 1, .. })));
        r.run_at(&crate::command::parse("workspace 1 --auto-back-and-forth").unwrap(), t(1200)).0.unwrap();
        assert_eq!(r.tiling.focused_workspace, "2");
        r.run_at(&crate::command::parse("summon-workspace 1").unwrap(), t(1300)).0.unwrap();
        assert_eq!(r.tiling.monitors[0].workspace, "1");
    }

    #[test]
    fn dragging_an_edge_resizes_and_dropping_on_a_window_swaps() {
        let mut r = tiling();
        let t = |ms| Instant::now() + std::time::Duration::from_millis(ms);
        let left = Rect::new(0.0, 0.0, 600.0, 800.0);
        let right = Rect::new(600.0, 0.0, 600.0, 800.0);
        // The user drags 11's right edge to 800 points.
        snap_at(&mut r, &[(11, left), (10, right)], 11, false, t(900));
        r.handle_at(Input::MouseDown, t(950));
        snap_at(&mut r, &[(11, Rect::new(0.0, 0.0, 800.0, 800.0)), (10, right)], 11, false, t(1000));
        assert!(writes(&r.handle_at(Input::MouseUp, t(1100))).is_empty(), "judged once settled");
        let fx = r.handle_at(Input::Tick, t(1300));
        assert!(writes(&fx).contains(&(10, Rect::new(800.0, 0.0, 400.0, 800.0))), "{fx:?}");
        // Then drags 11 (now 800 wide) onto 10.
        snap_at(
            &mut r,
            &[(11, Rect::new(0.0, 0.0, 800.0, 800.0)), (10, Rect::new(800.0, 0.0, 400.0, 800.0))],
            11,
            false,
            t(1150),
        );
        r.handle_at(Input::MouseDown, t(1160));
        snap_at(
            &mut r,
            &[(11, Rect::new(700.0, 50.0, 800.0, 800.0)), (10, Rect::new(800.0, 0.0, 400.0, 800.0))],
            11,
            false,
            t(1200),
        );
        r.handle_at(Input::MouseUp, t(1300));
        r.handle_at(Input::Tick, t(1500));
        assert_eq!(tiled(&r), vec![WindowId(1), WindowId(2)], "swapped: 10 left, 11 right");
        let _ = left;
    }

    #[test]
    fn callbacks_run_with_aerospace_variables_and_the_menu_bar_follows() {
        let mut r = tiling();
        r.set_config(
            Config::parse(
                "exec-on-workspace-change = ['/bin/sh', '-c', 'true']\non-focus-changed = ['move-mouse window-lazy-center']\n",
            )
            .unwrap(),
        );
        let fx = cmd(&mut r, "workspace 3");
        let Some(Effect::Spawn { env, .. }) = fx.iter().find(|e| matches!(e, Effect::Spawn { .. })) else {
            panic!("{fx:?}")
        };
        assert!(env.contains(&("AEROSPACE_FOCUSED_WORKSPACE".into(), "3".into())));
        assert!(env.contains(&("FRACT_PREV_WORKSPACE".into(), "1".into())));
        let Some(Effect::MenuBar(Some(menu))) = fx.iter().rev().find(|e| matches!(e, Effect::MenuBar(_))) else {
            panic!("{fx:?}")
        };
        assert_eq!(menu.workspace, "3");
        cmd(&mut r, "workspace 1");
        // Back on the same window: focus did not change, nothing runs.
        let fx = cmd(&mut r, "focus right");
        assert!(fx.iter().any(|e| matches!(e, Effect::MoveMouse { .. })), "on-focus-changed ran: {fx:?}");
    }

    #[test]
    fn windows_find_their_workspace_again_after_a_restart_of_the_mac() {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace 4");
        // Switching off saves the hints; titles only as hashes.
        let (_, fx) = r.run(&Command::Enable(crate::command::Toggle::Off));
        let Some(Effect::SaveHints(store)) = fx.iter().find(|e| matches!(e, Effect::SaveHints(_))) else {
            panic!("{fx:?}")
        };
        let text = serde_json::to_string(store).unwrap();
        assert!(!text.contains("window 11"), "no titles in the file: {text}");
        assert!(store.hints.iter().any(|h| h.title_hash == store.title_hash("window 11") && h.workspace == "4"));
        // After a reboot (other process ids): the hints place the windows.
        let mut fresh = started();
        fresh.handle(Input::Screens(vec![screen(1, SCREEN)]));
        snap_frames(&mut fresh, &[(10, SCREEN), (11, SCREEN)], 10);
        fresh.tiling.hint_store = store.clone();
        fresh.tiling.use_hints_at_next_start(false);
        fresh.run(&Command::Enable(crate::command::Toggle::On)).0.unwrap();
        assert_eq!(fresh.tiling.workspace_of(WindowId(2)), Some("4"));
        // Hints merge: an app quitting does not erase them.
        fresh.handle(Input::AppTerminated(1));
        fresh.run(&Command::Enable(crate::command::Toggle::Off)).0.unwrap();
        assert_eq!(fresh.tiling.hint_store.hints.len(), store.hints.len());
    }

    #[test]
    fn a_restart_of_fract_alone_rebuilds_the_layout_even_when_titles_changed() {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace 4");
        // The daemon quits: tiling stops and the hints file keeps the layout.
        let (_, fx) = r.run(&Command::Enable(crate::command::Toggle::Off));
        let Some(Effect::SaveHints(store)) = fx.iter().find(|e| matches!(e, Effect::SaveHints(_))) else {
            panic!("{fx:?}")
        };
        assert!(store.layout.is_some());
        // The next daemon, same boot: same process ids, but the titles changed.
        let mut fresh = started();
        fresh.handle(Input::Screens(vec![screen(1, SCREEN)]));
        let retitled = |n| WindowInfo { title: format!("renamed {n}"), frame: Some(SCREEN), ..win(n) };
        fresh.handle(Input::Snapshot {
            pid: 1,
            result: Ok(AppSnapshot {
                windows: vec![retitled(10), retitled(11)],
                focused: Some(10),
                ..Default::default()
            }),
        });
        fresh.tiling.hint_store = store.clone();
        fresh.tiling.use_hints_at_next_start(true);
        fresh.run(&Command::Enable(crate::command::Toggle::On)).0.unwrap();
        let moved = fresh.model.by_native[&(1, 11)];
        assert_eq!(fresh.tiling.workspace_of(moved), Some("4"));
        assert!(fresh.tiling.hint_store.layout.is_none(), "used once");
    }

    /// The live test of 2026-12-23 21:54:24: lists went empty 0.5 s before the
    /// fullscreen window showed, so Fract had lost the others when it quit.
    /// A lock does the same.
    #[test]
    fn a_restart_behind_a_fullscreen_window_or_a_lock_forgets_no_window() {
        let retitled = |n| WindowInfo { title: format!("renamed {n}"), ..at(n, 0.0) };
        for lock in [false, true] {
            let mut r = one_window_elsewhere();
            let t0 = Instant::now();
            list_at(&mut r, vec![], t0);
            assert_eq!(homes(&r), (None, None), "lost before Fract knows why");
            if lock {
                r.handle_at(Input::ScreenLocked(true), t0 + secs(0.5));
            } else {
                let snapshot = AppSnapshot {
                    windows: vec![WindowInfo { fullscreen: true, ..retitled(10) }],
                    focused: Some(10),
                    ..Default::default()
                };
                r.handle_at(Input::Snapshot { pid: 1, result: Ok(snapshot) }, t0 + secs(0.5));
            }
            let (_, fx) = r.run_at(&Command::Enable(crate::command::Toggle::Off), t0 + secs(600.0));
            let store = fx.iter().find_map(|e| if let Effect::SaveHints(s) = e { Some(s) } else { None }).unwrap();
            // Through the file, as the next daemon reads it.
            let store = serde_json::from_str(&serde_json::to_string(store).unwrap()).unwrap();

            let mut fresh = started();
            fresh.handle(Input::Screens(vec![screen(1, SCREEN)]));
            list_at(&mut fresh, vec![retitled(10), retitled(11)], Instant::now());
            fresh.tiling.hint_store = store;
            fresh.tiling.use_hints_at_next_start(true);
            fresh.run(&Command::Enable(crate::command::Toggle::On)).0.unwrap();
            assert_eq!(homes(&fresh), (Some("1"), Some("T")), "lock: {lock}");
        }
    }

    #[test]
    fn move_mouse_aims_at_where_the_window_goes_not_where_it_was_parked() {
        let mut r = tiling();
        r.set_config(Config::parse("on-focus-changed = ['move-mouse window-lazy-center']").unwrap());
        with_second_app_on_workspace_2(&mut r);
        let fx = cmd(&mut r, "workspace 2");
        let Some(Effect::MoveMouse { x, y, .. }) = fx.iter().find(|e| matches!(e, Effect::MoveMouse { .. })) else {
            panic!("{fx:?}")
        };
        assert!(*x < SCREEN.right() && *y < SCREEN.bottom(), "({x}, {y}) is on screen");
    }

    #[test]
    fn a_late_focus_from_before_a_switch_does_not_pull_the_old_workspace_back() {
        let mut r = tiling();
        with_second_app_on_workspace_2(&mut r);
        let t = |ms| Instant::now() + std::time::Duration::from_millis(ms);
        let app2 = |r: &mut Reactor, natives: &[u32], focused: u32, at| {
            let windows = natives.iter().map(|n| WindowInfo { frame: Some(SCREEN), ..win(*n) }).collect();
            r.handle_at(
                Input::Snapshot {
                    pid: 2,
                    result: Ok(AppSnapshot { windows, focused: Some(focused), ..Default::default() }),
                },
                at,
            )
        };
        r.handle_at(Input::AppActivated(2), t(1000));
        r.handle_at(Input::Tick, t(1150));
        app2(&mut r, &[20, 21], 21, t(1200));
        assert_eq!(r.tiling.focused_workspace, "2");
        // Window 21 closes: Fract asks app 2 to focus window 20.
        let fx = app2(&mut r, &[20], 20, t(2000));
        assert!(fx.iter().any(|e| matches!(e, Effect::Focus { pid: 2, .. })), "{fx:?}");
        // Before app 2 has done so, the owner switches to workspace 1, and app 1 takes focus.
        let (result, _) = r.run_at(&crate::command::parse("workspace 1").unwrap(), t(2100));
        result.unwrap();
        r.handle_at(Input::AppActivated(1), t(2150));
        // Then app 2 carries out the older request and comes to the front.
        let fx = r.handle_at(Input::AppActivated(2), t(2250));
        assert!(fx.iter().any(|e| matches!(e, Effect::Focus { pid: 1, .. })), "focus goes back to app 1: {fx:?}");
        r.handle_at(Input::Tick, t(2400));
        assert_eq!(r.tiling.focused_workspace, "1", "the late focus is not the owner's choice");
        // A later Command-Tab to app 2 still shows its workspace.
        r.handle_at(Input::AppActivated(1), t(2450));
        r.handle_at(Input::AppActivated(2), t(4000));
        r.handle_at(Input::Tick, t(4150));
        assert_eq!(r.tiling.focused_workspace, "2");
    }

    #[test]
    fn a_quit_reported_after_the_next_apps_activation_still_counts_as_a_close() {
        let mut r = tiling();
        with_second_app_on_workspace_2(&mut r);
        let t = |ms| Instant::now() + std::time::Duration::from_millis(ms);
        r.handle_at(Input::AppActivated(1), t(1000));
        // macOS: app 2 activates first, then app 1's quit arrives.
        r.handle_at(Input::AppActivated(2), t(2000));
        assert_eq!(r.tiling.focused_workspace, "1", "the switch waits");
        r.handle_at(Input::AppTerminated(1), t(2020));
        r.handle_at(Input::Tick, t(2200));
        // Workspace 1 is empty now and there is no earlier workspace: Fract
        // follows macOS rather than leave focus in an invisible window.
        r.handle_at(Input::Tick, t(3000));
        assert_eq!(r.tiling.focused_workspace, "2");
    }

    #[test]
    fn a_click_is_not_a_drag_even_on_a_window_that_refuses_its_size() {
        let mut r = tiling();
        let t = |ms| Instant::now() + std::time::Duration::from_millis(ms);
        // The app keeps 11 at 560 wide instead of 600.
        let clamped = Rect::new(0.0, 0.0, 560.0, 800.0);
        let right = Rect::new(600.0, 0.0, 600.0, 800.0);
        snap_at(&mut r, &[(11, clamped), (10, right)], 11, false, t(500));
        let mut written = 0;
        for i in 0..10u64 {
            r.handle_at(Input::MouseDown, t(1000 + i * 400));
            r.handle_at(Input::MouseUp, t(1050 + i * 400));
            written += writes(&r.handle_at(Input::Tick, t(1300 + i * 400))).len();
        }
        assert!(written <= 2, "bounded retries, no write per click: {written}");
        assert_eq!(
            r.tiling.workspaces["1"].layout.frames(SCREEN, crate::layout::Gaps::uniform(0.0, 0.0))[0].1.width,
            600.0
        );
    }

    #[test]
    fn focus_back_and_forth_never_shows_the_scratchpad() {
        let mut r = tiling();
        cmd(&mut r, "focus right");
        cmd(&mut r, "focus left");
        cmd(&mut r, "scratchpad");
        let _ = r.run(&crate::command::parse("focus-back-and-forth").unwrap());
        assert!(r.tiling.monitors.iter().all(|m| m.workspace != crate::tiling::SCRATCHPAD));
        assert_ne!(r.tiling.focused_workspace, crate::tiling::SCRATCHPAD);
    }

    #[test]
    fn window_id_works_on_hidden_windows_and_leaves_focus_alone() {
        let mut r = tiling();
        with_second_app_on_workspace_2(&mut r);
        let hidden = r.model.by_native[&(2, 20)];
        let (result, fx) = r.run_on(&Command::Close, Instant::now(), Some(hidden));
        result.unwrap();
        assert!(fx.contains(&Effect::Close { pid: 2, native_id: 20 }));
        let other = r.model.by_native[&(1, 10)];
        let (result, fx) =
            r.run_on(&crate::command::parse("move-node-to-workspace 5").unwrap(), Instant::now(), Some(other));
        result.unwrap();
        assert!(fx.iter().all(|e| !matches!(e, Effect::Focus { .. })), "focus stays: {fx:?}");
    }

    #[test]
    fn a_test_run_manages_only_the_named_process() {
        let mut r = started();
        r.tiling.only_pids = Some([2].into_iter().collect());
        r.handle(Input::Screens(vec![screen(1, SCREEN)]));
        snap_frames(&mut r, &[(10, SCREEN), (11, SCREEN)], 10);
        r.run(&Command::Enable(crate::command::Toggle::On)).0.unwrap();
        assert!(tiled(&r).is_empty(), "app 1's windows are left alone");
        with_second_app_on_workspace_2(&mut r);
        assert_eq!(r.tiling.workspace_of(r.model.by_native[&(2, 20)]), Some("2"));
    }

    #[test]
    fn window_rules_float_and_place_new_windows() {
        let mut r = tiling();
        r.set_config(
            Config::parse(
                "[[on-window-detected]]\nif.window-title-regex-substring = 'window 12'\n\
                 run = ['layout floating', 'move-node-to-workspace 5']\n",
            )
            .unwrap(),
        );
        let left = Rect::new(0.0, 0.0, 600.0, 800.0);
        let right = Rect::new(600.0, 0.0, 600.0, 800.0);
        snap_frames(&mut r, &[(11, left), (10, right), (12, Rect::new(100.0, 100.0, 300.0, 200.0))], 11);
        let id = r.model.by_native[&(1, 12)];
        assert_eq!(r.tiling.workspace_of(id), Some("5"));
        assert_eq!(r.model.windows[&id].effective_class(), Class::Float);
        assert_eq!(tiled(&r).len(), 2);
    }

    #[test]
    fn new_windows_open_where_you_are_and_launched_apps_where_they_were() {
        let mut r = tiling();
        r.set_config(
            Config::parse(
                "[apps]\n'com.example.app1' = 5\n'com.example.app2' = 6\n\
                 [[on-window-detected]]\nif.window-title-regex-substring = 'window 14'\nrun = 'move-node-to-workspace 8'\n",
            )
            .unwrap(),
        );
        let frame = |n| (n, Rect::new(0.0, 0.0, 600.0, 800.0));
        let ws_of = |r: &Reactor, pid, n| r.tiling.workspace_of(r.model.by_native[&(pid, n)]).map(String::from);
        // App 1 runs: its new windows (Cmd-N) open where you are, whatever
        // its workspace rule says.
        snap_frames(&mut r, &[frame(10), frame(11), frame(12)], 12);
        assert_eq!(ws_of(&r, 1, 12).as_deref(), Some("1"));
        cmd(&mut r, "workspace 3");
        snap_frames(&mut r, &[frame(10), frame(11), frame(12), frame(13)], 13);
        assert_eq!(ws_of(&r, 1, 13).as_deref(), Some("3"));
        // A rule that picks a window by title still places it.
        snap_frames(&mut r, &[frame(10), frame(11), frame(12), frame(13), frame(14)], 14);
        assert_eq!(ws_of(&r, 1, 14).as_deref(), Some("8"));

        // App 2 launches for the first time: its rule places it.
        let launch_at = |r: &mut Reactor, pid: i32, natives: &[u32], now: Instant| {
            let info = AppInfo { bundle_id: Some("com.example.app2".into()), ..app(pid, AppPolicy::Regular) };
            r.handle_at(Input::AppLaunched(info), now);
            let windows = natives.iter().map(|n| WindowInfo { frame: Some(SCREEN), ..win(*n) }).collect();
            r.handle_at(Input::Snapshot { pid, result: Ok(AppSnapshot { windows, ..Default::default() }) }, now);
        };
        let launch = |r: &mut Reactor, pid: i32, natives: &[u32]| launch_at(r, pid, natives, Instant::now());
        launch(&mut r, 2, &[20]);
        assert_eq!(ws_of(&r, 2, 20).as_deref(), Some("6"));
        // Moved to 4 and quit, it comes back on 4: Fract remembers.
        let id = r.model.by_native[&(2, 20)];
        r.run_on(&crate::command::parse("move-node-to-workspace 4").unwrap(), Instant::now(), Some(id)).0.unwrap();
        r.handle(Input::Tick);
        assert_eq!(r.tiling.hint_store.apps.get("com.example.app2").map(String::as_str), Some("4"));
        r.handle(Input::AppTerminated(2));
        launch(&mut r, 3, &[30]);
        assert_eq!(ws_of(&r, 3, 30).as_deref(), Some("4"));
        // Once it has started, its next window opens where you are.
        launch_at(&mut r, 3, &[30, 31], Instant::now() + std::time::Duration::from_secs(21));
        assert_eq!(ws_of(&r, 3, 31).as_deref(), Some(r.tiling.focused_workspace.as_str()));

        // A floating app has no remembered workspace: it opens where you are.
        r.set_config(Config::parse("[apps]\n'com.example.app2' = 'float'\n").unwrap());
        r.handle(Input::Tick);
        assert_eq!(r.tiling.hint_store.apps.get("com.example.app2"), None);
        r.tiling.hint_store.apps.insert("com.example.app2".into(), "4".into());
        r.handle(Input::AppTerminated(3));
        launch(&mut r, 4, &[40]);
        assert_eq!(ws_of(&r, 4, 40).as_deref(), Some(r.tiling.focused_workspace.as_str()));
    }

    #[test]
    fn a_reloaded_rule_reaches_windows_already_open() {
        let mut r = tiling();
        let left = Rect::new(0.0, 0.0, 600.0, 800.0);
        let right = Rect::new(600.0, 0.0, 600.0, 800.0);
        snap_frames(&mut r, &[(11, left), (10, right), (12, Rect::new(100.0, 100.0, 300.0, 200.0))], 11);
        let (floated_by_hand, ruled) = (r.model.by_native[&(1, 10)], r.model.by_native[&(1, 12)]);
        assert_eq!(tiled(&r).len(), 3);
        r.model.windows.get_mut(&floated_by_hand).unwrap().forced = Some(Class::Float);
        r.tiling.sync(&mut r.model);

        let float_12 =
            "[[on-window-detected]]\nif.window-title-regex-substring = 'window 12'\nrun = 'layout floating'\n";
        r.set_config(Config::parse(float_12).unwrap());
        assert_eq!(r.model.windows[&ruled].effective_class(), Class::Float);
        assert_eq!(r.model.windows[&floated_by_hand].effective_class(), Class::Float, "a hand-floated window stays");
        assert_eq!(tiled(&r).len(), 1);

        // Reloading the same rules changes nothing; dropping the rule tiles it again.
        r.set_config(Config::parse(float_12).unwrap());
        assert_eq!(r.model.windows[&ruled].effective_class(), Class::Float);
        r.set_config(Config::parse("config-version = 1\n").unwrap());
        assert_eq!(r.model.windows[&ruled].effective_class(), Class::Tile);
        assert_eq!(r.tiling.workspace_of(ruled), Some("1"), "no window changes workspace");
    }

    #[test]
    fn rules_wait_for_a_late_title() {
        let mut r = tiling();
        r.set_config(
            Config::parse(
                "[[on-window-detected]]\nif.app-id = 'com.example.app1'\n\
                 if.window-title-regex-substring = '(?i)sign in'\nrun = 'layout floating'\n",
            )
            .unwrap(),
        );
        let t0 = Instant::now();
        let at_ms = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let snap_titled = |r: &mut Reactor, extra: Vec<WindowInfo>, when| {
            let mut windows = vec![
                WindowInfo { frame: Some(Rect::new(0.0, 0.0, 600.0, 800.0)), ..win(11) },
                WindowInfo { frame: Some(Rect::new(600.0, 0.0, 600.0, 800.0)), ..win(10) },
            ];
            windows.extend(extra);
            r.handle_at(
                Input::Snapshot {
                    pid: 1,
                    result: Ok(AppSnapshot { windows, focused: Some(11), ..Default::default() }),
                },
                when,
            )
        };
        let untitled =
            |n| WindowInfo { title: "Untitled".into(), frame: Some(Rect::new(100.0, 100.0, 400.0, 500.0)), ..win(n) };
        // The popup opens untitled: it waits, and a wake-up is asked for.
        let fx = snap_titled(&mut r, vec![untitled(12)], at_ms(0));
        assert!(writes(&fx).is_empty(), "no split while waiting: {fx:?}");
        assert!(fx.iter().any(|e| matches!(e, Effect::WakeAfter(_))));
        // 200 ms later its title arrives: it floats, the others never moved.
        let fx =
            snap_titled(&mut r, vec![WindowInfo { title: "Sign in - Accounts".into(), ..untitled(12) }], at_ms(200));
        let id = r.model.by_native[&(1, 12)];
        assert_eq!(r.model.windows[&id].effective_class(), Class::Float);
        assert!(writes(&fx).iter().all(|(n, _)| *n == 12 || *n == 0), "{fx:?}");
        let note = format!("window {} of app1: Float by on-window-detected[0]", id.0);
        assert!(fx.contains(&Effect::Log(note)), "the log says what the rule did: {fx:?}");
        // A normal page that never gets a title in time is tiled after the wait.
        snap_titled(&mut r, vec![untitled(13)], at_ms(300));
        assert_eq!(tiled(&r).len(), 2);
        let fx = r.handle_at(Input::Tick, at_ms(1900));
        assert_eq!(tiled(&r).len(), 3, "{fx:?}");
    }

    #[test]
    fn binding_modes_switch_the_key_table() {
        let mut r = tiling();
        let fx = cmd(&mut r, "mode service");
        let Some(Effect::Hotkeys(Some(table))) = fx.iter().find(|e| matches!(e, Effect::Hotkeys(_))) else {
            panic!("{fx:?}")
        };
        assert_eq!(table.find(53, 0).map(<[Command]>::len), Some(2), "esc reloads and returns to main");
        assert!(r.run(&crate::command::parse("mode nowhere").unwrap()).0.is_err());
    }

    #[test]
    fn trigger_binding_runs_what_a_key_is_bound_to() {
        let mut r = tiling();
        let fx = cmd(&mut r, "trigger-binding alt-2");
        assert_eq!(r.tiling.focused_workspace, "2", "{fx:?}");
        assert!(
            r.run(&crate::command::parse("trigger-binding alt-q").unwrap()).0.unwrap_err().contains("nothing is bound")
        );
    }

    #[test]
    fn triggering_a_binding_with_reload_config_hands_it_to_the_daemon() {
        let mut r = tiling();
        let fx = cmd(&mut r, "trigger-binding esc --mode service");
        assert!(fx.contains(&Effect::RunCommand(Command::ReloadConfig)), "{fx:?}");
        assert_eq!(r.tiling.mode, "main");
        let mut r = tiling();
        r.set_config(Config::parse("after-startup-command = ['reload-config']").unwrap());
        r.run(&Command::Enable(crate::command::Toggle::Off)).0.unwrap();
        let (result, fx) = r.run(&Command::Enable(crate::command::Toggle::On));
        result.unwrap();
        assert!(fx.contains(&Effect::RunCommand(Command::ReloadConfig)));
    }

    #[test]
    fn the_scratchpad_sends_and_summons_a_window() {
        let mut r = tiling();
        cmd(&mut r, "scratchpad");
        assert_eq!(r.tiling.workspace_of(WindowId(2)), Some(crate::tiling::SCRATCHPAD));
        snap_frames(&mut r, &[(10, SCREEN), (11, parked(600.0, 800.0))], 10);
        let fx = cmd(&mut r, "scratchpad");
        assert_eq!(r.tiling.workspace_of(WindowId(2)), Some("1"));
        assert!(fx.contains(&Effect::Focus { pid: 1, native_id: 11 }));
        assert!(writes(&fx).contains(&(11, Rect::new(300.0, 0.0, 600.0, 800.0))), "centred: {fx:?}");
        cmd(&mut r, "scratchpad");
        assert_eq!(r.tiling.workspace_of(WindowId(2)), Some(crate::tiling::SCRATCHPAD));
    }

    #[test]
    fn close_all_but_current_and_shell_commands() {
        let mut r = tiling();
        let fx = cmd(&mut r, "close-all-windows-but-current");
        assert_eq!(
            fx.iter().filter(|e| matches!(e, Effect::Close { .. })).collect::<Vec<_>>(),
            vec![&Effect::Close { pid: 1, native_id: 10 }]
        );
        let fx = cmd(&mut r, "volume set 0");
        assert!(fx.iter().any(|e| matches!(e, Effect::Spawn { args, .. } if args[0] == "/usr/bin/osascript")));
    }

    #[test]
    fn excluded_apps_pause_the_bindings() {
        let mut r = tiling();
        r.set_config(Config::parse("exclude-bindings-for-apps = ['com.example.app2']").unwrap());
        r.handle(Input::AppLaunched(app(2, AppPolicy::Regular)));
        let fx = r.handle(Input::AppActivated(2));
        assert!(fx.contains(&Effect::BindingsPaused(true)));
        let fx = r.handle(Input::AppActivated(1));
        assert!(fx.contains(&Effect::BindingsPaused(false)));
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

    #[test]
    fn an_empty_workspace_shown_on_purpose_stays_shown() {
        let mut r = tiling();
        let t = |ms| Instant::now() + std::time::Duration::from_millis(ms);
        r.run_at(&crate::command::parse("workspace 5").unwrap(), t(100)).0.unwrap();
        assert_eq!(r.tiling.focused_workspace, "5");
        let away = parked(600.0, 800.0);
        // macOS keeps focus on window 11, now parked. Later inputs (a click,
        // a snapshot, any command) leave workspace 5 shown.
        let fx = r.handle_at(Input::MouseDown, t(1200));
        assert!(writes(&fx).is_empty(), "{fx:?}");
        snap_at(&mut r, &[(11, away), (10, away)], 11, false, t(1300));
        r.run_at(&crate::command::parse("mode main").unwrap(), t(1400)).0.unwrap();
        assert_eq!(r.tiling.focused_workspace, "5");
        // A real change (Command-Tab to window 10) still shows its workspace.
        snap_at(&mut r, &[(11, away), (10, away)], 10, false, t(1500));
        r.handle_at(Input::Tick, t(1700));
        assert_eq!(r.tiling.focused_workspace, "1");
    }

    #[test]
    fn switching_off_brings_back_a_window_whose_park_write_is_still_queued() {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace 2");
        // The app has not carried out the park yet: it still reports 11 on screen.
        let (_, fx) = r.run(&Command::Enable(crate::command::Toggle::Off));
        assert!(writes(&fx).contains(&(11, Rect::new(50.0, 100.0, 300.0, 300.0))), "{fx:?}");
    }

    #[test]
    fn switching_tiling_off_and_on_keeps_each_window_on_its_workspace() {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace 2");
        r.run(&Command::Enable(crate::command::Toggle::Off)).0.unwrap();
        r.run(&Command::Enable(crate::command::Toggle::On)).0.unwrap();
        assert_eq!(r.tiling.workspace_of(WindowId(2)), Some("2"));
        assert_eq!(r.tiling.workspace_of(WindowId(1)), Some("1"));
    }

    #[test]
    fn a_display_keeps_its_workspace_while_asleep_or_unplugged() {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace 2");
        cmd(&mut r, "workspace 2");
        // Displays asleep: no screen reported; nothing changes.
        r.handle(Input::Screens(Vec::new()));
        assert_eq!(r.tiling.monitors.len(), 1);
        assert_eq!(r.tiling.monitors[0].workspace, "2");
        // Unplugged for another display, then back: it shows workspace 2 again.
        r.handle(Input::Screens(vec![screen(2, SCREEN)]));
        r.handle(Input::Screens(vec![screen(1, SCREEN)]));
        assert_eq!(r.tiling.monitors[0].workspace, "2");
    }

    #[test]
    fn a_window_command_on_a_minimized_window_never_crashes() {
        let mut r = tiling();
        cmd(&mut r, "move-node-to-workspace 3");
        let minimized = WindowInfo { minimized: true, frame: Some(parked(300.0, 300.0)), ..win(11) };
        r.handle(Input::Snapshot {
            pid: 1,
            result: Ok(AppSnapshot {
                windows: vec![WindowInfo { frame: Some(SCREEN), ..win(10) }, minimized],
                focused: Some(10),
                ..Default::default()
            }),
        });
        assert!(r.tiling.workspaces.contains_key("3"), "its workspace stays while it is minimized");
        for line in ["layout tiling", "focus left", "close-all-windows-but-current"] {
            let _ = r.run_on(&crate::command::parse(line).unwrap(), Instant::now(), Some(WindowId(2)));
        }
    }

    #[test]
    fn next_workspace_with_no_workspace_at_all_is_an_error() {
        let mut r = started();
        r.run(&Command::Enable(crate::command::Toggle::On)).0.unwrap();
        r.tiling.workspaces.clear();
        assert!(r.run(&crate::command::parse("workspace next --wrap-around").unwrap()).0.is_err());
    }

    #[test]
    fn losing_the_accessibility_permission_stops_tiling_and_says_so() {
        let mut r = tiling();
        let fx = r.handle(Input::Trusted(false));
        assert!(!r.tiling.enabled);
        assert!(!r.problems().is_empty());
        assert!(fx.iter().any(|e| matches!(e, Effect::MenuBar(Some(m)) if !m.problems.is_empty())), "{fx:?}");
        r.handle(Input::Trusted(true));
        assert!(r.problems().is_empty());
    }

    #[test]
    fn an_app_whose_first_scan_fails_does_not_hold_up_the_start() {
        let mut r = started();
        r.handle(Input::Snapshot { pid: 1, result: Err(ScanError::Other("no windows attribute".into())) });
        assert_ne!(r.model.apps[&1].state, AppState::Scanning);
    }

    #[test]
    fn titles_can_be_kept_from_clients() {
        let mut r = tiling();
        let config = Config::parse("config-version = 1\ncommand-line-titles = false\n").unwrap();
        r.set_config(config);
        let line = r.answer(&Request::ListWindows).unwrap();
        assert!(!line.contains("window 1"), "{line}");
    }

    #[test]
    fn a_window_sent_to_a_workspace_is_the_one_seen_there_and_floats_stay_on_top() {
        let mut r = tiling();
        let half = Rect::new(0.0, 0.0, 600.0, 800.0);
        let all = [(10, half), (11, half), (12, half)];
        // Workspace 2 gets its own tiled window, 12.
        cmd(&mut r, "workspace 2");
        snap_frames(&mut r, &all, 12);
        assert_eq!(r.tiling.workspace_of(r.model.by_native[&(1, 12)]), Some("2"));
        // Back on 1, window 11 is floated and sent to 2.
        cmd(&mut r, "workspace 1");
        snap_frames(&mut r, &all, 11);
        cmd(&mut r, "layout floating");
        cmd(&mut r, "move-node-to-workspace 2");
        snap_frames(&mut r, &all, 10);
        // Going to 2 shows the window just sent there, not 12.
        let fx = cmd(&mut r, "workspace 2");
        assert!(fx.contains(&Effect::Focus { pid: 1, native_id: 11 }), "{fx:?}");
        snap_frames(&mut r, &all, 11);

        // Later 12 is used, and the owner leaves and comes back: 12 gets
        // focus, and once macOS confirms it, the floating 11 is raised above
        // it without taking focus.
        snap_frames(&mut r, &all, 12);
        cmd(&mut r, "workspace 1");
        snap_frames(&mut r, &all, 10);
        let fx = cmd(&mut r, "workspace 2");
        assert!(fx.contains(&Effect::Focus { pid: 1, native_id: 12 }), "{fx:?}");
        assert!(!fx.iter().any(|e| matches!(e, Effect::Raise { .. })), "not before the focus is confirmed");
        let fx = snap_frames(&mut r, &all, 12);
        assert!(fx.contains(&Effect::Raise { pid: 1, native_id: 11 }), "{fx:?}");
        assert!(!fx.iter().any(|e| matches!(e, Effect::Focus { .. })), "{fx:?}");
        // Only once: clicking 12 again later raises nothing.
        snap_frames(&mut r, &all, 11);
        let fx = snap_frames(&mut r, &all, 12);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Raise { .. })), "{fx:?}");
    }

    #[test]
    fn a_new_window_that_gets_its_fullscreen_button_late_is_tiled() {
        let mut r = tiling();
        let t0 = Instant::now();
        let frame = Rect::new(0.0, 0.0, 600.0, 800.0);
        let snap_with = |r: &mut Reactor, button: bool, at: Instant| {
            let mut windows: Vec<WindowInfo> =
                [10, 11].iter().map(|n| WindowInfo { frame: Some(frame), ..win(*n) }).collect();
            windows.push(WindowInfo { frame: Some(frame), fullscreen_button: button, ..win(12) });
            r.handle_at(
                Input::Snapshot {
                    pid: 1,
                    result: Ok(AppSnapshot { windows, focused: Some(12), ..Default::default() }),
                },
                at,
            )
        };
        // Like a Chromium browser: the window appears before its buttons.
        snap_with(&mut r, false, t0);
        let id = r.model.by_native[&(1, 12)];
        assert_eq!(r.model.windows[&id].class, Class::Float);
        snap_with(&mut r, true, t0 + std::time::Duration::from_secs(3));
        assert_eq!(r.model.windows[&id].class, Class::Tile);
        assert!(tiled(&r).contains(&id));

        // A window still without the button after the wait stays floating
        // for good.
        let mut windows: Vec<WindowInfo> =
            [10, 11, 12].iter().map(|n| WindowInfo { frame: Some(frame), ..win(*n) }).collect();
        windows.push(WindowInfo { frame: Some(frame), fullscreen_button: false, ..win(13) });
        let snap13 = |windows: Vec<WindowInfo>| Input::Snapshot {
            pid: 1,
            result: Ok(AppSnapshot { windows, focused: Some(13), ..Default::default() }),
        };
        r.handle_at(snap13(windows.clone()), t0);
        r.handle_at(snap13(windows.clone()), t0 + std::time::Duration::from_secs(11));
        windows[3].fullscreen_button = true;
        r.handle_at(snap13(windows), t0 + std::time::Duration::from_secs(12));
        assert_eq!(r.model.windows[&r.model.by_native[&(1, 13)]].class, Class::Float);
    }

    #[test]
    fn the_menu_bar_marks_a_tiled_or_floating_focused_window() {
        let mut r = tiling();
        let state = r.tiling.menu_state(&r.model);
        assert_eq!(state.window, Some(Class::Tile));
        assert_eq!(state.title(), "1 ⊞");
        cmd(&mut r, "layout floating");
        let state = r.tiling.menu_state(&r.model);
        assert_eq!(state.window, Some(Class::Float));
        assert_eq!(state.title(), "1 ❐");
        let other_mode = crate::tiling::MenuState { mode: "service".into(), problems: vec!["x".into()], ..state };
        assert_eq!(other_mode.title(), "1 ❐ · service !");
        let off = crate::tiling::MenuState { enabled: false, problems: Vec::new(), ..other_mode };
        assert_eq!(off.title(), "Fract off");
    }
}
