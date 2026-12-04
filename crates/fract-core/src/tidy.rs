//! Rewrites a config in Fract's short form (`fract tidy-config`):
//!
//! - settings equal to the built-in ones are left out;
//! - `key-mapping.preset` becomes `keyboard`, and six equal gaps `gaps = <n>`;
//! - workspace bindings become one `[workspaces] keys = "1-9 a-z"` line, and
//!   the other bindings only what differs from the built-in modes, in `[keys]`;
//! - `[[on-window-detected]]` rules that each name one app become one
//!   `[apps]` line per app.
//!
//! The result is loaded again and compared with the original: settings and
//! key bindings must come out the same, or nothing is returned. Window rules
//! are compared by trying them on every app and title they mention; where an
//! `[apps]` entry places a window differently (its parts add up, where
//! AeroSpace's rules stop at the first match), a note says so.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::command;
use crate::config::{
    AppEntry, Config, DEFAULT, Outcome, WindowRule, app_entry, colemak_direction, rule_outcome, string_lines,
};
use crate::keys::{KeyMapping, parse_combo};

/// A config in the short form, with notes on what changed.
pub struct Tidied {
    pub text: String,
    pub notes: Vec<String>,
}

const HEADER: &str = "# Fract config, short form: only what differs from the built-in config\n\
                      # (config/default-config.toml in Fract's repository).\n";

/// Rewrites `text` in the short form. `layout` is what `keyboard = "auto"`
/// means on this Mac; `app_name` gives an app's name from its bundle id, for
/// comments in `[apps]`.
pub fn tidy(text: &str, layout: KeyMapping, app_name: &dyn Fn(&str) -> Option<String>) -> Result<Tidied, String> {
    let before = Config::parse_for(text, layout)?;
    let mut table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let mut notes = Vec::new();

    if let Some(mapping) = table.remove("key-mapping") {
        let preset = match &mapping {
            toml::Value::Table(t) => t.get("preset").cloned(),
            other => Some(other.clone()),
        };
        table.insert("keyboard".into(), preset.unwrap_or("qwerty".into()));
    }

    if table.contains_key("mode") && !table.contains_key("keys") && !table.contains_key("workspaces") {
        match short_keys(&table, &before, layout)? {
            Some(short) => table = short,
            None => notes.push("mode: kept as it is; the short form would bind different keys".into()),
        }
    }

    if table.contains_key("on-window-detected") && !table.contains_key("apps") {
        match short_apps(&table) {
            Ok((apps, dropped)) => {
                notes.extend(dropped);
                table.remove("on-window-detected");
                if !apps.is_empty() {
                    table.insert("apps".into(), toml::Value::Table(apps));
                }
            }
            Err(reason) => notes.push(format!("on-window-detected: kept as it is; {reason}")),
        }
    }

    // Settings equal to the built-in ones go. An explicit keyboard stays:
    // the file should mean the same on a Mac with another layout.
    let settings: Vec<String> = table
        .iter()
        .filter(|(k, v)| !v.is_table() && k.as_str() != "on-window-detected")
        .map(|(k, _)| k.clone())
        .filter(|k| k != "keyboard" || table[k].as_str() == Some("auto"))
        .chain(table.contains_key("gaps").then(|| "gaps".to_string()))
        .collect();
    for key in settings {
        let mut trial = table.clone();
        trial.remove(&key);
        if same(&before, &trial, layout)? {
            table = trial;
        }
    }
    if let Some(n) = uniform_gaps(&before)
        && table.get("gaps").is_some_and(|g| g.is_table())
    {
        let mut trial = table.clone();
        trial.insert("gaps".into(), number(n));
        if same(&before, &trial, layout)? {
            table = trial;
        }
    }

    let out = render(&table, app_name)?;
    let after = Config::parse_for(&out, layout).map_err(|e| format!("the short form does not load: {e}"))?;
    let changed = differences(&before, &after);
    if !changed.is_empty() {
        return Err(format!("the short form would change {}; nothing was rewritten", changed.join(", ")));
    }
    notes.extend(rule_differences(&before.rules, &after.rules));
    Ok(Tidied { text: out, notes })
}

/// Whether the table loads to a config with the same settings and keys.
fn same(before: &Config, table: &toml::Table, layout: KeyMapping) -> Result<bool, String> {
    let text = toml::to_string(table).map_err(|e| e.to_string())?;
    Ok(Config::parse_for(&text, layout).is_ok_and(|c| differences(before, &c).is_empty()))
}

/// The settings (everything but the window rules) that differ.
fn differences(a: &Config, b: &Config) -> Vec<&'static str> {
    let debug = |x: &dyn std::fmt::Debug| format!("{x:?}");
    [
        ("start-enabled", a.start_enabled == b.start_enabled),
        ("keyboard", a.key_mapping == b.key_mapping),
        ("gaps", a.gaps == b.gaps),
        ("default-root-container-layout", a.default_root_layout == b.default_root_layout),
        ("default-root-container-orientation", a.default_root_orientation == b.default_root_orientation),
        ("key bindings", a.modes == b.modes),
        ("workspace-to-monitor-force-assignment", debug(&a.workspace_monitors) == debug(&b.workspace_monitors)),
        ("on-focused-monitor-changed", a.on_focused_monitor_changed == b.on_focused_monitor_changed),
        ("exclude-bindings-for-apps", a.exclude_bindings_for_apps == b.exclude_bindings_for_apps),
        ("exec-on-workspace-change", a.exec_on_workspace_change == b.exec_on_workspace_change),
        ("on-focus-changed", a.on_focus_changed == b.on_focus_changed),
        ("after-startup-command", a.after_startup_command == b.after_startup_command),
        ("persistent-workspaces", a.persistent_workspaces == b.persistent_workspaces),
        ("menu-bar", a.menu_bar == b.menu_bar),
        ("exec-from-command-line", a.exec_from_command_line == b.exec_from_command_line),
        ("command-line-titles", a.command_line_titles == b.command_line_titles),
    ]
    .into_iter()
    .filter(|(_, same)| !same)
    .map(|(name, _)| name)
    .collect()
}

fn uniform_gaps(c: &Config) -> Option<f64> {
    let g = &c.gaps;
    let all = [g.inner_horizontal, g.inner_vertical, g.outer_left, g.outer_right, g.outer_top, g.outer_bottom];
    all.iter().all(|v| *v == all[0]).then_some(all[0])
}

fn number(n: f64) -> toml::Value {
    if n.fract() == 0.0 && n.abs() < 1e15 { toml::Value::Integer(n as i64) } else { toml::Value::Float(n) }
}

fn keyboard_name(mapping: KeyMapping) -> &'static str {
    match mapping {
        KeyMapping::Qwerty => "qwerty",
        KeyMapping::Colemak => "colemak",
    }
}

/// The built-in binding names of each mode, as the given keyboard sees them.
fn builtin_names(mapping: KeyMapping) -> BTreeMap<String, Vec<String>> {
    let base: toml::Table = DEFAULT.parse().expect("the built-in config is valid");
    let mut names = BTreeMap::new();
    for (mode, value) in base.get("mode").and_then(|m| m.as_table()).into_iter().flatten() {
        let bindings = value.get("binding").and_then(|b| b.as_table()).into_iter().flatten();
        let list = bindings
            .map(|(k, _)| if mapping == KeyMapping::Colemak { colemak_direction(k) } else { k.clone() })
            .collect();
        names.insert(mode.clone(), list);
    }
    names
}

/// The `[mode]` tables as `[workspaces]` and `[keys]`, or `None` when that
/// would bind different keys.
fn short_keys(table: &toml::Table, before: &Config, layout: KeyMapping) -> Result<Option<toml::Table>, String> {
    let mapping = before.key_mapping;
    let base = Config::parse_for(&format!("keyboard = '{}'", keyboard_name(mapping)), layout)?;
    let base_names = builtin_names(mapping);
    let mut own: BTreeMap<String, Vec<(String, toml::Value)>> = BTreeMap::new();
    for (mode, value) in table["mode"].as_table().into_iter().flatten() {
        let bindings = value.get("binding").and_then(|b| b.as_table()).into_iter().flatten();
        own.insert(mode.clone(), bindings.map(|(k, v)| (k.clone(), v.clone())).collect());
    }
    if base.modes.keys().any(|m| !own.contains_key(m)) {
        // A built-in mode the owner left out cannot be taken away in [keys].
        return Ok(None);
    }

    // What differs from the built-in modes, by the owner's own key names.
    let mut keys: BTreeMap<String, Vec<(String, toml::Value)>> = BTreeMap::new();
    for (mode, bindings) in &own {
        let mine = &before.modes[mode];
        let builtin = base.modes.get(mode);
        let list = keys.entry(mode.clone()).or_default();
        for (name, value) in bindings {
            let combo = parse_combo(name, mapping)?;
            if builtin.and_then(|b| b.get(combo)) != mine.get(combo) || builtin.is_none() {
                list.push((name.clone(), value.clone()));
            }
        }
        for name in base_names.get(mode).into_iter().flatten() {
            if mine.get(parse_combo(name, mapping)?).is_none() {
                list.push((name.clone(), toml::Value::Array(Vec::new())));
            }
        }
    }

    // alt-<k> = "workspace K" with alt-shift-<k> = "move-node-to-workspace K",
    // built-in or not, so that the line reads "1-9 a-z".
    let main = own.get("main").cloned().unwrap_or_default();
    let command_of = |name: &str| {
        main.iter().find(|(n, _)| n == name).and_then(|(_, v)| v.as_str()).and_then(|s| command::parse(s).ok())
    };
    let workspace_key = |k: &str| {
        let name = k.to_uppercase();
        command_of(&format!("alt-{k}")) == command::parse(&format!("workspace {name}")).ok()
            && command_of(&format!("alt-shift-{k}")) == command::parse(&format!("move-node-to-workspace {name}")).ok()
    };
    let found: BTreeSet<String> = main
        .iter()
        .filter_map(|(n, _)| n.strip_prefix("alt-"))
        .filter(|k| !k.contains('-') && workspace_key(k))
        .map(String::from)
        .collect();

    for bridge in [true, false] {
        let spec = if found.is_empty() { None } else { Some(key_ranges(&found, before, bridge)?) };
        let mut trial = table.clone();
        trial.remove("mode");
        let mut short = toml::Table::new();
        for (mode, list) in &keys {
            let list: Vec<_> = list
                .iter()
                .filter(|(n, _)| {
                    mode != "main"
                        || !(n.strip_prefix("alt-shift-").or(n.strip_prefix("alt-")).is_some_and(|k| found.contains(k)))
                })
                .cloned()
                .collect();
            if list.is_empty() {
                continue;
            }
            if mode == "main" {
                short.extend(list);
            } else {
                short.insert(mode.clone(), toml::Value::Table(list.into_iter().collect()));
            }
        }
        if let Some(spec) = &spec {
            let mut ws = toml::Table::new();
            ws.insert("keys".into(), spec.clone().into());
            trial.insert("workspaces".into(), toml::Value::Table(ws));
        }
        if !short.is_empty() {
            trial.insert("keys".into(), toml::Value::Table(short));
        }
        if same(before, &trial, layout)? {
            return Ok(Some(trial));
        }
    }
    Ok(None)
}

/// `"1-9 a-z"` for the given keys. With `bridge`, a range runs over keys
/// that are bound both ways to something else already, which `[workspaces]`
/// leaves alone (the direction keys inside a-z).
fn key_ranges(keys: &BTreeSet<String>, config: &Config, bridge: bool) -> Result<String, String> {
    let main = config.bindings("main");
    let bound = |k: char| -> Result<bool, String> {
        let both = [format!("alt-{k}"), format!("alt-shift-{k}")];
        Ok(both
            .iter()
            .map(|n| parse_combo(n, config.key_mapping))
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .all(|c| main.has(*c)))
    };
    let mut parts = Vec::new();
    for class in ["0123456789", "abcdefghijklmnopqrstuvwxyz"] {
        let chars: Vec<char> = class.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if !keys.contains(&chars[i].to_string()) {
                i += 1;
                continue;
            }
            let (start, mut end, mut j) = (i, i, i + 1);
            while j < chars.len() {
                if keys.contains(&chars[j].to_string()) {
                    end = j;
                } else if !(bridge && bound(chars[j])?) {
                    break;
                }
                j += 1;
            }
            parts.push(match end - start {
                0 => chars[start].to_string(),
                1 => format!("{} {}", chars[start], chars[end]),
                _ => format!("{}-{}", chars[start], chars[end]),
            });
            i = end + 1;
        }
    }
    parts.extend(keys.iter().filter(|k| k.chars().count() > 1).cloned());
    Ok(parts.join(" "))
}

/// `'^Google Calendar$'` is the one name "Google Calendar".
fn exact_name(pattern: &str) -> Option<String> {
    let inner = pattern.strip_prefix('^')?.strip_suffix('$')?;
    (!inner.is_empty() && !inner.contains(|c: char| r"\.+*?()[]{}|^$".contains(c))).then(|| inner.to_string())
}

/// What a rule's commands do: float or tile, and a workspace.
fn effect(lines: &[String]) -> Result<(Option<bool>, Option<String>), String> {
    let mut rule = WindowRule {
        app_id: None,
        app: None,
        app_name: None,
        title: None,
        app_has_other_windows: None,
        check_further: false,
        run: Vec::new(),
        source: String::new(),
    };
    for line in lines {
        rule.run.push(command::parse(line)?);
    }
    let o = rule_outcome(&[rule], None, "", "", false);
    Ok((o.class.map(|c| c == crate::classify::Class::Float), o.workspace))
}

/// The `[[on-window-detected]]` rules as `[apps]` entries, with notes on
/// rules left out because they never apply; an error says why they cannot
/// be written that way.
fn short_apps(table: &toml::Table) -> Result<(toml::Table, Vec<String>), String> {
    let Some(rules) = table["on-window-detected"].as_array() else {
        return Err("expected a list of rules".into());
    };
    let mut drafts: Vec<AppEntry> = Vec::new();
    let mut whole_app: HashSet<String> = HashSet::new();
    let mut notes = Vec::new();
    for (i, rule) in rules.iter().enumerate() {
        let path = format!("on-window-detected[{i}]");
        if rule.get("check-further-callbacks").and_then(|v| v.as_bool()) == Some(true) {
            return Err(format!("{path} checks further rules"));
        }
        let cond = rule.get("if").and_then(|c| c.as_table()).cloned().unwrap_or_default();
        let text = |k: &str| cond.get(k).and_then(|v| v.as_str());
        let key = match (text("app-id"), text("app-name-regex-substring")) {
            (Some(id), None) => id.to_string(),
            (None, Some(re)) => exact_name(re).ok_or(format!("{path} matches app names by a pattern"))?,
            _ => return Err(format!("{path} does not name exactly one app")),
        };
        if let Some(other) = cond.keys().find(|k| {
            !["app-id", "app-name-regex-substring", "window-title-regex-substring", "app-has-other-windows"]
                .contains(&k.as_str())
                && k.as_str() != "during-aerospace-startup"
        }) {
            return Err(format!("{path}: if.{other} has no [apps] form"));
        }
        let (float, workspace) = effect(&string_lines(rule.get("run")))?;
        let index = match drafts.iter().position(|d| d.key == key) {
            Some(n) => n,
            None => {
                drafts.push(AppEntry { key: key.clone(), ..Default::default() });
                drafts.len() - 1
            }
        };
        let d = &mut drafts[index];
        if whole_app.contains(&key) {
            notes.push(format!("{path} never applied: an earlier rule for {key} matches all its windows; left out"));
            continue;
        }
        let title = text("window-title-regex-substring").map(String::from);
        match (title, cond.get("app-has-other-windows").and_then(|v| v.as_bool())) {
            (None, None) => {
                d.float = float;
                d.workspace = workspace;
                whole_app.insert(key);
            }
            (Some(t), None) if workspace.is_none() => {
                let slot = match float {
                    Some(true) => &mut d.float_title,
                    Some(false) => &mut d.tile_title,
                    None => continue,
                };
                if slot.is_some() {
                    return Err(format!("{path} is a second title rule for {key}"));
                }
                *slot = Some(t);
            }
            (None, Some(true)) if float == Some(true) && workspace.is_none() => d.float_extra_windows = true,
            _ => return Err(format!("{path} has no [apps] form")),
        }
    }

    // Parts the built-in [apps] entries have already.
    let base: toml::Table = DEFAULT.parse().expect("the built-in config is valid");
    let builtin: Vec<AppEntry> = base
        .get("apps")
        .and_then(|a| a.as_table())
        .into_iter()
        .flatten()
        .map(|(k, v)| app_entry(k, v))
        .collect::<Result<_, _>>()?;
    let mut apps = toml::Table::new();
    for mut d in drafts {
        if let Some(b) = builtin.iter().find(|b| b.key == d.key) {
            if d.float == b.float {
                d.float = None;
            }
            if d.workspace == b.workspace {
                d.workspace = None;
            }
            if d.float_title == b.float_title {
                d.float_title = None;
            }
            if d.tile_title == b.tile_title {
                d.tile_title = None;
            }
            if d.float_extra_windows && b.float_extra_windows {
                d.float_extra_windows = false;
            }
        }
        if let Some(v) = entry_value(&d) {
            apps.insert(d.key.clone(), v);
        }
    }
    Ok((apps, notes))
}

/// An `[apps]` value: `1`, `"float"`, or a table when there is more to say.
fn entry_value(e: &AppEntry) -> Option<toml::Value> {
    let only_workspace = e.float.is_none();
    let plain = e.float_title.is_none() && e.tile_title.is_none() && !e.float_extra_windows;
    let workspace = |w: &String| match w.parse::<i64>() {
        Ok(n) if n.to_string() == *w => toml::Value::Integer(n),
        _ => toml::Value::String(w.clone()),
    };
    match (&e.workspace, e.float) {
        (Some(w), None) if plain && only_workspace => return Some(workspace(w)),
        (None, Some(f)) if plain => return Some(if f { "float" } else { "tile" }.into()),
        (None, None) if plain => return None,
        _ => {}
    }
    let mut t = toml::Table::new();
    if let Some(w) = &e.workspace {
        t.insert("workspace".into(), workspace(w));
    }
    if let Some(f) = e.float {
        t.insert("float".into(), f.into());
    }
    if let Some(p) = &e.float_title {
        t.insert("float-title".into(), p.clone().into());
    }
    if let Some(p) = &e.tile_title {
        t.insert("tile-title".into(), p.clone().into());
    }
    if e.float_extra_windows {
        t.insert("float-extra-windows".into(), true.into());
    }
    Some(toml::Value::Table(t))
}

/// Titles that a title pattern matches, read from its plain alternatives:
/// `(?i)sign ?in|oauth` gives "sign in" and "oauth".
fn sample_titles(pattern: &str) -> Vec<String> {
    let body = pattern.trim_start_matches("(?i)").trim_start_matches('^').trim_end_matches('$');
    let body = body.strip_prefix('(').and_then(|b| b.strip_suffix(')')).unwrap_or(body);
    body.split('|')
        .map(|alt| alt.replace(" ?", " "))
        .filter(|alt| !alt.is_empty() && !alt.contains(|c: char| r"\.+*?()[]{}^$".contains(c)))
        .collect()
}

fn describe(o: &Outcome) -> String {
    match (o.class, &o.workspace) {
        (None, None) => "left to Fract's own rules".into(),
        (Some(c), None) => format!("{c:?}").to_lowercase(),
        (None, Some(w)) => format!("on workspace {w}"),
        (Some(c), Some(w)) => format!("{} on workspace {w}", format!("{c:?}").to_lowercase()),
    }
}

/// Windows the two rule lists treat differently, tried on every app and
/// title the rules mention.
fn rule_differences(before: &[WindowRule], after: &[WindowRule]) -> Vec<String> {
    let mut apps = BTreeSet::new();
    // In the patterns' own order, so a note shows "sign in", not "authenticat".
    let mut titles = vec![String::new(), "Document".to_string()];
    for r in before.iter().chain(after) {
        apps.extend(r.app_id.clone());
        apps.extend(r.app.clone());
        apps.extend(r.app_name.as_ref().and_then(|re| exact_name(re.as_str())));
        if let Some(t) = &r.title {
            for sample in sample_titles(t.as_str()) {
                if t.is_match(&sample) && !titles.contains(&sample) {
                    titles.push(sample);
                }
            }
        }
    }
    let mut seen = HashSet::new();
    let mut notes = Vec::new();
    for app in &apps {
        for title in &titles {
            for has_other in [false, true] {
                let a = rule_outcome(before, Some(app), app, title, has_other);
                let b = rule_outcome(after, Some(app), app, title, has_other);
                if (a.class, &a.workspace) == (b.class, &b.workspace) {
                    continue;
                }
                let (was, now) = (describe(&a), describe(&b));
                if seen.insert((app.clone(), was.clone(), now.clone())) {
                    let other = if has_other { ", opened while the app has another window" } else { "" };
                    notes.push(format!("{app}: a window titled {title:?}{other} was {was}, now {now}"));
                }
            }
        }
    }
    notes
}

fn key(k: &str) -> String {
    if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        k.to_string()
    } else {
        toml::Value::String(k.to_string()).to_string()
    }
}

fn lines(table: &toml::Table, prefix: &str) -> Vec<String> {
    table.iter().filter(|(_, v)| !v.is_table()).map(|(k, v)| format!("{prefix}{} = {v}", key(k))).collect()
}

/// Writes the short form: plain settings first, then `[workspaces]`,
/// `[apps]` (with each app's name beside its bundle id), `[keys]`, and any
/// AeroSpace tables kept as they were.
fn render(table: &toml::Table, app_name: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::from(HEADER);
    let mut rest = toml::Table::new();
    let mut plain = toml::Table::new();
    for (k, v) in table {
        match k.as_str() {
            "workspaces" | "apps" | "keys" => {}
            _ if v.is_table() || (v.is_array() && v.as_array().is_some_and(|a| a.iter().any(|i| i.is_table()))) => {
                rest.insert(k.clone(), v.clone());
            }
            _ => {
                plain.insert(k.clone(), v.clone());
            }
        }
    }
    if let Some(v) = plain.remove("keyboard") {
        out.push_str(&format!("keyboard = {v}\n"));
    }
    for line in lines(&plain, "") {
        out.push_str(&line);
        out.push('\n');
    }
    if let Some(toml::Value::Table(ws)) = table.get("workspaces") {
        out.push_str("\n[workspaces]\n");
        for line in lines(ws, "") {
            out.push_str(&line);
            out.push('\n');
        }
    }
    if let Some(toml::Value::Table(apps)) = table.get("apps") {
        out.push_str("\n[apps]\n");
        // Apps with a workspace first, by workspace; then the rest.
        let workspace_of = |v: &toml::Value| {
            let w = v.get("workspace").unwrap_or(v);
            w.as_integer()
                .map(|n| n.to_string())
                .or(w.as_str().filter(|s| !["float", "tile"].contains(s)).map(String::from))
        };
        let mut entries: Vec<(Option<String>, String, String)> = apps
            .iter()
            .map(|(k, v)| {
                let name = app_name(k).filter(|n| !n.eq_ignore_ascii_case(k)).unwrap_or_default();
                (workspace_of(v), format!("{} = {v}", key(k)), name)
            })
            .collect();
        entries.sort_by(|(x, a, _), (y, b, _)| match (x, y) {
            (Some(x), Some(y)) => crate::tiling::name_order(x, y).then(a.cmp(b)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.cmp(b),
        });
        let width = entries.iter().map(|(_, l, _)| l.len()).filter(|n| *n <= 48).max().unwrap_or(0);
        for (_, line, name) in entries {
            if name.is_empty() {
                out.push_str(&format!("{line}\n"));
            } else {
                out.push_str(&format!("{line:width$}  # {name}\n"));
            }
        }
    }
    if let Some(toml::Value::Table(keys)) = table.get("keys") {
        let main = lines(keys, "");
        if !main.is_empty() {
            out.push_str("\n[keys]\n");
            for line in main {
                out.push_str(&line);
                out.push('\n');
            }
        }
        for (mode, v) in keys.iter().filter(|(_, v)| v.is_table()) {
            out.push_str(&format!("\n[keys.{}]\n", key(mode)));
            for line in lines(v.as_table().expect("filtered"), "") {
                out.push_str(&line);
                out.push('\n');
            }
        }
    }
    if !rest.is_empty() {
        out.push('\n');
        out.push_str(&toml::to_string_pretty(&rest).map_err(|e| e.to_string())?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::Class;

    fn no_names(_: &str) -> Option<String> {
        None
    }

    /// An imported AeroSpace config: Colemak, the built-in keys, a workspace
    /// for every free key, and a rule block per app.
    fn long_config() -> String {
        let mut text = String::from(
            "config-version = 1\naccordion-padding = 30\nafter-startup-command = []\n\
             enable-normalization-flatten-containers = true\n\
             on-focused-monitor-changed = ['move-mouse monitor-lazy-center']\n\
             [key-mapping]\npreset = 'colemak'\n[gaps.inner]\nhorizontal = 0\nvertical = 0\n\
             [gaps.outer]\nleft = 0\nright = 0\ntop = 0\nbottom = 0\n[mode.main.binding]\n",
        );
        let base: toml::Table = DEFAULT.parse().unwrap();
        for (k, v) in base["mode"]["main"]["binding"].as_table().unwrap() {
            text.push_str(&format!("{} = {v}\n", colemak_direction(k)));
        }
        for k in "abcdfgjklmopqrstuvwxyz".chars() {
            let n = k.to_ascii_uppercase();
            text.push_str(&format!("alt-{k} = 'workspace {n}'\nalt-shift-{k} = 'move-node-to-workspace {n}'\n"));
        }
        text.push_str("[mode.service.binding]\n");
        for (k, v) in base["mode"]["service"]["binding"].as_table().unwrap() {
            text.push_str(&format!("{} = {v}\n", colemak_direction(k)));
        }
        text.push_str("up = 'volume up'\ndown = 'volume down'\n");
        let rule = |cond: &str, run: &str| format!("[[on-window-detected]]\n{cond}\nrun = '{run}'\n");
        for (cond, run) in [
            ("if.app-id = 'com.apple.finder'", "layout floating"),
            ("if.app-id = 'com.apple.calculator'", "layout floating"),
            (
                "if.app-id = 'com.microsoft.edgemac'\nif.window-title-regex-substring = '(?i)sign ?in|sign ?up|log ?in|authori[sz]|authenticat|oauth|consent'",
                "layout floating",
            ),
            (
                "if.app-id = 'us.zoom.xos'\nif.window-title-regex-substring = '^(Zoom Meeting|Zoom Webinar)$'",
                "layout tiling",
            ),
            ("if.app-id = 'us.zoom.xos'", "layout floating"),
            ("if.app-id = 'org.mozilla.thunderbird'\nif.app-has-other-windows = true", "layout floating"),
            ("if.app-id = 'com.mitchellh.ghostty'", "move-node-to-workspace 1"),
            ("if.app-id = 'com.microsoft.edgemac'", "move-node-to-workspace 2"),
            ("if.app-name-regex-substring = '^Google Calendar$'", "move-node-to-workspace 5"),
            ("if.app-id = 'com.mitchellh.ghostty'", "move-node-to-workspace 9"),
        ] {
            text.push_str(&rule(cond, run));
        }
        text
    }

    #[test]
    fn a_long_config_becomes_short_and_binds_the_same_keys() {
        let long = long_config();
        let t = tidy(&long, KeyMapping::Qwerty, &no_names).unwrap();
        let expected = "keyboard = \"colemak\"\n\
             on-focused-monitor-changed = [\"move-mouse monitor-lazy-center\"]\n\n\
             [workspaces]\nkeys = \"1-9 a-z\"\n\n\
             [apps]\n\
             \"com.mitchellh.ghostty\" = 1\n\
             \"com.microsoft.edgemac\" = 2\n\
             \"Google Calendar\" = 5\n\
             \"com.apple.finder\" = \"float\"\n\
             \"org.mozilla.thunderbird\" = { float-extra-windows = true }\n\
             \"us.zoom.xos\" = { float = true, tile-title = \"^(Zoom Meeting|Zoom Webinar)$\" }\n\n\
             [keys.service]\n";
        assert!(t.text.starts_with(HEADER), "{}", t.text);
        assert!(t.text[HEADER.len()..].starts_with(expected), "{}", t.text);
        assert!(t.text.contains("down = \"volume down\"") && t.text.contains("up = \"volume up\""), "{}", t.text);
        assert!(t.text.lines().count() < 25, "{}", t.text);

        let (a, b) = (Config::parse(&long).unwrap(), Config::parse(&t.text).unwrap());
        assert!(differences(&a, &b).is_empty());
        let outcome = |c: &Config, app: &str, title: &str, other: bool| {
            let o = rule_outcome(&c.rules, Some(app), app, title, other);
            (o.class, o.workspace)
        };
        for (app, title, other) in [
            ("us.zoom.xos", "Zoom Meeting", false),
            ("us.zoom.xos", "Chat", false),
            ("org.mozilla.thunderbird", "x", true),
        ] {
            assert_eq!(outcome(&a, app, title, other), outcome(&b, app, title, other), "{app} {title}");
        }
        assert_eq!(outcome(&b, "us.zoom.xos", "Zoom Meeting", false).0, Some(Class::Tile));

        // What changed is said: Edge's sign-in windows now go to workspace 2,
        // and the second Ghostty rule never applied.
        assert!(
            t.notes.iter().any(|n| n.starts_with("com.microsoft.edgemac:") && n.contains("now float on workspace 2")),
            "{:?}",
            t.notes
        );
        assert!(t.notes.iter().any(|n| n.starts_with("on-window-detected[9] never applied")), "{:?}", t.notes);
        assert_eq!(t.notes.len(), 2, "{:?}", t.notes);
    }

    #[test]
    fn a_short_config_stays_as_it_is() {
        let long = long_config();
        let short = tidy(&long, KeyMapping::Qwerty, &no_names).unwrap().text;
        let again = tidy(&short, KeyMapping::Qwerty, &no_names).unwrap();
        assert_eq!(again.text, short);
        assert!(again.notes.is_empty(), "{:?}", again.notes);
    }

    #[test]
    fn app_names_go_beside_bundle_ids() {
        let names = |id: &str| (id == "com.mitchellh.ghostty").then(|| "Ghostty".to_string());
        let t = tidy(
            "[[on-window-detected]]\nif.app-id = 'com.mitchellh.ghostty'\nrun = 'move-node-to-workspace 1'\n",
            KeyMapping::Qwerty,
            &names,
        )
        .unwrap();
        assert!(t.text.contains("\"com.mitchellh.ghostty\" = 1  # Ghostty\n"), "{}", t.text);
    }

    #[test]
    fn what_has_no_short_form_is_kept() {
        let text = "[[on-window-detected]]\nif.window-title-regex-substring = 'Picture in Picture'\nrun = 'layout floating'\n\
                    [mode.main.binding]\nalt-x = 'close'\n";
        let t = tidy(text, KeyMapping::Qwerty, &no_names).unwrap();
        assert!(t.text.contains("[[on-window-detected]]"), "{}", t.text);
        assert!(t.notes.iter().any(|n| n.starts_with("on-window-detected: kept")), "{:?}", t.notes);
        // A mode table with one binding takes all the built-in ones away.
        let c = Config::parse(&t.text).unwrap();
        assert_eq!(c.bindings("main").len(), 1);
    }

    #[test]
    fn equal_gaps_become_one_number() {
        let t = tidy("[gaps]\ninner.horizontal = 8\ninner.vertical = 8\nouter = 8\n", KeyMapping::Qwerty, &no_names)
            .unwrap();
        assert!(t.text.contains("\ngaps = 8\n"), "{}", t.text);
    }

    #[test]
    fn titles_are_read_from_plain_alternatives() {
        assert_eq!(sample_titles("(?i)sign ?in|oauth|authori[sz]"), ["sign in", "oauth"]);
        assert_eq!(sample_titles("^(Zoom Meeting|Zoom Webinar)$"), ["Zoom Meeting", "Zoom Webinar"]);
        assert_eq!(exact_name("^Google Calendar$").as_deref(), Some("Google Calendar"));
        assert_eq!(exact_name("Slack"), None);
    }
}
