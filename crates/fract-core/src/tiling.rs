//! Workspaces, monitors and the frames of every managed window.
//!
//! Every managed window (classified tile or float) belongs to one workspace.
//! Each monitor shows one workspace; the windows of the others are parked just
//! past a corner of their monitor, as AeroSpace does, because moving windows
//! between native Spaces needs private APIs that break between macOS versions.
//!
//! Frames are written only when a window's target changes, or on a "repair"
//! pass (mouse button released, screen changed, tiling switched on). A move or
//! resize reported by an app never causes a write by itself, so an app that
//! answers every write with a slightly different frame cannot start a loop
//! (AeroSpace issue 2407). A window that keeps refusing its frame is retried
//! at most `MAX_ATTEMPTS` times, then left as the app wants it.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::classify::Class;
use crate::command::{Command, LayoutArg, MonitorTarget, MouseTarget, Volume, WorkspaceTarget};
use crate::config::{Config, MonitorPattern, WindowRule, rule_outcome};
use crate::ipc::{Event, MonitorView, WorkspaceView};
use crate::layout::{Amount, ContainerLayout, Dimension, Direction, Layout, Orientation, SavedNode};
use crate::model::{Model, Rect, Window, WindowId};
use crate::reactor::Effect;

const MAX_ATTEMPTS: u8 = 3;

/// How long a focus change Fract asked for may take to show up in macOS's
/// reports. Until then, reports of other windows are stale and ignored; after
/// that, Fract believes macOS again.
const PENDING_FOCUS_TIMEOUT: Duration = Duration::from_millis(500);

/// How long a new window of an app with title rules may wait for its title
/// before the rules run anyway. Browsers name a new window "Untitled" first
/// and set the real title some 100 to 300 ms later (AeroSpace cannot wait,
/// which is why its users float every browser window and fix it in scripts).
const TITLE_WAIT: Duration = Duration::from_millis(1500);

/// How long a switch to a hidden workspace caused by macOS focus waits, in
/// case it is macOS reacting to the frontmost app quitting (its quit can be
/// reported after the next app's activation).
const SHOW_DELAY: Duration = Duration::from_millis(100);
/// How long after Fract replaces a focus request an app may still carry out
/// the old one (it was busy, Finder after a close for one) without that
/// counting as the owner's choice.
const STALE_FOCUS: Duration = Duration::from_millis(500);

/// How long after the mouse button is released the window's frame is read,
/// so the app's last move report is in.
const DRAG_SETTLE: Duration = Duration::from_millis(150);

/// The hidden workspace that holds scratchpad windows.
pub const SCRATCHPAD: &str = "scratchpad";

/// What the menu bar shows: the focused workspace (and the binding mode when
/// it is not the main one), and the workspaces to pick from.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuState {
    pub enabled: bool,
    pub workspace: String,
    pub mode: String,
    pub workspaces: Vec<MenuWorkspace>,
    /// Problems the owner should know about (set by the reactor).
    pub problems: Vec<String>,
    /// How the focused window is placed: `Tile` (in the layout) or `Float`;
    /// `None` when the focused window is not one Fract places.
    pub window: Option<Class>,
}

/// Shown after the workspace name for a tiled focused window.
pub const TILED_MARK: &str = "⊞";
/// Shown after the workspace name for a floating focused window.
pub const FLOATING_MARK: &str = "❐";

impl MenuState {
    /// The menu bar text: the workspace, a mark for how the focused window is
    /// placed, the binding mode when it is not the main one, and "!" when the
    /// menu lists a problem.
    pub fn title(&self) -> String {
        if !self.enabled {
            return if self.problems.is_empty() { "Fract off".into() } else { "Fract off !".into() };
        }
        let mut title = self.workspace.clone();
        match self.window {
            Some(Class::Tile) => title = format!("{title} {TILED_MARK}"),
            Some(Class::Float) => title = format!("{title} {FLOATING_MARK}"),
            _ => {}
        }
        if self.mode != "main" {
            title = format!("{title} · {}", self.mode);
        }
        if !self.problems.is_empty() {
            title.push_str(" !");
        }
        title
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MenuWorkspace {
    pub name: String,
    pub focused: bool,
    pub visible: bool,
    pub windows: usize,
}

/// A window's workspace, remembered by app and title, so windows find their
/// workspaces again after the Mac restarts (process ids do not survive that).
/// The title is kept only as a hash: the file never holds mail subjects,
/// document names or private browsing titles.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SessionHint {
    pub bundle_id: String,
    pub title_hash: u64,
    pub workspace: String,
    /// Higher is more recent; the oldest hints are dropped first.
    pub seq: u64,
}

/// The hints file (`hints.json`), kept apart from the state file: merged
/// rather than rebuilt, so apps quitting at logout do not erase it, and not
/// deleted when tiling stops.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HintStore {
    /// The boot the hints were written in (filled in by the daemon).
    pub boot_time: Option<u64>,
    /// A random value mixed into every title hash, so a hash cannot be
    /// checked against guessed titles without it. Made once per install.
    #[serde(default)]
    pub salt: u64,
    pub hints: Vec<SessionHint>,
    /// The whole layout when tiling last stopped, by process id and window
    /// number (no titles). A start in the same boot (after a quit or an
    /// upgrade of Fract) rebuilds it exactly; titles change too often to
    /// find every window by them.
    #[serde(default)]
    pub layout: Option<Journal>,
    /// Each app's workspace, by bundle id: where its most recently focused
    /// window was. A launched app's first window goes there.
    #[serde(default)]
    pub apps: BTreeMap<String, String>,
}

impl HintStore {
    /// The hash of a title with this store's salt.
    pub fn title_hash(&self, title: &str) -> u64 {
        title_hash(self.salt, title)
    }

    /// Makes sure the store has a salt. Hints from a store without one
    /// cannot be matched any more and are dropped.
    pub fn ensure_salt(&mut self) {
        if self.salt == 0 {
            use std::hash::{BuildHasher, Hasher};
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(std::process::id().into());
            self.salt = h.finish().max(1);
            self.hints.clear();
        }
    }
}

/// How many hints are kept.
const MAX_HINTS: usize = 300;

/// How long after an app's launch its windows count as the launch's (Edge
/// showed its second one 10.4 s after its launch).
const LAUNCH_WINDOW: Duration = Duration::from_secs(20);

/// How often the hints file is written at most while tiling runs.
const HINTS_EVERY: Duration = Duration::from_secs(60);

/// A stable 64-bit hash of a salted title (FNV-1a), so hints match titles
/// without storing them.
pub fn title_hash(salt: u64, title: &str) -> u64 {
    salt.to_le_bytes()
        .into_iter()
        .chain(title.bytes())
        .fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// A screen as macOS reports it, in Accessibility coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Screen {
    /// The display id (`CGDirectDisplayID`).
    pub id: u32,
    pub name: String,
    pub frame: Rect,
    /// Without the menu bar and the Dock.
    pub visible: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub screen: Screen,
    pub main: bool,
    /// The workspace it shows.
    pub workspace: String,
}

#[derive(Clone, Debug, Default)]
pub struct Workspace {
    pub layout: Layout,
    pub floating: Vec<WindowId>,
    /// Windows by most recent focus, most recent first.
    pub mru: Vec<WindowId>,
    /// The monitor it was last shown on, so it parks and returns there.
    pub monitor: Option<u32>,
}

impl Workspace {
    fn forget(&mut self, id: WindowId) {
        self.layout.remove(id);
        self.floating.retain(|w| *w != id);
        self.mru.retain(|w| *w != id);
    }

    fn touch(&mut self, id: WindowId) {
        self.mru.retain(|w| *w != id);
        self.mru.insert(0, id);
    }

    fn is_empty(&self) -> bool {
        self.layout.is_empty() && self.floating.is_empty()
    }

    fn windows(&self) -> Vec<WindowId> {
        let mut all = self.layout.windows();
        all.extend(self.floating.iter().copied());
        all
    }

    /// The most recently focused window, tiled ones first when asked.
    fn recent(&self, tiled_only: bool) -> Option<WindowId> {
        self.mru.iter().copied().find(|id| !tiled_only || self.layout.contains(*id)).or_else(|| {
            let all = self.windows();
            if tiled_only { self.layout.windows().first().copied() } else { all.first().copied() }
        })
    }
}

/// What the state file keeps, so a crash or `kill -9` loses no windows:
/// workspace membership, layouts and the frames of parked floating windows,
/// with windows named by process id and macOS window number.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Journal {
    pub version: u32,
    pub focused_workspace: String,
    /// Monitor id to the workspace it shows.
    pub monitors: BTreeMap<u32, String>,
    pub workspaces: BTreeMap<String, JournalWorkspace>,
    /// Frames to give back to floating windows when they are shown again.
    pub saved_frames: Vec<SavedFrame>,
    pub sticky: Vec<(i32, u32)>,
    /// Windows no app listed as the screen went away (locked, or behind a
    /// fullscreen window), and their workspaces.
    #[serde(default)]
    pub lost: Vec<(i32, u32, String)>,
    /// When the Mac started (seconds since 1970), filled in by the daemon:
    /// process ids repeat after a restart, so a file from an earlier boot
    /// must not be trusted.
    #[serde(default)]
    pub boot_time: Option<u64>,
}

impl Journal {
    /// The windows this file says Fract had parked: those of workspaces no
    /// monitor showed.
    pub fn parked_windows(&self) -> HashSet<(i32, u32)> {
        let shown: HashSet<&String> = self.monitors.values().collect();
        let sticky: HashSet<&(i32, u32)> = self.sticky.iter().collect();
        self.workspaces
            .iter()
            .filter(|(name, _)| !shown.contains(name))
            .flat_map(|(_, w)| w.layout.windows().into_iter().chain(w.floating.iter().copied()))
            .filter(|key| !sticky.contains(key))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct JournalWorkspace {
    pub layout: SavedNode,
    pub floating: Vec<(i32, u32)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SavedFrame {
    pub pid: i32,
    pub native_id: u32,
    pub frame: Rect,
}

struct FrameState {
    target: Rect,
    /// Writes since the window last matched its target.
    attempts: u8,
}

pub struct Tiling {
    pub enabled: bool,
    pub config: Config,
    /// Left to right; the main monitor is marked.
    pub monitors: Vec<Monitor>,
    /// The workspace each display showed last, kept while a display is
    /// unplugged, so it shows the same one when it comes back.
    last_shown: HashMap<u32, String>,
    pub workspaces: BTreeMap<String, Workspace>,
    /// The workspace each managed window belongs to.
    home: HashMap<WindowId, String>,
    pub focused_workspace: String,
    previous_workspace: Option<String>,
    /// The active binding mode.
    pub mode: String,
    /// A focus change Fract asked for (`None`: "no window", after switching to
    /// an empty workspace), and when.
    pending_focus: Option<(Option<WindowId>, Instant)>,
    /// The window Fract last asked macOS to focus.
    requested: Option<WindowId>,
    /// A workspace just shown with a tiled window focused: once macOS
    /// confirms that focus, its floating windows are brought above the tiled
    /// ones, or a full-size tiled window would hide them.
    raise_floats: Option<String>,
    /// A focus request Fract replaced with a newer one, and when.
    superseded: Option<(WindowId, Instant)>,
    /// Fract chose "no window" on purpose (an empty workspace was shown):
    /// the window macOS kept focused then, now parked. Only a different
    /// focus is a real change; that one never brings its workspace back.
    empty_by_choice: Option<Option<WindowId>>,
    /// The window macOS had focused before the input being handled (set by
    /// the reactor), to tell when the focused window closed.
    pub mac_focus_before: Option<WindowId>,
    /// macOS focused a window on a hidden workspace: shown after
    /// `SHOW_DELAY` unless the app the owner was in quits meanwhile (then
    /// it was macOS's reaction to the quit). With the window focused before.
    deferred_show: Option<(WindowId, Option<WindowId>, Instant)>,
    /// The focused window and its frame when the mouse button went down.
    press: Option<(WindowId, Rect)>,
    /// A button release to look at once the app has reported the window's
    /// final frame: the window, its frame at the press, when released.
    pending_drag: Option<(WindowId, Rect, Instant)>,
    /// The focused window was closed (or its app quit) on this workspace.
    closed_focus: Option<String>,
    frames: HashMap<WindowId, FrameState>,
    /// Where floating windows were before they were parked.
    saved: HashMap<WindowId, Rect>,
    /// Where each window was when Fract took it over: a window hidden on
    /// another workspace goes back there when tiling stops.
    before: HashMap<WindowId, Rect>,
    sticky: HashSet<WindowId>,
    /// The scratchpad window currently shown, if any.
    summoned: Option<WindowId>,
    /// Tiling is being switched on: windows already on screen stay on the
    /// workspace of the monitor they are on.
    starting: bool,
    /// A state file to restore from at the next start.
    pub restore_from: Option<Journal>,
    /// The time of the input being handled (set by the reactor).
    pub now: Instant,
    /// New windows waiting for their title, since when.
    waiting_for_title: HashMap<WindowId, Instant>,
    /// Log lines about window rules applied to new windows, for the reactor.
    notes: Vec<String>,
    /// A wake-up already asked for, so the waiting windows are placed in time.
    wake_at: Option<Instant>,
    /// Recently focused windows, most recent first (for focus-back-and-forth).
    history: Vec<WindowId>,
    /// Commands from callbacks (on-focus-changed, after-startup-command),
    /// run by the reactor once the current input is handled.
    pub callbacks: Vec<Command>,
    /// Workspaces by app and title from before a restart of the Mac.
    session_hints: HashMap<(String, u64), String>,
    /// All remembered hints (loaded and saved by the daemon).
    pub hint_store: HintStore,
    /// For automated tests: manage only the windows of these processes and
    /// leave every other window alone (`fract daemon --only-pid <pid>`).
    pub only_pids: Option<HashSet<i32>>,
    hints_saved_at: Option<Instant>,
    /// Apps launched or brought to the front lately that have shown no window
    /// yet, with when.
    launches: HashMap<i32, Instant>,
    /// Apps that started lately, with when: all the windows they open at
    /// first are the ones they had.
    started: HashMap<i32, Instant>,
    /// New windows that are an old one back (lost as the screen locked or a
    /// window went fullscreen), and
    /// the workspace that one was on. Taken when the window is placed.
    returning: HashMap<WindowId, String>,
    /// Process id, macOS window number and workspace of the windows the
    /// reactor expects back, for the state file and the saved layout.
    pub lost: Vec<(i32, u32, String)>,
    /// The apps' workspaces in the hint store changed since the last save.
    hints_dirty: bool,
    last_journal: Option<Option<Journal>>,
    last_views: Option<Vec<WorkspaceView>>,
}

/// Workspace names in AeroSpace's order: numbers by value first, then the rest.
pub fn name_order(a: &str, b: &str) -> Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

fn center(r: &Rect) -> (f64, f64) {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

fn contains_point(r: &Rect, (x, y): (f64, f64)) -> bool {
    x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}

fn intersects(a: &Rect, b: &Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// A rectangle of the given size centred in `area`, no bigger than it.
fn centered(area: &Rect, width: f64, height: f64) -> Rect {
    let (w, h) = (width.min(area.width), height.min(area.height));
    Rect::new((area.x + (area.width - w) / 2.0).round(), (area.y + (area.height - h) / 2.0).round(), w, h)
}

impl Tiling {
    pub fn new(config: Config) -> Tiling {
        Tiling {
            enabled: false,
            config,
            monitors: Vec::new(),
            last_shown: HashMap::new(),
            workspaces: BTreeMap::new(),
            home: HashMap::new(),
            focused_workspace: "1".into(),
            previous_workspace: None,
            mode: "main".into(),
            pending_focus: None,
            requested: None,
            raise_floats: None,
            superseded: None,
            empty_by_choice: None,
            mac_focus_before: None,
            deferred_show: None,
            press: None,
            pending_drag: None,
            closed_focus: None,
            frames: HashMap::new(),
            saved: HashMap::new(),
            before: HashMap::new(),
            sticky: HashSet::new(),
            summoned: None,
            starting: false,
            restore_from: None,
            now: Instant::now(),
            waiting_for_title: HashMap::new(),
            notes: Vec::new(),
            wake_at: None,
            history: Vec::new(),
            callbacks: Vec::new(),
            session_hints: HashMap::new(),
            hint_store: HintStore::default(),
            only_pids: None,
            hints_saved_at: None,
            launches: HashMap::new(),
            started: HashMap::new(),
            returning: HashMap::new(),
            lost: Vec::new(),
            hints_dirty: false,
            last_journal: None,
            last_views: None,
        }
    }

    pub fn hotkeys(&self) -> Effect {
        Effect::Hotkeys(self.enabled.then(|| Arc::new(self.config.bindings(&self.mode).clone())))
    }

    // ---- monitors -------------------------------------------------------

    fn visible(&self, ws: &str) -> bool {
        self.monitors.iter().any(|m| m.workspace == ws)
    }

    fn monitor_of_workspace(&self, ws: &str) -> Option<usize> {
        self.monitors.iter().position(|m| m.workspace == ws)
    }

    pub fn focused_monitor(&self) -> Option<usize> {
        self.monitor_of_workspace(&self.focused_workspace).or(if self.monitors.is_empty() { None } else { Some(0) })
    }

    /// The monitor a forced assignment puts this workspace on, if any.
    fn assigned_monitor(&self, ws: &str) -> Option<usize> {
        let patterns = self.config.workspace_monitors.get(ws)?;
        patterns.iter().find_map(|p| match p {
            MonitorPattern::Main => self.monitors.iter().position(|m| m.main),
            MonitorPattern::Secondary => self.monitors.iter().position(|m| !m.main),
            MonitorPattern::Index(n) => (*n <= self.monitors.len()).then(|| n - 1),
            MonitorPattern::Name(r) => self.monitors.iter().position(|m| r.is_match(&m.screen.name)),
        })
    }

    /// The smallest numbered workspace name that no monitor shows and that
    /// is not forced onto another monitor.
    fn free_workspace_name(&self, for_monitor: usize) -> String {
        (1..)
            .map(|n| n.to_string())
            .find(|n| {
                !self.visible(n)
                    && self.assigned_monitor(n).is_none_or(|m| m == for_monitor)
                    && self.workspaces.get(n).is_none_or(|w| w.is_empty() || w.monitor.is_none())
            })
            .expect("names never run out")
    }

    /// Takes in the screens: keeps each known monitor's workspace, gives new
    /// monitors one, and leaves the workspaces of unplugged monitors hidden
    /// (their windows park, and come back when the monitor does).
    pub fn set_screens(&mut self, screens: Vec<Screen>) {
        for m in &self.monitors {
            self.last_shown.insert(m.screen.id, m.workspace.clone());
        }
        let old = self.last_shown.clone();
        let mut monitors: Vec<Monitor> = screens
            .into_iter()
            .enumerate()
            .map(|(i, screen)| Monitor { main: i == 0, workspace: String::new(), screen })
            .collect();
        monitors.sort_by(|a, b| {
            a.screen.frame.x.total_cmp(&b.screen.frame.x).then(a.screen.frame.y.total_cmp(&b.screen.frame.y))
        });
        self.monitors = monitors;
        for i in 0..self.monitors.len() {
            let id = self.monitors[i].screen.id;
            // The workspace it showed before, or one that last lived on it.
            let ws = old.get(&id).cloned().or_else(|| {
                let mut names: Vec<&String> = self
                    .workspaces
                    .iter()
                    .filter(|(n, w)| w.monitor == Some(id) && !self.visible(n))
                    .map(|(n, _)| n)
                    .collect();
                names.sort_by(|a, b| name_order(a, b));
                names.first().map(|n| n.to_string())
            });
            let ws = match ws {
                Some(ws) if !self.visible(&ws) => ws,
                _ => self.free_workspace_name(i),
            };
            self.monitors[i].workspace = ws.clone();
            self.workspace_mut(&ws).monitor = Some(id);
        }
        if !self.monitors.is_empty() && !self.visible(&self.focused_workspace) {
            self.focused_workspace = self.monitors[0].workspace.clone();
        }
    }

    fn workspace_mut(&mut self, name: &str) -> &mut Workspace {
        if !self.workspaces.contains_key(name) {
            let area = self
                .assigned_monitor(name)
                .or(self.focused_monitor())
                .and_then(|i| self.monitors.get(i))
                .map(|m| m.screen.visible);
            let orientation = self.config.default_root_orientation.unwrap_or(match area {
                Some(a) if a.height > a.width => Orientation::Vertical,
                _ => Orientation::Horizontal,
            });
            self.workspaces.insert(
                name.to_string(),
                Workspace { layout: Layout::new(orientation, self.config.default_root_layout), ..Default::default() },
            );
        }
        self.workspaces.get_mut(name).expect("just inserted")
    }

    /// Drops workspaces that are empty and not shown.
    fn collect_garbage(&mut self) {
        let mut keep: HashSet<String> = self.monitors.iter().map(|m| m.workspace.clone()).collect();
        keep.extend(self.config.persistent_workspaces.iter().cloned());
        // A minimized window, or one of a hidden app, is in no layout but
        // still belongs to its workspace.
        keep.extend(self.home.values().cloned());
        let focused = self.focused_workspace.clone();
        self.workspaces.retain(|name, w| !w.is_empty() || keep.contains(name) || *name == focused);
    }

    // ---- starting and stopping -------------------------------------------

    pub fn start(&mut self, model: &mut Model, fx: &mut Vec<Effect>) {
        self.enabled = true;
        self.workspaces.clear();
        self.home.clear();
        self.frames.clear();
        self.saved.clear();
        self.before.clear();
        self.sticky.clear();
        self.summoned = None;
        self.pending_focus = None;
        self.requested = None;
        self.superseded = None;
        self.empty_by_choice = None;
        self.last_views = None;
        self.mode = "main".into();
        let screens: Vec<Screen> = self.monitors.drain(..).map(|m| m.screen).collect();
        // Monitors keep no workspace from a previous session...
        self.set_screens(screens);
        // ...unless the state file says otherwise.
        if let Some(journal) = self.restore_from.take() {
            self.restore(model, &journal);
            // Windows put back on their workspaces are still where the user
            // left them while tiling was off.
            for id in self.home.keys() {
                if let Some(f) = model.windows.get(id).and_then(|w| w.info.frame)
                    && self.on_screen(&f)
                {
                    self.before.insert(*id, f);
                }
            }
        }
        for ws in self.config.persistent_workspaces.clone() {
            self.workspace_mut(&ws);
        }
        self.starting = true;
        self.sync(model);
        self.starting = false;
        // An app that listed no window yet may only be slow (just unlocked):
        // the windows it shows soon are ones it had, as after its launch.
        let shown: HashSet<i32> = self.home.keys().filter_map(|id| Some(model.windows.get(id)?.pid)).collect();
        for pid in model.apps.keys().filter(|pid| !shown.contains(pid)) {
            self.app_launched(*pid, true, self.now);
        }
        self.session_hints.clear();
        self.callbacks.extend(self.config.after_startup_command.iter().cloned());
        if let Some(id) = model.focused_window().filter(|id| self.home.contains_key(id)) {
            let ws = self.home[&id].clone();
            // A restored layout can put the focused window on a hidden
            // workspace; show it rather than park the window in use.
            self.show(&ws, fx);
            self.focused_workspace = ws.clone();
            self.workspace_mut(&ws).touch(id);
            self.history = vec![id];
        }
        self.apply(model, true, fx);
        fx.push(self.hotkeys());
    }

    /// The next start puts windows on the workspaces the hints remember. In
    /// the same boot, the saved layout comes back whole: process ids and
    /// window numbers still name the same windows.
    pub fn use_hints_at_next_start(&mut self, same_boot: bool) {
        let layout = self.hint_store.layout.take();
        if same_boot && self.restore_from.is_none() {
            self.restore_from = layout;
        }
        let mut hints: Vec<&SessionHint> = self.hint_store.hints.iter().collect();
        hints.sort_by_key(|h| h.seq); // the most recent wins
        self.session_hints =
            hints.into_iter().map(|h| ((h.bundle_id.clone(), h.title_hash), h.workspace.clone())).collect();
    }

    /// Takes every managed window's workspace into the hint store. Returns
    /// true when anything changed.
    fn record_hints(&mut self, model: &Model) -> bool {
        self.hint_store.ensure_salt();
        let mut changed = false;
        let mut seq = self.hint_store.hints.iter().map(|h| h.seq).max().unwrap_or(0);
        for (id, ws) in &self.home {
            if ws == SCRATCHPAD {
                continue;
            }
            let Some(w) = model.windows.get(id) else { continue };
            let Some(bundle_id) = model.apps.get(&w.pid).and_then(|a| a.info.bundle_id.clone()) else { continue };
            if w.info.title.is_empty() {
                continue;
            }
            let hash = self.hint_store.title_hash(&w.info.title);
            match self.hint_store.hints.iter_mut().find(|h| h.bundle_id == bundle_id && h.title_hash == hash) {
                Some(h) if h.workspace == *ws => {}
                Some(h) => {
                    seq += 1;
                    (h.workspace, h.seq) = (ws.clone(), seq);
                    changed = true;
                }
                None => {
                    seq += 1;
                    self.hint_store.hints.push(SessionHint { bundle_id, title_hash: hash, workspace: ws.clone(), seq });
                    changed = true;
                }
            }
        }
        if self.hint_store.hints.len() > MAX_HINTS {
            self.hint_store.hints.sort_by_key(|h| std::cmp::Reverse(h.seq));
            self.hint_store.hints.truncate(MAX_HINTS);
        }
        changed
    }

    fn save_hints(&mut self, model: &Model, force: bool, fx: &mut Vec<Effect>) {
        let due = force || self.hints_saved_at.is_none_or(|at| self.now.duration_since(at) >= HINTS_EVERY);
        if due && (self.record_hints(model) | std::mem::take(&mut self.hints_dirty)) {
            self.hints_saved_at = Some(self.now);
            fx.push(Effect::SaveHints(self.hint_store.clone()));
        }
    }

    fn restore(&mut self, model: &mut Model, journal: &Journal) {
        let by_native = model.by_native.clone();
        let resolve = |pid: i32, native: u32| by_native.get(&(pid, native)).copied();
        for (name, saved) in &journal.workspaces {
            let mut layout = Layout::restore(&saved.layout, resolve);
            let mut floating: Vec<WindowId> = saved.floating.iter().filter_map(|(p, n)| resolve(*p, *n)).collect();
            // A window can live in one workspace only.
            for id in layout.windows() {
                if self.home.contains_key(&id) {
                    layout.remove(id);
                }
            }
            floating.retain(|id| !self.home.contains_key(id) && !layout.contains(*id));
            for id in layout.windows().into_iter().chain(floating.iter().copied()) {
                self.home.insert(id, name.clone());
                if let Some(window) = model.windows.get_mut(&id) {
                    // Keep the side it was on, whatever a rescan says now.
                    window.forced = Some(if floating.contains(&id) { Class::Float } else { Class::Tile });
                }
            }
            let ws = self.workspace_mut(name);
            ws.layout = layout;
            ws.floating = floating;
        }
        for saved in &journal.saved_frames {
            if let Some(id) = resolve(saved.pid, saved.native_id) {
                self.saved.insert(id, saved.frame);
            }
        }
        for (pid, native) in &journal.sticky {
            if let Some(id) = resolve(*pid, *native) {
                self.sticky.insert(id);
            }
        }
        for (pid, native, ws) in &journal.lost {
            if let Some(id) = resolve(*pid, *native) {
                self.place_returning(id, ws.clone());
            }
        }
        for m in 0..self.monitors.len() {
            if let Some(ws) = journal.monitors.get(&self.monitors[m].screen.id)
                && !self.visible(ws)
            {
                let id = self.monitors[m].screen.id;
                self.monitors[m].workspace = ws.clone();
                self.workspace_mut(ws).monitor = Some(id);
            }
        }
        if self.visible(&journal.focused_workspace) {
            self.focused_workspace = journal.focused_workspace.clone();
        }
    }

    /// Brings every parked window back onto a monitor, then forgets all
    /// workspaces. Used when tiling is switched off and when the daemon quits.
    pub fn stop(&mut self, model: &Model, fx: &mut Vec<Effect>) {
        // Switched on again in this session, or after Fract restarts:
        // windows go back to the workspaces they had, not all onto the one
        // shown.
        let journal = self.journal(model);
        self.record_hints(model);
        self.hint_store.layout = Some(journal.clone());
        self.hints_saved_at = Some(self.now);
        fx.push(Effect::SaveHints(self.hint_store.clone()));
        self.restore_from = Some(journal);
        let mut writes: BTreeMap<i32, Vec<(u32, Rect)>> = BTreeMap::new();
        let main = self.monitors.iter().find(|m| m.main).or(self.monitors.first()).map(|m| m.screen.visible);
        // Decided by where each window really is, not by workspace: a window
        // whose app was hidden while its workspace was shown again is still
        // in the corner. Hidden apps' windows are written too; Accessibility
        // moves them while hidden.
        for (id, ws) in &self.home {
            let Some(w) = model.windows.get(id) else { continue };
            let Some(f) = w.info.frame else { continue };
            // A park write the app has not carried out yet counts too: it
            // would land after this restore otherwise.
            let parking = self.frames.get(id).is_some_and(|s| !self.on_screen(&s.target));
            if w.info.minimized || w.info.fullscreen || (self.on_screen(&f) && !parking) {
                continue;
            }
            let Some(area) = self
                .workspaces
                .get(ws)
                .and_then(|w| w.monitor)
                .and_then(|mid| self.monitors.iter().find(|m| m.screen.id == mid).map(|m| m.screen.visible))
                .or(main)
            else {
                continue;
            };
            let frame = if self.on_screen(&f) {
                f // still where it was: it stays there
            } else {
                // Where it was before it was parked (floating) or before
                // Fract took it over, else the middle of its monitor.
                [self.saved.get(id), self.before.get(id)]
                    .into_iter()
                    .flatten()
                    .copied()
                    .find(|s| self.on_screen(s))
                    .unwrap_or_else(|| centered(&area, f.width, f.height))
            };
            writes.entry(w.pid).or_default().push((w.info.native_id, frame));
        }
        // With no monitor known (displays asleep) nothing can be placed; the
        // state file stays so the next start can bring the windows back.
        let keep_state = self.monitors.is_empty() && !self.home.is_empty();
        if keep_state {
            fx.push(Effect::SaveState(Some(self.journal(model))));
        }
        for (pid, frames) in writes {
            fx.push(Effect::SetFrames { pid, frames });
        }
        self.enabled = false;
        self.workspaces.clear();
        self.home.clear();
        self.frames.clear();
        self.saved.clear();
        self.before.clear();
        self.sticky.clear();
        self.summoned = None;
        self.mode = "main".into();
        self.last_views = None;
        self.last_journal = Some(None);
        self.callbacks.clear();
        self.history.clear();
        self.closed_focus = None;
        self.deferred_show = None;
        self.press = None;
        self.pending_drag = None;
        self.pending_focus = None;
        self.requested = None;
        self.superseded = None;
        self.empty_by_choice = None;
        self.waiting_for_title.clear();
        if !keep_state {
            // The daemon deletes the file only once the apps confirm the moves.
            fx.push(Effect::SaveState(None));
        }
        fx.push(self.hotkeys());
    }

    /// Whether the middle of `r` lies on a monitor.
    fn on_screen(&self, r: &Rect) -> bool {
        self.monitors.iter().any(|m| contains_point(&m.screen.frame, center(r)))
    }

    // ---- keeping up with the model -----------------------------------------

    /// Whether Fract may move the window now: not minimized, not in native
    /// fullscreen (its own Space), its app not hidden.
    fn movable(model: &Model, w: &Window) -> bool {
        !w.info.minimized && !w.info.fullscreen && model.apps.get(&w.pid).is_some_and(|a| !a.hidden)
    }

    fn tiles(model: &Model, w: &Window) -> bool {
        w.effective_class() == Class::Tile && Tiling::movable(model, w)
    }

    /// The workspace a newly seen window starts on: a rule's, or the one
    /// shown on the monitor it appeared on (at start), or the focused one.
    fn place_new(&mut self, model: &mut Model, id: WindowId, at_start: bool) -> String {
        let w = &model.windows[&id];
        let app = model.apps.get(&w.pid);
        let (bundle, name) =
            (app.and_then(|a| a.info.bundle_id.clone()), app.map(|a| a.info.name.clone()).unwrap_or_default());
        let title = w.info.title.clone();
        let frame = w.info.frame;
        let pid = w.pid;
        let has_other = self.home.keys().any(|other| model.windows.get(other).is_some_and(|o| o.pid == pid));
        let outcome = rule_outcome(&self.config.rules, bundle.as_deref(), &name, &title, has_other);
        // The reactor logged the built-in classification; say what the
        // owner's rules changed, so the log matches what happens.
        if let Some(class) = outcome.class {
            self.notes.push(format!("window {} of {name}: {class:?} by {}", id.0, outcome.by.join(", ")));
            if let Some(window) = model.windows.get_mut(&id) {
                window.forced = Some(class);
            }
        }
        // Where the window goes. A window an app opens while it runs (Cmd-N)
        // goes to the focused workspace. Fract's start and an app's launch put
        // windows back where they were: by title, else where the app was last
        // used. A workspace rule counts only before Fract has seen the app,
        // except a rule that picks the window by its title.
        //
        // A floating window (Finder, a utility) opens where you are: only
        // tiled windows have a remembered workspace.
        let floats = model.windows.get(&id).is_some_and(|w| w.effective_class() == Class::Float);
        let launching = !at_start
            && if has_other { !floats && self.reopening_windows(model, pid) } else { self.just_launched(pid) };
        let remembered = bundle.as_ref().and_then(|b| self.hint_store.apps.get(b)).filter(|_| !floats).cloned();
        let hinted = || {
            let key = (bundle.clone()?, self.hint_store.title_hash(&title));
            self.session_hints.get(&key).cloned()
        };
        let by_rule = || outcome.workspace.clone().map(|ws| (ws, outcome.by.join(", ")));
        let placed = if let Some(ws) = self.returning.remove(&id) {
            Some((ws, "where it was before the screen went away".to_string()))
        } else if outcome.workspace_by_title {
            by_rule()
        } else if at_start {
            hinted()
                .map(|ws| (ws, "where the window was".to_string()))
                .or(remembered.map(|ws| (ws, "where the app was last used".into())))
                .or_else(by_rule)
        } else if launching {
            remembered.map(|ws| (ws, "where the app was last used".into())).or_else(by_rule)
        } else {
            None
        };
        if let Some((ws, why)) = &placed {
            self.notes.push(format!("window {} of {name}: workspace {ws}, {why}", id.0));
        }
        let target = placed.map(|(ws, _)| ws);
        target.unwrap_or_else(|| {
            let on_monitor =
                frame.and_then(|f| self.monitors.iter().find(|m| contains_point(&m.screen.frame, center(&f))));
            match on_monitor {
                Some(m) if at_start => m.workspace.clone(),
                _ => self.focused_workspace.clone(),
            }
        })
    }

    /// An app was launched (`started`: it was not running before) or came to
    /// the front: its first window, if it comes within `LAUNCH_WINDOW`, goes
    /// where the app was last used.
    pub fn app_launched(&mut self, pid: i32, started: bool, now: Instant) {
        self.launches.retain(|_, at| now.duration_since(*at) < LAUNCH_WINDOW);
        self.launches.insert(pid, now);
        self.started.retain(|_, at| now.duration_since(*at) < LAUNCH_WINDOW);
        if started {
            self.started.insert(pid, now);
        }
    }

    /// Whether one more window of this app is one it had before it quit: a
    /// browser reopens several, seconds apart, while you may already be on
    /// another workspace. Not when you left the app's window for an empty
    /// workspace: the app is still in front, so that is Cmd-N.
    fn reopening_windows(&self, model: &Model, pid: i32) -> bool {
        let here_is_empty = self.workspaces.get(&self.focused_workspace).is_none_or(Workspace::is_empty);
        // Focus on a window about to be shown is the launch itself.
        let left_its_window = self.mac_focus_before.is_some_and(|held| {
            model.windows.get(&held).is_some_and(|w| w.pid == pid)
                && self.home.get(&held).is_some_and(|ws| !self.visible(ws))
                && self.deferred_show.is_none_or(|(id, _, _)| id != held)
        });
        !(here_is_empty && left_its_window)
            && self.started.get(&pid).is_some_and(|at| self.now.duration_since(*at) < LAUNCH_WINDOW)
    }

    fn just_launched(&mut self, pid: i32) -> bool {
        self.launches.remove(&pid).is_some_and(|at| self.now.duration_since(at) < LAUNCH_WINDOW)
    }

    /// Remembers each app's workspace: the one of its most recently focused
    /// tiled window. Saved with the hints, so it lasts after the app quits
    /// and after a restart. An app whose windows all float has none: it
    /// opens where you are.
    fn remember_apps(&mut self, model: &Model) {
        let mut chosen: HashMap<String, (usize, WindowId, String)> = HashMap::new();
        let mut floating: HashSet<String> = HashSet::new();
        for (id, ws) in &self.home {
            if ws == SCRATCHPAD {
                continue;
            }
            let Some(w) = model.windows.get(id) else { continue };
            let Some(bundle) = model.apps.get(&w.pid).and_then(|a| a.info.bundle_id.clone()) else {
                continue;
            };
            if w.effective_class() != Class::Tile {
                floating.insert(bundle);
                continue;
            }
            let rank = self.history.iter().position(|h| h == id).unwrap_or(usize::MAX);
            let better = chosen.get(&bundle).is_none_or(|(r, other, _)| (rank, *id) < (*r, *other));
            if better {
                chosen.insert(bundle, (rank, *id, ws.clone()));
            }
        }
        for bundle in floating.iter().filter(|b| !chosen.contains_key(*b)) {
            self.hints_dirty |= self.hint_store.apps.remove(bundle).is_some();
        }
        for (bundle, (_, _, ws)) in chosen {
            if self.hint_store.apps.get(&bundle) != Some(&ws) {
                self.hint_store.apps.insert(bundle, ws);
                self.hints_dirty = true;
            }
        }
    }

    /// Log lines gathered since the last call.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// Applies changed window rules to the windows already managed: a window
    /// whose float-or-tile outcome differs between `old` and the current
    /// rules takes the new one. Windows the rules treat the same keep their
    /// class, including one floated or tiled by hand, and no window changes
    /// workspace. Returns true when a window changed.
    pub fn reclassify(&mut self, model: &mut Model, old: &[WindowRule]) -> bool {
        let mut ids: Vec<WindowId> = self.home.keys().copied().collect();
        // Window ids grow in the order windows appear, so "other windows"
        // means the app's older ones, as when the window first appeared.
        ids.sort();
        let mut changed = false;
        for (i, id) in ids.iter().enumerate() {
            let Some(w) = model.windows.get(id) else { continue };
            let app = model.apps.get(&w.pid);
            let bundle = app.and_then(|a| a.info.bundle_id.clone());
            let name = app.map(|a| a.info.name.clone()).unwrap_or_default();
            let has_other = ids[..i].iter().any(|o| model.windows.get(o).is_some_and(|o| o.pid == w.pid));
            let title = w.info.title.clone();
            let before = rule_outcome(old, bundle.as_deref(), &name, &title, has_other).class;
            let now = rule_outcome(&self.config.rules, bundle.as_deref(), &name, &title, has_other).class;
            if before != now
                && let Some(w) = model.windows.get_mut(id)
            {
                w.forced = now;
                changed = true;
            }
        }
        if changed {
            self.sync(model);
        }
        changed
    }

    /// Brings workspaces in line with the model: new windows get a workspace,
    /// gone ones are forgotten, windows move between the tree and the
    /// floating list as their class or state changes. Returns true when
    /// anything changed.
    pub fn sync(&mut self, model: &mut Model) -> bool {
        let mut changed = false;
        let only = self.only_pids.as_ref();
        let managed: Vec<WindowId> = model
            .windows
            .values()
            .filter(|w| w.effective_class() != Class::Ignore && only.is_none_or(|p| p.contains(&w.pid)))
            .map(|w| w.id)
            .collect();
        let managed_set: HashSet<WindowId> = managed.iter().copied().collect();
        let gone: Vec<WindowId> = self.home.keys().filter(|id| !managed_set.contains(id)).copied().collect();
        for id in gone {
            let ws = self.home.remove(&id).expect("listed");
            let deferred_prev = self.deferred_show.as_ref().is_some_and(|(_, prev, _)| *prev == Some(id));
            if self.mac_focus_before == Some(id) || deferred_prev {
                self.closed_focus = Some(ws.clone());
                if deferred_prev {
                    // That activation was macOS reacting to this quit.
                    self.deferred_show = None;
                }
            }
            self.history.retain(|w| *w != id);
            if let Some(w) = self.workspaces.get_mut(&ws) {
                w.forget(id);
            }
            self.saved.remove(&id);
            self.before.remove(&id);
            self.sticky.remove(&id);
            self.frames.remove(&id);
            if self.summoned == Some(id) {
                self.summoned = None;
            }
            changed = true;
        }
        let at_start = self.starting;
        self.waiting_for_title.retain(|id, _| managed_set.contains(id));
        self.returning.retain(|id, _| model.windows.contains_key(id));
        let mut unplaced: Vec<WindowId> = managed.iter().filter(|id| !self.home.contains_key(id)).copied().collect();
        // Rules see windows in the order apps created them (window numbers
        // grow), so "the app's first window" means its oldest one.
        unplaced.sort_by_key(|id| (model.windows[id].pid, model.windows[id].info.native_id));
        let mut new = Vec::new();
        for id in unplaced {
            if at_start || !self.wait_for_title(model, id) {
                new.push(id);
            }
        }
        for id in new {
            self.waiting_for_title.remove(&id);
            if let Some(f) = model.windows[&id].info.frame
                && self.on_screen(&f)
            {
                self.before.insert(id, f);
            }
            let ws = self.place_new(model, id, at_start);
            self.home.insert(id, ws.clone());
            self.workspace_mut(&ws);
            changed = true;
        }
        let homes: Vec<(WindowId, String)> = self.home.iter().map(|(id, ws)| (*id, ws.clone())).collect();
        let mut by_ws: BTreeMap<String, Vec<WindowId>> = BTreeMap::new();
        for (id, ws) in homes {
            by_ws.entry(ws).or_default().push(id);
        }
        for (ws_name, mut ids) in by_ws {
            ids.sort_by(|a, b| {
                let (fa, fb) =
                    (model.windows[a].info.frame.unwrap_or_default(), model.windows[b].info.frame.unwrap_or_default());
                fa.x.total_cmp(&fb.x).then(fa.y.total_cmp(&fb.y)).then(a.cmp(b))
            });
            let ws = self.workspace_mut(&ws_name);
            let mut near = ws.recent(true);
            for id in ids {
                let w = &model.windows[&id];
                let tiles = Tiling::tiles(model, w);
                let floats = w.effective_class() == Class::Float;
                if tiles && !ws.layout.contains(id) {
                    ws.floating.retain(|f| *f != id);
                    ws.layout.insert(id, near);
                    near = Some(id);
                    changed = true;
                } else if !tiles && ws.layout.contains(id) {
                    ws.layout.remove(id);
                    changed = true;
                }
                if floats && !ws.floating.contains(&id) {
                    ws.floating.push(id);
                    changed = true;
                } else if !floats && ws.floating.contains(&id) {
                    ws.floating.retain(|f| *f != id);
                    changed = true;
                }
            }
        }
        // A window that shows its target again may be retried later.
        for (id, state) in &mut self.frames {
            if model.windows.get(id).and_then(|w| w.info.frame).is_some_and(|f| f.approx_eq(&state.target)) {
                state.attempts = 0;
            }
        }
        self.remember_apps(model);
        if changed {
            self.collect_garbage();
        }
        changed
    }

    /// Whether a new window should wait for its title: its app has a rule
    /// that looks at titles, it has no real title yet, and it has not waited
    /// `TITLE_WAIT` already.
    fn wait_for_title(&mut self, model: &Model, id: WindowId) -> bool {
        let w = &model.windows[&id];
        let title = w.info.title.as_str();
        let untitled = title.is_empty() || title.starts_with("Untitled") || title == "about:blank";
        let app = model.apps.get(&w.pid);
        let bundle = app.and_then(|a| a.info.bundle_id.as_deref());
        let name = app.map(|a| a.info.name.as_str()).unwrap_or_default();
        let title_rules = self.config.rules.iter().any(|r| r.title.is_some() && r.names(bundle, name));
        if !untitled || !title_rules {
            return false;
        }
        let since = *self.waiting_for_title.entry(id).or_insert(self.now);
        self.now.duration_since(since) < TITLE_WAIT
    }

    /// When a waiting window must be placed even if nothing else happens,
    /// and no wake-up for that time was asked for yet.
    pub fn wake_needed(&mut self) -> Option<Duration> {
        let deadline = self
            .waiting_for_title
            .values()
            .map(|since| *since + TITLE_WAIT)
            .chain(self.deferred_show.map(|(_, _, at)| at + SHOW_DELAY))
            .chain(self.pending_drag.map(|(_, _, at)| at + DRAG_SETTLE))
            .min()?;
        if self.wake_at.is_some_and(|w| w <= deadline && w > self.now) {
            return None;
        }
        self.wake_at = Some(deadline);
        Some(deadline.saturating_duration_since(self.now) + Duration::from_millis(10))
    }

    // ---- focus -------------------------------------------------------------

    /// Gives up on a focus change that macOS never confirmed, and takes in
    /// whatever macOS reports now (a Command-Tab during the wait was not
    /// lost, only deferred). Returns true when a workspace was shown.
    pub fn expire_focus(&mut self, model: &Model, now: Instant, fx: &mut Vec<Effect>) -> bool {
        if self.pending_focus.is_none_or(|(_, at)| now.duration_since(at) <= PENDING_FOCUS_TIMEOUT) {
            return false;
        }
        self.pending_focus = None;
        self.raise_floats = None;
        let focused = model.focused_window();
        // An empty workspace shown on purpose stays shown while macOS keeps
        // focus on the window it had (now parked): nothing changed.
        if self.empty_by_choice == Some(focused) {
            return false;
        }
        self.empty_by_choice = None;
        // After a close: whatever has focus now. Even a window on a hidden
        // workspace beats keyboard focus staying on a window no one can see.
        match focused {
            Some(id) => self.adopt_focus(model, id, fx),
            None => false,
        }
    }

    /// Takes in a focus change reported by macOS. Focusing a window on a
    /// hidden workspace (Command-Tab, a Dock click) shows that workspace.
    pub fn follow_focus(&mut self, model: &Model, before: Option<WindowId>, fx: &mut Vec<Effect>) -> bool {
        let reported = model.focused_window();
        let Some(id) = reported.filter(|_| reported != before) else { return false };
        if let Some((stale, at)) = self.superseded
            && stale == id
            && self.now.duration_since(at) <= STALE_FOCUS
            && !self.home.get(&id).is_some_and(|ws| self.visible(ws))
        {
            // An app carried out a focus request Fract had already replaced:
            // not the owner's choice. Focus goes back to the newer window.
            self.superseded = None;
            if let Some(want) = self.requested.filter(|w| *w != id) {
                let now = self.now;
                self.focus(model, Some(want), now, fx);
            }
            return false;
        }
        if let Some(held) = self.empty_by_choice {
            if held == Some(id) {
                return false; // still the parked window from before the switch
            }
            // The owner picked something (Command-Tab, the Dock, a click):
            // Fract asked for no change, so this report is not stale.
            self.empty_by_choice = None;
            if self.pending_focus.is_some_and(|(wanted, _)| wanted.is_none()) {
                self.pending_focus = None;
            }
        }
        if let Some((wanted, _)) = self.pending_focus {
            if Some(id) != wanted {
                return false; // a stale report from before the change Fract asked for
            }
            self.pending_focus = None;
            if let Some(ws) = self.raise_floats.take() {
                self.raise_floating(model, &ws, fx);
            }
        }
        let hidden =
            self.home.get(&id).is_some_and(|ws| ws != SCRATCHPAD && !self.visible(ws) && !self.sticky.contains(&id));
        if hidden {
            self.deferred_show = Some((id, before, self.now));
            return false;
        }
        self.deferred_show = None;
        self.adopt_focus(model, id, fx)
    }

    /// Shows the workspace of a window macOS focused, once `SHOW_DELAY` has
    /// passed without a quit explaining it.
    pub fn process_deferred_show(&mut self, model: &Model, fx: &mut Vec<Effect>) -> bool {
        let Some((id, _, at)) = self.deferred_show else { return false };
        if self.now.duration_since(at) < SHOW_DELAY {
            return false;
        }
        self.deferred_show = None;
        if model.focused_window() == Some(id) { self.adopt_focus(model, id, fx) } else { false }
    }

    /// Makes a window macOS focused the current one: shows its workspace if
    /// it is hidden; a scratchpad window is summoned instead.
    fn adopt_focus(&mut self, model: &Model, id: WindowId, fx: &mut Vec<Effect>) -> bool {
        let Some(ws) = self.home.get(&id).cloned() else { return false };
        if ws == SCRATCHPAD {
            let here = self.focused_workspace.clone();
            self.move_to_workspace(id, &here);
            if let (Some(w), Some(m)) = (model.windows.get(&id), self.focused_monitor()) {
                let size = w.info.frame.unwrap_or(Rect::new(0.0, 0.0, 800.0, 600.0));
                self.saved.insert(id, centered(&self.monitors[m].screen.visible, size.width, size.height));
            }
            self.summoned = Some(id);
            self.workspace_mut(&here).touch(id);
            return true;
        }
        let mut changed = false;
        if !self.visible(&ws) && !self.sticky.contains(&id) {
            self.show(&ws, fx);
            changed = true;
        }
        if self.focused_workspace != ws && !self.sticky.contains(&id) {
            self.set_focused_workspace(&ws, fx);
        }
        self.workspace_mut(&ws).touch(id);
        self.remember_focus(id);
        changed
    }

    /// Records a focus change for focus-back-and-forth and runs the
    /// on-focus-changed callbacks.
    fn remember_focus(&mut self, id: WindowId) {
        if self.history.first() == Some(&id) {
            return;
        }
        self.history.retain(|w| *w != id);
        self.history.insert(0, id);
        self.history.truncate(16);
        self.callbacks.extend(self.config.on_focus_changed.iter().cloned());
    }

    fn set_focused_workspace(&mut self, ws: &str, fx: &mut Vec<Effect>) {
        if self.focused_workspace == ws {
            return;
        }
        let old_monitor = self.focused_monitor();
        self.previous_workspace = Some(std::mem::replace(&mut self.focused_workspace, ws.to_string()));
        fx.push(Effect::Publish(Event::WorkspaceChanged {
            workspace: ws.to_string(),
            previous: self.previous_workspace.clone(),
        }));
        if !self.config.exec_on_workspace_change.is_empty() {
            let previous = self.previous_workspace.clone().unwrap_or_default();
            let mut env = Vec::new();
            for prefix in ["FRACT", "AEROSPACE"] {
                env.push((format!("{prefix}_FOCUSED_WORKSPACE"), ws.to_string()));
                env.push((format!("{prefix}_PREV_WORKSPACE"), previous.clone()));
            }
            fx.push(Effect::Spawn { args: self.config.exec_on_workspace_change.clone(), env });
        }
        if old_monitor != self.focused_monitor() {
            for c in self.config.on_focused_monitor_changed.clone() {
                if let Command::MoveMouse(target) = c {
                    self.move_mouse(target, None, fx);
                }
            }
        }
    }

    /// The window commands act on: the focused window if it is managed and
    /// shown, otherwise the focused workspace's most recent window.
    pub fn current(&self, model: &Model) -> Option<WindowId> {
        if let Some((wanted, _)) = self.pending_focus {
            return wanted;
        }
        let mac = model.focused_window();
        if let Some(m) = mac
            && self.home.get(&m).is_some_and(|ws| self.visible(ws))
        {
            return Some(m);
        }
        self.workspaces.get(&self.focused_workspace).and_then(|w| w.recent(false))
    }

    /// Where a window is (or is about to be): its layout target if it has
    /// one, otherwise its reported frame if that is on a monitor. A window
    /// still parked has no place yet.
    fn where_window_goes(&self, model: &Model, id: WindowId) -> Option<Rect> {
        self.frames
            .get(&id)
            .map(|s| s.target)
            .filter(|t| self.on_screen(t))
            .or_else(|| model.windows.get(&id).and_then(|w| w.info.frame).filter(|f| self.on_screen(f)))
    }

    /// The window to focus next on a workspace: the most recent one that can
    /// be shown (not minimized, its app not hidden), other than `except`.
    fn next_focus(&self, model: &Model, ws: &str, except: Option<WindowId>) -> Option<WindowId> {
        let w = self.workspaces.get(ws)?;
        let usable =
            |id: &WindowId| Some(*id) != except && model.windows.get(id).is_some_and(|win| Tiling::movable(model, win));
        w.mru.iter().copied().find(usable).or_else(|| w.windows().into_iter().find(usable))
    }

    /// macOS has focus on a window Fract does not manage (a popup, or a new
    /// window still waiting for its title), so "the current window" would be
    /// a guess.
    fn focus_is_unmanaged(&self, model: &Model) -> bool {
        self.pending_focus.is_none() && model.focused_window().is_some_and(|m| !self.home.contains_key(&m))
    }

    fn focus(&mut self, model: &Model, id: Option<WindowId>, now: Instant, fx: &mut Vec<Effect>) {
        self.raise_floats = None;
        if let Some(id) = id
            && let Some(w) = model.windows.get(&id)
        {
            fx.push(Effect::Focus { pid: w.pid, native_id: w.info.native_id });
            if let Some(ws) = self.home.get(&id).cloned() {
                self.workspace_mut(&ws).touch(id);
            }
            self.remember_focus(id);
        }
        // "No window" on purpose: macOS keeps focus where it was.
        self.empty_by_choice = if id.is_none() { Some(model.focused_window()) } else { None };
        self.pending_focus = Some((id, now));
        if let Some(old) = self.requested.filter(|old| Some(*old) != id) {
            self.superseded = Some((old, now));
        }
        self.requested = id;
    }

    /// After the focused window closed or its app quit: stay on the
    /// workspace and focus its most recent window; if the workspace is now
    /// empty, go back to the workspace before it. Whatever app macOS brings
    /// forward on its own meanwhile is ignored. Returns true when another
    /// workspace was shown.
    pub fn after_close(&mut self, model: &Model, now: Instant, fx: &mut Vec<Effect>) -> bool {
        let Some(ws) = self.closed_focus.take() else { return false };
        if ws != self.focused_workspace || !self.visible(&ws) {
            return false;
        }
        let next = self.next_focus(model, &ws, None);
        let back = self
            .previous_workspace
            .clone()
            .filter(|p| *p != ws && *p != SCRATCHPAD && self.workspaces.get(p).is_some_and(|w| !w.is_empty()));
        let shown = match (next, back) {
            (Some(n), _) => {
                self.focus(model, Some(n), now, fx);
                false
            }
            (None, Some(prev)) => {
                self.switch_to(model, &prev, now, fx);
                true
            }
            (None, None) => {
                // Nowhere to go: follow macOS once the short wait ends.
                self.empty_by_choice = None;
                self.pending_focus = Some((None, now));
                false
            }
        };
        self.deferred_show = None;
        shown
    }

    // ---- frames ------------------------------------------------------------

    /// Where a window of a hidden workspace waits: just past the bottom-right
    /// corner of its monitor, or the bottom-left one when another monitor
    /// lies there, so a parked window never shows on a neighbour.
    fn park_frame(&self, monitor: &Monitor, size: Rect) -> Rect {
        let v = monitor.screen.visible;
        let right = Rect::new(v.right() - 1.0, v.bottom() - 1.0, size.width, size.height);
        let left = Rect::new(v.x - size.width + 1.0, v.bottom() - 1.0, size.width, size.height);
        let clashes =
            |r: &Rect| self.monitors.iter().any(|m| m.screen.id != monitor.screen.id && intersects(r, &m.screen.frame));
        if clashes(&right) && !clashes(&left) { left } else { right }
    }

    /// Works out every managed window's frame, writes those that need it
    /// (the shown workspaces first, then the parked windows, so the new
    /// windows appear before the old ones leave) and publishes changes.
    pub fn apply(&mut self, model: &Model, repair: bool, fx: &mut Vec<Effect>) {
        self.publish(model, fx);
        if self.monitors.is_empty() {
            return;
        }
        let mut shown: Vec<(WindowId, Rect)> = Vec::new();
        let mut parked: Vec<(WindowId, Rect)> = Vec::new();
        // Floating windows coming back on screen: written once, never
        // retried, so a window the user then drags does not snap back.
        let mut restores: Vec<(WindowId, Rect)> = Vec::new();
        let focused_monitor = self.focused_monitor().unwrap_or(0);
        for m in &self.monitors {
            let Some(ws) = self.workspaces.get(&m.workspace) else { continue };
            shown.extend(ws.layout.frames(m.screen.visible, self.config.gaps));
            for id in &ws.floating {
                let Some(w) = model.windows.get(id) else { continue };
                if !Tiling::movable(model, w) {
                    continue;
                }
                let Some(f) = w.info.frame else { continue };
                if self.on_screen(&f) {
                    continue; // where the user put it
                }
                // Back from a hidden workspace: where it was (if that is on a
                // monitor now), otherwise the middle of this monitor.
                let frame = self
                    .saved
                    .get(id)
                    .copied()
                    .filter(|s| self.on_screen(s))
                    .unwrap_or_else(|| centered(&m.screen.visible, f.width, f.height));
                restores.push((*id, frame));
            }
        }
        for (name, ws) in &self.workspaces {
            if self.visible(name) {
                continue;
            }
            let monitor = ws
                .monitor
                .and_then(|id| self.monitors.iter().find(|m| m.screen.id == id))
                .unwrap_or(&self.monitors[focused_monitor]);
            for id in ws.windows() {
                if self.sticky.contains(&id) {
                    continue;
                }
                let Some(w) = model.windows.get(&id) else { continue };
                if !Tiling::movable(model, w) {
                    continue;
                }
                let size = w.info.frame.unwrap_or(Rect::new(0.0, 0.0, 800.0, 600.0));
                parked.push((id, self.park_frame(monitor, size)));
            }
        }
        // Remember where floating windows were before they leave the screen.
        for (id, _) in &parked {
            let ws = &self.home[id];
            let floating = self.workspaces.get(ws).is_some_and(|w| w.floating.contains(id));
            if floating
                && !self.saved.contains_key(id)
                && let Some(f) = model.windows.get(id).and_then(|w| w.info.frame)
                && self.monitors.iter().any(|m| contains_point(&m.screen.frame, center(&f)))
            {
                self.saved.insert(*id, f);
            }
        }
        let mut restore_writes: BTreeMap<i32, Vec<(u32, Rect)>> = BTreeMap::new();
        for (id, frame) in restores {
            self.saved.remove(&id);
            self.frames.remove(&id);
            if let Some(w) = model.windows.get(&id) {
                restore_writes.entry(w.pid).or_default().push((w.info.native_id, frame));
            }
        }
        for (pid, frames) in restore_writes {
            fx.push(Effect::SetFrames { pid, frames });
        }
        let all_targets: HashSet<WindowId> = shown.iter().chain(&parked).map(|(id, _)| *id).collect();
        for batch in [shown, parked] {
            let mut writes: BTreeMap<i32, Vec<(u32, Rect)>> = BTreeMap::new();
            for (id, target) in batch {
                let Some(w) = model.windows.get(&id) else { continue };
                let state = self.frames.entry(id).or_insert(FrameState { target, attempts: 0 });
                if !state.target.approx_eq(&target) {
                    *state = FrameState { target, attempts: 0 };
                }
                // Written once per new target; after that only a repair pass
                // retries, a bounded number of times.
                let off = w.info.frame.is_none_or(|f| !f.approx_eq(&target));
                if off && (state.attempts == 0 || (repair && state.attempts < MAX_ATTEMPTS)) {
                    state.attempts = state.attempts.saturating_add(1);
                    writes.entry(w.pid).or_default().push((w.info.native_id, target));
                }
            }
            for (pid, frames) in writes {
                fx.push(Effect::SetFrames { pid, frames });
            }
        }
        // Floating windows have no target once they are where they belong.
        self.frames.retain(|id, _| all_targets.contains(id));
        self.save_journal(model, fx);
    }

    fn publish(&mut self, model: &Model, fx: &mut Vec<Effect>) {
        let views = self.workspace_views(model);
        if self.last_views.as_ref() != Some(&views) {
            if let Some(ws) = views.iter().find(|v| v.name == self.focused_workspace) {
                fx.push(Effect::Publish(Event::LayoutChanged { layout: ws.layout.clone() }));
            }
            self.last_views = Some(views);
        }
    }

    pub fn journal(&self, model: &Model) -> Journal {
        let key = |id: WindowId| model.windows.get(&id).map(|w| (w.pid, w.info.native_id));
        Journal {
            version: 1,
            focused_workspace: self.focused_workspace.clone(),
            monitors: self.monitors.iter().map(|m| (m.screen.id, m.workspace.clone())).collect(),
            workspaces: self
                .workspaces
                .iter()
                .filter(|(_, w)| !w.is_empty())
                .map(|(name, w)| {
                    let floating = w.floating.iter().filter_map(|id| key(*id)).collect();
                    (name.clone(), JournalWorkspace { layout: w.layout.save(key), floating })
                })
                .collect(),
            saved_frames: self
                .saved
                .iter()
                .filter_map(|(id, frame)| key(*id).map(|(pid, native_id)| SavedFrame { pid, native_id, frame: *frame }))
                .collect(),
            sticky: self.sticky.iter().filter_map(|id| key(*id)).collect(),
            lost: self.lost.clone(),
            boot_time: None,
        }
    }

    fn save_journal(&mut self, model: &Model, fx: &mut Vec<Effect>) {
        self.save_hints(model, false, fx);
        let journal = self.journal(model);
        if self.last_journal.as_ref() != Some(&Some(journal.clone())) {
            self.last_journal = Some(Some(journal.clone()));
            fx.push(Effect::SaveState(Some(journal)));
        }
    }

    // ---- the mouse ---------------------------------------------------------

    /// After the left mouse button is released: if the focused tiled window
    /// was resized by dragging an edge, its share of the layout follows; if
    /// it was dragged onto another tiled window, the two swap places (onto a
    /// window on another monitor: it moves to that workspace). A floating
    /// window dragged to another monitor joins the workspace shown there.
    /// Returns true when the layout changed.
    /// The left button went down: remember the focused window's frame, so
    /// the release can tell a drag from a click.
    pub fn mouse_down(&mut self, model: &Model) {
        self.press = model.focused_window().and_then(|id| Some((id, model.windows.get(&id)?.info.frame?)));
    }

    /// The left button came up. Returns true when it may end a drag, which is
    /// judged a moment later (`process_drag`); false for a plain repair.
    pub fn mouse_released(&mut self) -> bool {
        match self.press.take() {
            Some((id, frame)) => {
                self.pending_drag = Some((id, frame, self.now));
                true
            }
            None => false,
        }
    }

    /// Once the release has settled: whether a drag happened, and if so the
    /// layout follows it. `None` while still settling.
    pub fn process_drag(&mut self, model: &Model, fx: &mut Vec<Effect>) -> Option<bool> {
        let (id, pressed, at) = self.pending_drag?;
        if self.now.duration_since(at) < DRAG_SETTLE {
            return None;
        }
        self.pending_drag = None;
        // A click leaves the window where it was: nothing to follow. This
        // also keeps apps that refuse their size from moving the layout.
        let now_frame = model.windows.get(&id).and_then(|w| w.info.frame)?;
        if now_frame.approx_eq(&pressed) {
            return Some(false);
        }
        Some(self.mouse_up(model, id, fx))
    }

    fn mouse_up(&mut self, model: &Model, id: WindowId, fx: &mut Vec<Effect>) -> bool {
        let Some(ws) = self.home.get(&id).cloned() else { return false };
        let Some(m) = self.monitor_of_workspace(&ws) else { return false };
        let Some(f) = model.windows.get(&id).and_then(|w| w.info.frame) else { return false };
        let floating = self.workspaces.get(&ws).is_some_and(|w| w.floating.contains(&id));
        if floating {
            let landed = self.monitors.iter().find(|mon| contains_point(&mon.screen.frame, center(&f)));
            if let Some(to) = landed.map(|mon| mon.workspace.clone())
                && to != ws
            {
                self.move_to_workspace(id, &to);
                return true;
            }
            return false;
        }
        let Some(target) = self.frames.get(&id).map(|s| s.target) else { return false };
        let resized = (f.width - target.width).abs() > 2.0 || (f.height - target.height).abs() > 2.0;
        let gaps = self.config.gaps;
        let area = self.monitors[m].screen.visible;
        if resized {
            let layout = &mut self.workspace_mut(&ws).layout;
            let mut changed = false;
            if (f.width - target.width).abs() > 2.0 {
                changed |= layout.resize(id, Dimension::Width, Amount::To(f.width), area, gaps);
            }
            if (f.height - target.height).abs() > 2.0 {
                changed |= layout.resize(id, Dimension::Height, Amount::To(f.height), area, gaps);
            }
            if changed {
                // New targets for it and its neighbours.
                self.frames.remove(&id);
            }
            return changed;
        }
        let moved = (f.x - target.x).abs() > 10.0 || (f.y - target.y).abs() > 10.0;
        if !moved {
            return false;
        }
        let point = center(&f);
        for mon in &self.monitors {
            let Some(other_ws) = self.workspaces.get(&mon.workspace) else { continue };
            let hit = other_ws
                .layout
                .tiled_frames(mon.screen.visible, gaps)
                .into_iter()
                .find(|(other, r)| *other != id && contains_point(r, point));
            if let Some((other, _)) = hit {
                let other_name = mon.workspace.clone();
                if other_name == ws {
                    self.workspace_mut(&ws).layout.swap(id, other);
                } else {
                    // Onto another monitor: the window and focus go there.
                    self.move_to_workspace(id, &other_name);
                    self.set_focused_workspace(&other_name, fx);
                }
                return true;
            }
        }
        false // dropped on nothing: it snaps back
    }

    // ---- views -------------------------------------------------------------

    pub fn menu_state(&self, model: &Model) -> MenuState {
        let mut names: Vec<&String> = self.workspaces.keys().filter(|n| *n != SCRATCHPAD).collect();
        names.sort_by(|a, b| name_order(a, b));
        MenuState {
            enabled: self.enabled,
            workspace: self.focused_workspace.clone(),
            mode: self.mode.clone(),
            workspaces: names
                .into_iter()
                .map(|name| {
                    let ws = &self.workspaces[name];
                    MenuWorkspace {
                        name: name.clone(),
                        focused: *name == self.focused_workspace,
                        visible: self.visible(name),
                        windows: ws.layout.windows().len() + ws.floating.len(),
                    }
                })
                .collect(),
            problems: Vec::new(),
            window: self.focused_placement(model),
        }
    }

    /// Whether the focused window is tiled or floating, when Fract places it
    /// on a shown workspace.
    fn focused_placement(&self, model: &Model) -> Option<Class> {
        let id = model.focused_window()?;
        let ws = self.workspaces.get(self.home.get(&id)?)?;
        if ws.layout.contains(id) {
            Some(Class::Tile)
        } else if ws.floating.contains(&id) {
            Some(Class::Float)
        } else {
            None
        }
    }

    pub fn workspace_views(&self, model: &Model) -> Vec<WorkspaceView> {
        let mut names: Vec<&String> = self.workspaces.keys().collect();
        names.sort_by(|a, b| name_order(a, b));
        names
            .into_iter()
            .map(|name| {
                let ws = &self.workspaces[name];
                WorkspaceView {
                    name: name.clone(),
                    visible: self.visible(name),
                    focused: *name == self.focused_workspace,
                    monitor: ws.monitor,
                    layout: ws.layout.view(),
                    floating: ws.floating.iter().copied().filter(|id| model.windows.contains_key(id)).collect(),
                }
            })
            .collect()
    }

    pub fn monitor_views(&self) -> Vec<MonitorView> {
        self.monitors
            .iter()
            .map(|m| MonitorView {
                id: m.screen.id,
                name: m.screen.name.clone(),
                main: m.main,
                frame: m.screen.frame,
                visible: m.screen.visible,
                workspace: m.workspace.clone(),
            })
            .collect()
    }

    pub fn workspace_of(&self, id: WindowId) -> Option<&str> {
        self.home.get(&id).map(String::as_str)
    }

    /// The new window `id` is one Fract lost as the screen locked or a window
    /// went fullscreen: it goes back to `workspace` instead of the focused one.
    pub fn place_returning(&mut self, id: WindowId, workspace: String) {
        self.returning.insert(id, workspace);
    }

    // ---- workspaces and monitors -------------------------------------------

    /// Shows a workspace on its monitor (its forced one, the one it last
    /// lived on if free... or the focused one), replacing what that monitor
    /// showed. Does not move focus.
    fn show(&mut self, ws: &str, fx: &mut Vec<Effect>) {
        if self.visible(ws) || self.monitors.is_empty() {
            return;
        }
        let monitor = self.assigned_monitor(ws).or(self.focused_monitor()).unwrap_or(0);
        let id = self.monitors[monitor].screen.id;
        let old = std::mem::replace(&mut self.monitors[monitor].workspace, ws.to_string());
        self.workspace_mut(ws).monitor = Some(id);
        fx.push(Effect::Log(format!(
            "monitor {} shows workspace {ws} instead of {old}",
            self.monitors[monitor].screen.name
        )));
    }

    fn switch_to(&mut self, model: &Model, ws: &str, now: Instant, fx: &mut Vec<Effect>) {
        if ws == SCRATCHPAD {
            return;
        }
        self.show(ws, fx);
        self.set_focused_workspace(ws, fx);
        let target = self.workspace_mut(ws).recent(false);
        self.focus(model, target, now, fx);
        let w = &self.workspaces[ws];
        if target.is_some_and(|t| w.layout.contains(t)) && !w.floating.is_empty() {
            self.raise_floats = Some(ws.to_string());
        }
    }

    /// Brings a workspace's floating windows above its tiled ones without
    /// moving keyboard focus, the most recently used one on top.
    fn raise_floating(&self, model: &Model, ws: &str, fx: &mut Vec<Effect>) {
        let Some(w) = self.workspaces.get(ws) else { return };
        let mut floats: Vec<WindowId> = w
            .floating
            .iter()
            .copied()
            .filter(|id| model.windows.get(id).is_some_and(|win| Tiling::movable(model, win)))
            .collect();
        // Least recent first, so the most recent ends up on top.
        floats.sort_by_key(|id| std::cmp::Reverse(w.mru.iter().position(|m| m == id).unwrap_or(usize::MAX)));
        for id in floats {
            let win = &model.windows[&id];
            fx.push(Effect::Raise { pid: win.pid, native_id: win.info.native_id });
        }
    }

    fn resolve_workspace(&self, target: &WorkspaceTarget) -> Result<String, String> {
        let (forward, wrap) = match target {
            WorkspaceTarget::Name(n) if n == SCRATCHPAD => return Ok(n.clone()),
            WorkspaceTarget::Name(n) if n.is_empty() || n.starts_with('-') => {
                return Err(format!("{n:?} is not a workspace name"));
            }
            WorkspaceTarget::Name(n) => return Ok(n.clone()),
            WorkspaceTarget::Next { wrap } => (true, *wrap),
            WorkspaceTarget::Prev { wrap } => (false, *wrap),
        };
        let mut names: Vec<&String> = self.workspaces.keys().filter(|n| *n != SCRATCHPAD).collect();
        if names.is_empty() {
            return Err("there is no workspace yet".into());
        }
        names.sort_by(|a, b| name_order(a, b));
        let i = names.iter().position(|n| **n == self.focused_workspace).unwrap_or(0);
        let j = if forward {
            if i + 1 < names.len() {
                i + 1
            } else if wrap {
                0
            } else {
                return Err("no next workspace".into());
            }
        } else if i > 0 {
            i - 1
        } else if wrap {
            names.len() - 1
        } else {
            return Err("no previous workspace".into());
        };
        Ok(names[j].clone())
    }

    fn resolve_monitor(&self, target: &MonitorTarget) -> Result<usize, String> {
        let n = self.monitors.len();
        let from = self.focused_monitor().ok_or("no monitor is known yet")?;
        let found = match target {
            MonitorTarget::Index(i) => (*i <= n).then(|| i - 1),
            MonitorTarget::Next { wrap } => {
                if from + 1 < n {
                    Some(from + 1)
                } else if *wrap {
                    Some(0)
                } else {
                    None
                }
            }
            MonitorTarget::Prev { wrap } => {
                if from > 0 {
                    Some(from - 1)
                } else if *wrap {
                    Some(n - 1)
                } else {
                    None
                }
            }
            MonitorTarget::Direction(dir) => {
                let (cx, cy) = center(&self.monitors[from].screen.frame);
                self.monitors
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != from)
                    .filter(|(_, m)| {
                        let (x, y) = center(&m.screen.frame);
                        match dir {
                            Direction::Left => x < cx,
                            Direction::Right => x > cx,
                            Direction::Up => y < cy,
                            Direction::Down => y > cy,
                        }
                    })
                    .min_by(|(_, a), (_, b)| {
                        let d = |m: &Monitor| {
                            let (x, y) = center(&m.screen.frame);
                            (x - cx).abs() + (y - cy).abs()
                        };
                        d(a).total_cmp(&d(b))
                    })
                    .map(|(i, _)| i)
            }
        };
        found.ok_or_else(|| "no monitor there".to_string())
    }

    /// Moves a window to another workspace, next to its most recent tiled
    /// window (or into its floating list).
    fn move_to_workspace(&mut self, id: WindowId, ws: &str) {
        let Some(from) = self.home.get(&id).cloned() else { return };
        if from == ws {
            return;
        }
        let tiled = self.workspaces.get(&from).is_some_and(|w| w.layout.contains(id));
        if let Some(w) = self.workspaces.get_mut(&from) {
            w.forget(id);
        }
        self.home.insert(id, ws.to_string());
        let target = self.workspace_mut(ws);
        if tiled {
            let near = target.recent(true);
            target.layout.insert(id, near);
        } else {
            target.floating.push(id);
        }
        // The window just sent there is the one to see when going there.
        target.touch(id);
    }

    fn move_mouse(&self, target: MouseTarget, window: Option<Rect>, fx: &mut Vec<Effect>) {
        let area = match target {
            MouseTarget::MonitorLazyCenter => self.focused_monitor().map(|i| self.monitors[i].screen.visible),
            MouseTarget::WindowLazyCenter => window,
        };
        if let Some(area) = area {
            let (x, y) = center(&area);
            fx.push(Effect::MoveMouse { x, y, unless_inside: area });
        }
    }

    // ---- commands ----------------------------------------------------------

    /// Runs a command. `Enable` and `ReloadConfig` are handled by the caller.
    pub fn run(
        &mut self,
        model: &mut Model,
        command: &Command,
        fx: &mut Vec<Effect>,
        now: Instant,
        target: Option<WindowId>,
    ) -> Result<(), String> {
        if !self.enabled {
            return Err("Fract is not managing windows; turn it on with: fract enable on".into());
        }
        if self.expire_focus(model, now, fx) {
            // A workspace came back: its windows are written now, since
            // several commands below return before laying anything out.
            self.apply(model, false, fx);
        }
        // Commands that need no window.
        match command {
            Command::Workspace(target) => {
                let ws = self.resolve_workspace(target)?;
                if ws == self.focused_workspace {
                    return Ok(());
                }
                self.switch_to(model, &ws, now, fx);
                self.apply(model, false, fx);
                return Ok(());
            }
            Command::WorkspaceBackAndForth => {
                let ws = self.previous_workspace.clone().ok_or("no previous workspace yet")?;
                self.switch_to(model, &ws, now, fx);
                self.apply(model, false, fx);
                return Ok(());
            }
            Command::WorkspaceAutoBackAndForth(name) => {
                let ws = if *name == self.focused_workspace {
                    self.previous_workspace.clone().ok_or("no previous workspace yet")?
                } else {
                    self.resolve_workspace(&WorkspaceTarget::Name(name.clone()))?
                };
                self.switch_to(model, &ws, now, fx);
                self.apply(model, false, fx);
                return Ok(());
            }
            Command::SummonWorkspace(name) => {
                let ws = self.resolve_workspace(&WorkspaceTarget::Name(name.clone()))?;
                if ws == SCRATCHPAD {
                    return Err("use the scratchpad command for the scratchpad".into());
                }
                let to = self.focused_monitor().ok_or("no monitor is known yet")?;
                match self.monitor_of_workspace(&ws) {
                    Some(from) if from != to => {
                        // On another monitor: the two monitors swap.
                        let here = self.monitors[to].workspace.clone();
                        self.monitors[from].workspace = here.clone();
                        let fid = self.monitors[from].screen.id;
                        self.workspace_mut(&here).monitor = Some(fid);
                        self.monitors[to].workspace = ws.clone();
                    }
                    Some(_) => {}
                    None => self.monitors[to].workspace = ws.clone(),
                }
                let tid = self.monitors[to].screen.id;
                self.workspace_mut(&ws).monitor = Some(tid);
                self.set_focused_workspace(&ws, fx);
                let recent = self.workspace_mut(&ws).recent(false);
                self.focus(model, recent, now, fx);
                self.apply(model, false, fx);
                return Ok(());
            }
            Command::FocusBackAndForth => {
                let previous = self
                    .history
                    .iter()
                    .skip(1)
                    .copied()
                    .find(|id| {
                        self.home.get(id).is_some_and(|ws| ws != SCRATCHPAD)
                            && model.windows.get(id).is_some_and(|w| Tiling::movable(model, w))
                    })
                    .ok_or("no previously focused window")?;
                if !self.sticky.contains(&previous) {
                    let ws = self.home[&previous].clone();
                    self.show(&ws, fx);
                    self.set_focused_workspace(&ws, fx);
                }
                self.focus(model, Some(previous), now, fx);
                self.apply(model, false, fx);
                return Ok(());
            }
            Command::FocusMonitor(target) => {
                let m = self.resolve_monitor(target)?;
                let ws = self.monitors[m].workspace.clone();
                self.switch_to(model, &ws, now, fx);
                return Ok(());
            }
            Command::MoveWorkspaceToMonitor(target) => {
                let to = self.resolve_monitor(target)?;
                let from = self.focused_monitor().ok_or("no monitor is known yet")?;
                if to == from {
                    return Ok(());
                }
                // The two monitors swap workspaces.
                let (a, b) = (self.monitors[from].workspace.clone(), self.monitors[to].workspace.clone());
                self.monitors[from].workspace = b.clone();
                self.monitors[to].workspace = a.clone();
                let (fid, tid) = (self.monitors[from].screen.id, self.monitors[to].screen.id);
                self.workspace_mut(&a).monitor = Some(tid);
                self.workspace_mut(&b).monitor = Some(fid);
                self.apply(model, false, fx);
                return Ok(());
            }
            Command::Mode(mode) => {
                if !self.config.modes.contains_key(mode) {
                    return Err(format!("there is no binding mode {mode:?}"));
                }
                if *mode != self.mode {
                    self.mode = mode.clone();
                    fx.push(self.hotkeys());
                    fx.push(Effect::Publish(Event::ModeChanged { mode: mode.clone() }));
                }
                return Ok(());
            }
            Command::Volume(v) => {
                let script = match v {
                    Volume::Up => "set volume output volume ((output volume of (get volume settings)) + 6)".to_string(),
                    Volume::Down => {
                        "set volume output volume ((output volume of (get volume settings)) - 6)".to_string()
                    }
                    Volume::MuteToggle => {
                        "set volume output muted (not (output muted of (get volume settings)))".to_string()
                    }
                    Volume::Set(n) => format!("set volume output volume {n}"),
                };
                fx.push(Effect::Spawn {
                    args: vec!["/usr/bin/osascript".into(), "-e".into(), script],
                    env: Vec::new(),
                });
                return Ok(());
            }
            Command::ExecAndForget(line) => {
                // The same variables AeroSpace sets, so scripts written for it work.
                let window = target.or_else(|| self.current(model)).map(|id| id.0.to_string()).unwrap_or_default();
                let mut env = Vec::new();
                for prefix in ["FRACT", "AEROSPACE"] {
                    env.push((format!("{prefix}_FOCUSED_WORKSPACE"), self.focused_workspace.clone()));
                    env.push((format!("{prefix}_WINDOW_ID"), window.clone()));
                }
                fx.push(Effect::Spawn { args: vec!["/bin/sh".into(), "-c".into(), line.clone()], env });
                return Ok(());
            }
            Command::MoveMouse(mouse) => {
                let window = target.or_else(|| self.current(model)).and_then(|id| self.where_window_goes(model, id));
                self.move_mouse(*mouse, window, fx);
                return Ok(());
            }
            Command::Scratchpad => return self.scratchpad(model, now, fx),
            Command::TriggerBinding { key, mode } => {
                let mode = mode.clone().unwrap_or_else(|| self.mode.clone());
                let bindings =
                    self.config.modes.get(&mode).ok_or_else(|| format!("there is no binding mode {mode:?}"))?;
                let combo = crate::keys::parse_combo(key, self.config.key_mapping)?;
                let commands = bindings
                    .find(combo.key, combo.generic | combo.sided)
                    .ok_or_else(|| format!("nothing is bound to {key} in mode {mode}"))?;
                if commands.iter().any(|c| matches!(c, Command::TriggerBinding { .. })) {
                    return Err("a binding cannot trigger another binding".into());
                }
                // Run after this command, like a key press.
                self.callbacks.extend(commands.iter().cloned());
                return Ok(());
            }
            _ => {}
        }

        let current = match target {
            Some(id) if self.home.contains_key(&id) => id,
            Some(id) => return Err(format!("window {} is not managed by Fract (see fract list-windows)", id.0)),
            None => self.current(model).ok_or("no window has focus")?,
        };
        let ws_name = self.home.get(&current).cloned().ok_or("the focused window is not managed by Fract")?;
        // Only commands that lay the window out need its workspace shown;
        // close, minimize or moving it elsewhere work on hidden windows too.
        let area = self.monitor_of_workspace(&ws_name).map(|m| self.monitors[m].screen.visible);
        let shown = || area.ok_or_else(|| "the window is on a hidden workspace".to_string());
        // A --window-id command on another window leaves focus where it is.
        let acts_on_focus = target.is_none() || model.focused_window() == Some(current);
        let gaps = self.config.gaps;
        let tiled = self.workspaces.get(&ws_name).is_some_and(|w| w.layout.contains(current));
        let need_tiled = || if tiled { Ok(()) } else { Err("the focused window is not tiled".to_string()) };
        let mru = self.workspaces.get(&ws_name).map(|w| w.mru.clone()).unwrap_or_default();
        match command {
            Command::Focus(dir) => {
                let ws = self.workspaces.get(&ws_name).ok_or("the window's workspace is gone")?;
                let target = if tiled {
                    ws.layout.neighbor(current, *dir, &mru)
                } else {
                    // From a floating window: the tiled window nearest in that direction.
                    let from =
                        model.windows.get(&current).and_then(|w| w.info.frame).ok_or("the window has no frame")?;
                    let frames = ws.layout.tiled_frames(shown()?, gaps);
                    nearest(&frames, from, *dir)
                };
                let target = match target {
                    Some(t) => t,
                    None => {
                        // At the edge of the workspace: the next monitor that way.
                        let m = self
                            .resolve_monitor(&MonitorTarget::Direction(*dir))
                            .map_err(|_| format!("no window to the {}", dir.name()))?;
                        let ws = self.monitors[m].workspace.clone();
                        self.switch_to(model, &ws, now, fx);
                        return Ok(());
                    }
                };
                self.focus(model, Some(target), now, fx);
                return Ok(());
            }
            Command::Move(dir) => {
                need_tiled()?;
                let ws = self.workspace_mut(&ws_name);
                if !ws.layout.move_window(current, *dir) {
                    // At the edge: on to the monitor that way, if any.
                    let m = self
                        .resolve_monitor(&MonitorTarget::Direction(*dir))
                        .map_err(|_| format!("cannot move further {}", dir.name()))?;
                    let to = self.monitors[m].workspace.clone();
                    self.move_to_workspace(current, &to);
                    self.set_focused_workspace(&to, fx);
                    self.focus(model, Some(current), now, fx);
                }
            }
            Command::Swap(dir) => {
                need_tiled()?;
                let ws = self.workspace_mut(&ws_name);
                let other = ws
                    .layout
                    .neighbor(current, *dir, &mru)
                    .ok_or_else(|| format!("no window to the {}", dir.name()))?;
                ws.layout.swap(current, other);
            }
            Command::JoinWith(dir) => {
                need_tiled()?;
                self.workspace_mut(&ws_name).layout.join_with(current, *dir)?;
            }
            Command::Resize(dimension, amount) => {
                need_tiled()?;
                let area = shown()?;
                if !self.workspace_mut(&ws_name).layout.resize(current, *dimension, *amount, area, gaps) {
                    return Err("nothing to resize against in that direction".into());
                }
            }
            Command::Layout(args) => {
                let ws = self.workspaces.get(&ws_name).ok_or("the window's workspace is gone")?;
                let orientation = ws.layout.parent_orientation(current);
                let layout = ws.layout.parent_layout(current);
                let holds = |arg: &LayoutArg| match arg {
                    LayoutArg::Tiling => tiled,
                    LayoutArg::Floating => !tiled,
                    LayoutArg::Tiles => tiled && layout == Some(ContainerLayout::Tiles),
                    LayoutArg::Accordion => tiled && layout == Some(ContainerLayout::Accordion),
                    LayoutArg::Horizontal => orientation == Some(Orientation::Horizontal),
                    LayoutArg::Vertical => orientation == Some(Orientation::Vertical),
                    LayoutArg::HorizontalTiles => {
                        orientation == Some(Orientation::Horizontal) && layout == Some(ContainerLayout::Tiles)
                    }
                    LayoutArg::VerticalTiles => {
                        orientation == Some(Orientation::Vertical) && layout == Some(ContainerLayout::Tiles)
                    }
                    LayoutArg::HorizontalAccordion => {
                        orientation == Some(Orientation::Horizontal) && layout == Some(ContainerLayout::Accordion)
                    }
                    LayoutArg::VerticalAccordion => {
                        orientation == Some(Orientation::Vertical) && layout == Some(ContainerLayout::Accordion)
                    }
                };
                let Some(arg) = args.iter().find(|a| !holds(a)).copied() else { return Ok(()) };
                let window = model.windows.get_mut(&current).ok_or("the focused window is gone")?;
                // Only a change between floating and tiled pins the class;
                // turning a container keeps the window's own classification.
                match arg {
                    LayoutArg::Floating => window.forced = Some(Class::Float),
                    _ if !tiled => window.forced = Some(Class::Tile),
                    _ => {}
                }
                self.sync(model);
                let ws = self.workspace_mut(&ws_name);
                ws.touch(current);
                let (o, l) = match arg {
                    LayoutArg::Horizontal => (Some(Orientation::Horizontal), None),
                    LayoutArg::Vertical => (Some(Orientation::Vertical), None),
                    LayoutArg::Tiles => (None, Some(ContainerLayout::Tiles)),
                    LayoutArg::Accordion => (None, Some(ContainerLayout::Accordion)),
                    LayoutArg::HorizontalTiles => (Some(Orientation::Horizontal), Some(ContainerLayout::Tiles)),
                    LayoutArg::VerticalTiles => (Some(Orientation::Vertical), Some(ContainerLayout::Tiles)),
                    LayoutArg::HorizontalAccordion => (Some(Orientation::Horizontal), Some(ContainerLayout::Accordion)),
                    LayoutArg::VerticalAccordion => (Some(Orientation::Vertical), Some(ContainerLayout::Accordion)),
                    LayoutArg::Floating | LayoutArg::Tiling => (None, None),
                };
                if let Some(l) = l {
                    ws.layout.set_parent_layout(current, l);
                }
                if let Some(o) = o {
                    ws.layout.set_parent_orientation(current, o);
                }
            }
            Command::Fullscreen(toggle) => {
                need_tiled()?;
                let ws = self.workspace_mut(&ws_name);
                let on = toggle.apply(ws.layout.fullscreen == Some(current));
                ws.layout.fullscreen = on.then_some(current);
            }
            Command::Close if target.is_none() && self.focus_is_unmanaged(model) => {
                return Err("the focused window is not managed by Fract; close it with Command-W".into());
            }
            Command::CloseAllWindowsButCurrent if target.is_none() && self.focus_is_unmanaged(model) => {
                return Err("the focused window is not managed by Fract".into());
            }
            Command::Close => {
                let w = model.windows.get(&current).ok_or("the focused window is gone")?;
                fx.push(Effect::Close { pid: w.pid, native_id: w.info.native_id });
                return Ok(());
            }
            Command::CloseAllWindowsButCurrent => {
                let ws = self.workspaces.get(&ws_name).ok_or("the window's workspace is gone")?;
                for id in ws.windows() {
                    if id != current
                        && let Some(w) = model.windows.get(&id)
                    {
                        fx.push(Effect::Close { pid: w.pid, native_id: w.info.native_id });
                    }
                }
                return Ok(());
            }
            Command::BalanceSizes => self.workspace_mut(&ws_name).layout.balance(),
            Command::FlattenWorkspaceTree => self.workspace_mut(&ws_name).layout.flatten(),
            Command::MoveNodeToWorkspace { target, focus_follows_window } => {
                let to = self.resolve_workspace(target)?;
                if to == ws_name {
                    return Ok(());
                }
                self.move_to_workspace(current, &to);
                if *focus_follows_window && to != SCRATCHPAD {
                    self.switch_to(model, &to, now, fx);
                    self.focus(model, Some(current), now, fx);
                } else if acts_on_focus {
                    let next = self.next_focus(model, &ws_name, Some(current));
                    self.focus(model, next, now, fx);
                }
            }
            Command::MoveNodeToMonitor(target) => {
                let m = self.resolve_monitor(target)?;
                let to = self.monitors[m].workspace.clone();
                self.move_to_workspace(current, &to);
                if acts_on_focus {
                    let next = self.next_focus(model, &ws_name, Some(current));
                    self.focus(model, next, now, fx);
                }
            }
            Command::Sticky(toggle) => {
                let on = toggle.apply(self.sticky.contains(&current));
                if on {
                    if let Some(w) = model.windows.get_mut(&current) {
                        w.forced = Some(Class::Float);
                    }
                    self.sticky.insert(current);
                    self.sync(model);
                } else {
                    self.sticky.remove(&current);
                    // It belongs to the workspace it is shown on now.
                    let shown = self.focused_workspace.clone();
                    self.move_to_workspace(current, &shown);
                }
            }
            Command::MacosNativeFullscreen(toggle) => {
                let w = model.windows.get(&current).ok_or("the window is gone")?;
                let on = toggle.apply(w.info.fullscreen);
                fx.push(Effect::SetWindowFlag {
                    pid: w.pid,
                    native_id: w.info.native_id,
                    attribute: "AXFullScreen".into(),
                    value: on,
                });
                return Ok(());
            }
            Command::MacosNativeMinimize => {
                let w = model.windows.get(&current).ok_or("the window is gone")?;
                if model.focused_window() == Some(current) {
                    // macOS picks the next window itself, perhaps on a hidden
                    // workspace; treat it like a close instead.
                    self.closed_focus = Some(ws_name.clone());
                }
                fx.push(Effect::SetWindowFlag {
                    pid: w.pid,
                    native_id: w.info.native_id,
                    attribute: "AXMinimized".into(),
                    value: true,
                });
                return Ok(());
            }
            other => return Err(format!("{other:?} cannot run here")),
        }
        self.collect_garbage();
        self.apply(model, false, fx);
        Ok(())
    }

    /// The scratchpad: a hidden workspace for floating windows that come
    /// and go on demand. With a window shown from it, sends it back; with
    /// windows in it, shows the most recent one, centred; otherwise sends the
    /// focused window there.
    fn scratchpad(&mut self, model: &mut Model, now: Instant, fx: &mut Vec<Effect>) -> Result<(), String> {
        if let Some(id) = self.summoned.take()
            && self.home.contains_key(&id)
        {
            self.move_to_workspace(id, SCRATCHPAD);
            let next = self.workspace_mut(&self.focused_workspace.clone()).recent(false);
            self.focus(model, next, now, fx);
        } else if let Some(id) = self.workspaces.get(SCRATCHPAD).and_then(|w| w.recent(false)) {
            let ws = self.focused_workspace.clone();
            self.move_to_workspace(id, &ws);
            if let (Some(w), Some(m)) = (model.windows.get(&id), self.focused_monitor()) {
                let size = w.info.frame.unwrap_or(Rect::new(0.0, 0.0, 800.0, 600.0));
                self.saved.insert(id, centered(&self.monitors[m].screen.visible, size.width, size.height));
            }
            self.summoned = Some(id);
            self.focus(model, Some(id), now, fx);
        } else {
            let current = self.current(model).ok_or("no window has focus, and the scratchpad is empty")?;
            if !self.home.contains_key(&current) {
                return Err("the focused window is not managed by Fract".into());
            }
            if let Some(w) = model.windows.get_mut(&current) {
                w.forced = Some(Class::Float);
            }
            self.sync(model);
            self.move_to_workspace(current, SCRATCHPAD);
            let next = self.workspace_mut(&self.focused_workspace.clone()).recent(false);
            self.focus(model, next, now, fx);
        }
        self.collect_garbage();
        self.apply(model, false, fx);
        Ok(())
    }
}

/// The tiled window nearest to `from` in `dir`, by screen position (used
/// from floating windows, which have no place in the tree).
fn nearest(frames: &[(WindowId, Rect)], from: Rect, dir: Direction) -> Option<WindowId> {
    let (cx, cy) = center(&from);
    frames
        .iter()
        .filter(|(_, r)| {
            let (x, y) = center(r);
            match dir {
                Direction::Left => x < cx,
                Direction::Right => x > cx,
                Direction::Up => y < cy,
                Direction::Down => y > cy,
            }
        })
        .min_by(|(_, a), (_, b)| {
            let d = |r: &Rect| {
                let (x, y) = center(r);
                (x - cx).abs() + (y - cy).abs()
            };
            d(a).total_cmp(&d(b))
        })
        .map(|(id, _)| *id)
}
