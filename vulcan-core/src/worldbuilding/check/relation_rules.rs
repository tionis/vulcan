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

pub(super) fn is_truth(item: &Map<String, Value>) -> bool {
    item.get("stance")
        .and_then(Value::as_str)
        .unwrap_or("truth")
        == "truth"
        && item.get("retracted") != Some(&Value::Bool(true))
}

/// One stored side of a relation.
struct Side<'n> {
    note: &'n Note<'n>,
    holder: String,
    target: String,
    /// The tie in forward form: subject, forward kind, object.
    tie: (String, String, String),
    at: String,
    validity: [Option<&'n Value>; 5],
}

/// A kind's forward name, whether it is the inverse name, whether it is
/// symmetric and functional.
pub(super) struct KindInfo {
    pub(super) forward: String,
    pub(super) inverse: bool,
    pub(super) symmetric: bool,
    pub(super) functional: bool,
}

/// Every known kind name: the declared ones, and a name declared only as
/// another's `inverse` (spec 4.7).
pub(super) fn kind_table(
    declared: &BTreeMap<String, super::RelationKind>,
) -> BTreeMap<String, KindInfo> {
    let mut table = BTreeMap::new();
    for (name, kind) in declared {
        table.insert(
            name.clone(),
            KindInfo {
                forward: name.clone(),
                inverse: false,
                symmetric: kind.symmetric,
                functional: kind.functional,
            },
        );
    }
    for (name, kind) in declared {
        if let Some(inverse) = &kind.inverse {
            table.entry(inverse.clone()).or_insert(KindInfo {
                forward: name.clone(),
                inverse: true,
                symmetric: kind.symmetric,
                functional: kind.functional,
            });
        }
    }
    table
}

/// A tie stored by `holder` as `kind` to `target`, in forward form.
fn forward_tie(
    kinds: &BTreeMap<String, KindInfo>,
    holder: &str,
    kind: &str,
    target: &str,
) -> Option<(String, String, String)> {
    let info = kinds.get(kind)?;
    let (subject, object) = if info.symmetric {
        if holder < target {
            (holder, target)
        } else {
            (target, holder)
        }
    } else if info.inverse {
        (target, holder)
    } else {
        (holder, target)
    };
    Some((
        subject.to_string(),
        info.forward.clone(),
        object.to_string(),
    ))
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

    /// The two sides of a relation disagree (spec 4.7): both notes store
    /// the same tie (in its forward form, whichever name each side uses),
    /// and none of the other side's items has this item's validity. Claims
    /// and variants never disagree.
    fn inverse_disagrees(&self, out: &mut Vec<WbDiagnostic>) {
        let kinds = kind_table(&self.input.pack.relation_kinds);
        let mut sides: Vec<Side<'_>> = Vec::new();
        for note in self.notes.iter().filter(|note| !note.is_sl()) {
            let holder = link_name(note.path()).to_string();
            for (index, item) in items(&note.value, "relations") {
                let (Some(kind), Some(target)) = (
                    item.get("kind").and_then(Value::as_str),
                    reference(item.get("target")),
                ) else {
                    continue;
                };
                if !is_truth(item) || target == holder {
                    continue;
                }
                let Some(tie) = forward_tie(&kinds, &holder, kind, &target) else {
                    continue;
                };
                sides.push(Side {
                    note,
                    holder: holder.clone(),
                    target,
                    tie,
                    at: format!("relations[{index}]"),
                    validity: ["from", "to", "era", "branch", "recur"].map(|key| item.get(key)),
                });
            }
        }
        for a in &sides {
            let theirs: Vec<&Side<'_>> = sides
                .iter()
                .filter(|b| b.holder == a.target && b.target == a.holder && b.tie == a.tie)
                .collect();
            // The other side stating the reverse tie of an asymmetric kind
            // with the same validity (both notes `child_of` each other)
            // contradicts this one; at other times a tie may flip (spec
            // 0cc4015: `employed_by` one way, later the other).
            let reversed = (a.tie.2.clone(), a.tie.1.clone(), a.tie.0.clone());
            if let Some(b) = sides.iter().find(|b| {
                b.holder == a.target
                    && b.target == a.holder
                    && b.tie == reversed
                    && b.tie != a.tie
                    && b.validity == a.validity
            }) {
                let mut item = diagnostic(
                    a.note,
                    "relation.inverseDisagrees",
                    &a.at,
                    format!(
                        "`{}` states the reverse `{}` tie back to this note",
                        a.target, a.tie.1
                    ),
                );
                item.related_paths.push(b.note.path().to_string());
                out.push(item);
                continue;
            }
            if !theirs.is_empty() && !theirs.iter().any(|b| b.validity == a.validity) {
                let mut item = diagnostic(
                    a.note,
                    "relation.inverseDisagrees",
                    &a.at,
                    format!("`{}` states this tie with another validity", a.target),
                );
                item.related_paths.push(theirs[0].note.path().to_string());
                out.push(item);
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
