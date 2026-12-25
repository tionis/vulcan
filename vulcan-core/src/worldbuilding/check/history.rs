//! The history layer's Git codes (spec 8.4 and 10; saga's ruling of
//! 2026-12-25), over two versions of one note's frontmatter: an agent write
//! that raised `canon` or added items without `cites`, and a code changed
//! after the note reached table canon. Which writes are agent writes, and
//! which versions to compare, is the caller's (Git) business.

use crate::worldbuilding::check::{WbDiagnostic, WbSeverity};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The frontmatter of a Markdown source as a JSON object, if it has one
/// that parses.
#[must_use]
pub fn frontmatter_object(source: &str) -> Option<Map<String, Value>> {
    let yaml = crate::refactor::frontmatter_yaml_value(source)?;
    match serde_json::to_value(yaml).ok()? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

/// `idea` < `personal` < `table`; a missing or invalid canon is `idea`
/// (C60), and no note at all ranks below it.
fn canon_rank(note: Option<&Map<String, Value>>) -> u8 {
    match note {
        None => 0,
        Some(note) => match note.get("canon").and_then(Value::as_str) {
            Some("table") => 3,
            Some("personal") => 2,
            _ => 1,
        },
    }
}

fn warning(path: &str, code: &str, at: &str, message: String) -> WbDiagnostic {
    WbDiagnostic {
        code: code.to_string(),
        severity: WbSeverity::Warning,
        path: path.to_string(),
        at: at.to_string(),
        label: None,
        message,
        related_paths: Vec::new(),
    }
}

fn has_cites(object: &Map<String, Value>) -> bool {
    match object.get("cites") {
        Some(Value::Array(cites)) => !cites.is_empty(),
        Some(Value::String(cite)) => !cite.trim().is_empty(),
        Some(Value::Object(_)) => true,
        _ => false,
    }
}

/// `history.canonRaised` and `history.uncited` for one agent write of the
/// note at `path`: `before` is the note before the write (`None` when the
/// write created it), `after` the note it wrote.
#[must_use]
pub fn agent_write_diagnostics(
    path: &str,
    before: Option<&Map<String, Value>>,
    after: &Map<String, Value>,
) -> Vec<WbDiagnostic> {
    let mut out = Vec::new();
    let (from, to) = (canon_rank(before), canon_rank(Some(after)));
    let canon = after.get("canon").and_then(Value::as_str).unwrap_or("idea");
    if to >= 2 && to > from {
        let message = if before.is_none() {
            format!("an agent write created the note at `canon: {canon}`")
        } else {
            format!("an agent write raised `canon` to `{canon}`")
        };
        out.push(warning(path, "history.canonRaised", "canon", message));
    }
    // Agent material belongs in idea notes; only personal and table notes
    // need their evidence.
    if to < 2 {
        return out;
    }
    match before {
        None => {
            if !has_cites(after) {
                out.push(warning(
                    path,
                    "history.uncited",
                    "cites",
                    format!("an agent write created a `canon: {canon}` note without `cites`"),
                ));
            }
        }
        Some(before) => {
            let mut known = BTreeSet::new();
            collect_item_keys(&Value::Object(before.clone()), &mut known);
            let mut added = Vec::new();
            new_items(&Value::Object(after.clone()), "", &known, &mut added);
            for at in added {
                out.push(warning(
                    path,
                    "history.uncited",
                    &at,
                    "an agent write added an item without `cites`".to_string(),
                ));
            }
        }
    }
    out
}

/// Every item `key` anywhere in the note.
fn collect_item_keys(value: &Value, keys: &mut BTreeSet<String>) {
    match value {
        Value::Object(object) => {
            for value in object.values() {
                collect_item_keys(value, keys);
            }
        }
        Value::Array(items) => {
            for item in items {
                if let Some(key) = item.get("key").and_then(Value::as_str) {
                    keys.insert(key.to_string());
                }
                collect_item_keys(item, keys);
            }
        }
        _ => {}
    }
}

/// The paths of keyed list items whose key is not in `known` and that carry
/// no `cites`.
fn new_items(value: &Value, at: &str, known: &BTreeSet<String>, out: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                new_items(value, &join(at, key), known, out);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let item_at = format!("{at}[{index}]");
                if let Some(object) = item.as_object() {
                    let fresh = object
                        .get("key")
                        .and_then(Value::as_str)
                        .is_some_and(|key| !known.contains(key));
                    if fresh && !has_cites(object) {
                        out.push(item_at.clone());
                    }
                }
                new_items(item, &item_at, known, out);
            }
        }
        _ => {}
    }
}

fn join(at: &str, key: &str) -> String {
    if at.is_empty() {
        key.to_string()
    } else {
        format!("{at}.{key}")
    }
}

/// `history.frozenCode`: the codes the note at `path` held at table canon
/// in `base`, compared with `current`. A code belongs to the object holding
/// it, found again by its item `key` where it has one, else by position.
#[must_use]
pub fn frozen_code_diagnostics(
    path: &str,
    base: &Map<String, Value>,
    current: &Map<String, Value>,
) -> Vec<WbDiagnostic> {
    if canon_rank(Some(base)) < 3 {
        return Vec::new();
    }
    let mut before = BTreeMap::new();
    codes(&Value::Object(base.clone()), "", "", &mut before);
    let mut now = BTreeMap::new();
    codes(&Value::Object(current.clone()), "", "", &mut now);
    let mut out = Vec::new();
    for (identity, (code, _)) in &before {
        if let Some((current_code, at)) = now.get(identity) {
            if current_code != code {
                out.push(warning(
                    path,
                    "history.frozenCode",
                    at,
                    format!(
                        "the code `{code}` was frozen at table canon and is now `{current_code}`"
                    ),
                ));
            }
        }
    }
    out
}

/// Identity → (code, path of its `code` key), for every `code` string.
fn codes(value: &Value, identity: &str, at: &str, out: &mut BTreeMap<String, (String, String)>) {
    match value {
        Value::Object(object) => {
            if let Some(code) = object.get("code").and_then(Value::as_str) {
                out.insert(identity.to_string(), (code.to_string(), join(at, "code")));
            }
            for (key, value) in object {
                codes(value, &join(identity, key), &join(at, key), out);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let identity = match item.get("key").and_then(Value::as_str) {
                    Some(key) => format!("{identity}{{{key}}}"),
                    None => format!("{identity}[{index}]"),
                };
                codes(item, &identity, &format!("{at}[{index}]"), out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn note(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(object) => object,
            _ => panic!("object"),
        }
    }

    fn codes_of(found: &[WbDiagnostic]) -> Vec<(&str, &str)> {
        found
            .iter()
            .map(|diagnostic| (diagnostic.code.as_str(), diagnostic.at.as_str()))
            .collect()
    }

    #[test]
    fn creating_a_personal_note_without_cites_raises_canon_and_is_uncited() {
        let after = note(json!({"canon": "personal"}));
        assert_eq!(
            codes_of(&agent_write_diagnostics("a.md", None, &after)),
            [
                ("history.canonRaised", "canon"),
                ("history.uncited", "cites")
            ]
        );
        let idea = note(json!({"canon": "idea"}));
        assert!(agent_write_diagnostics("a.md", None, &idea).is_empty());
        let cited = note(json!({"canon": "table", "cites": ["[[Log 1]]"]}));
        assert_eq!(
            codes_of(&agent_write_diagnostics("a.md", None, &cited)),
            [("history.canonRaised", "canon")]
        );
    }

    #[test]
    fn added_items_need_cites_and_raising_canon_warns() {
        let before = note(json!({"canon": "personal", "placements": [{"key": "a1"}]}));
        let after = note(json!({
            "canon": "table",
            "placements": [{"key": "a1"}, {"key": "b2"}, {"key": "c3", "cites": ["[[Log]]"]}],
            "span": {"claims": [{"key": "d4"}]}
        }));
        assert_eq!(
            codes_of(&agent_write_diagnostics("a.md", Some(&before), &after)),
            [
                ("history.canonRaised", "canon"),
                ("history.uncited", "placements[1]"),
                ("history.uncited", "span.claims[0]"),
            ]
        );
        let lowered = note(json!({"canon": "idea", "placements": [{"key": "z"}]}));
        assert!(agent_write_diagnostics("a.md", Some(&before), &lowered).is_empty());
    }

    #[test]
    fn codes_frozen_at_table_canon_may_not_change() {
        let base = note(json!({
            "canon": "table",
            "code": "ERA-60",
            "branches": [{"key": "k1", "code": "a"}, {"code": "b"}]
        }));
        let current = note(json!({
            "canon": "table",
            "code": "ERA-61",
            "branches": [{"code": "new"}, {"key": "k1", "code": "a2"}, {"code": "b"}]
        }));
        assert_eq!(
            codes_of(&frozen_code_diagnostics("a.md", &base, &current)),
            [
                ("history.frozenCode", "code"),
                ("history.frozenCode", "branches[1].code")
            ]
        );
        let personal = note(json!({"canon": "personal", "code": "X"}));
        assert!(frozen_code_diagnostics("a.md", &personal, &current).is_empty());
    }
}
