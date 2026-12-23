//! The model's ops for one note under a view (RFC 0004 §5, algorithms
//! C62–C64), and the closure an op reads (C63).
//!
//! A view drops every note its kind does not see (spec 8.1: in the players'
//! view, every note that is not player-visible, infrastructure included) and
//! every note `readable` leaves out, before anything is computed. References
//! to a dropped note are unresolved: each becomes a placeholder of its own,
//! so two of them never compare equal (C64), and answers show it as
//! `#unresolved`.

use super::explain_input::{correlations, frames, overlay_note, viewed_entities, Asker};
use super::time_rules::TimeModel;
use super::{collect_references, link_name, reference_name, Target, WbCheckInput, World};
use crate::mdbase::MdbaseRecordSet;
use crate::worldbuilding::explain::Query;
use crate::worldbuilding::overlay::{Audience, View};
use crate::worldbuilding::space::SpaceContext;
use crate::worldbuilding::time::{TimeValue, Timeline};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// How an unresolved reference reads in an answer.
pub const UNRESOLVED: &str = "#unresolved";

/// The prefix of the placeholder a reference to a dropped note becomes.
const PLACEHOLDER: &str = "\u{0}unresolved:";

/// Who reads, and which notes they may read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WbView {
    pub audience: Audience,
    /// Note names the reader may read; `None` for every note.
    pub readable: Option<BTreeSet<String>>,
}

/// An op of the model for one subject.
#[derive(Debug, Clone, PartialEq)]
pub enum WbViewOp {
    Assemble,
    /// `position`, or with `frame` (a note name) `positionIn` (C71).
    Position {
        at: TimeValue,
        branch: Option<String>,
        frame: Option<String>,
    },
    /// `shapeAt` into `frame`, a note name (C72).
    Shape {
        at: TimeValue,
        branch: Option<String>,
        frame: String,
    },
    /// `valueAt`, per line or on `branch`'s line (C70).
    ValueAt {
        at: TimeValue,
        field: String,
        branch: Option<String>,
    },
    Explain(Query),
}

impl WbViewOp {
    /// Whether the op reads places (C63: space keys besides time keys).
    fn spatial(&self) -> bool {
        match self {
            Self::Position { .. } | Self::Shape { .. } => true,
            Self::Explain(query) => query.op == "position",
            Self::Assemble | Self::ValueAt { .. } => false,
        }
    }

    /// The frame `positionIn` converts into.
    fn frame(&self) -> Option<&str> {
        match self {
            Self::Position { frame, .. } => frame.as_deref(),
            Self::Shape { frame, .. } => Some(frame),
            _ => None,
        }
    }
}

/// The record paths a view keeps.
fn kept(world: &World<'_>, view: &WbView) -> BTreeSet<String> {
    let players = (view.audience != Audience::Gm).then(|| world.players_visible());
    world
        .input
        .records
        .records
        .iter()
        .map(|record| record.path.as_str())
        .filter(|path| {
            players
                .as_ref()
                .is_none_or(|players| players.contains(*path))
        })
        .filter(|path| {
            view.readable
                .as_ref()
                .is_none_or(|readable| readable.contains(link_name(path)))
        })
        .map(str::to_string)
        .collect()
}

/// The records a view keeps, with every reference to a dropped note, or to
/// no note at all, replaced by a placeholder of its own, and the file listing without the
/// dropped notes.
fn narrowed(world: &World<'_>, kept: &BTreeSet<String>) -> (MdbaseRecordSet, Vec<String>) {
    let dropped: BTreeSet<&str> = world
        .input
        .records
        .records
        .iter()
        .map(|record| record.path.as_str())
        .filter(|path| !kept.contains(*path))
        .collect();
    let mut count = 0usize;
    let mut rewrite = |value: &mut Value| {
        rewrite_references(value, &mut |reference| {
            // A dropped note, or one the collection does not hold: the
            // answer must not depend on which (C62).
            let hidden = match world.resolve(reference) {
                Some(Target::Note(path)) => dropped.contains(path),
                Some(Target::Attachment(_)) => false,
                None => true,
            };
            hidden.then(|| {
                count += 1;
                format!("[[{PLACEHOLDER}{count}]]")
            })
        });
    };
    let records = world
        .input
        .records
        .records
        .iter()
        .filter(|record| kept.contains(&record.path))
        .map(|record| {
            let mut record = record.clone();
            rewrite(&mut record.frontmatter);
            rewrite(&mut record.effective_frontmatter);
            record
        })
        .collect();
    let files = world
        .input
        .files
        .iter()
        .filter(|path| !dropped.contains(path.as_str()))
        .cloned()
        .collect();
    (MdbaseRecordSet { records }, files)
}

/// The records and file listing `audience`'s view keeps (C62), for the
/// collection-level ops that take no `readable` list: what the reader may
/// read was already left out when the collection was loaded.
pub(super) fn narrow(
    input: &WbCheckInput<'_>,
    audience: Audience,
) -> (MdbaseRecordSet, Vec<String>) {
    let full = World::new(input);
    let kept = kept(
        &full,
        &WbView {
            audience,
            readable: None,
        },
    );
    narrowed(&full, &kept)
}

/// Replaces each whole-reference string for which `replace` gives a
/// replacement, at any depth.
fn rewrite_references(value: &mut Value, replace: &mut dyn FnMut(&str) -> Option<String>) {
    match value {
        Value::String(text) if reference_name(text).is_some() => {
            if let Some(replacement) = replace(text) {
                *text = replacement;
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| rewrite_references(item, replace)),
        Value::Object(object) => object
            .values_mut()
            .for_each(|item| rewrite_references(item, replace)),
        _ => {}
    }
}

/// An answer as a reader sees it: a reference by its note's name, and an
/// unresolved one as [`UNRESOLVED`].
pub(super) fn shown(value: Value) -> Value {
    match value {
        Value::String(text) if text.contains(PLACEHOLDER) => Value::String(UNRESOLVED.to_string()),
        Value::String(text) => match reference_name(&text) {
            Some(name) => Value::String(name.trim().to_string()),
            None => Value::String(text),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(shown).collect()),
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| (key, shown(value)))
                .collect(),
        ),
        other => other,
    }
}

/// What a subject is in a view.
enum Subject<'w, 'a> {
    /// The view does not keep the subject.
    Hidden,
    /// The view does not keep the subject's timeline.
    NoTimeline,
    /// The subject, its timeline's name and the timeline.
    Kept(&'w super::Note<'a>, String, Box<Timeline>),
}

/// `subject` (a note name) in `narrow`, compared with `full`.
fn subject_in<'w, 'a>(full: &World<'_>, narrow: &'w World<'a>, subject: &str) -> Subject<'w, 'a> {
    let Some(note) = note_named(narrow, subject) else {
        return Subject::Hidden;
    };
    let full_model = TimeModel::new(full);
    let model = TimeModel::new(narrow);
    let wanted = note_named(full, subject).and_then(|note| full_model.note_timeline(full, note));
    let found = model.note_timeline(narrow, note);
    let Some(name) = found.filter(|found| Some(found) == wanted.as_ref()) else {
        return Subject::NoTimeline;
    };
    let timeline = match model.timelines.get(&name) {
        Some(timeline) => timeline.clone(),
        None if name.starts_with('\u{0}') => {
            serde_json::from_value(json!({"unit": "a"})).unwrap_or_default()
        }
        None => return Subject::NoTimeline,
    };
    Subject::Kept(note, name, Box::new(timeline))
}

/// The model note (not an SL note) named `name`.
fn note_named<'w, 'a>(world: &'w World<'a>, name: &str) -> Option<&'w super::Note<'a>> {
    world
        .notes
        .iter()
        .find(|note| !note.is_sl() && link_name(note.path()) == name)
}

/// The answer an op gives when the subject or its timeline is not kept.
fn missing(op: &WbViewOp, reason: &str) -> Value {
    let unknown = json!({"status": "unknown", "why": "missing"});
    match op {
        WbViewOp::Assemble => json!({"visible": false, "reason": reason}),
        WbViewOp::Position { .. } | WbViewOp::Shape { .. } => json!({"main": unknown}),
        WbViewOp::ValueAt { .. } => unknown,
        WbViewOp::Explain(_) => json!({
            "answer": if matches!(op, WbViewOp::Explain(query) if query.op == "position") {
                json!({"main": unknown})
            } else {
                unknown
            },
            "sources": [], "claims": [], "suggestions": [], "warnings": [], "trace": null,
        }),
    }
}

/// `op` about the note named `subject`, under `view` (C62).
#[must_use]
pub fn wb_view_answer(
    input: &WbCheckInput<'_>,
    subject: &str,
    view: &WbView,
    op: &WbViewOp,
) -> Value {
    let full = World::new(input);
    let kept = kept(&full, view);
    let (records, files) = narrowed(&full, &kept);
    let narrow_input = WbCheckInput {
        records: &records,
        files: &files,
        ..*input
    };
    let narrow = World::new(&narrow_input);
    let (note, timeline_name, timeline) = match subject_in(&full, &narrow, subject) {
        Subject::Hidden => return missing(op, "audience"),
        Subject::NoTimeline => return missing(op, "timeline"),
        Subject::Kept(note, name, timeline) => (note, name, timeline),
    };
    let model = TimeModel::new(&narrow);
    let frames = frames(&narrow);
    let correlations = correlations(&narrow);
    let overlay_view = View {
        audience: view.audience,
        canon_floor: None,
        prepared: false,
    };
    let entities = viewed_entities(&narrow, &model, &overlay_view);
    let asker = Asker {
        world: &narrow,
        model: &model,
        frames: &frames,
        correlations: &correlations,
        entities: &entities,
    };
    let query = |op: &str, at: &TimeValue, field: Option<&String>, branch: &Option<String>| Query {
        op: op.to_string(),
        at: at.clone(),
        field: field.cloned(),
        branch: branch.clone(),
    };
    let answer = match op {
        WbViewOp::Assemble => {
            let sls: Vec<_> = asker
                .sl_notes(note)
                .iter()
                .map(|sl| overlay_note(sl))
                .collect();
            let sl_refs: Vec<_> = sls.iter().collect();
            let assembly = model.context(&timeline_name, &timeline).assemble(
                &overlay_note(note),
                &sl_refs,
                &overlay_view,
                Asker::rules(note),
            );
            serde_json::to_value(&assembly).unwrap_or(Value::Null)
        }
        WbViewOp::Position { frame: Some(_), .. } | WbViewOp::Shape { .. } => {
            in_frame(&asker, note, &timeline_name, &timeline, op)
        }
        WbViewOp::Position { at, branch, .. } => {
            let explained = asker.ask(
                note,
                &timeline_name,
                &timeline,
                &query("position", at, None, branch),
                &overlay_view,
            );
            explained.get("answer").cloned().unwrap_or(Value::Null)
        }
        WbViewOp::ValueAt { at, field, branch } => {
            let explained = asker.ask(
                note,
                &timeline_name,
                &timeline,
                &query("value", at, Some(field), branch),
                &overlay_view,
            );
            explained.get("answer").cloned().unwrap_or(Value::Null)
        }
        WbViewOp::Explain(query) => {
            asker.ask(note, &timeline_name, &timeline, query, &overlay_view)
        }
    };
    shown(answer)
}

/// `positionIn` (C71) or `shapeAt` (C72) of the subject into `frame` over
/// the view's entities; missing when `frame` is not a frame or map the
/// view keeps.
fn in_frame(
    asker: &Asker<'_, '_>,
    note: &super::Note<'_>,
    timeline_name: &str,
    timeline: &Timeline,
    op: &WbViewOp,
) -> Value {
    let (at, branch, frame, shape) = match op {
        WbViewOp::Position {
            at,
            branch,
            frame: Some(frame),
        } => (at, branch.as_deref(), frame.as_str(), false),
        WbViewOp::Shape { at, branch, frame } => (at, branch.as_deref(), frame.as_str(), true),
        _ => return Value::Null,
    };
    let raw_frames: BTreeMap<String, Value> = asker
        .world
        .notes
        .iter()
        .filter(|note| !note.is_sl() && matches!(note.base_type(), "frame" | "map"))
        .map(|note| {
            (
                link_name(note.path()).to_string(),
                Value::Object(note.value.clone()),
            )
        })
        .collect();
    if !raw_frames.contains_key(frame) {
        return json!({"main": {"status": "unknown", "why": "missing"}});
    }
    let no_entities = BTreeMap::new();
    let units = BTreeMap::new();
    let space = SpaceContext {
        place: asker.context(note, timeline_name, timeline),
        frames: &raw_frames,
        entities: &no_entities,
        units: &units,
    };
    let name = link_name(note.path());
    let answers = if shape {
        space.shape_at(name, at, frame, branch)
    } else {
        space.position_in(name, at, branch, frame)
    };
    Value::Object(
        answers
            .into_iter()
            .map(|(track, answer)| (track, serde_json::to_value(answer).unwrap_or(Value::Null)))
            .collect(),
    )
}

/// The names of the notes `op` about `subject` reads under `view`, sorted
/// (C63): the subject, its SL notes and what they reference; transitively
/// the time keys (and the space keys for `position` and `explain` of a
/// position), the universe and its default timeline; and the eras,
/// calendars, correlations and derived timelines of a reached timeline, the
/// timelines naming a reached note as their world, and for places the frames
/// doing so. Empty when the view does not keep the subject.
#[must_use]
pub fn wb_closure(
    input: &WbCheckInput<'_>,
    subject: &str,
    view: &WbView,
    op: &WbViewOp,
) -> Vec<String> {
    let full = World::new(input);
    let kept = kept(&full, view);
    let (records, files) = narrowed(&full, &kept);
    let narrow_input = WbCheckInput {
        records: &records,
        files: &files,
        ..*input
    };
    let world = World::new(&narrow_input);
    let Some(note) = note_named(&world, subject) else {
        return Vec::new();
    };
    let mut reached = Closure::new(&world, op.spatial()).of(note, op.frame());
    reached.sort();
    reached
}

/// The indexes a closure is computed over.
struct Closure<'w, 'a> {
    world: &'w World<'a>,
    spatial: bool,
    /// Universe code → universe note name.
    universes: BTreeMap<String, String>,
    /// Era code → era note names.
    eras: BTreeMap<String, Vec<String>>,
}

impl<'w, 'a> Closure<'w, 'a> {
    fn new(world: &'w World<'a>, spatial: bool) -> Self {
        let mut universes = BTreeMap::new();
        let mut eras: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for note in world.notes.iter().filter(|note| !note.is_sl()) {
            let name = link_name(note.path()).to_string();
            match (note.base_type(), note.string("code")) {
                ("universe", Some(code)) => {
                    universes.insert(code.to_string(), name);
                }
                ("era", Some(code)) => eras.entry(code.to_string()).or_default().push(name),
                _ => {}
            }
        }
        Self {
            world,
            spatial,
            universes,
            eras,
        }
    }

    fn of(&self, subject: &super::Note<'_>, frame: Option<&str>) -> Vec<String> {
        let mut reached: BTreeSet<String> = BTreeSet::new();
        let mut queue: Vec<String> = Vec::new();
        let reach = |name: String, reached: &mut BTreeSet<String>, queue: &mut Vec<String>| {
            if reached.insert(name.clone()) {
                queue.push(name);
            }
        };
        // The subject, its SL notes and everything they reference.
        // The frame `positionIn` converts into, when the view keeps it.
        if let Some(frame) = frame.and_then(|frame| note_named(self.world, frame)) {
            reach(
                link_name(frame.path()).to_string(),
                &mut reached,
                &mut queue,
            );
        }
        let mut direct = vec![subject];
        direct.extend(
            self.world
                .overlays
                .get(subject.path())
                .into_iter()
                .flatten()
                .map(|&index| &self.world.notes[index]),
        );
        for note in direct {
            reach(link_name(note.path()).to_string(), &mut reached, &mut queue);
            for name in self.references(&note.value) {
                reach(name, &mut reached, &mut queue);
            }
            for name in self.codes(&note.value) {
                reach(name, &mut reached, &mut queue);
            }
        }
        loop {
            while let Some(name) = queue.pop() {
                let Some(note) = note_named(self.world, &name) else {
                    continue;
                };
                for found in self.keys(note) {
                    reach(found, &mut reached, &mut queue);
                }
            }
            let before = reached.len();
            for found in self.reverse(&reached) {
                reach(found, &mut reached, &mut queue);
            }
            if reached.len() == before && queue.is_empty() {
                break;
            }
        }
        reached.into_iter().collect()
    }

    /// The note names every whole reference in `value` resolves to.
    fn references(&self, value: &Map<String, Value>) -> Vec<String> {
        let mut found = Vec::new();
        collect_references(value, "", &mut found);
        found
            .into_iter()
            .filter_map(|(_, reference)| match self.world.resolve(&reference) {
                Some(Target::Note(path)) => Some(link_name(path).to_string()),
                _ => None,
            })
            .collect()
    }

    /// The universe and era notes `value` names by code: `universe`, `eras`
    /// and the `era` of time values at any depth.
    fn codes(&self, value: &Map<String, Value>) -> Vec<String> {
        let mut found = Vec::new();
        if let Some(universe) = value
            .get("universe")
            .and_then(Value::as_str)
            .and_then(|code| self.universes.get(code))
        {
            found.push(universe.clone());
        }
        let mut era_codes = Vec::new();
        if let Some(eras) = value.get("eras").and_then(Value::as_array) {
            era_codes.extend(eras.iter().filter_map(Value::as_str).map(str::to_string));
        }
        era_values(&Value::Object(value.clone()), &mut era_codes);
        for code in era_codes {
            found.extend(self.eras.get(&code).into_iter().flatten().cloned());
        }
        found
    }

    /// What a reached note leads to: its time keys (and space keys for
    /// places), its universe and a universe's default timeline.
    fn keys(&self, note: &super::Note<'_>) -> Vec<String> {
        let mut keys = vec![
            "timeline",
            "derived_from",
            "default_timeline",
            "calendar",
            "a",
            "b",
        ];
        if self.spatial {
            keys.extend(["world", "frame"]);
        }
        // A frame's embedding: the frame it sits in and its anchor (C71).
        let embedding: Vec<String> = if self.spatial {
            note.value
                .get("embedding")
                .and_then(Value::as_object)
                .map_or_default(|embedding| {
                    let mut single = Map::new();
                    for key in ["in", "anchor"] {
                        if let Some(value) = embedding.get(key) {
                            single.insert(key.to_string(), value.clone());
                        }
                    }
                    self.references(&single)
                })
        } else {
            Vec::new()
        };
        let mut found = embedding;
        for key in keys {
            if let Some(value) = note.value.get(key) {
                let mut single = Map::new();
                single.insert(key.to_string(), value.clone());
                found.extend(self.references(&single));
            }
        }
        // Relative references inside time values, at any depth.
        let mut refs = Vec::new();
        relative_refs(&Value::Object(note.value.clone()), &mut refs);
        for reference in refs {
            if let Some(Target::Note(path)) = self.world.resolve(&reference) {
                found.push(link_name(path).to_string());
            }
        }
        if self.spatial {
            let mut within = Vec::new();
            values_of(&Value::Object(note.value.clone()), "within", &mut within);
            for reference in within {
                if let Some(Target::Note(path)) = self.world.resolve(&reference) {
                    found.push(link_name(path).to_string());
                }
            }
        }
        found.extend(self.codes(&note.value));
        // The SL forms the view keeps of every reached entity: a timeline's
        // declare its GM-only branches (C69), any other's are laid over it
        // when an op reads it (C71).
        if !note.is_sl() {
            found.extend(
                self.world
                    .overlays
                    .get(note.path())
                    .into_iter()
                    .flatten()
                    .map(|&index| link_name(self.world.notes[index].path()).to_string()),
            );
        }
        found
    }

    /// Infrastructure pointing at reached notes.
    fn reverse(&self, reached: &BTreeSet<String>) -> Vec<String> {
        let points_at = |note: &super::Note<'_>, key: &str| {
            note.value
                .get(key)
                .and_then(Value::as_str)
                .and_then(|reference| match self.world.resolve(reference) {
                    Some(Target::Note(path)) => Some(link_name(path)),
                    _ => None,
                })
                .is_some_and(|name| reached.contains(name))
        };
        let mut found = Vec::new();
        for note in self.world.notes.iter().filter(|note| !note.is_sl()) {
            let hit = match note.base_type() {
                "era" | "calendar" => points_at(note, "timeline"),
                "correlation" => points_at(note, "a") || points_at(note, "b"),
                "timeline" => points_at(note, "derived_from") || points_at(note, "world"),
                "frame" | "map" => self.spatial && points_at(note, "world"),
                _ => false,
            };
            if hit {
                found.push(link_name(note.path()).to_string());
            }
        }
        found
    }
}

/// The `era` codes of time values (`kind: era`) at any depth.
fn era_values(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            if object.get("kind").and_then(Value::as_str) == Some("era") {
                if let Some(code) = object.get("era").and_then(Value::as_str) {
                    out.push(code.to_string());
                }
            }
            object.values().for_each(|item| era_values(item, out));
        }
        Value::Array(items) => items.iter().for_each(|item| era_values(item, out)),
        _ => {}
    }
}

/// The `ref` of relative time values (`kind: relative`) at any depth.
fn relative_refs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            if object.get("kind").and_then(Value::as_str) == Some("relative") {
                if let Some(reference) = object.get("ref").and_then(Value::as_str) {
                    out.push(reference.to_string());
                }
            }
            object.values().for_each(|item| relative_refs(item, out));
        }
        Value::Array(items) => items.iter().for_each(|item| relative_refs(item, out)),
        _ => {}
    }
}

/// The string values of `key` at any depth.
fn values_of(value: &Value, key: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            if let Some(text) = object.get(key).and_then(Value::as_str) {
                out.push(text.to_string());
            }
            object.values().for_each(|item| values_of(item, key, out));
        }
        Value::Array(items) => items.iter().for_each(|item| values_of(item, key, out)),
        _ => {}
    }
}
