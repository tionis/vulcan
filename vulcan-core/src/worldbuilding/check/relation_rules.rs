//! Rules across notes that are neither time nor space: the two sides of a
//! relation (spec 4.7), arc codes (spec 9) and ties between SL notes of
//! one subject (spec 8.3).

use super::{diagnostic, link_name, reference_name, Note, Target, WbDiagnostic, World};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

fn reference(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .and_then(reference_name)
        .map(|name| name.trim().to_string())
}

fn items<'v>(value: &'v Map<String, Value>, key: &str) -> Vec<(usize, &'v Map<String, Value>)> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, item)| item.as_object().map(|item| (index, item)))
        .collect()
}

fn is_truth(item: &Map<String, Value>) -> bool {
    item.get("stance")
        .and_then(Value::as_str)
        .unwrap_or("truth")
        == "truth"
        && item.get("retracted") != Some(&Value::Bool(true))
}

/// One stored side of a relation.
struct Side<'n> {
    note: &'n Note<'n>,
    from: String,
    kind: String,
    target: String,
    at: String,
    validity: (Option<&'n Value>, Option<&'n Value>),
}

/// Keys an SL note never merges as plain scalars (spec 8.3).
const NOT_SCALARS: &[&str] = &[
    "type",
    "schema",
    "id",
    "about",
    "canon",
    "tags",
    "universe",
    "continuity",
    "span",
];

impl World<'_> {
    /// The rules of this module over the whole collection.
    pub(super) fn relation_rules(&self, out: &mut Vec<WbDiagnostic>) {
        self.inverse_disagrees(out);
        self.arc_codes(out);
        self.overlay_conflicts(out);
    }

    /// The two sides of a relation disagree (spec 4.7): an asymmetric kind
    /// stated both ways, or both sides with different validity. Claims and
    /// variants never disagree.
    fn inverse_disagrees(&self, out: &mut Vec<WbDiagnostic>) {
        let kinds = &self.input.pack.relation_kinds;
        let mut sides: Vec<Side<'_>> = Vec::new();
        for note in self.notes.iter().filter(|note| !note.is_sl()) {
            let from = link_name(note.path()).to_string();
            for (index, item) in items(&note.value, "relations") {
                let (Some(kind), Some(target)) = (
                    item.get("kind").and_then(Value::as_str),
                    reference(item.get("target")),
                ) else {
                    continue;
                };
                if !is_truth(item) || !kinds.contains_key(kind) {
                    continue;
                }
                sides.push(Side {
                    note,
                    from: from.clone(),
                    kind: kind.to_string(),
                    target,
                    at: format!("relations[{index}]"),
                    validity: (item.get("from"), item.get("to")),
                });
            }
        }
        for a in &sides {
            for b in &sides {
                if a.from != b.target || a.target != b.from || a.from == a.target {
                    continue;
                }
                let kind = &kinds[&a.kind];
                let agrees_in_kind = if kind.symmetric {
                    b.kind == a.kind
                } else {
                    kind.inverse.as_deref() == Some(b.kind.as_str())
                };
                let message = if !kind.symmetric && b.kind == a.kind {
                    format!("`{}` states `{}` back to this note", b.from, a.kind)
                } else if agrees_in_kind && a.validity != b.validity {
                    format!("`{}` states this tie with another validity", b.from)
                } else {
                    continue;
                };
                out.push(diagnostic(
                    a.note,
                    "relation.inverseDisagrees",
                    &a.at,
                    message,
                ));
            }
        }
    }

    /// A session's `arc` names an arc of its campaign (spec 9; its SL
    /// forms' arcs included).
    fn arc_codes(&self, out: &mut Vec<WbDiagnostic>) {
        let mut arcs: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for note in &self.notes {
            if note.base_type() != "campaign" {
                continue;
            }
            let campaign = if note.is_sl() {
                match self.subject(note) {
                    Some(subject) => subject.path(),
                    None => continue,
                }
            } else {
                note.path()
            };
            let codes = items(&note.value, "arcs")
                .into_iter()
                .filter_map(|(_, arc)| arc.get("code").and_then(Value::as_str));
            arcs.entry(campaign).or_default().extend(codes);
        }
        for note in self
            .notes
            .iter()
            .filter(|note| note.base_type() == "session")
        {
            let (Some(arc), Some(Target::Note(campaign))) = (
                note.string("arc"),
                note.string("campaign")
                    .and_then(|campaign| self.resolve(campaign)),
            ) else {
                continue;
            };
            if !arcs.get(campaign).is_some_and(|codes| codes.contains(arc)) {
                out.push(diagnostic(
                    note,
                    "code.unknown",
                    "arc",
                    format!("arc `{arc}` is not declared by the campaign"),
                ));
            }
        }
    }

    /// Two SL notes of one subject at the same canon that set one plain
    /// scalar or span edge to different values, or replace one item
    /// differently: still tied after precedence (spec 8.3 rule 8).
    fn overlay_conflicts(&self, out: &mut Vec<WbDiagnostic>) {
        for (subject, overlays) in &self.overlays {
            let Some(subject) = self
                .note_index
                .get(subject.as_str())
                .map(|&at| &self.notes[at])
            else {
                continue;
            };
            let merge = &subject.rules.overlay.merge;
            let applied: Vec<&Note<'_>> = overlays
                .iter()
                .map(|&at| &self.notes[at])
                .filter(|note| matches!(note.string("canon"), Some("personal" | "table")))
                .filter(|note| !matches!(note.string("gm_status"), Some("prepared" | "triggered")))
                .collect();
            for (index, a) in applied.iter().enumerate() {
                for b in &applied[index + 1..] {
                    if a.string("canon") != b.string("canon") {
                        continue;
                    }
                    for (at, message) in scalar_ties(a, b, merge, &subject.rules.temporal) {
                        out.push(diagnostic(a, "overlay.conflict", &at, message.clone()));
                        out.push(diagnostic(b, "overlay.conflict", &at, message));
                    }
                    for (a_at, b_at, message) in replace_ties(a, b) {
                        out.push(diagnostic(a, "overlay.conflict", &a_at, message.clone()));
                        out.push(diagnostic(b, "overlay.conflict", &b_at, message));
                    }
                }
            }
        }
    }
}

/// Plain scalars and span edges two SL notes set differently.
fn scalar_ties(
    a: &Note<'_>,
    b: &Note<'_>,
    merge: &BTreeMap<String, String>,
    temporal: &[String],
) -> Vec<(String, String)> {
    let mut ties = Vec::new();
    for (key, value) in &a.value {
        // A temporal key at the top level is replaced (spec 8.3), so two
        // values of it tie whatever the merge rules say.
        if NOT_SCALARS.contains(&key.as_str())
            || value.is_array()
            || (!temporal.contains(key) && merge.get(key).is_some_and(|rule| rule != "replace"))
        {
            continue;
        }
        if b.value.get(key).is_some_and(|other| other != value) {
            let message = format!(
                "`{key}` differs between `{}` and `{}` at the same canon",
                link_name(a.path()),
                link_name(b.path())
            );
            ties.push((key.clone(), message));
        }
    }
    for edge in ["from", "to"] {
        let (Some(x), Some(y)) = (
            a.value.get("span").and_then(|span| span.get(edge)),
            b.value.get("span").and_then(|span| span.get(edge)),
        ) else {
            continue;
        };
        if x != y {
            let message = format!(
                "`span.{edge}` differs between `{}` and `{}` at the same canon",
                link_name(a.path()),
                link_name(b.path())
            );
            ties.push((format!("span.{edge}"), message));
        }
    }
    ties
}

/// Items of two SL notes that replace one subject item differently.
fn replace_ties(a: &Note<'_>, b: &Note<'_>) -> Vec<(String, String, String)> {
    let mut ties = Vec::new();
    for (list, value) in &a.value {
        let Some(list_items) = value.as_array() else {
            continue;
        };
        for (a_index, item) in list_items.iter().enumerate() {
            let Some(target) = item.get("replaces") else {
                continue;
            };
            for (b_index, other) in items(&b.value, list) {
                if other.get("replaces") != Some(target) {
                    continue;
                }
                let strip = |item: &Map<String, Value>| {
                    let mut item = item.clone();
                    item.remove("key");
                    item.remove("cites");
                    item.remove("note");
                    item
                };
                let Some(item) = item.as_object() else {
                    continue;
                };
                if strip(item) != strip(other) {
                    let key = target.as_str().unwrap_or_default();
                    ties.push((
                        format!("{list}[{a_index}].replaces"),
                        format!("{list}[{b_index}].replaces"),
                        format!("two SL notes at the same canon replace `{key}` differently"),
                    ));
                }
            }
        }
    }
    ties
}
