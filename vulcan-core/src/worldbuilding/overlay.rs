//! Overlay assembly (algorithms A.8, C31–C35): SL notes laid over their
//! subject for one view, and reading a temporal slot from the result.

use super::position::{canon_rank, conflict_or_validity, Dated, Source};
use super::time::{Bounds, Comparison, Line, Recur, Resolution, Span, TimeContext, TimeValue};
use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fmt;

/// A note's frontmatter with its key order kept (suggestions and SL
/// scalars follow it), plus `$note`, the note name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Note(pub Vec<(String, Value)>);

impl Note {
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.0
            .iter_mut()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub(crate) fn string(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    fn insert(&mut self, key: &str, value: Value) {
        match self.get_mut(key) {
            Some(slot) => *slot = value,
            None => self.0.push((key.to_string(), value)),
        }
    }

    fn remove(&mut self, key: &str) {
        self.0.retain(|(name, _)| name != key);
    }

    /// The note as one JSON object (key order not kept).
    #[must_use]
    pub fn to_value(&self) -> Value {
        Value::Object(self.0.iter().cloned().collect())
    }

    pub(crate) fn name(&self) -> &str {
        self.string("$note").unwrap_or("")
    }

    /// The note's canon; a missing or invalid one counts as `idea` (C60).
    pub(crate) fn canon(&self) -> &str {
        match self.string("canon") {
            Some(canon @ ("idea" | "personal" | "table")) => canon,
            _ => "idea",
        }
    }

    pub(crate) fn source(&self, layer: &str) -> Source {
        Source {
            note: self.name().to_string(),
            canon: Some(self.canon().to_string()),
            layer: layer.to_string(),
        }
    }

    pub(crate) fn audience(&self) -> Audience {
        let tags: Vec<&str> = self
            .get("tags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        Audience::of_tags(&tags)
    }

    pub(crate) fn is_prep(&self) -> bool {
        matches!(self.string("gm_status"), Some("prepared" | "triggered"))
    }
}

impl Serialize for Note {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Note {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NoteVisitor;
        impl<'de> Visitor<'de> for NoteVisitor {
            type Value = Note;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a note's frontmatter object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Note, A::Error> {
                let mut entries: Vec<(String, Value)> = Vec::new();
                while let Some((key, value)) = access.next_entry::<String, Value>()? {
                    entries.retain(|(name, _)| *name != key);
                    entries.push((key, value));
                }
                Ok(Note(entries))
            }
        }
        deserializer.deserialize_map(NoteVisitor)
    }
}

/// Who a view is for (A.8 step 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Audience {
    Players,
    Gm,
    Private,
}

impl Audience {
    /// A note's audience from its tags: untagged notes are private.
    pub(crate) fn of_tags(tags: &[&str]) -> Self {
        if tags.contains(&"audience/players") {
            Self::Players
        } else if tags.contains(&"audience/gm") {
            Self::Gm
        } else {
            Self::Private
        }
    }

    pub(crate) fn sees(self, note: Audience) -> bool {
        match self {
            Self::Players => note == Self::Players,
            Self::Gm => note != Self::Private,
            Self::Private => true,
        }
    }
}

/// A view: its audience and canon floor.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct View {
    pub audience: Audience,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canon_floor: Option<String>,
    /// Assemble a prepared or triggered subject as visible, to answer for
    /// the plan (C68); GM and private views only, players views ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prepared: bool,
}

/// The pack's overlay declarations: merge rules and temporal fields.
#[derive(Debug, Clone, Copy)]
pub struct OverlayRules<'a> {
    pub merge: &'a BTreeMap<String, String>,
    pub temporal: &'a [String],
}

/// The result of `assemble`.
#[derive(Debug, Clone, PartialEq)]
pub enum Assembly {
    Hidden(&'static str),
    Visible {
        entity: Note,
        suggestions: Vec<Value>,
        warnings: Vec<Value>,
        /// A prepared subject assembled on request (C68).
        prepared: bool,
    },
}

impl Serialize for Assembly {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Hidden(reason) => {
                map.serialize_entry("visible", &false)?;
                map.serialize_entry("reason", reason)?;
            }
            Self::Visible {
                entity,
                suggestions,
                warnings,
                prepared,
            } => {
                map.serialize_entry("visible", &true)?;
                map.serialize_entry("entity", entity)?;
                if *prepared {
                    map.serialize_entry("prepared", &true)?;
                }
                map.serialize_entry("suggestions", suggestions)?;
                map.serialize_entry("warnings", warnings)?;
            }
        }
        map.end()
    }
}

/// Keys never merged (A.8 step 5).
const NOT_MERGED: &[&str] = &[
    "$note",
    "type",
    "about",
    "canon",
    "tags",
    "id",
    "schema",
    "universe",
    "continuity",
    "world",
    "timeline",
    "gm_status",
    "former_ids",
    "merged_into",
];
const LISTS: &[&str] = &[
    "placements",
    "states",
    "relations",
    "names",
    "connections",
    "geometry",
];
const GM_KEYS: &[&str] = &["gm_status", "gm_disposition", "campaigns", "plot_hooks"];
/// The marker of an undated SL item until step 8 dates it.
const UNDATED: &str = "\u{0}undated";

fn below(canon: &str, floor: &str) -> bool {
    match (canon_rank(canon), canon_rank(floor)) {
        (Some(canon), Some(floor)) => canon < floor,
        _ => false,
    }
}

fn is_dated_item(item: &Map<String, Value>) -> bool {
    ["from", "to", "era"]
        .iter()
        .any(|key| item.contains_key(*key))
}

fn source_value(source: &Source) -> Value {
    serde_json::to_value(source).unwrap_or(Value::Null)
}

impl TimeContext<'_> {
    /// `assemble(subject, sls, view)` (A.8).
    #[must_use]
    pub fn assemble(
        &self,
        subject: &Note,
        sls: &[&Note],
        view: &View,
        rules: OverlayRules<'_>,
    ) -> Assembly {
        let floor = view.canon_floor.as_deref().unwrap_or(match view.audience {
            Audience::Players => "idea",
            _ => "personal",
        });
        let visible = |note: &Note| {
            view.audience.sees(note.audience())
                && !(view.audience == Audience::Players && note.canon() == "idea")
        };
        if !visible(subject) {
            return Assembly::Hidden("audience");
        }
        if below(subject.canon(), floor) {
            return Assembly::Hidden("canon");
        }
        // A GM or private view may ask for the plan (C68).
        let plan = view.prepared && view.audience != Audience::Players;
        if subject.is_prep() && !plan {
            return Assembly::Hidden("prepared");
        }
        let prepared = subject.is_prep();
        let mut entity = subject.clone();
        let subject_source = source_value(&subject.source("subject"));
        for list in LISTS {
            if let Some(Value::Array(items)) = entity.get_mut(list) {
                items.retain(|item| item.get("retracted") != Some(&Value::Bool(true)));
                for item in items.iter_mut() {
                    if let Value::Object(item) = item {
                        item.insert("source".to_string(), subject_source.clone());
                    }
                }
            }
        }
        let original = entity.clone();
        let mut suggestions = Vec::new();
        let mut warnings = Vec::new();
        let mut layers: Vec<&Note> = if view.audience == Audience::Players {
            Vec::new()
        } else {
            sls.iter().copied().filter(|note| visible(note)).collect()
        };
        layers.sort_by_key(|note| canon_rank(note.canon()).unwrap_or(0));
        for sl in layers {
            let source = source_value(&sl.source("sl"));
            let reason = if sl.canon() == "idea" {
                Some("idea")
            } else if sl.is_prep() {
                Some("prepared")
            } else if below(sl.canon(), floor) {
                Some("canon")
            } else {
                None
            };
            if let Some(reason) = reason {
                for (key, value) in &sl.0 {
                    if NOT_MERGED.contains(&key.as_str()) {
                        continue;
                    }
                    let suggest = |value: &Value| json!({"path": key, "value": value, "source": source, "reason": reason});
                    match (LISTS.contains(&key.as_str()), value) {
                        (true, Value::Array(items)) => {
                            suggestions.extend(items.iter().map(suggest));
                        }
                        (true, _) => {}
                        (false, value) => suggestions.push(suggest(value)),
                    }
                }
                continue;
            }
            self.apply_scalars(&mut entity, sl, &source, rules);
            apply_lists(&mut entity, sl, &source, &mut warnings);
        }
        self.date_undated(&mut entity, &original, rules);
        if view.audience == Audience::Players {
            for key in GM_KEYS {
                entity.remove(key);
            }
        }
        Assembly::Visible {
            entity,
            suggestions,
            warnings,
            prepared,
        }
    }

    /// A.8 step 6.
    #[allow(clippy::unused_self)] // Kept beside its siblings.
    fn apply_scalars(&self, entity: &mut Note, sl: &Note, source: &Value, rules: OverlayRules<'_>) {
        for (key, value) in &sl.0 {
            if NOT_MERGED.contains(&key.as_str()) || LISTS.contains(&key.as_str()) {
                continue;
            }
            if rules.temporal.iter().any(|field| field == key) {
                let item = json!({key: value, "source": source, UNDATED: true});
                match entity.get_mut("states") {
                    Some(Value::Array(states)) => states.push(item),
                    _ => entity.insert("states", Value::Array(vec![item])),
                }
                continue;
            }
            if key == "span" {
                let mut span = match entity.get("span") {
                    Some(Value::Object(span)) => span.clone(),
                    _ => Map::new(),
                };
                if let Value::Object(edges) = value {
                    span.extend(edges.clone());
                    // Which note set each edge, for explain (A.9).
                    let mut sources = match entity.get("span_sources") {
                        Some(Value::Object(sources)) => sources.clone(),
                        _ => Map::new(),
                    };
                    for edge in ["from", "to"] {
                        if edges.contains_key(edge) {
                            sources.insert(edge.to_string(), source.clone());
                        }
                    }
                    if !sources.is_empty() {
                        entity.insert("span_sources", Value::Object(sources));
                    }
                }
                entity.insert("span", Value::Object(span));
                continue;
            }
            let rule = rules.merge.get(key).map_or_else(
                || {
                    if key == "campaigns" || key == "plot_hooks" {
                        "union"
                    } else {
                        "replace"
                    }
                },
                String::as_str,
            );
            match (rule, value) {
                ("ignore", _) => {}
                ("union", Value::Array(added)) => {
                    let mut union: Vec<Value> = match entity.get(key) {
                        Some(Value::Array(items)) => items.clone(),
                        _ => Vec::new(),
                    };
                    let mut merged: Vec<Value> = Vec::new();
                    for item in union.drain(..).chain(added.iter().cloned()) {
                        if !merged.contains(&item) {
                            merged.push(item);
                        }
                    }
                    entity.insert(key, Value::Array(merged));
                }
                _ => entity.insert(key, value.clone()),
            }
        }
    }

    /// A.8 step 8 (C33): undated SL items in placements and states hold
    /// from the subject's latest dated bound in their slot; geometry is
    /// layered like placements (C72).
    fn date_undated(&self, entity: &mut Note, original: &Note, rules: OverlayRules<'_>) {
        for list in ["placements", "states", "geometry"] {
            let originals: Vec<Map<String, Value>> = match original.get(list) {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(|item| item.as_object().cloned())
                    .collect(),
                _ => Vec::new(),
            };
            let Some(Value::Array(items)) = entity.get_mut(list) else {
                continue;
            };
            for item in items.iter_mut().filter_map(Value::as_object_mut) {
                if item.remove(UNDATED).is_none() {
                    continue;
                }
                let slot = slot_of(list, item, rules);
                // Only the subject's truth items are its history in the
                // slot; claims and variants are not (C46).
                let in_slot = originals.iter().filter(|other| {
                    slot_of(list, other, rules) == slot
                        && other
                            .get("stance")
                            .and_then(Value::as_str)
                            .unwrap_or("truth")
                            == "truth"
                });
                if let Some(bound) = self.last_bound(in_slot) {
                    item.insert("from".to_string(), bound);
                    item.insert("implied_from".to_string(), Value::Bool(true));
                }
            }
        }
    }

    /// The latest dated bound (`from` or `to`, by core) of some items.
    fn last_bound<'i>(&self, items: impl Iterator<Item = &'i Map<String, Value>>) -> Option<Value> {
        let mut best: Option<(f64, &Value)> = None;
        for item in items {
            for value in ["from", "to"].iter().filter_map(|key| item.get(*key)) {
                let Ok(time) = serde_json::from_value::<TimeValue>(value.clone()) else {
                    continue;
                };
                if matches!(time, TimeValue::Open | TimeValue::Unknown { .. }) {
                    continue;
                }
                let Resolution::Bounds(bounds) = self.resolve(&time) else {
                    continue;
                };
                let key = bounds.core.unwrap_or(bounds.lo);
                if best.is_none_or(|(best, _)| key > best) {
                    best = Some((key, value));
                }
            }
        }
        best.map(|(_, value)| value.clone())
    }

    /// `valueAt(entity, field, t)` (C34).
    #[must_use]
    pub fn value_at(
        &self,
        entity: &Note,
        field: &str,
        t: &TimeValue,
        branch: Option<&str>,
    ) -> ValueAnswer {
        let q = match self.resolve(t) {
            Resolution::Bounds(q) => q,
            Resolution::Unknown(why) => return ValueAnswer::Unknown(why),
            Resolution::Unsupported(what) => return ValueAnswer::Unsupported(what),
        };
        // Per line of A.4.2, like `exists` and `position` (C70).
        if let Some(code) = branch {
            return match self.named_line(code, &q) {
                Some(line) => self.value_line(entity, field, t, &q, line),
                None => ValueAnswer::Unknown("missing".to_string()),
            };
        }
        let answers: Vec<(String, ValueAnswer)> = self
            .lines_at(&q)
            .into_iter()
            .map(|line| {
                (
                    line.code.unwrap_or("trunk").to_string(),
                    self.value_line(entity, field, t, &q, line),
                )
            })
            .collect();
        match answers.as_slice() {
            [] => ValueAnswer::Unknown("missing".to_string()),
            [(_, first), rest @ ..] if rest.iter().all(|(_, answer)| answer == first) => {
                first.clone()
            }
            _ => ValueAnswer::ByBranch(answers.into_iter().collect()),
        }
    }

    /// A line's answer; an uncertain line is compared with the full answer
    /// of the line it split from (C25, C70).
    fn value_line(
        &self,
        entity: &Note,
        field: &str,
        t: &TimeValue,
        q: &Bounds,
        line: Line<'_>,
    ) -> ValueAnswer {
        let answer = self.value_on_line(entity, field, t, q, line.code);
        let Some(code) = line.code.filter(|_| !line.certain) else {
            return answer;
        };
        let parent = self.parent_of(code);
        let back = self.value_line(
            entity,
            field,
            t,
            q,
            Line {
                code: parent,
                certain: self.line_certain(parent, q),
            },
        );
        if back == answer {
            return answer;
        }
        let readings = [answer, back]
            .into_iter()
            .flat_map(|answer| match answer {
                ValueAnswer::Value(value) => vec![(value, "branch".to_string())],
                ValueAnswer::Possibly(readings) => readings,
                _ => Vec::new(),
            })
            .collect();
        ValueAnswer::Possibly(readings)
    }

    /// The answer on one line (C34): the line's span decides
    /// `not_existing`; `states` items count without `branch` or with a
    /// branch of the line's ancestry.
    fn value_on_line(
        &self,
        entity: &Note,
        field: &str,
        t: &TimeValue,
        q: &Bounds,
        code: Option<&str>,
    ) -> ValueAnswer {
        let span: Span = entity
            .get("span")
            .and_then(|span| serde_json::from_value(span.clone()).ok())
            .unwrap_or_default();
        let type_name = entity
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let span = span.for_existence(type_name);
        let (from, to) = self.span_on_line(&span, code, false);
        if self.holds(from, to, t) == Comparison::No {
            return ValueAnswer::NotExisting;
        }
        let ancestry = self.ancestry(code);
        let mut items: Vec<SlotItem> = match entity.get("states") {
            Some(Value::Array(states)) => states
                .iter()
                .filter_map(Value::as_object)
                .filter(|item| {
                    item.contains_key(field)
                        && item.get("retracted") != Some(&Value::Bool(true))
                        && item
                            .get("stance")
                            .and_then(Value::as_str)
                            .unwrap_or("truth")
                            == "truth"
                        && item
                            .get("branch")
                            .and_then(Value::as_str)
                            .is_none_or(|branch| ancestry.contains(&branch))
                })
                .map(|item| SlotItem::new(item, field))
                .collect(),
            _ => Vec::new(),
        };
        if let Some(value) = entity.get(field) {
            items.push(SlotItem {
                validity: Validity {
                    source: Some(entity.source("subject")),
                    ..Validity::default()
                },
                value: value.clone(),
                item: Map::from_iter([(field.to_string(), value.clone())]),
            });
        }
        let refs: Vec<&SlotItem> = items.iter().collect();
        let closed = self.close_track(&refs, "location", to);
        let candidates = self.select(&closed, q);
        match candidates.as_slice() {
            [] => ValueAnswer::Unknown("missing".to_string()),
            [(entry, Comparison::Yes)] => ValueAnswer::Value(entry.item.value.clone()),
            _ => {
                let reason = conflict_or_validity(&candidates);
                ValueAnswer::Possibly(
                    candidates
                        .iter()
                        .map(|(entry, _)| (entry.item.value.clone(), reason.to_string()))
                        .collect(),
                )
            }
        }
    }
}

/// The slot an item belongs to (C33): placements by track, states by
/// their temporal field.
fn slot_of(list: &str, item: &Map<String, Value>, rules: OverlayRules<'_>) -> String {
    if list == "placements" || list == "geometry" {
        let track = item.get("track").and_then(Value::as_str).unwrap_or("main");
        format!("track:{track}")
    } else {
        let field = rules
            .temporal
            .iter()
            .find(|field| item.contains_key(field.as_str()))
            .map_or("?", String::as_str);
        format!("field:{field}")
    }
}

/// A.8 step 7 (C32).
fn apply_lists(entity: &mut Note, sl: &Note, source: &Value, warnings: &mut Vec<Value>) {
    for list in LISTS {
        let Some(Value::Array(raw_items)) = sl.get(list) else {
            continue;
        };
        for raw in raw_items.iter().filter_map(Value::as_object) {
            if raw.get("retracted") == Some(&Value::Bool(true)) {
                continue;
            }
            let mut item = raw.clone();
            item.insert("source".to_string(), source.clone());
            let target = ["replaces", "retracts", "annotates"]
                .iter()
                .find_map(|key| raw.get(*key).filter(|value| !value.is_null()));
            if let Some(target) = target {
                let index = match entity.get(list) {
                    Some(Value::Array(items)) => items.iter().position(|other| {
                        other.get("key") == Some(target)
                            && other
                                .get("source")
                                .and_then(|source| source.get("layer"))
                                .and_then(Value::as_str)
                                == Some("subject")
                    }),
                    _ => None,
                };
                let (Some(index), Some(Value::Array(items))) = (index, entity.get_mut(list)) else {
                    warnings.push(json!({
                        "code": "overlay.unknownKey",
                        "note": sl.name(),
                        "path": list,
                        "key": target,
                    }));
                    continue;
                };
                if raw.contains_key("retracts") && !raw["retracts"].is_null() {
                    items.remove(index);
                } else if raw.contains_key("annotates") && !raw["annotates"].is_null() {
                    annotate(&mut items[index], raw);
                } else {
                    if let Some(old) = items[index].as_object() {
                        for key in ["from", "to", "era", "track", "branch", "recur", "timeline"] {
                            if !item.contains_key(key) {
                                if let Some(value) = old.get(key) {
                                    item.insert(key.to_string(), value.clone());
                                }
                            }
                        }
                    }
                    item.remove("replaces");
                    items[index] = Value::Object(item);
                }
                continue;
            }
            if !is_dated_item(&item)
                && !item.contains_key("recur")
                && matches!(*list, "placements" | "states" | "geometry")
            {
                item.insert(UNDATED.to_string(), Value::Bool(true));
            }
            match entity.get_mut(list) {
                Some(Value::Array(items)) => items.push(Value::Object(item)),
                _ => entity.insert(list, Value::Array(vec![Value::Object(item)])),
            }
        }
    }
}

/// `annotates`: the SL item's `cites` (set union) and `note` go onto the
/// subject item.
fn annotate(target: &mut Value, raw: &Map<String, Value>) {
    let Some(target) = target.as_object_mut() else {
        return;
    };
    let mut cites: Vec<Value> = Vec::new();
    for cite in [target.get("cites"), raw.get("cites")]
        .into_iter()
        .flatten()
        .flat_map(|cites| match cites {
            Value::Array(items) => items.clone(),
            other => vec![other.clone()],
        })
    {
        if !cites.contains(&cite) {
            cites.push(cite);
        }
    }
    if !cites.is_empty() {
        target.insert("cites".to_string(), Value::Array(cites));
    }
    if let Some(note) = raw
        .get("note")
        .filter(|note| !note.is_null() && *note != "")
    {
        match target.get_mut("annotations") {
            Some(Value::Array(annotations)) => annotations.push(note.clone()),
            _ => {
                target.insert("annotations".to_string(), Value::Array(vec![note.clone()]));
            }
        }
    }
}

/// The validity keys of a slot item.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct Validity {
    #[serde(default)]
    pub from: Option<TimeValue>,
    #[serde(default)]
    pub to: Option<TimeValue>,
    #[serde(default)]
    pub era: Option<String>,
    #[serde(default)]
    pub recur: Option<Recur>,
    #[serde(default)]
    pub source: Option<Source>,
}

/// A list item with its validity read: a `states` item (or the top-level
/// value) with the field it carries, or a placement as written.
pub(crate) struct SlotItem {
    pub validity: Validity,
    pub value: Value,
    /// The item as written.
    pub item: Map<String, Value>,
}

impl SlotItem {
    pub(crate) fn new(item: &Map<String, Value>, field: &str) -> Self {
        Self {
            validity: serde_json::from_value(Value::Object(item.clone())).unwrap_or_default(),
            value: item.get(field).cloned().unwrap_or(Value::Null),
            item: item.clone(),
        }
    }
}

impl Dated for SlotItem {
    fn from(&self) -> Option<&TimeValue> {
        self.validity.from.as_ref()
    }
    fn to(&self) -> Option<&TimeValue> {
        self.validity.to.as_ref()
    }
    fn era(&self) -> Option<&str> {
        self.validity.era.as_deref()
    }
    fn recur(&self) -> Option<&Recur> {
        self.validity.recur.as_ref()
    }
    fn source(&self) -> Option<&Source> {
        self.validity.source.as_ref()
    }
    fn implied_from(&self) -> bool {
        self.item.get("implied_from") == Some(&Value::Bool(true))
    }
}

/// The answer of `valueAt` (spec 7.2).
#[derive(Debug, Clone, PartialEq)]
pub enum ValueAnswer {
    Value(Value),
    Possibly(Vec<(Value, String)>),
    NotExisting,
    Unknown(String),
    Unsupported(String),
    /// Lines answering differently (C70), by branch code or `trunk`.
    ByBranch(BTreeMap<String, ValueAnswer>),
}

impl Serialize for ValueAnswer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Value(value) => {
                map.serialize_entry("status", "value")?;
                map.serialize_entry("value", value)?;
                map.serialize_entry("approximate", &false)?;
            }
            Self::Possibly(readings) => {
                map.serialize_entry("status", "possibly")?;
                let readings: Vec<Value> = readings
                    .iter()
                    .map(|(value, reason)| json!({"value": value, "reason": reason}))
                    .collect();
                map.serialize_entry("readings", &readings)?;
            }
            Self::NotExisting => map.serialize_entry("status", "not_existing")?,
            Self::Unknown(why) => {
                map.serialize_entry("status", "unknown")?;
                map.serialize_entry("why", why)?;
            }
            Self::Unsupported(what) => {
                map.serialize_entry("status", "unsupported")?;
                map.serialize_entry("what", what)?;
            }
            Self::ByBranch(answers) => {
                map.serialize_entry("status", "by_branch")?;
                map.serialize_entry("answers", answers)?;
            }
        }
        map.end()
    }
}
