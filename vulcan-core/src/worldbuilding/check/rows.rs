//! The worldbuilding answers `vulcan bases eval` adds to its rows (spec
//! 11.2): for each model note, the library's own answers at one time,
//! read on a reference timeline.

use super::explain_input::{correlations, find, frames, parse_time, Asker};
use super::time_rules::TimeModel;
use super::{link_name, WbCheckInput, World};
use crate::worldbuilding::correlate::{Answer, TimeWorld};
use crate::worldbuilding::explain::Query;
use crate::worldbuilding::overlay::{Assembly, Audience, View};
use crate::worldbuilding::time::{Resolution, Span, TimeValue, Timeline};
use serde_json::{json, Value};
use std::fmt;

/// What `bases eval` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WbRowsRequest {
    /// The time, read as `wb explain` reads it; `None` for the reference
    /// timeline's `present`.
    pub at: Option<String>,
    /// The reference timeline: a timeline note, or a model note standing
    /// for its own timeline.
    pub timeline: Option<String>,
    /// The base's `this` note; it gives the reference timeline when it
    /// names one, and is passed over otherwise.
    pub this: Option<String>,
    pub audience: Audience,
}

/// One row to answer: the note's path and the column keys its view shows.
#[derive(Debug, Clone, Copy)]
pub struct WbRowQuery<'q> {
    pub path: &'q str,
    pub shown: &'q [String],
}

/// What becomes of a row.
#[derive(Debug, Clone, PartialEq)]
pub enum WbRow {
    /// Not a model note: the row is unchanged.
    Keep,
    /// The players' view may not see the note: the row is dropped.
    Drop,
    /// A model note, with its `wb` object.
    Model(Value),
}

/// The answers for a list of rows.
#[derive(Debug, Clone, PartialEq)]
pub struct WbRows {
    /// The reference timeline; `None` for a universe's implicit one.
    pub timeline: Option<String>,
    pub at: TimeValue,
    pub view: View,
    /// One entry per queried row, in order.
    pub rows: Vec<WbRow>,
}

/// Why rows cannot be answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WbRowsError {
    /// `--timeline` names no timeline and no model note on one.
    UnknownTimeline(String),
    /// Neither `--timeline`, the base's `this` note nor a single universe's
    /// `default_timeline` gives a reference timeline.
    NoReferenceTimeline,
    /// `at` was left out and the reference timeline has no `present`.
    NoPresent(String),
    Time(String),
}

impl fmt::Display for WbRowsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTimeline(name) => {
                write!(f, "`{name}` is no timeline and no model note on one")
            }
            Self::NoReferenceTimeline => f.write_str(
                "no reference timeline: name one with --timeline (the base's `this` note names none, and the rows' universes have no single default_timeline)",
            ),
            Self::NoPresent(name) => write!(
                f,
                "timeline `{name}` has no `present`: give the time with --at"
            ),
            Self::Time(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for WbRowsError {}

/// Answers `rows` over the collection (spec 11.2).
///
/// # Errors
///
/// When no reference timeline can be found, `timeline` names none, or the
/// time cannot be read or defaulted.
pub fn wb_rows(
    input: &WbCheckInput<'_>,
    request: &WbRowsRequest,
    rows: &[WbRowQuery<'_>],
) -> Result<WbRows, WbRowsError> {
    // Rows players may not see are dropped; the answers are computed over
    // what the view keeps (C62).
    let visible =
        (request.audience == Audience::Players).then(|| World::new(input).players_visible());
    let (records, files) = super::view::narrow(input, request.audience);
    let input = &WbCheckInput {
        records: &records,
        files: &files,
        ..*input
    };
    let world = World::new(input);
    let model = TimeModel::new(&world);
    let view = View {
        audience: request.audience,
        canon_floor: None,
        prepared: false,
    };
    let reference = reference_timeline(&world, &model, request, rows)?;
    let implicit: Timeline = serde_json::from_value(json!({"unit": "a"})).unwrap_or_default();
    let (timeline, shown) = match model.timelines.get(&reference) {
        Some(timeline) => (timeline, Some(reference.clone())),
        None => (&implicit, None),
    };
    let at = match &request.at {
        Some(text) => {
            parse_time(text, timeline).map_err(|error| WbRowsError::Time(error.to_string()))?
        }
        None => present(timeline)
            .ok_or_else(|| WbRowsError::NoPresent(shown.clone().unwrap_or_default()))?,
    };
    let frames = frames(&world);
    let correlations = correlations(&world);
    let entities = super::explain_input::viewed_entities(&world, &model, &view);
    let asker = Asker {
        world: &world,
        model: &model,
        frames: &frames,
        correlations: &correlations,
        entities: &entities,
    };
    let answered = rows
        .iter()
        .map(|row| {
            if visible
                .as_ref()
                .is_some_and(|visible| !visible.contains(row.path))
            {
                return WbRow::Drop;
            }
            let Some(subject) = world
                .note_index
                .get(row.path)
                .map(|&index| &world.notes[index])
                .filter(|note| !note.is_sl())
            else {
                return WbRow::Keep;
            };
            WbRow::Model(super::view::shown(answer(
                &asker, subject, &reference, timeline, &at, &view, row.shown,
            )))
        })
        .collect();
    Ok(WbRows {
        timeline: shown,
        at,
        view,
        rows: answered,
    })
}

/// The `wb` object of one model note.
fn answer(
    asker: &Asker<'_, '_>,
    subject: &super::Note<'_>,
    reference: &str,
    timeline: &Timeline,
    at: &TimeValue,
    view: &View,
    shown: &[String],
) -> Value {
    let ask = |op: &str, field: Option<&str>| {
        let query = Query {
            op: op.to_string(),
            at: at.clone(),
            field: field.map(str::to_string),
            branch: None,
            frame: None,
        };
        asker.ask(subject, reference, timeline, &query, view)["answer"].take()
    };
    let exists = ask("exists", None);
    let tracks = ask("position", None);
    let mut position = tracks
        .get("main")
        .or_else(|| tracks.as_object().and_then(|tracks| tracks.values().next()))
        .cloned()
        .unwrap_or(Value::Null);
    if let Some(object) = position.as_object_mut() {
        let chain = (object.get("status") == Some(&json!("value")))
            .then(|| object["value"].get("within").cloned())
            .flatten()
            .unwrap_or(Value::Null);
        object.insert("within_chain".to_string(), chain);
    }
    let values: serde_json::Map<String, Value> = shown
        .iter()
        .map(|key| key.strip_prefix("note.").unwrap_or(key))
        .filter(|field| {
            subject
                .rules
                .temporal
                .iter()
                .any(|temporal| temporal == field)
        })
        .map(|field| (field.to_string(), ask("value", Some(field))))
        .collect();
    let (span, sort) = span_and_sort(asker, subject, reference, timeline, view);
    json!({
        "exists": exists,
        "position": position,
        "span": span,
        "sort": sort,
        "values": values,
    })
}

/// The resolved span edges on their timeline (A.3), and the start converted
/// to the reference timeline (A.5), `null` when no correlation connects
/// them.
fn span_and_sort(
    asker: &Asker<'_, '_>,
    subject: &super::Note<'_>,
    reference: &str,
    timeline: &Timeline,
    view: &View,
) -> (Value, Value) {
    let context = asker.context(subject, reference, timeline);
    let sls: Vec<crate::worldbuilding::overlay::Note> = asker
        .sl_notes(subject)
        .iter()
        .map(|note| super::explain_input::overlay_note(note))
        .collect();
    let sl_refs: Vec<&crate::worldbuilding::overlay::Note> = sls.iter().collect();
    let Assembly::Visible {
        entity: assembled, ..
    } = context.time.assemble(
        &super::explain_input::overlay_note(subject),
        &sl_refs,
        view,
        Asker::rules(subject),
    )
    else {
        return (Value::Null, Value::Null);
    };
    let name = link_name(subject.path()).to_string();
    let entity = serde_json::from_value(assembled.to_value()).unwrap_or_default();
    let span: Span = assembled
        .get("span")
        .and_then(|span| serde_json::from_value(span.clone()).ok())
        .unwrap_or_default();
    let span_timeline = context
        .span_timeline(&name, &entity)
        .unwrap_or_else(|| reference.to_string());
    let implicit: Timeline = serde_json::from_value(json!({"unit": "a"})).unwrap_or_default();
    let own = asker
        .model
        .timelines
        .get(&span_timeline)
        .unwrap_or(&implicit);
    let time = asker.model.context(&span_timeline, own);
    let resolve = |value: Option<&TimeValue>| value.map(|value| time.resolve(value));
    let from = resolve(span.from.as_ref());
    let to = resolve(span.to.as_ref());
    let shown_timeline = asker
        .model
        .timelines
        .contains_key(&span_timeline)
        .then(|| span_timeline.clone());
    let world = TimeWorld {
        audience: Some(view.audience),
        ..context.world
    };
    let sort = match &from {
        Some(Resolution::Bounds(bounds)) => {
            match world.convert_bounds(bounds, &span_timeline, reference) {
                Answer::Unknown { why, .. } if why == "missing" => Value::Null,
                answer => serde_json::to_value(answer).unwrap_or(Value::Null),
            }
        }
        _ => Value::Null,
    };
    (
        json!({"timeline": shown_timeline, "from": from, "to": to}),
        sort,
    )
}

/// The reference timeline (spec 11.2): `--timeline`, else the base's `this`
/// note, else the single `default_timeline` of the rows' universes.
fn reference_timeline(
    world: &World<'_>,
    model: &TimeModel,
    request: &WbRowsRequest,
    rows: &[WbRowQuery<'_>],
) -> Result<String, WbRowsError> {
    if let Some(name) = &request.timeline {
        return timeline_of(world, model, name)
            .ok_or_else(|| WbRowsError::UnknownTimeline(name.clone()));
    }
    if let Some(timeline) = request
        .this
        .as_deref()
        .and_then(|this| timeline_of(world, model, this))
    {
        return Ok(timeline);
    }
    let universes = |notes: &mut dyn Iterator<Item = &super::Note<'_>>| {
        let mut found: Vec<&str> = notes
            .filter_map(|note| TimeModel::universe(world, note))
            .filter_map(|universe| model.universes.get(universe))
            .filter_map(|universe| universe.default_timeline.as_deref())
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    };
    let mut from_rows = rows
        .iter()
        .filter_map(|row| world.note_index.get(row.path))
        .map(|&index| &world.notes[index]);
    let mut defaults = universes(&mut from_rows);
    if defaults.is_empty() {
        defaults = universes(&mut world.notes.iter());
    }
    match defaults.as_slice() {
        [one] => Ok((*one).to_string()),
        _ => Err(WbRowsError::NoReferenceTimeline),
    }
}

/// The timeline a note names: a timeline note itself, or a model note's
/// own timeline (spec 5.2).
fn timeline_of(world: &World<'_>, model: &TimeModel, name: &str) -> Option<String> {
    let path = find(world, name)?;
    let note = world
        .note_index
        .get(path.as_str())
        .map(|&index| &world.notes[index])?;
    let own = link_name(note.path());
    if model.timelines.contains_key(own) {
        return Some(own.to_string());
    }
    model
        .note_timeline(world, note)
        .filter(|timeline| model.timelines.contains_key(timeline))
}

/// The timeline's `present` as a time value, approximate when it is.
fn present(timeline: &Timeline) -> Option<TimeValue> {
    let t = timeline.present?;
    Some(if timeline.present_approx {
        TimeValue::Approx {
            t,
            pm: None,
            precision: None,
            calendar: None,
        }
    } else {
        TimeValue::Exact {
            t,
            precision: None,
            calendar: None,
        }
    })
}
