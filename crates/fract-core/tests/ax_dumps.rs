//! Replays recorded windows through the classification rules.
//!
//! Each file in `tests/fixtures/ax-dumps/` is the output of
//! `fract debug-window <id> --redact --json`, saved as `<app>-<what>.json`.
//! The test reclassifies the recorded `read` facts and expects the class the
//! daemon gave the window (`window.class`), or the `expected` field when one
//! is added by hand: for a window recorded while minimized or hidden, or for a
//! window the rules got wrong and a new rule now fixes.

use std::fs;
use std::path::Path;

use fract_core::classify::{Class, Facts, Rules};
use fract_core::model::{AppPolicy, WindowInfo};
use serde_json::Value;

#[test]
fn recorded_windows_keep_their_class() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/ax-dumps");
    let rules = Rules::builtin();
    let mut checked = 0;
    let mut failures = Vec::new();
    for entry in fs::read_dir(&dir).expect("fixture folder exists") {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let dump: Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let info: WindowInfo =
            serde_json::from_value(dump["read"].clone()).unwrap_or_else(|e| panic!("{name}: read: {e}"));
        let policy: AppPolicy = serde_json::from_value(dump["app"]["policy"].clone()).unwrap_or(AppPolicy::Regular);
        let expected: Class = serde_json::from_value(dump.get("expected").unwrap_or(&dump["window"]["class"]).clone())
            .unwrap_or_else(|e| panic!("{name}: expected class: {e}"));
        let facts = Facts {
            info: &info,
            bundle_id: dump["app"]["bundle-id"].as_str(),
            policy,
            focused: dump["app-focused"].as_bool().unwrap_or(false),
        };
        let (got, rule) = rules.classify(&facts);
        if got != expected {
            failures.push(format!("{name}: expected {expected:?}, rules say {got:?} (rule {rule})"));
        }
        checked += 1;
    }
    assert!(checked > 0, "no fixtures found in {}", dir.display());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
