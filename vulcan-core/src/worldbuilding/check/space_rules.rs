//! The space rules of the rule layer (spec 6.1–6.6): placements need a
//! frame of the right kind and stay in its bounds, embeddings and
//! `within` chains form no cycles, placements lie in the entity's span,
//! and an edge is stated once.

use super::time_rules::TimeModel;
use super::{diagnostic, link_name, reference_name, Note, WbDiagnostic, World};
use crate::worldbuilding::time::Span;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

fn reference(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .and_then(reference_name)
        .map(|name| name.trim().to_string())
}

fn number(item: &Map<String, Value>, key: &str) -> Option<f64> {
    item.get(key).and_then(Value::as_f64)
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

/// The frames of the vault, by note name.
pub(super) struct SpaceModel<'w> {
    /// Frame (or self-framed map) → its keys.
    frames: BTreeMap<String, &'w Map<String, Value>>,
    /// Map → the frame it renders (`frame_of`, spec 6.2).
    renders: BTreeMap<String, String>,
    /// World → its frames.
    world_frames: BTreeMap<String, Vec<String>>,
}

impl<'w> SpaceModel<'w> {
    pub(super) fn new(world: &'w World<'_>) -> Self {
        let mut model = Self {
            frames: BTreeMap::new(),
            renders: BTreeMap::new(),
            world_frames: BTreeMap::new(),
        };
        for note in world.notes.iter().filter(|note| !note.is_sl()) {
            if !matches!(note.base_type(), "frame" | "map") {
                continue;
            }
            let name = link_name(note.path()).to_string();
            if let Some(frame) = reference(note.value.get("frame")) {
                model.renders.insert(name, frame);
                continue;
            }
            if let Some(of) = reference(note.value.get("world")) {
                model.world_frames.entry(of).or_default().push(name.clone());
            }
            model.frames.insert(name, &note.value);
        }
        model
    }

    fn frame_of(&self, name: &str) -> String {
        let mut name = name.to_string();
        for _ in 0..8 {
            match self.renders.get(&name) {
                Some(next) => name = next.clone(),
                None => break,
            }
        }
        name
    }

    fn kind(&self, name: &str) -> Option<&str> {
        self.frames
            .get(name)
            .and_then(|frame| frame.get("frame_kind"))
            .and_then(Value::as_str)
    }
}

/// The kind of frame a placement's coordinates need.
fn needed_kind(item: &Map<String, Value>) -> Option<&'static str> {
    if item.contains_key("x") || item.contains_key("y") {
        Some("plane")
    } else if item.contains_key("lat") || item.contains_key("lon") {
        Some("sphere")
    } else {
        None
    }
}

/// Coordinates outside a frame's bounds (spec 6.1: checked only when
/// present).
/// Each axis of `item` outside `frame`'s bounds, with why.
fn out_of_bounds(
    item: &Map<String, Value>,
    frame: &Map<String, Value>,
) -> Vec<(&'static str, String)> {
    let mut outside = Vec::new();
    for (key, min, max) in [("x", "x_min", "x_max"), ("y", "y_min", "y_max")] {
        let Some(value) = number(item, key) else {
            continue;
        };
        let (low, high) = (number(frame, min), number(frame, max));
        let (low, high) = match (low, high) {
            (Some(low), Some(high)) => (low.min(high), low.max(high)),
            _ => continue,
        };
        if value < low || value > high {
            outside.push((key, format!("`{key}` {value} is outside [{low}, {high}]")));
        }
    }
    if let Some(lat) = number(item, "lat") {
        if !(-90.0..=90.0).contains(&lat) {
            outside.push(("lat", format!("`lat` {lat} is outside [-90, 90]")));
        }
    }
    outside
}

impl World<'_> {
    /// The space rules of one note.
    pub(super) fn space_rules(
        &self,
        space: &SpaceModel<'_>,
        time: &TimeModel,
        note: &Note<'_>,
        found: &mut Vec<WbDiagnostic>,
    ) {
        let subject = self.subject(note);
        let world_name = reference(note.value.get("world"))
            .or_else(|| subject.and_then(|subject| reference(subject.value.get("world"))));
        let span: Span = note
            .value
            .get("span")
            .or_else(|| subject.and_then(|subject| subject.value.get("span")))
            .and_then(|span| serde_json::from_value(span.clone()).ok())
            .unwrap_or_default();
        for (index, item) in items(&note.value, "placements") {
            let at = format!("placements[{index}]");
            if let Some(kind) = needed_kind(item) {
                let frame = match reference(item.get("frame")) {
                    Some(frame) => Some(space.frame_of(&frame)),
                    // The world's frame of the right kind (spec 6.3).
                    None => world_name
                        .as_ref()
                        .and_then(|of| space.world_frames.get(of))
                        .into_iter()
                        .flatten()
                        .find(|name| space.kind(name) == Some(kind))
                        .cloned(),
                };
                match frame.filter(|frame| space.kind(frame) == Some(kind)) {
                    Some(frame) => {
                        // At the axis at fault (spec diagnostics, Form).
                        for (axis, message) in out_of_bounds(item, space.frames[&frame]) {
                            found.push(diagnostic(
                                note,
                                "space.outOfBounds",
                                &format!("{at}.{axis}"),
                                message,
                            ));
                        }
                    }
                    None => found.push(diagnostic(
                        note,
                        "space.noFrame",
                        &at,
                        format!("coordinates need a `{kind}` frame, and none resolves"),
                    )),
                }
            }
            if span.from.is_some() || span.to.is_some() {
                if let Some(message) = time.outside_span(self, note, item, &span) {
                    found.push(diagnostic(note, "space.placementOutsideSpan", &at, message));
                }
            }
        }
    }

    /// Embedding cycles, `within` cycles and duplicate edges, over the
    /// whole collection.
    pub(super) fn space_collection_rules(
        &self,
        space: &SpaceModel<'_>,
        out: &mut Vec<WbDiagnostic>,
    ) {
        let by_name: BTreeMap<&str, &Note<'_>> = self
            .notes
            .iter()
            .filter(|note| !note.is_sl())
            .map(|note| (link_name(note.path()), note))
            .collect();

        embedding_cycles(space, &by_name, out);
        within_cycles(&by_name, out);
        duplicate_connections(&by_name, out);
    }
}

type ByName<'b, 'n> = BTreeMap<&'b str, &'b Note<'n>>;

/// Embeddings form a forest (spec 6.5).
fn embedding_cycles(space: &SpaceModel<'_>, by_name: &ByName<'_, '_>, out: &mut Vec<WbDiagnostic>) {
    for (name, frame) in &space.frames {
        let Some(embedding) = frame.get("embedding").and_then(Value::as_object) else {
            continue;
        };
        if embedding.get("transform").and_then(Value::as_str) == Some("none") {
            continue;
        }
        let mut seen = BTreeSet::from([name.clone()]);
        let mut next = reference(embedding.get("in")).map(|parent| space.frame_of(&parent));
        while let Some(current) = next {
            if current == *name {
                if let Some(note) = by_name.get(name.as_str()) {
                    out.push(diagnostic(
                        note,
                        "space.embeddingCycle",
                        "embedding.in",
                        "the embeddings lead back to this frame".to_string(),
                    ));
                }
                break;
            }
            if !seen.insert(current.clone()) {
                break;
            }
            next = space
                .frames
                .get(&current)
                .and_then(|frame| frame.get("embedding"))
                .filter(|embedding| {
                    embedding.get("transform").and_then(Value::as_str) != Some("none")
                })
                .and_then(|embedding| reference(embedding.get("in")))
                .map(|parent| space.frame_of(&parent));
        }
    }
}

/// `within` chains that lead back (spec 6.3).
fn within_cycles(by_name: &ByName<'_, '_>, out: &mut Vec<WbDiagnostic>) {
    let mut within: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
    for (name, note) in by_name {
        for (index, item) in items(&note.value, "placements") {
            if item.get("retracted") == Some(&Value::Bool(true))
                || item
                    .get("stance")
                    .and_then(Value::as_str)
                    .unwrap_or("truth")
                    != "truth"
            {
                continue;
            }
            if let Some(target) = reference(item.get("within")) {
                within
                    .entry(name)
                    .or_default()
                    .push((target, format!("placements[{index}].within")));
            }
        }
    }
    let reaches = |from: &str, goal: &str| {
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::from([from.to_string()]);
        while let Some(next) = queue.pop_front() {
            if next == goal {
                return true;
            }
            if !seen.insert(next.clone()) {
                continue;
            }
            for (target, _) in within.get(next.as_str()).into_iter().flatten() {
                queue.push_back(target.clone());
            }
        }
        false
    };
    for (name, edges) in &within {
        for (target, at) in edges {
            if reaches(target, name) {
                out.push(diagnostic(
                    by_name[name],
                    "space.withinCycle",
                    at,
                    format!("`within` leads back to this note through `{target}`"),
                ));
            }
        }
    }
}

/// The same edge as a connection note and an inline connection (spec 6.6).
fn duplicate_connections(by_name: &ByName<'_, '_>, out: &mut Vec<WbDiagnostic>) {
    // Connection notes as unordered edges: an inline connection either way
    // round is the same edge (spec 6.6).
    let mut notes_edges: BTreeSet<(String, String)> = BTreeSet::new();
    for note in by_name
        .values()
        .filter(|note| note.base_type() == "connection")
        .filter(|note| note.value.get("retracted").and_then(Value::as_bool) != Some(true))
    {
        if let (Some(origin), Some(destination)) = (
            reference(note.value.get("origin")),
            reference(note.value.get("destination")),
        ) {
            notes_edges.insert((destination.clone(), origin.clone()));
            notes_edges.insert((origin, destination));
        }
    }
    for (name, note) in by_name {
        for (index, item) in items(&note.value, "connections") {
            let Some(destination) = reference(item.get("destination")) else {
                continue;
            };
            let duplicate = notes_edges.contains(&((*name).to_string(), destination.clone()));
            if duplicate {
                out.push(diagnostic(
                    note,
                    "space.duplicateConnection",
                    &format!("connections[{index}]"),
                    format!("a connection note already states the edge to `{destination}`"),
                ));
            }
        }
    }
}
