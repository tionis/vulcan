//! `explain` (algorithms A.9) over a collection: the subject, its SL notes,
//! timelines, correlations and frames read from the vault's notes.

use super::time_rules::TimeModel;
use super::{link_name, reference_name, Target, WbCheckInput, World};
use crate::worldbuilding::correlate::{Correlation, TimeWorld};
use crate::worldbuilding::distance::Frame;
use crate::worldbuilding::explain::Query;
use crate::worldbuilding::overlay::{self, Audience, OverlayRules, View};
use crate::worldbuilding::position::{Frames, PositionContext};
use crate::worldbuilding::time::{Entity, TimeContext, TimeValue, Timeline};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;

/// The questions `explain` answers.
pub const WB_EXPLAIN_OPS: &[&str] = &["exists", "value", "position", "shape"];

/// What to explain, as a person writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WbExplainRequest {
    /// A collection-relative path (with or without `.md`) or a note name.
    /// An SL note stands for its subject.
    pub note: String,
    /// `exists`, `value` or `position`.
    pub op: String,
    /// A time value as JSON, a number on the timeline's axis, or text in the
    /// timeline's notation.
    pub at: String,
    /// The field `value` reads (`status` by default).
    pub field: Option<String>,
    pub branch: Option<String>,
    pub audience: Audience,
    pub canon_floor: Option<String>,
    /// The frame a `shape` question asks about, a note name (C75).
    pub frame: Option<String>,
    /// Answer for a prepared or triggered subject's plan (C68); ignored in
    /// the players' view.
    pub prepared: bool,
}

/// An answer with what it was computed from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WbExplanation {
    /// The subject's collection-relative path.
    pub path: String,
    /// The SL notes about it, collection-relative.
    pub sls: Vec<String>,
    /// The subject's timeline (spec 5.2), `None` for the implicit one.
    pub timeline: Option<String>,
    pub query: Query,
    pub view: View,
    /// `answer`, `sources`, `claims`, `suggestions`, `warnings` and `trace`.
    pub result: Value,
    /// The pack's labels, for rendering the result as text.
    #[serde(skip)]
    pub labels: super::WbLabels,
    /// The subject's universe's `content_lang`, the default label language.
    #[serde(skip)]
    pub content_lang: Option<String>,
}

/// Why a request cannot be explained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WbExplainError {
    UnknownNote(String),
    NotAModelNote(String),
    NoTimeline(String),
    UnknownOp(String),
    Time(String),
    /// A `shape` question without the frame it asks about (C75).
    NoFrame,
}

impl fmt::Display for WbExplainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownNote(note) => write!(f, "no note `{note}` in the collection"),
            Self::NotAModelNote(path) => {
                write!(
                    f,
                    "`{path}` is not a worldbuilding note (or an SL note about one)"
                )
            }
            Self::NoTimeline(path) => write!(f, "`{path}` resolves on no timeline (spec 5.2)"),
            Self::UnknownOp(op) => write!(
                f,
                "unknown question `{op}`: use {}",
                WB_EXPLAIN_OPS.join(", ")
            ),
            Self::Time(message) => f.write_str(message),
            Self::NoFrame => f.write_str("a `shape` question needs the frame it asks about"),
        }
    }
}

impl std::error::Error for WbExplainError {}

/// Answers `request` over the collection, with the reasons (A.9).
///
/// # Errors
///
/// When the note is missing or no model note, the question unknown, the
/// note on no timeline, or `at` unreadable.
pub fn explain(
    input: &WbCheckInput<'_>,
    request: &WbExplainRequest,
) -> Result<WbExplanation, WbExplainError> {
    if !WB_EXPLAIN_OPS.contains(&request.op.as_str()) {
        return Err(WbExplainError::UnknownOp(request.op.clone()));
    }
    if request.op == "shape" && request.frame.is_none() {
        return Err(WbExplainError::NoFrame);
    }
    // The view drops what its kind does not see before anything is
    // computed (C62).
    let (records, files) = super::view::narrow(input, request.audience);
    let input = &WbCheckInput {
        records: &records,
        files: &files,
        ..*input
    };
    let world = World::new(input);
    let model = TimeModel::new(&world);
    let path = find(&world, &request.note)
        .ok_or_else(|| WbExplainError::UnknownNote(request.note.clone()))?;
    let not_model = || WbExplainError::NotAModelNote(path.clone());
    let mut subject = world
        .note_index
        .get(path.as_str())
        .map(|&index| &world.notes[index])
        .ok_or_else(not_model)?;
    if subject.is_sl() {
        subject = world.subject(subject).ok_or_else(not_model)?;
    }
    let timeline_name = model
        .note_timeline(&world, subject)
        .ok_or_else(|| WbExplainError::NoTimeline(subject.path().to_string()))?;
    let implicit: Timeline = serde_json::from_value(json!({"unit": "a"})).unwrap_or_default();
    let (timeline, shown) = match model.timelines.get(&timeline_name) {
        Some(timeline) => (timeline, Some(timeline_name.clone())),
        None if timeline_name.starts_with('\u{0}') => (&implicit, None),
        None => return Err(WbExplainError::NoTimeline(subject.path().to_string())),
    };
    let at = parse_time(&request.at, timeline)?;
    let query = Query {
        op: request.op.clone(),
        at,
        field: request.field.clone(),
        branch: request.branch.clone(),
        frame: request.frame.clone(),
    };
    let view = View {
        audience: request.audience,
        canon_floor: request.canon_floor.clone(),
        prepared: request.prepared,
    };

    let frames = frames(&world);
    let correlations = correlations(&world);
    let entities = viewed_entities(&world, &model, &view);
    let asker = Asker {
        world: &world,
        model: &model,
        frames: &frames,
        correlations: &correlations,
        entities: &entities,
    };
    let sl_notes = asker.sl_notes(subject);
    let result = super::view::shown(asker.ask(subject, &timeline_name, timeline, &query, &view));
    Ok(WbExplanation {
        path: subject.path().to_string(),
        sls: sl_notes
            .iter()
            .map(|note| note.path().to_string())
            .collect(),
        timeline: shown,
        query,
        view,
        result,
        labels: world.input.pack.labels.clone(),
        content_lang: world.content_lang(subject),
    })
}

/// What answering a question about one subject needs, shared across
/// subjects: the world, its time model, frames and correlations.
pub(super) struct Asker<'w, 'a> {
    pub(super) world: &'w World<'a>,
    pub(super) model: &'w TimeModel,
    pub(super) frames: &'w Frames,
    pub(super) correlations: &'w [Correlation],
    /// Every entity as the view assembles it (C71).
    pub(super) entities: &'w BTreeMap<String, Entity>,
}

/// Every entity as `view` assembles it, its SL forms laid over it; one the
/// view would not show as a subject (audience, canon floor, prepared
/// without `prepared`) is left out, so an op reading it finds it missing
/// (A.8, C71).
pub(super) fn viewed_entities(
    world: &World<'_>,
    model: &TimeModel,
    view: &View,
) -> BTreeMap<String, Entity> {
    let implicit = Timeline::default();
    let mut entities = BTreeMap::new();
    for note in world.notes.iter().filter(|note| !note.is_sl()) {
        let name = link_name(note.path()).to_string();
        let Some(written) = model.entities.get(&name) else {
            continue;
        };
        let timeline_name = written.timeline.clone().unwrap_or_default();
        let timeline = model.timelines.get(&timeline_name).unwrap_or(&implicit);
        let sls: Vec<overlay::Note> = world
            .overlays
            .get(note.path())
            .into_iter()
            .flatten()
            .map(|&index| overlay_note(&world.notes[index]))
            .collect();
        let sl_refs: Vec<&overlay::Note> = sls.iter().collect();
        let assembly = model.context(&timeline_name, timeline).assemble(
            &overlay_note(note),
            &sl_refs,
            view,
            Asker::rules(note),
        );
        if let overlay::Assembly::Visible { entity, .. } = assembly {
            let mut assembled: Entity =
                serde_json::from_value(entity.to_value()).unwrap_or_default();
            assembled.type_name.clone_from(&written.type_name);
            assembled.timeline.clone_from(&written.timeline);
            entities.insert(name, assembled);
        }
    }
    entities
}

impl<'a> Asker<'_, 'a> {
    /// The SL notes about `subject`.
    pub(super) fn sl_notes(&self, subject: &super::Note<'_>) -> Vec<&super::Note<'a>> {
        self.world
            .overlays
            .get(subject.path())
            .into_iter()
            .flatten()
            .map(|&index| &self.world.notes[index])
            .collect()
    }

    /// The overlay rules of `subject`'s type.
    pub(super) fn rules<'n>(subject: &'n super::Note<'_>) -> OverlayRules<'n> {
        OverlayRules {
            merge: &subject.rules.overlay.merge,
            temporal: &subject.rules.temporal,
        }
    }

    /// The position context with `timeline` as the query's timeline.
    pub(super) fn context<'c>(
        &'c self,
        subject: &super::Note<'_>,
        timeline_name: &'c str,
        timeline: &'c Timeline,
    ) -> PositionContext<'c> {
        let default_timeline = TimeModel::universe(self.world, subject)
            .and_then(|universe| self.model.universes.get(universe))
            .and_then(|universe| universe.default_timeline.as_deref());
        PositionContext {
            time: TimeContext {
                entities: self.entities,
                ..self.model.context(timeline_name, timeline)
            },
            frames: self.frames,
            world: TimeWorld {
                timelines: &self.model.timelines,
                calendars: &self.model.calendars,
                eras: &self.model.eras,
                correlations: self.correlations,
                entities: self.entities,
                audience: None,
            },
            default_timeline,
        }
    }

    /// `explain` (A.9) of `query` about `subject`, `query.at` read on
    /// `timeline`.
    pub(super) fn ask(
        &self,
        subject: &super::Note<'_>,
        timeline_name: &str,
        timeline: &Timeline,
        query: &Query,
        view: &View,
    ) -> Value {
        let sls: Vec<overlay::Note> = self
            .sl_notes(subject)
            .iter()
            .map(|note| overlay_note(note))
            .collect();
        let sl_refs: Vec<&overlay::Note> = sls.iter().collect();
        self.context(subject, timeline_name, timeline).explain_in(
            query,
            &overlay_note(subject),
            &sl_refs,
            view,
            Self::rules(subject),
            &self.raw_frames(),
        )
    }

    /// The frame and map notes as written, by name: what converting a place
    /// or an outline between frames reads (A.6.1).
    pub(super) fn raw_frames(&self) -> BTreeMap<String, Value> {
        self.world
            .notes
            .iter()
            .filter(|note| !note.is_sl() && matches!(note.base_type(), "frame" | "map"))
            .map(|note| {
                (
                    link_name(note.path()).to_string(),
                    Value::Object(note.value.clone()),
                )
            })
            .collect()
    }
}

/// A note as the overlay functions read it, with its name as `$note`.
pub(super) fn overlay_note(note: &super::Note<'_>) -> overlay::Note {
    let mut entries = vec![(
        "$note".to_string(),
        Value::String(link_name(note.path()).to_string()),
    )];
    entries.extend(
        note.value
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    overlay::Note(entries)
}

/// A note by collection-relative path (`.md` optional) or by name.
pub(super) fn find(world: &World<'_>, note: &str) -> Option<String> {
    let note = note.trim();
    for path in [note.to_string(), format!("{note}.md")] {
        if world.note_index.contains_key(path.as_str()) {
            return Some(path);
        }
    }
    let name = reference_name(note).unwrap_or(note);
    match world.resolve(&format!("[[{name}]]"))? {
        Target::Note(path) => Some(path.to_string()),
        Target::Attachment(_) => None,
    }
}

/// `at` as JSON, a number on the axis, or text in the timeline's notation.
pub(super) fn parse_time(text: &str, timeline: &Timeline) -> Result<TimeValue, WbExplainError> {
    let text = text.trim();
    if text.starts_with('{') {
        return serde_json::from_str(text)
            .map_err(|error| WbExplainError::Time(format!("`{text}` is no time value: {error}")));
    }
    if let Ok(t) = text.parse::<f64>() {
        if t.is_finite() {
            return Ok(TimeValue::Exact {
                t,
                precision: None,
                calendar: None,
            });
        }
    }
    let Some(notation) = &timeline.notation else {
        return Err(WbExplainError::Time(format!(
            "`{text}` is no number or time value, and the timeline has no notation to read it"
        )));
    };
    notation
        .parse(text)
        .map_err(|error| WbExplainError::Time(format!("`{text}`: {error}")))
}

/// Frame notes by name; a map stands for the frame it renders.
pub(super) fn frames(world: &World<'_>) -> Frames {
    let mut frames = Frames::new();
    for note in world.notes.iter().filter(|note| !note.is_sl()) {
        if note.base_type() == "frame" {
            if let Ok(frame) = serde_json::from_value::<Frame>(Value::Object(note.value.clone())) {
                frames.insert(link_name(note.path()).to_string(), frame);
            }
        }
    }
    for note in world.notes.iter().filter(|note| !note.is_sl()) {
        if note.base_type() != "map" {
            continue;
        }
        let rendered = note
            .string("frame")
            .and_then(reference_name)
            .and_then(|frame| frames.get(frame.trim()).cloned());
        if let Some(frame) = rendered {
            frames.insert(link_name(note.path()).to_string(), frame);
        }
    }
    frames
}

/// Correlation notes, their timelines by name and their tags kept for the
/// audience filter (C50).
pub(super) fn correlations(world: &World<'_>) -> Vec<Correlation> {
    let mut out = Vec::new();
    for note in world.notes.iter().filter(|note| !note.is_sl()) {
        if note.base_type() != "correlation" {
            continue;
        }
        let mut value = note.value.clone();
        for side in ["a", "b"] {
            if let Some(name) = value
                .get(side)
                .and_then(Value::as_str)
                .and_then(reference_name)
            {
                let name = Value::String(name.trim().to_string());
                value.insert(side.to_string(), name);
            }
        }
        if let Ok(correlation) = serde_json::from_value::<Correlation>(Value::Object(value)) {
            out.push(correlation);
        }
    }
    out
}
