//! Decides what Fract does with a window: tile it, float it, or leave it alone.
//!
//! The decision is a table of rules in TOML (`rules/default-rules.toml`),
//! checked top to bottom; the first rule whose every field matches wins. New
//! problem apps are fixed by adding a rule, not by changing code.

use serde::{Deserialize, Serialize};

use crate::model::{AppPolicy, WindowInfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    /// A real window that Fract lays out.
    Tile,
    /// A real window that Fract tracks but does not lay out (dialogs, panels).
    Float,
    /// Not a window for Fract (popups, tooltips, heads-up displays).
    Ignore,
}

/// What a rule can look at for one window.
pub struct Facts<'a> {
    pub info: &'a WindowInfo,
    pub bundle_id: Option<&'a str>,
    pub policy: AppPolicy,
    /// This is the app's focused window.
    pub focused: bool,
}

/// One value or a list of values; a list matches if any entry matches.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    fn matches(&self, actual: &str) -> bool {
        match self {
            OneOrMany::One(v) => v == actual,
            OneOrMany::Many(vs) => vs.iter().any(|v| v == actual),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Rule {
    pub name: String,
    pub class: Class,
    pub bundle_id: Option<OneOrMany>,
    pub app_policy: Option<AppPolicy>,
    pub role: Option<OneOrMany>,
    pub subrole: Option<OneOrMany>,
    pub title: Option<OneOrMany>,
    pub close_button: Option<bool>,
    pub fullscreen_button: Option<bool>,
    pub minimize_button: Option<bool>,
    pub zoom_button: Option<bool>,
    /// True when the window has at least one of the four title-bar buttons.
    pub any_button: Option<bool>,
    pub main: Option<bool>,
    pub focused: Option<bool>,
}

impl Rule {
    fn matches(&self, f: &Facts) -> bool {
        // A missing string value is matched as "" (the empty string).
        let text = |want: &Option<OneOrMany>, actual: Option<&str>| {
            want.as_ref().is_none_or(|w| w.matches(actual.unwrap_or("")))
        };
        let flag = |want: Option<bool>, actual: bool| want.is_none_or(|w| w == actual);
        let i = f.info;
        let any_button = i.close_button || i.fullscreen_button || i.minimize_button || i.zoom_button;
        text(&self.bundle_id, f.bundle_id)
            && self.app_policy.is_none_or(|p| p == f.policy)
            && text(&self.role, i.role.as_deref())
            && text(&self.subrole, i.subrole.as_deref())
            && text(&self.title, Some(&i.title))
            && flag(self.close_button, i.close_button)
            && flag(self.fullscreen_button, i.fullscreen_button)
            && flag(self.minimize_button, i.minimize_button)
            && flag(self.zoom_button, i.zoom_button)
            && flag(self.any_button, any_button)
            && flag(self.main, i.main)
            && flag(self.focused, f.focused)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    rule: Vec<Rule>,
}

#[derive(Clone, Debug)]
pub struct Rules {
    rules: Vec<Rule>,
}

/// Name reported when no rule matched; such windows are ignored.
pub const NO_RULE: &str = "no-matching-rule";

impl Rules {
    /// The table shipped inside the binary.
    pub fn builtin() -> Rules {
        Rules::parse(include_str!("../../../rules/default-rules.toml")).expect("built-in rules are valid")
    }

    /// Parses a rules file. The error names the line and the key at fault.
    pub fn parse(text: &str) -> Result<Rules, String> {
        let file: RuleFile = toml::from_str(text).map_err(|e| e.to_string())?;
        Ok(Rules { rules: file.rule })
    }

    pub fn classify(&self, facts: &Facts) -> (Class, &str) {
        self.rules
            .iter()
            .find(|r| r.matches(facts))
            .map(|r| (r.class, r.name.as_str()))
            .unwrap_or((Class::Ignore, NO_RULE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard() -> WindowInfo {
        WindowInfo {
            native_id: 7,
            role: Some("AXWindow".into()),
            subrole: Some("AXStandardWindow".into()),
            title: "Document".into(),
            close_button: true,
            fullscreen_button: true,
            minimize_button: true,
            zoom_button: true,
            ..Default::default()
        }
    }

    fn classify(info: &WindowInfo, bundle_id: Option<&str>, policy: AppPolicy) -> (Class, String) {
        let rules = Rules::builtin();
        let (class, rule) = rules.classify(&Facts { info, bundle_id, policy, focused: false });
        (class, rule.to_string())
    }

    #[test]
    fn standard_window_with_fullscreen_button_is_tiled() {
        assert_eq!(classify(&standard(), Some("com.apple.Safari"), AppPolicy::Regular).0, Class::Tile);
    }

    #[test]
    fn terminal_without_fullscreen_button_is_still_tiled() {
        let info = WindowInfo { fullscreen_button: false, ..standard() };
        assert_eq!(classify(&info, Some("net.kovidgoyal.kitty"), AppPolicy::Regular).0, Class::Tile);
        // The same window from an app not on the list is a fixed-size window: float it.
        assert_eq!(classify(&info, Some("com.example.app"), AppPolicy::Regular).0, Class::Float);
    }

    #[test]
    fn dialogs_float() {
        let info = WindowInfo { subrole: Some("AXDialog".into()), fullscreen_button: false, ..standard() };
        assert_eq!(classify(&info, None, AppPolicy::Regular).0, Class::Float);
    }

    #[test]
    fn untitled_buttonless_window_is_a_popup() {
        let info = WindowInfo {
            subrole: Some("AXUnknown".into()),
            title: String::new(),
            close_button: false,
            fullscreen_button: false,
            minimize_button: false,
            zoom_button: false,
            ..standard()
        };
        assert_eq!(classify(&info, None, AppPolicy::Regular).0, Class::Ignore);
    }

    #[test]
    fn accessory_app_panel_without_close_button_is_ignored() {
        let info = WindowInfo { close_button: false, ..standard() };
        assert_eq!(classify(&info, None, AppPolicy::Accessory).0, Class::Ignore);
    }

    #[test]
    fn missing_subrole_falls_through_to_ignore() {
        let info = WindowInfo { subrole: None, ..standard() };
        assert_eq!(classify(&info, None, AppPolicy::Regular).0, Class::Ignore);
    }

    #[test]
    fn list_values_and_empty_string_match_missing_values() {
        let rules = Rules::parse(
            r#"
            [[rule]]
            name = "no-subrole"
            subrole = ["", "AXUnknown"]
            class = "float"
            "#,
        )
        .unwrap();
        let info = WindowInfo { subrole: None, ..standard() };
        let facts = Facts { info: &info, bundle_id: None, policy: AppPolicy::Regular, focused: false };
        assert_eq!(rules.classify(&facts), (Class::Float, "no-subrole"));
    }

    #[test]
    fn unknown_keys_are_rejected_with_their_name() {
        let err = Rules::parse("[[rule]]\nname = \"x\"\nclass = \"tile\"\nsubrol = \"AXDialog\"\n").unwrap_err();
        assert!(err.contains("subrol"), "{err}");
    }
}
