//! The config file, `~/.config/fract/fract.toml`, layered over the built-in
//! `config/default-config.toml`. The syntax follows AeroSpace's where the two
//! overlap (`[mode.main.binding]`, `[gaps]`, `[[on-window-detected]]`,
//! `[workspace-to-monitor-force-assignment]`), so `fract import-aerospace`
//! converts an AeroSpace config mostly by copying. Errors name the key they
//! are about, and a file with an error never replaces a working config.

use std::collections::{BTreeMap, HashMap};

use regex_lite::Regex;
use serde::Deserialize;

use crate::command::{self, Command, LayoutArg, WorkspaceTarget};
use crate::keys::{Bindings, Combo, KeyMapping, parse_combo};
use crate::layout::{ContainerLayout, Gaps, Orientation};

const DEFAULT: &str = include_str!("../../../config/default-config.toml");
pub const CONFIG_VERSION: i64 = 1;

/// Which monitor a workspace belongs on.
#[derive(Clone, Debug)]
pub enum MonitorPattern {
    /// The monitor with the menu bar.
    Main,
    /// Any monitor but the main one.
    Secondary,
    /// The n-th monitor from the left, from 1.
    Index(usize),
    /// A monitor whose name matches (case-insensitive).
    Name(Regex),
}

/// An `[[on-window-detected]]` rule: when a new window matches, run commands
/// on it.
#[derive(Clone, Debug)]
pub struct WindowRule {
    pub app_id: Option<String>,
    pub app_name: Option<Regex>,
    pub title: Option<Regex>,
    /// Matches only when the app already has (true) or has no (false) other
    /// window Fract manages: the app's first window is usually its main one.
    pub app_has_other_windows: Option<bool>,
    /// Keep checking the rules after this one matched.
    pub check_further: bool,
    pub run: Vec<Command>,
}

impl WindowRule {
    pub fn matches(&self, bundle_id: Option<&str>, app_name: &str, title: &str, has_other_windows: bool) -> bool {
        self.app_id.as_deref().is_none_or(|id| bundle_id == Some(id))
            && self.app_name.as_ref().is_none_or(|r| r.is_match(app_name))
            && self.title.as_ref().is_none_or(|r| r.is_match(title))
            && self.app_has_other_windows.is_none_or(|want| want == has_other_windows)
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub start_enabled: bool,
    pub key_mapping: KeyMapping,
    pub gaps: Gaps,
    pub default_root_layout: ContainerLayout,
    /// `None` is AeroSpace's "auto": horizontal on a wide screen.
    pub default_root_orientation: Option<Orientation>,
    /// Binding modes by name; "main" is always there.
    pub modes: BTreeMap<String, Bindings>,
    pub rules: Vec<WindowRule>,
    pub workspace_monitors: BTreeMap<String, Vec<MonitorPattern>>,
    pub on_focused_monitor_changed: Vec<Command>,
    /// Apps (bundle ids) that get every key, bindings or not, while in front.
    pub exclude_bindings_for_apps: Vec<String>,
    /// A program and its arguments, started whenever the focused workspace
    /// changes, with `FRACT_FOCUSED_WORKSPACE` and `FRACT_PREV_WORKSPACE` (and
    /// AeroSpace's names for them, so status bar scripts keep working).
    pub exec_on_workspace_change: Vec<String>,
    /// Commands run when the focused window changes (move-mouse,
    /// exec-and-forget).
    pub on_focus_changed: Vec<Command>,
    /// Commands run each time tiling starts.
    pub after_startup_command: Vec<Command>,
    /// Workspaces that exist even when empty (shown in the menu bar list).
    pub persistent_workspaces: Vec<String>,
    /// Show the focused workspace in the menu bar.
    pub menu_bar: bool,
    /// `fract exec-and-forget` from the command line (or any program talking
    /// to Fract's socket) may start programs. Off by default: such programs
    /// would run as a child of Fract, perhaps with its Accessibility
    /// permission. Key bindings and callbacks can always use it.
    pub exec_from_command_line: bool,
    /// Window titles appear in `list-windows`, `tree`, `subscribe` and
    /// `debug-window`. macOS shows titles only to apps with a permission;
    /// `false` keeps any program that talks to Fract from reading them.
    pub command_line_titles: bool,
}

impl PartialEq for Config {
    /// Compared by what changes behaviour that tests look at; regexes have no
    /// equality.
    fn eq(&self, other: &Config) -> bool {
        self.start_enabled == other.start_enabled
            && self.key_mapping == other.key_mapping
            && self.gaps == other.gaps
            && self.modes == other.modes
            && self.rules.len() == other.rules.len()
    }
}

#[derive(Deserialize, Default)]
#[serde(untagged)]
enum OneOrMany {
    #[default]
    None,
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    fn list(self) -> Vec<String> {
        match self {
            OneOrMany::None => Vec::new(),
            OneOrMany::One(s) => vec![s],
            OneOrMany::Many(v) => v,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawKeyMapping {
    Name(String),
    Table(RawKeyMappingTable),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKeyMappingTable {
    preset: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawInner {
    Both(f64),
    Split(RawInnerTable),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawInnerTable {
    horizontal: Option<f64>,
    vertical: Option<f64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawOuter {
    All(f64),
    Sides(RawOuterTable),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOuterTable {
    left: Option<f64>,
    right: Option<f64>,
    top: Option<f64>,
    bottom: Option<f64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawGaps {
    inner: Option<RawInner>,
    outer: Option<RawOuter>,
}

/// A built-in binding's key name for a Colemak typist: the last key j, k or l
/// becomes n, e or i, which sit where Vim's keys do.
fn colemak_direction(key: &str) -> String {
    let (mods, last) = key.rsplit_once('-').map_or(("", key), |(m, l)| (m, l));
    let last = match last {
        "j" => "n",
        "k" => "e",
        "l" => "i",
        other => other,
    };
    if mods.is_empty() { last.to_string() } else { format!("{mods}-{last}") }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMode {
    #[serde(default)]
    binding: BTreeMap<String, OneOrMany>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct RawIf {
    app_id: Option<String>,
    app_name_regex_substring: Option<String>,
    window_title_regex_substring: Option<String>,
    app_has_other_windows: Option<bool>,
    /// Accepted for AeroSpace configs; Fract applies rules at any time.
    during_aerospace_startup: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct RawRule {
    #[serde(rename = "if", default)]
    condition: RawIf,
    check_further_callbacks: Option<bool>,
    #[serde(default)]
    run: OneOrMany,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Raw {
    config_version: Option<i64>,
    start_enabled: Option<bool>,
    key_mapping: Option<RawKeyMapping>,
    default_root_container_layout: Option<String>,
    default_root_container_orientation: Option<String>,
    accordion_padding: Option<f64>,
    /// Fract always normalizes; `false` is refused.
    enable_normalization_flatten_containers: Option<bool>,
    enable_normalization_opposite_orientation_for_nested_containers: Option<bool>,
    on_focused_monitor_changed: Option<OneOrMany>,
    exclude_bindings_for_apps: Option<Vec<String>>,
    exec_on_workspace_change: Option<Vec<String>>,
    on_focus_changed: Option<OneOrMany>,
    after_startup_command: Option<OneOrMany>,
    persistent_workspaces: Option<Vec<String>>,
    menu_bar: Option<bool>,
    exec_from_command_line: Option<bool>,
    command_line_titles: Option<bool>,
    gaps: Option<RawGaps>,
    mode: Option<BTreeMap<String, RawMode>>,
    on_window_detected: Option<Vec<RawRule>>,
    workspace_to_monitor_force_assignment: Option<BTreeMap<String, toml::Value>>,
}

fn non_negative(name: &str, v: Option<f64>) -> Result<Option<f64>, String> {
    match v {
        Some(x) if !x.is_finite() || x < 0.0 => Err(format!("{name} must be zero or more")),
        other => Ok(other),
    }
}

fn commands(key: &str, lines: Vec<String>) -> Result<Vec<Command>, String> {
    if lines.is_empty() {
        return Err(format!("{key}: no command"));
    }
    lines.iter().map(|l| command::parse(l).map_err(|e| format!("{key}: {e}"))).collect()
}

/// Window rules may only float, tile or place the new window.
fn rule_can_run(c: &Command) -> bool {
    matches!(c, Command::Layout(args) if args.iter().all(|a| matches!(a, LayoutArg::Floating | LayoutArg::Tiling)))
        || matches!(c, Command::MoveNodeToWorkspace { target: WorkspaceTarget::Name(_), .. })
}

fn regex(key: &str, pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| format!("{key}: not a valid regular expression: {e}"))
}

impl Config {
    pub fn builtin() -> Config {
        Config::layered(None).expect("the built-in config is valid")
    }

    /// The built-in config with the user's file on top.
    pub fn parse(user: &str) -> Result<Config, String> {
        Config::layered(Some(user))
    }

    /// Bindings of the given mode (the main mode if it does not exist).
    pub fn bindings(&self, mode: &str) -> &Bindings {
        self.modes.get(mode).or_else(|| self.modes.get("main")).expect("main mode exists")
    }

    fn layered(user: Option<&str>) -> Result<Config, String> {
        let base: Raw = toml::from_str(DEFAULT).map_err(|e| format!("built-in config: {e}"))?;
        let user: Raw = match user {
            Some(text) => toml::from_str(text).map_err(|e| e.to_string().trim_end().to_string())?,
            None => Raw::default(),
        };
        if let Some(v) = user.config_version
            && v != CONFIG_VERSION
        {
            return Err(format!(
                "config-version {v} is not supported; this Fract reads version {CONFIG_VERSION} \
                 (for an AeroSpace config, run: fract import-aerospace)"
            ));
        }
        for (name, value) in [
            ("enable-normalization-flatten-containers", user.enable_normalization_flatten_containers),
            (
                "enable-normalization-opposite-orientation-for-nested-containers",
                user.enable_normalization_opposite_orientation_for_nested_containers,
            ),
        ] {
            if value == Some(false) {
                return Err(format!("{name}: Fract always normalizes the tree; remove the line or set it to true"));
            }
        }
        let mapping_name = match user.key_mapping.or(base.key_mapping) {
            Some(RawKeyMapping::Name(n)) | Some(RawKeyMapping::Table(RawKeyMappingTable { preset: n })) => n,
            None => "qwerty".into(),
        };
        let key_mapping = KeyMapping::parse(&mapping_name)
            .ok_or_else(|| format!("key-mapping.preset: expected \"qwerty\" or \"colemak\", not {mapping_name:?}"))?;

        let mut gaps = Gaps::uniform(0.0, 0.0);
        for raw in [base.gaps.unwrap_or_default(), user.gaps.unwrap_or_default()] {
            match raw.inner {
                Some(RawInner::Both(v)) => {
                    let v = non_negative("gaps.inner", Some(v))?.unwrap_or(0.0);
                    (gaps.inner_horizontal, gaps.inner_vertical) = (v, v);
                }
                Some(RawInner::Split(t)) => {
                    if let Some(v) = non_negative("gaps.inner.horizontal", t.horizontal)? {
                        gaps.inner_horizontal = v;
                    }
                    if let Some(v) = non_negative("gaps.inner.vertical", t.vertical)? {
                        gaps.inner_vertical = v;
                    }
                }
                None => {}
            }
            match raw.outer {
                Some(RawOuter::All(v)) => {
                    let v = non_negative("gaps.outer", Some(v))?.unwrap_or(0.0);
                    (gaps.outer_left, gaps.outer_right, gaps.outer_top, gaps.outer_bottom) = (v, v, v, v);
                }
                Some(RawOuter::Sides(t)) => {
                    for (name, value, field) in [
                        ("left", t.left, &mut gaps.outer_left),
                        ("right", t.right, &mut gaps.outer_right),
                        ("top", t.top, &mut gaps.outer_top),
                        ("bottom", t.bottom, &mut gaps.outer_bottom),
                    ] {
                        if let Some(v) = non_negative(&format!("gaps.outer.{name}"), value)? {
                            *field = v;
                        }
                    }
                }
                None => {}
            }
        }
        if let Some(p) = non_negative("accordion-padding", user.accordion_padding.or(base.accordion_padding))? {
            gaps.accordion_padding = p;
        }

        let layout_name = user.default_root_container_layout.or(base.default_root_container_layout);
        let default_root_layout = match layout_name.as_deref() {
            None | Some("tiles") => ContainerLayout::Tiles,
            Some("accordion") => ContainerLayout::Accordion,
            Some(other) => {
                return Err(format!("default-root-container-layout: expected tiles or accordion, not {other:?}"));
            }
        };
        let orientation_name = user.default_root_container_orientation.or(base.default_root_container_orientation);
        let default_root_orientation = match orientation_name.as_deref() {
            None | Some("auto") => None,
            Some("horizontal") => Some(Orientation::Horizontal),
            Some("vertical") => Some(Orientation::Vertical),
            Some(other) => {
                return Err(format!(
                    "default-root-container-orientation: expected auto, horizontal or vertical, not {other:?}"
                ));
            }
        };

        let own_bindings = user.mode.is_some();
        let mut raw_modes = user.mode.or(base.mode).unwrap_or_default();
        if !own_bindings && key_mapping == KeyMapping::Colemak {
            // The built-in direction keys are Vim's h j k l on a US keyboard;
            // on Colemak the same places type h n e i.
            for raw in raw_modes.values_mut() {
                raw.binding =
                    std::mem::take(&mut raw.binding).into_iter().map(|(k, v)| (colemak_direction(&k), v)).collect();
            }
        }
        if !raw_modes.contains_key("main") {
            return Err("mode.main: the main binding mode is missing".into());
        }
        let mut modes = BTreeMap::new();
        for (mode, raw) in raw_modes {
            let mut bindings = Bindings::default();
            let mut seen: HashMap<Combo, String> = HashMap::new();
            for (key, value) in raw.binding {
                let path = format!("mode.{mode}.binding.{key}");
                let combo = parse_combo(&key, key_mapping).map_err(|e| format!("{path}: {e}"))?;
                if mode == "main" && !combo.safe_for_typing() {
                    return Err(format!(
                        "{path}: main-mode bindings need alt, ctrl or cmd, or a function key, \
                         or the key could not be typed any more"
                    ));
                }
                if let Some(other) = seen.insert(combo, key.to_string()) {
                    return Err(format!("mode.{mode}.binding.{other} and {path} are the same keys"));
                }
                bindings.insert(combo, commands(&path, value.list())?);
            }
            modes.insert(mode, bindings);
        }
        for (mode, bindings) in &modes {
            for c in bindings.commands() {
                if let Command::Mode(target) = c
                    && !modes.contains_key(target)
                {
                    return Err(format!("mode.{mode}: a binding switches to mode {target:?}, which is not defined"));
                }
            }
        }

        let mut rules = Vec::new();
        for (i, raw) in user.on_window_detected.or(base.on_window_detected).unwrap_or_default().into_iter().enumerate()
        {
            let path = format!("on-window-detected[{i}]");
            let run = commands(&format!("{path}.run"), raw.run.list())?;
            for c in &run {
                if !rule_can_run(c) {
                    return Err(format!(
                        "{path}.run: rules can run only 'layout floating', 'layout tiling' and \
                         'move-node-to-workspace <name>', not {c:?}"
                    ));
                }
            }
            let cond = raw.condition;
            let _ = cond.during_aerospace_startup;
            rules.push(WindowRule {
                app_id: cond.app_id,
                app_name: cond
                    .app_name_regex_substring
                    .map(|p| regex(&format!("{path}.if.app-name-regex-substring"), &p))
                    .transpose()?,
                title: cond
                    .window_title_regex_substring
                    .map(|p| regex(&format!("{path}.if.window-title-regex-substring"), &p))
                    .transpose()?,
                app_has_other_windows: cond.app_has_other_windows,
                check_further: raw.check_further_callbacks.unwrap_or(false),
                run,
            });
        }

        let mut workspace_monitors = BTreeMap::new();
        for (ws, value) in user
            .workspace_to_monitor_force_assignment
            .or(base.workspace_to_monitor_force_assignment)
            .unwrap_or_default()
        {
            let path = format!("workspace-to-monitor-force-assignment.{ws}");
            let items = match value {
                toml::Value::Array(a) => a,
                other => vec![other],
            };
            let mut patterns = Vec::new();
            for item in items {
                patterns.push(match item {
                    toml::Value::Integer(n) if n > 0 => MonitorPattern::Index(n as usize),
                    toml::Value::String(s) if s == "main" => MonitorPattern::Main,
                    toml::Value::String(s) if s == "secondary" => MonitorPattern::Secondary,
                    toml::Value::String(s) => MonitorPattern::Name(regex(&path, &format!("(?i){s}"))?),
                    other => {
                        return Err(format!("{path}: expected a monitor number, name, main or secondary, not {other}"));
                    }
                });
            }
            workspace_monitors.insert(ws, patterns);
        }

        let on_focused_monitor_changed = match user.on_focused_monitor_changed.or(base.on_focused_monitor_changed) {
            Some(list) => {
                let list = list.list();
                if list.is_empty() { Vec::new() } else { commands("on-focused-monitor-changed", list)? }
            }
            None => Vec::new(),
        };
        // Only move-mouse runs after a monitor change; anything else would be accepted and then ignored.
        if let Some(c) = on_focused_monitor_changed.iter().find(|c| !matches!(c, Command::MoveMouse(_))) {
            return Err(format!("on-focused-monitor-changed: only move-mouse can run here, not {c:?}"));
        }

        let exec_on_workspace_change =
            user.exec_on_workspace_change.or(base.exec_on_workspace_change).unwrap_or_default();
        let on_focus_changed = match user.on_focus_changed.or(base.on_focus_changed).map(OneOrMany::list) {
            Some(list) if !list.is_empty() => commands("on-focus-changed", list)?,
            _ => Vec::new(),
        };
        // Callbacks that move focus themselves would call themselves again.
        if let Some(c) =
            on_focus_changed.iter().find(|c| !matches!(c, Command::MoveMouse(_) | Command::ExecAndForget(_)))
        {
            return Err(format!("on-focus-changed: only move-mouse and exec-and-forget can run here, not {c:?}"));
        }
        let after_startup_command = match user.after_startup_command.or(base.after_startup_command).map(OneOrMany::list)
        {
            Some(list) if !list.is_empty() => commands("after-startup-command", list)?,
            _ => Vec::new(),
        };
        if let Some(c) = after_startup_command.iter().find(|c| matches!(c, Command::Enable(_))) {
            return Err(format!("after-startup-command: {c:?} would switch tiling from inside its own start"));
        }

        Ok(Config {
            start_enabled: user.start_enabled.or(base.start_enabled).unwrap_or(false),
            key_mapping,
            gaps,
            default_root_layout,
            default_root_orientation,
            modes,
            rules,
            workspace_monitors,
            on_focused_monitor_changed,
            exclude_bindings_for_apps: user
                .exclude_bindings_for_apps
                .or(base.exclude_bindings_for_apps)
                .unwrap_or_default(),
            exec_on_workspace_change,
            on_focus_changed,
            after_startup_command,
            persistent_workspaces: user.persistent_workspaces.or(base.persistent_workspaces).unwrap_or_default(),
            menu_bar: user.menu_bar.or(base.menu_bar).unwrap_or(true),
            exec_from_command_line: user.exec_from_command_line.or(base.exec_from_command_line).unwrap_or(false),
            command_line_titles: user.command_line_titles.or(base.command_line_titles).unwrap_or(true),
        })
    }
}

/// AeroSpace settings Fract does not have, with what to do instead.
const AEROSPACE_UNSUPPORTED: &[(&str, &str)] = &[
    ("after-login-command", "not supported; use after-startup-command"),
    ("start-at-login", "use: fract service install"),
    ("automatically-unhide-macos-hidden-apps", "not supported; hidden apps stay hidden"),
    ("auto-reload-config", "not needed: Fract always reloads its config when the file changes"),
];

/// Every top-level key a Fract config accepts.
const TOP_LEVEL_KEYS: &[&str] = &[
    "config-version",
    "start-enabled",
    "key-mapping",
    "default-root-container-layout",
    "default-root-container-orientation",
    "accordion-padding",
    "enable-normalization-flatten-containers",
    "enable-normalization-opposite-orientation-for-nested-containers",
    "on-focused-monitor-changed",
    "exclude-bindings-for-apps",
    "exec-on-workspace-change",
    "on-focus-changed",
    "after-startup-command",
    "persistent-workspaces",
    "menu-bar",
    "exec-from-command-line",
    "command-line-titles",
    "gaps",
    "mode",
    "on-window-detected",
    "workspace-to-monitor-force-assignment",
];

const RULE_KEYS: &[&str] = &["if", "check-further-callbacks", "run"];
const RULE_CONDITION_KEYS: &[&str] = &[
    "app-id",
    "app-name-regex-substring",
    "window-title-regex-substring",
    "app-has-other-windows",
    "during-aerospace-startup",
];

fn string_lines(value: Option<&toml::Value>) -> Vec<String> {
    match value {
        Some(toml::Value::String(s)) => vec![s.clone()],
        Some(toml::Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
        _ => Vec::new(),
    }
}

/// Keeps a gap number; a per-monitor list becomes its last entry, which
/// AeroSpace uses for every monitor not named in the list.
fn keep_gap_number(path: &str, value: &mut toml::Value, notes: &mut Vec<String>) -> bool {
    if let toml::Value::Array(items) = value {
        match items.last().filter(|v| v.is_integer() || v.is_float()).cloned() {
            Some(last) => {
                notes.push(format!(
                    "{path}: Fract has one value for all monitors, not a list per monitor; using the last entry, {last}"
                ));
                *value = last;
            }
            None => {
                notes.push(format!("{path}: a list without a plain number at the end is not supported; left out"));
                return false;
            }
        }
    }
    let number = match value {
        toml::Value::Integer(n) => Some(*n as f64),
        toml::Value::Float(f) => Some(*f),
        _ => None,
    };
    match number {
        Some(n) if n.is_finite() && n >= 0.0 => true,
        _ => {
            notes.push(format!("{path}: expected a number of zero or more; left out"));
            false
        }
    }
}

fn clean_gaps(gaps: &mut toml::Table, notes: &mut Vec<String>) {
    for key in gaps.keys().cloned().collect::<Vec<_>>() {
        let allowed: &[&str] = match key.as_str() {
            "inner" => &["horizontal", "vertical"],
            "outer" => &["left", "right", "top", "bottom"],
            _ => {
                gaps.remove(&key);
                notes.push(format!("gaps.{key}: not a Fract setting; left out"));
                continue;
            }
        };
        let path = format!("gaps.{key}");
        let keep = match gaps.get_mut(&key) {
            Some(toml::Value::Table(sides)) => {
                for side in sides.keys().cloned().collect::<Vec<_>>() {
                    let side_path = format!("{path}.{side}");
                    let keep = if allowed.contains(&side.as_str()) {
                        keep_gap_number(&side_path, sides.get_mut(&side).expect("key just listed"), notes)
                    } else {
                        notes.push(format!("{side_path}: not a Fract setting; left out"));
                        false
                    };
                    if !keep {
                        sides.remove(&side);
                    }
                }
                true
            }
            Some(value) => keep_gap_number(&path, value, notes),
            None => true,
        };
        if !keep {
            gaps.remove(&key);
        }
    }
}

/// Keeps the commands of a callback setting that parse and may run there; a
/// setting left with no command is removed.
fn clean_callback(table: &mut toml::Table, key: &str, can_run: fn(&Command) -> bool, notes: &mut Vec<String>) {
    let Some(value) = table.get(key) else { return };
    let lines = string_lines(Some(value));
    let kept: Vec<&String> = lines
        .iter()
        .filter(|l| match command::parse(l) {
            Ok(c) if can_run(&c) => true,
            Ok(_) => {
                notes.push(format!("{key}: {l:?} cannot run here; left out"));
                false
            }
            Err(e) => {
                notes.push(format!("{key}: {l:?}: {e}; left out"));
                false
            }
        })
        .collect();
    if kept.len() == lines.len() {
        return;
    }
    if kept.is_empty() {
        table.remove(key);
    } else {
        let kept = kept.into_iter().map(|l| toml::Value::String(l.clone())).collect();
        table.insert(key.into(), toml::Value::Array(kept));
    }
}

fn clean_bindings(table: &mut toml::Table, notes: &mut Vec<String>) {
    let mapping_name = match table.get("key-mapping") {
        Some(toml::Value::String(n)) => n.clone(),
        Some(toml::Value::Table(t)) => t.get("preset").and_then(|v| v.as_str()).unwrap_or("qwerty").to_string(),
        _ => "qwerty".into(),
    };
    let mapping = KeyMapping::parse(&mapping_name).unwrap_or(KeyMapping::Qwerty);
    let Some(toml::Value::Table(modes)) = table.get_mut("mode") else { return };
    let mode_names: Vec<String> = modes.keys().cloned().collect();
    for (mode, value) in modes.iter_mut() {
        let Some(toml::Value::Table(bindings)) = value.get_mut("binding") else { continue };
        let mut seen: HashMap<Combo, String> = HashMap::new();
        let mut dropped = Vec::new();
        bindings.retain(|key, value| {
            let path = format!("mode.{mode}.binding.{key}");
            let lines = string_lines(Some(value));
            let commands = match lines.iter().map(|l| command::parse(l)).collect::<Result<Vec<_>, _>>() {
                Ok(c) if !lines.is_empty() => c,
                Ok(_) => {
                    dropped.push(format!("{path}: empty"));
                    return false;
                }
                Err(e) => {
                    dropped.push(format!("{path} = {lines:?}: {e}"));
                    return false;
                }
            };
            let combo = match parse_combo(key, mapping) {
                Ok(c) => c,
                Err(e) => {
                    dropped.push(format!("{path}: {e}; the key is not supported"));
                    return false;
                }
            };
            if mode == "main" && !combo.safe_for_typing() {
                dropped.push(format!("{path}: main-mode bindings need alt, ctrl or cmd, or a function key"));
                return false;
            }
            if let Some(target) = commands.iter().find_map(|c| match c {
                Command::Mode(t) if !mode_names.contains(t) => Some(t),
                _ => None,
            }) {
                dropped.push(format!("{path}: switches to mode {target:?}, which is not defined"));
                return false;
            }
            if let Some(other) = seen.insert(combo, key.to_string()) {
                dropped.push(format!("{path}: the same keys as {other}, which is kept"));
                return false;
            }
            true
        });
        notes.extend(dropped);
    }
}

fn clean_rules(rules: &mut Vec<toml::Value>, notes: &mut Vec<String>) {
    rules.retain(|rule| {
        let app = rule.get("if").and_then(|c| c.get("app-id")).and_then(|v| v.as_str()).unwrap_or("any app");
        let mut unknown: Vec<String> = Vec::new();
        if let Some(t) = rule.as_table() {
            unknown.extend(t.keys().filter(|k| !RULE_KEYS.contains(&k.as_str())).cloned());
        }
        if let Some(t) = rule.get("if").and_then(|c| c.as_table()) {
            unknown.extend(t.keys().filter(|k| !RULE_CONDITION_KEYS.contains(&k.as_str())).map(|k| format!("if.{k}")));
            for key in ["app-name-regex-substring", "window-title-regex-substring"] {
                if let Some(p) = t.get(key).and_then(|v| v.as_str())
                    && let Err(e) = Regex::new(p)
                {
                    notes.push(format!(
                        "on-window-detected for {app}: if.{key} is not a valid regular expression ({e}); rule left out"
                    ));
                    return false;
                }
            }
        }
        if !unknown.is_empty() {
            notes.push(format!(
                "on-window-detected for {app}: Fract has no {}; the whole rule is left out",
                unknown.join(", ")
            ));
            return false;
        }
        let run = string_lines(rule.get("run"));
        if run.iter().all(|l| command::parse(l).is_ok_and(|c| rule_can_run(&c))) {
            return true;
        }
        notes.push(format!(
            "on-window-detected for {app}: runs {run:?}; rules can only float, tile or move a window. \
             Fract waits for late window titles, so a title rule usually replaces a script \
             (see docs/aerospace-migration.md)"
        ));
        false
    });
}

/// Converts an AeroSpace config to a Fract config. Returns the new file and
/// notes about everything left out. What Fract cannot read is dropped one
/// piece at a time (a setting, a binding, a rule, a gap value), each with a
/// note, so the result always loads.
pub fn import_aerospace(text: &str) -> Result<(String, Vec<String>), String> {
    let mut table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let mut notes = Vec::new();
    table.insert("config-version".into(), toml::Value::Integer(CONFIG_VERSION));
    for (key, note) in AEROSPACE_UNSUPPORTED {
        if let Some(value) = table.remove(*key) {
            if *key == "start-at-login" && value.as_bool() == Some(true) {
                notes.push(
                    "start-at-login: use start-enabled = true (tile from the start) together with: fract service install"
                        .into(),
                );
            } else {
                notes.push(format!("{key}: {note}"));
            }
        }
    }
    for key in
        ["enable-normalization-flatten-containers", "enable-normalization-opposite-orientation-for-nested-containers"]
    {
        if table.get(key).and_then(|v| v.as_bool()) == Some(false) {
            table.remove(key);
            notes.push(format!("{key}: Fract always normalizes the tree; the setting is left out"));
        }
    }
    for key in table.keys().filter(|k| !TOP_LEVEL_KEYS.contains(&k.as_str())).cloned().collect::<Vec<_>>() {
        table.remove(&key);
        notes.push(format!("{key}: not a Fract setting; left out"));
    }
    if let Some(toml::Value::Table(km)) = table.get_mut("key-mapping")
        && km.remove("key-notation-to-key-code").is_some()
    {
        notes.push("key-mapping.key-notation-to-key-code: not supported; use key-mapping.preset".into());
    }
    if let Some(toml::Value::Table(gaps)) = table.get_mut("gaps") {
        clean_gaps(gaps, &mut notes);
    } else if table.remove("gaps").is_some() {
        notes.push("gaps: expected a table; left out".into());
    }
    clean_callback(&mut table, "on-focused-monitor-changed", |c| matches!(c, Command::MoveMouse(_)), &mut notes);
    clean_callback(
        &mut table,
        "on-focus-changed",
        |c| matches!(c, Command::MoveMouse(_) | Command::ExecAndForget(_)),
        &mut notes,
    );
    clean_callback(&mut table, "after-startup-command", |c| !matches!(c, Command::Enable(_)), &mut notes);
    clean_bindings(&mut table, &mut notes);
    if let Some(toml::Value::Array(rules)) = table.get_mut("on-window-detected") {
        clean_rules(rules, &mut notes);
    }
    let out = toml::to_string_pretty(&table).map_err(|e| e.to_string())?;
    // The result must load; anything else is a bug worth seeing at once.
    Config::parse(&out).map_err(|e| format!("the converted config does not load: {e}"))?;
    Ok((out, notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::FLAG_ALTERNATE;
    use crate::layout::Direction;

    #[test]
    fn the_built_in_config_is_valid() {
        let c = Config::builtin();
        assert!(!c.start_enabled);
        assert_eq!(c.gaps, Gaps::uniform(0.0, 0.0));
        assert_eq!(c.bindings("main").find(4, FLAG_ALTERNATE), Some(&[Command::Focus(Direction::Left)][..]));
    }

    #[test]
    fn user_settings_layer_over_the_defaults() {
        let c = Config::parse("[gaps]\ninner.horizontal = 8\nouter.top = 4\n").unwrap();
        assert_eq!((c.gaps.inner_horizontal, c.gaps.inner_vertical, c.gaps.outer_top), (8.0, 0.0, 4.0));
        assert!(!c.bindings("main").is_empty(), "no [mode] table: the built-in one stays");
        let c = Config::parse("[mode.main.binding]\nalt-x = \"close\"\n").unwrap();
        assert_eq!(c.bindings("main").len(), 1, "a [mode] table replaces the built-in one");
    }

    #[test]
    fn the_colemak_preset_alone_moves_the_direction_keys() {
        let c = Config::parse("key-mapping.preset = \"colemak\"\n").unwrap();
        // alt-n (Colemak n, on the US j key 38) focuses down, as alt-j does on qwerty.
        assert_eq!(c.bindings("main").find(38, FLAG_ALTERNATE), Some(&[Command::Focus(Direction::Down)][..]));
        // alt-i (Colemak i, on the US l key 37) focuses right.
        assert_eq!(c.bindings("main").find(37, FLAG_ALTERNATE), Some(&[Command::Focus(Direction::Right)][..]));
        let qwerty = Config::parse("config-version = 1\n").unwrap();
        assert_eq!(qwerty.bindings("main").find(38, FLAG_ALTERNATE), Some(&[Command::Focus(Direction::Down)][..]));
        assert_eq!(colemak_direction("alt-shift-k"), "alt-shift-e");
        assert_eq!(colemak_direction("alt-minus"), "alt-minus");
    }

    #[test]
    fn the_colemak_example_maps_letters_to_colemak_keys() {
        let c = Config::parse(include_str!("../../../config/examples/colemak.toml")).unwrap();
        assert_eq!(c.key_mapping, KeyMapping::Colemak);
        // Colemak n is on the US j key (38).
        assert_eq!(c.bindings("main").find(38, FLAG_ALTERNATE), Some(&[Command::Focus(Direction::Down)][..]));
        // Service mode: esc reloads and goes back to main.
        assert_eq!(c.bindings("service").find(53, 0).map(|c| c.len()), Some(2));
    }

    #[test]
    fn errors_name_the_key() {
        assert!(Config::parse("gapz = 1").unwrap_err().contains("gapz"));
        assert!(Config::parse("[gaps]\ninner = -1").unwrap_err().contains("gaps.inner"));
        assert!(Config::parse("config-version = 2").unwrap_err().contains("import-aerospace"));
        assert!(Config::parse("key-mapping.preset = \"dvorak\"").unwrap_err().contains("key-mapping"));
        let e = Config::parse("[mode.main.binding]\nalt-h = \"focus sideways\"").unwrap_err();
        assert!(e.starts_with("mode.main.binding.alt-h:"), "{e}");
        let e = Config::parse("[mode.main.binding]\nalt-h = \"close\"\noption-h = \"close\"").unwrap_err();
        assert!(e.contains("same keys"), "{e}");
        let e = Config::parse("[mode.main.binding]\nh = \"close\"").unwrap_err();
        assert!(e.contains("need alt, ctrl or cmd"), "{e}");
        let e = Config::parse("[mode.main.binding]\nalt-h = \"mode nowhere\"").unwrap_err();
        assert!(e.contains("not defined"), "{e}");
        let e = Config::parse("[[on-window-detected]]\nrun = \"close\"").unwrap_err();
        assert!(e.contains("rules can run only"), "{e}");
        assert!(Config::parse("enable-normalization-flatten-containers = false").unwrap_err().contains("always"));
    }

    #[test]
    fn rules_and_monitor_assignments_parse() {
        let c = Config::parse(
            "[[on-window-detected]]\nif.app-id = 'com.apple.finder'\nrun = 'layout floating'\n\
             [[on-window-detected]]\nif.window-title-regex-substring = '(?i)picture'\ncheck-further-callbacks = true\n\
             run = ['layout floating', 'move-node-to-workspace M']\n\
             [workspace-to-monitor-force-assignment]\n1 = 'main'\n2 = ['secondary', 'dell']\n3 = 2\n",
        )
        .unwrap();
        assert_eq!(c.rules.len(), 2);
        assert!(c.rules[0].matches(Some("com.apple.finder"), "Finder", "Documents", false));
        assert!(!c.rules[0].matches(Some("com.apple.Safari"), "Safari", "x", false));
        assert!(c.rules[1].matches(None, "Any", "Picture in Picture", true));
        assert_eq!(c.workspace_monitors["2"].len(), 2);
        assert!(matches!(c.workspace_monitors["3"][0], MonitorPattern::Index(2)));
        let first_window =
            Config::parse("[[on-window-detected]]\nif.app-has-other-windows = true\nrun = 'layout floating'").unwrap();
        assert!(first_window.rules[0].matches(None, "Mail", "Event", true));
        assert!(!first_window.rules[0].matches(None, "Mail", "Inbox", false));
    }

    #[test]
    fn callbacks_and_persistent_workspaces_parse() {
        let c = Config::parse(
            "exec-on-workspace-change = ['/bin/bash', '-c', 'sketchybar --trigger aerospace_workspace_change']\n\
             on-focus-changed = ['move-mouse window-lazy-center']\n\
             after-startup-command = ['workspace 1']\npersistent-workspaces = ['1', '2', 'M']\nmenu-bar = false\n",
        )
        .unwrap();
        assert_eq!(c.exec_on_workspace_change.len(), 3);
        assert_eq!(c.on_focus_changed.len(), 1);
        assert_eq!(c.after_startup_command.len(), 1);
        assert_eq!(c.persistent_workspaces, vec!["1", "2", "M"]);
        assert!(!c.menu_bar);
        assert!(Config::builtin().menu_bar);
        assert!(Config::parse("on-focus-changed = ['focus left']").unwrap_err().contains("only move-mouse"));
        assert!(Config::parse("on-focused-monitor-changed = ['move-mouse monitor-lazy-center']").is_ok());
        let e = Config::parse("on-focused-monitor-changed = ['focus left']").unwrap_err();
        assert!(e.starts_with("on-focused-monitor-changed: only move-mouse"), "{e}");
        let e = Config::parse("on-focused-monitor-changed = ['move-mouse monitor-lazy-center', 'close']").unwrap_err();
        assert!(e.contains("only move-mouse"), "{e}");
    }

    #[test]
    fn an_aerospace_config_imports_with_notes() {
        let aerospace = r#"
config-version = 2
after-startup-command = []
start-at-login = true
enable-normalization-flatten-containers = true
enable-normalization-opposite-orientation-for-nested-containers = true
accordion-padding = 30
default-root-container-layout = 'tiles'
default-root-container-orientation = 'auto'
on-focused-monitor-changed = ['move-mouse monitor-lazy-center']
automatically-unhide-macos-hidden-apps = false
[key-mapping]
    preset = 'colemak'
[gaps]
    inner.horizontal = 0
    inner.vertical =   0
    outer.left =       0
    outer.bottom =     0
    outer.top =        0
    outer.right =      0
[mode.main.binding]
    alt-n = 'focus down'
    alt-1 = 'workspace 1'
    alt-tab = 'workspace-back-and-forth'
    alt-shift-tab = 'move-workspace-to-monitor --wrap-around next'
    alt-shift-semicolon = 'mode service'
    alt-x = 'summon-dragons'
[mode.service.binding]
    esc = ['reload-config', 'mode main']
    backspace = ['close-all-windows-but-current', 'mode main']
    down = 'volume down'
[[on-window-detected]]
    if.app-id = 'com.apple.finder'
    run = 'layout floating'
"#;
        let (out, notes) = import_aerospace(aerospace).unwrap();
        let c = Config::parse(&out).unwrap();
        assert_eq!(c.key_mapping, KeyMapping::Colemak);
        assert_eq!(c.bindings("main").len(), 5);
        assert_eq!(c.bindings("service").len(), 3);
        assert_eq!(c.rules.len(), 1);
        assert!(notes.iter().any(|n| n.contains("start-at-login")));
        assert!(notes.iter().any(|n| n.contains("summon-dragons")));
    }

    fn import(text: &str) -> (Config, String, Vec<String>) {
        let (out, notes) = import_aerospace(text).unwrap();
        (Config::parse(&out).unwrap(), out, notes)
    }

    #[test]
    fn import_drops_unknown_top_level_keys() {
        let (_, out, notes) = import(
            "accordion-padding = 10\non-mode-changed = ['exec-and-forget true']\n[exec]\ninherit-env-vars = true\n[exec.env-vars]\nPATH = '/x'\n",
        );
        assert!(notes.iter().any(|n| n.starts_with("exec:")), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("on-mode-changed:")), "{notes:?}");
        assert!(!out.contains("exec") && !out.contains("on-mode-changed"), "{out}");
        assert!(out.contains("accordion-padding"));
    }

    #[test]
    fn import_drops_binding_keys_fract_does_not_know() {
        let (c, _, notes) = import(
            "[mode.main.binding]\nalt-h = 'focus left'\nalt-pageUp = 'focus up'\nalt-home = 'focus down'\n\
             alt-keypad1 = 'workspace 1'\nalt-f13 = 'workspace 2'\n",
        );
        assert_eq!(c.bindings("main").len(), 1);
        assert!(c.bindings("main").find(4, FLAG_ALTERNATE).is_some());
        for key in ["alt-pageUp", "alt-home", "alt-keypad1", "alt-f13"] {
            assert!(notes.iter().any(|n| n.starts_with(&format!("mode.main.binding.{key}:"))), "{key}: {notes:?}");
        }
    }

    #[test]
    fn import_drops_a_key_that_is_unknown_for_certain() {
        let (c, _, notes) = import("[mode.main.binding]\nalt-h = 'focus left'\nalt-nonsense = 'focus up'\n");
        assert_eq!(c.bindings("main").len(), 1);
        assert!(notes.iter().any(|n| n.starts_with("mode.main.binding.alt-nonsense:")), "{notes:?}");
    }

    #[test]
    fn import_drops_bindings_that_would_stop_the_load() {
        let (c, _, notes) = import(
            "[mode.main.binding]\nalt-h = 'focus left'\noption-h = 'focus right'\nh = 'close'\nalt-x = 'mode nowhere'\n",
        );
        assert_eq!(c.bindings("main").len(), 1);
        assert_eq!(notes.len(), 3, "{notes:?}");
    }

    #[test]
    fn import_takes_the_last_entry_of_a_per_monitor_gap_list() {
        let (c, _, notes) = import(
            "[gaps]\ninner.horizontal = 8\nouter.top = [{ monitor.main = 16 }, 24]\nouter.left = [{ monitor.main = 1 }]\n\
             outer.bottom = 5\n",
        );
        assert_eq!(c.gaps.inner_horizontal, 8.0);
        assert_eq!(c.gaps.outer_top, 24.0);
        assert_eq!(c.gaps.outer_left, 0.0, "a list without a plain number is dropped");
        assert_eq!(c.gaps.outer_bottom, 5.0);
        assert!(notes.iter().any(|n| n.starts_with("gaps.outer.top:") && n.contains("24")), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("gaps.outer.left:")), "{notes:?}");
    }

    #[test]
    fn import_handles_a_gap_list_for_the_whole_setting() {
        let (c, _, _) = import("[gaps]\ninner = [{ monitor.main = 2 }, 6]\n");
        assert_eq!((c.gaps.inner_horizontal, c.gaps.inner_vertical), (6.0, 6.0));
    }

    #[test]
    fn import_drops_rules_with_conditions_fract_does_not_have() {
        let (c, out, notes) = import(
            "[[on-window-detected]]\nif.app-id = 'com.apple.finder'\nrun = 'layout floating'\n\
             [[on-window-detected]]\nif.workspace = 'M'\nrun = 'layout floating'\n\
             [[on-window-detected]]\nif.app-id = 'x.y'\nif.window-title-regex-substring = '('\nrun = 'layout floating'\n",
        );
        assert_eq!(c.rules.len(), 1);
        assert!(!out.contains("workspace"), "{out}");
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("if.workspace")), "{notes:?}");
    }

    #[test]
    fn import_suggests_start_enabled_for_start_at_login() {
        let (c, _, notes) = import("start-at-login = true\n");
        assert!(!c.start_enabled);
        let note = notes.iter().find(|n| n.starts_with("start-at-login")).expect("a note");
        assert!(note.contains("start-enabled = true") && note.contains("fract service install"), "{note}");
        let (_, _, notes) = import("start-at-login = false\n");
        assert!(notes.iter().all(|n| !n.contains("start-enabled")), "{notes:?}");
    }

    #[test]
    fn import_drops_callback_commands_that_cannot_run_there() {
        let (c, _, notes) = import(
            "on-focused-monitor-changed = ['move-mouse monitor-lazy-center', 'focus left']\n\
             on-focus-changed = ['focus left']\nafter-startup-command = ['enable on', 'layout tiling', 'frobnicate']\n\
             enable-normalization-flatten-containers = false\n",
        );
        assert_eq!(c.on_focused_monitor_changed.len(), 1);
        assert!(c.on_focus_changed.is_empty());
        assert_eq!(c.after_startup_command.len(), 1);
        assert_eq!(notes.len(), 5, "{notes:?}");
    }
}
