//! Where an entity is at a time (algorithms A.7, C27–C30): one answer per
//! track of its placements, on an entity already assembled and on one
//! timeline.

use super::correlate::{bounds_of, Answer, Converted, TimeWorld};
use super::distance::{Frame, FrameKind};
use super::time::{
    holds_bounds, reference_name, Bounds, Comparison, Entity, EraEdge, Line, Recur, Resolution,
    TimeContext, TimeValue, OPEN_END_TYPES,
};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};

/// Where an assembled item comes from (A.8 step 3): its note, canon and
/// layer (`subject` or `sl`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct Source {
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canon: Option<String>,
    pub layer: String,
}

/// The rank of a canon level (spec 8.3, rule 7).
pub(crate) fn canon_rank(canon: &str) -> Option<u8> {
    match canon {
        "idea" => Some(0),
        "personal" => Some(1),
        "table" => Some(2),
        _ => None,
    }
}

/// An item with a validity, as tracks close and select it.
pub(crate) trait Dated {
    fn from(&self) -> Option<&TimeValue>;
    fn to(&self) -> Option<&TimeValue>;
    fn era(&self) -> Option<&str>;
    fn recur(&self) -> Option<&Recur>;
    fn source(&self) -> Option<&Source>;
    /// Whether overlay assembly implied the item's `from` (C33).
    fn implied_from(&self) -> bool {
        false
    }

    fn is_dated(&self) -> bool {
        self.from().is_some() || self.to().is_some() || self.era().is_some()
    }
}

/// A placement item (spec 6.3) with the validity keys `position` reads.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct Placement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<TimeValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<TimeValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub era: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recur: Option<Recur>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stance: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retracted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<String>,
    /// Set by overlay assembly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<String>,
    /// Set by overlay assembly when it implied `from` (C33); read only.
    #[serde(default, skip_serializing)]
    pub implied_from: bool,
    /// A geometry item's `polygon` or `line` (C72).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
    /// A geometry item's points, `{x, y}` or `{lat, lon}` (C72).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Vec<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The item's `key`, shown with shapes (C73).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<serde_json::Value>,
}

impl Dated for Placement {
    fn implied_from(&self) -> bool {
        self.implied_from
    }
    fn from(&self) -> Option<&TimeValue> {
        self.from.as_ref()
    }
    fn to(&self) -> Option<&TimeValue> {
        self.to.as_ref()
    }
    fn era(&self) -> Option<&str> {
        self.era.as_deref()
    }
    fn recur(&self) -> Option<&Recur> {
        self.recur.as_ref()
    }
    fn source(&self) -> Option<&Source> {
        self.source.as_ref()
    }
}

impl Placement {
    pub(crate) fn track(&self) -> &str {
        self.track.as_deref().unwrap_or(MAIN)
    }

    fn has_coordinates(&self) -> bool {
        self.x.is_some() || self.y.is_some() || self.lat.is_some() || self.lon.is_some()
    }
}

/// A frame as `position` reads it: its kind and the world it belongs to.
pub type Frames = BTreeMap<String, Frame>;

/// A place (C28): a frame with coordinates, or containers from the nearest
/// outwards.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Place {
    pub frame: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    pub within: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<String>,
}

/// One reading of a `possibly` answer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reading {
    pub value: Place,
    pub reason: String,
}

/// The answer for one track (spec 7.2).
#[derive(Debug, Clone, PartialEq)]
pub enum PlaceAnswer {
    Value { value: Place, approximate: bool },
    Possibly(Vec<Reading>),
    Unplaced,
    NotExisting,
    Unknown(String),
    Unsupported(String),
    ByBranch(BTreeMap<String, PlaceAnswer>),
}

impl Serialize for PlaceAnswer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Value { value, approximate } => {
                map.serialize_entry("status", "value")?;
                map.serialize_entry("value", value)?;
                map.serialize_entry("approximate", approximate)?;
            }
            Self::Possibly(readings) => {
                map.serialize_entry("status", "possibly")?;
                map.serialize_entry("readings", readings)?;
            }
            Self::Unplaced => map.serialize_entry("status", "unplaced")?,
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

/// The answers per track, in the order tracks first appear.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Position(pub Vec<(String, PlaceAnswer)>);

impl Position {
    fn one(answer: PlaceAnswer) -> Self {
        Self(vec![(MAIN.to_string(), answer)])
    }

    /// The answer of a track.
    #[must_use]
    pub fn get(&self, track: &str) -> Option<&PlaceAnswer> {
        self.0
            .iter()
            .find(|(name, _)| name == track)
            .map(|(_, answer)| answer)
    }

    /// The `main` track, else the first.
    fn main(&self) -> Option<&PlaceAnswer> {
        self.get(MAIN)
            .or_else(|| self.0.first().map(|(_, answer)| answer))
    }

    fn tracks(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(name, _)| name.as_str())
    }
}

impl Serialize for Position {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (track, answer) in &self.0 {
            map.serialize_entry(track, answer)?;
        }
        map.end()
    }
}

const MAIN: &str = "main";

fn missing() -> PlaceAnswer {
    PlaceAnswer::Unknown("missing".to_string())
}

/// What `position` needs: the timeline context (with its entities) and
/// the frames.
#[derive(Debug, Clone, Copy)]
pub struct PositionContext<'a> {
    pub time: TimeContext<'a>,
    pub frames: &'a Frames,
    /// Every timeline (for the worlds they name, spec 5.2 step 4) and the
    /// correlations that convert between them (C51).
    pub world: TimeWorld<'a>,
    /// The universe's `default_timeline` (spec 5.2 step 5).
    pub default_timeline: Option<&'a str>,
}

/// The timeline a value resolves on and the step of spec 5.2 that chose it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChosenTimeline {
    pub timeline: Option<String>,
    pub step: u8,
}

impl PositionContext<'_> {
    /// The timeline whose `world` is `world`.
    fn world_timeline(&self, world: &str) -> Option<String> {
        self.world
            .timelines
            .iter()
            .find(|(_, timeline)| timeline.world.as_deref().map(reference_name) == Some(world))
            .map(|(code, _)| code.clone())
    }

    /// The timeline of an item of entity `name` (spec 5.2, C47).
    pub(crate) fn item_timeline(
        &self,
        item_timeline: Option<&str>,
        frame: Option<&str>,
        name: &str,
        entity: &Entity,
    ) -> ChosenTimeline {
        let chosen = |timeline: String, step: u8| ChosenTimeline {
            timeline: Some(timeline),
            step,
        };
        if let Some(timeline) = item_timeline {
            return chosen(reference_name(timeline).to_string(), 1);
        }
        if let Some(frame) = frame.and_then(|frame| self.frames.get(reference_name(frame))) {
            if let Some(timeline) = &frame.timeline {
                return chosen(reference_name(timeline).to_string(), 2);
            }
            if let Some(timeline) = frame
                .world
                .as_deref()
                .and_then(|world| self.world_timeline(reference_name(world)))
            {
                return chosen(timeline, 2);
            }
        }
        if let Some(timeline) = &entity.timeline {
            return chosen(reference_name(timeline).to_string(), 3);
        }
        let world = entity.world.as_deref().map_or(name, reference_name);
        if let Some(timeline) = self.world_timeline(world) {
            return chosen(timeline, 4);
        }
        ChosenTimeline {
            timeline: Some(self.default_timeline.unwrap_or(self.time.code).to_string()),
            step: 5,
        }
    }

    /// The timeline a placement resolves on.
    pub(crate) fn placement_timeline(
        &self,
        item: &Placement,
        name: &str,
        entity: &Entity,
    ) -> Option<String> {
        self.item_timeline(
            item.timeline.as_deref(),
            item.frame.as_deref(),
            name,
            entity,
        )
        .timeline
    }

    /// The timeline an entity's span resolves on: its `from`'s.
    pub(crate) fn span_timeline(&self, name: &str, entity: &Entity) -> Option<String> {
        self.item_timeline(entity.span.from_timeline.as_deref(), None, name, entity)
            .timeline
    }

    /// The query `t` (resolved to `q` on the query's timeline) converted to
    /// `timeline` (C51). Each reading of the conversion gives the context
    /// of that timeline and the converted bounds, `Err(why)` when it has no
    /// value; on the query's own timeline, the one reading is `q` itself.
    pub(crate) fn on_timeline(
        &self,
        timeline: Option<&str>,
        q: &Bounds,
    ) -> (Option<Answer<Converted>>, Vec<TimelineReading<'_>>) {
        let Some(timeline) = timeline.filter(|timeline| *timeline != self.time.code) else {
            return (None, vec![(None, Ok((self.time, *q)))]);
        };
        let Some(context) = self.world.context(timeline) else {
            let missing = Answer::Unknown {
                why: "missing".to_string(),
                via: None,
            };
            return (Some(missing), vec![(None, Err("missing".to_string()))]);
        };
        let converted = self.world.convert_bounds(q, self.time.code, timeline);
        let readings = converted
            .clone()
            .readings()
            .into_iter()
            .map(|(piece, answer)| {
                let reading = match answer {
                    Answer::Value {
                        value, approximate, ..
                    } => Ok((context, bounds_of(&value, approximate))),
                    Answer::Unknown { why, .. } => Err(why),
                    Answer::Possibly { .. } => Err("missing".to_string()),
                };
                (piece, reading)
            })
            .collect();
        (Some(converted), readings)
    }
}

/// One reading of `t` on another timeline: its pieces and the timeline's
/// context with the converted bounds, or why it has none.
pub(crate) type TimelineReading<'c> = (Option<String>, Result<(TimeContext<'c>, Bounds), String>);

/// Readings of an existence answer (C51): equal statuses collapse,
/// unknown wins over possibly, anything else is possibly.
pub(crate) fn combine_status(answers: Vec<Comparison>) -> Comparison {
    let same = |left: &Comparison, right: &Comparison| {
        std::mem::discriminant(left) == std::mem::discriminant(right)
    };
    let first = answers.first().cloned().unwrap_or(Comparison::Possibly);
    if answers.iter().all(|answer| same(answer, &first)) {
        return first;
    }
    if answers
        .iter()
        .all(|answer| matches!(answer, Comparison::Unknown(_) | Comparison::Possibly))
    {
        if let Some(unknown) = answers
            .into_iter()
            .find(|answer| matches!(answer, Comparison::Unknown(_)))
        {
            return unknown;
        }
    }
    Comparison::Possibly
}

/// Readings of a place answer (C51): equal ones collapse, otherwise
/// possibly with every value reading, for reason `correlation`.
fn combine_places(answers: Vec<PlaceAnswer>) -> PlaceAnswer {
    if answers.len() == 1 || answers.windows(2).all(|pair| pair[0] == pair[1]) {
        return answers.into_iter().next().unwrap_or(PlaceAnswer::Unplaced);
    }
    let mut readings = Vec::new();
    for answer in answers {
        match answer {
            PlaceAnswer::Value { value, .. } => readings.push(Reading {
                value,
                reason: "correlation".to_string(),
            }),
            PlaceAnswer::Possibly(inner) => readings.extend(inner),
            _ => {}
        }
    }
    if readings.is_empty() {
        missing()
    } else {
        PlaceAnswer::Possibly(readings)
    }
}

/// An item of a track with its closed validity `[F, T)`.
pub(crate) struct Closed<'p, I> {
    pub item: &'p I,
    pub from: Bounds,
    pub to: Bounds,
    /// How the end was found (A.9): `stated`, `era`, `unknown_end`,
    /// `next_item`, `existence_end`, `open`, `open_npc` or `undated`.
    pub how: &'static str,
}

fn infinite_end() -> Bounds {
    Bounds {
        lo: f64::INFINITY,
        hi: f64::INFINITY,
        core: None,
        approximate: false,
        open: false,
    }
}

/// An end before every time: the item holds nowhere (C67).
fn empty_end() -> Bounds {
    Bounds {
        lo: f64::NEG_INFINITY,
        hi: f64::NEG_INFINITY,
        core: None,
        approximate: false,
        open: false,
    }
}

fn between(lo: f64, hi: f64) -> Bounds {
    Bounds {
        lo,
        hi,
        core: None,
        approximate: false,
        open: false,
    }
}

impl PositionContext<'_> {
    /// `position(entity, t, branch?)` (A.7).
    #[must_use]
    pub fn position(&self, name: &str, t: &TimeValue, branch: Option<&str>) -> Position {
        self.position_in(name, t, branch, &BTreeSet::new())
    }

    pub(crate) fn position_in(
        &self,
        name: &str,
        t: &TimeValue,
        branch: Option<&str>,
        seen: &BTreeSet<String>,
    ) -> Position {
        let Some(entity) = self.time.entities.get(name) else {
            return Position::one(missing());
        };
        let q = match self.time.resolve(t) {
            Resolution::Bounds(q) => q,
            Resolution::Unknown(why) => return Position::one(PlaceAnswer::Unknown(why)),
            Resolution::Unsupported(what) => return Position::one(PlaceAnswer::Unsupported(what)),
        };
        let mut inner = seen.clone();
        inner.insert(name.to_string());
        let walk = Walk {
            context: self,
            name,
            entity,
            t,
            q,
            seen: &inner,
        };
        if let Some(code) = branch {
            return match self.time.named_line(code, &q) {
                Some(line) => walk.line_result(line),
                None => Position::one(missing()),
            };
        }
        let per: Vec<(String, Position)> = self
            .time
            .lines_at(&q)
            .into_iter()
            .map(|line| {
                (
                    line.code.unwrap_or("trunk").to_string(),
                    walk.line_result(line),
                )
            })
            .collect();
        let mut tracks: Vec<&str> = Vec::new();
        for (_, result) in &per {
            for track in result.tracks() {
                if !tracks.contains(&track) {
                    tracks.push(track);
                }
            }
        }
        Position(
            tracks
                .iter()
                .map(|track| {
                    let answers: Vec<(String, PlaceAnswer)> = per
                        .iter()
                        .map(|(code, result)| {
                            (
                                code.clone(),
                                result.get(track).cloned().unwrap_or(PlaceAnswer::Unplaced),
                            )
                        })
                        .collect();
                    let answer = if answers.iter().all(|(_, answer)| *answer == answers[0].1) {
                        answers[0].1.clone()
                    } else {
                        PlaceAnswer::ByBranch(answers.into_iter().collect())
                    };
                    ((*track).to_string(), answer)
                })
                .collect(),
        )
    }
}

/// The selected geometry items of one track on one line (A.6.4 step 3),
/// each with how it holds at the query time.
pub(crate) type ShapeTrack = (String, Result<Vec<(Placement, Comparison)>, TrackGap>);

/// Why a geometry track gives no items: its items mix timelines, or `t`
/// does not convert to theirs (C74).
pub(crate) enum TrackGap {
    Unsupported(String),
    Unknown(String),
}

/// Why a line has no geometry to select from.
pub(crate) enum ShapeGap {
    /// The entity is missing.
    Missing,
    /// Outside the entity's span on the line.
    NotExisting,
}

impl PositionContext<'_> {
    /// A.6.4 steps 2–3 on one line: outside the line's span
    /// `not_existing`; otherwise the truth geometry items of no branch or
    /// of the line's ancestry, grouped by track, each track closed over all
    /// its items and selected at `q`.
    pub(crate) fn geometry_on_line(
        &self,
        name: &str,
        t: &TimeValue,
        q: &Bounds,
        code: Option<&str>,
    ) -> Result<Vec<ShapeTrack>, ShapeGap> {
        let Some(entity) = self.time.entities.get(name) else {
            return Err(ShapeGap::Missing);
        };
        let (from, to) = self.time.span_on_line(&entity.span, code, false);
        if self.time.holds_given_at(from, to, q, Some(t)) == Comparison::No {
            return Err(ShapeGap::NotExisting);
        }
        let ancestry = self.time.ancestry(code);
        let items: Vec<&Placement> = entity
            .geometry
            .iter()
            .filter(|item| {
                !item.retracted
                    && item.stance.as_deref().unwrap_or("truth") == "truth"
                    && item
                        .branch
                        .as_deref()
                        .is_none_or(|branch| ancestry.contains(&branch))
            })
            .collect();
        let mut tracks: Vec<&str> = Vec::new();
        for item in &items {
            if !tracks.contains(&item.track()) {
                tracks.push(item.track());
            }
        }
        Ok(tracks
            .into_iter()
            .map(|track| {
                let in_track: Vec<&Placement> = items
                    .iter()
                    .copied()
                    .filter(|item| item.track() == track)
                    .collect();
                // A track is read on its items' timeline, with `t`
                // converted there (C51, C74).
                let mut timelines: Vec<Option<String>> = Vec::new();
                for item in &in_track {
                    let timeline = self.placement_timeline(item, name, entity);
                    if !timelines.contains(&timeline) {
                        timelines.push(timeline);
                    }
                }
                if timelines.len() > 1 {
                    return (
                        track.to_string(),
                        Err(TrackGap::Unsupported(
                            "mixed timelines in a track".to_string(),
                        )),
                    );
                }
                let timeline = timelines.into_iter().next().flatten();
                let (_, readings) = self.on_timeline(timeline.as_deref(), q);
                let mut selected: Option<Vec<(Placement, Comparison)>> = None;
                let mut unknown = None;
                for (_, reading) in readings {
                    let (time, q) = match reading {
                        Ok(reading) => reading,
                        Err(why) => {
                            unknown.get_or_insert(why);
                            continue;
                        }
                    };
                    let closed =
                        time.close_track(&in_track, &entity.type_name, entity.span.to.as_ref());
                    let these: Vec<(Placement, Comparison)> = time
                        .select(&closed, &q)
                        .into_iter()
                        .map(|(entry, holds)| (entry.item.clone(), holds))
                        .collect();
                    // Readings that disagree leave each item only possible.
                    selected = Some(match selected {
                        None => these,
                        Some(before) if before == these => before,
                        Some(mut before) => {
                            for item in these {
                                if !before.iter().any(|(known, _)| *known == item.0) {
                                    before.push(item);
                                }
                            }
                            for (_, holds) in &mut before {
                                *holds = Comparison::Possibly;
                            }
                            before
                        }
                    });
                }
                let result = match (selected, unknown) {
                    (Some(selected), _) => Ok(selected),
                    (None, Some(why)) => Err(TrackGap::Unknown(why)),
                    (None, None) => Ok(Vec::new()),
                };
                (track.to_string(), result)
            })
            .collect())
    }
}

/// One query on one entity.
struct Walk<'w, 'a> {
    context: &'w PositionContext<'a>,
    name: &'w str,
    entity: &'w Entity,
    t: &'w TimeValue,
    q: Bounds,
    seen: &'w BTreeSet<String>,
}

impl Walk<'_, '_> {
    fn time(&self) -> &TimeContext<'_> {
        &self.context.time
    }

    /// A line's answers; an uncertain line is compared with the full answer
    /// of the line it split from (C25).
    fn line_result(&self, line: Line<'_>) -> Position {
        let result = self.on_line(line.code);
        let Some(code) = line.code.filter(|_| !line.certain) else {
            return result;
        };
        let parent = self.time().parent_of(code);
        let back = self.line_result(Line {
            code: parent,
            certain: self.time().line_certain(parent, &self.q),
        });
        let mut tracks: Vec<&str> = result.tracks().collect();
        for track in back.tracks() {
            if !tracks.contains(&track) {
                tracks.push(track);
            }
        }
        Position(
            tracks
                .into_iter()
                .map(|track| {
                    let a = result.get(track).cloned().unwrap_or(PlaceAnswer::Unplaced);
                    let b = back.get(track).cloned().unwrap_or(PlaceAnswer::Unplaced);
                    let answer = if a == b {
                        a
                    } else {
                        let readings = [a, b]
                            .into_iter()
                            .flat_map(|answer| match answer {
                                PlaceAnswer::Value { value, .. } => vec![Reading {
                                    value,
                                    reason: "branch".to_string(),
                                }],
                                PlaceAnswer::Possibly(readings) => readings,
                                _ => Vec::new(),
                            })
                            .collect();
                        PlaceAnswer::Possibly(readings)
                    };
                    (track.to_string(), answer)
                })
                .collect(),
        )
    }

    /// The answers on one line (A.7 steps 2–7).
    fn on_line(&self, code: Option<&str>) -> Position {
        let ancestry = self.time().ancestry(code);
        let items: Vec<&Placement> = self
            .entity
            .placements
            .iter()
            .filter(|item| {
                !item.retracted
                    && item.stance.as_deref().unwrap_or("truth") == "truth"
                    && item
                        .branch
                        .as_deref()
                        .is_none_or(|branch| ancestry.contains(&branch))
            })
            .collect();
        let mut tracks: Vec<&str> = Vec::new();
        for item in &items {
            if !tracks.contains(&item.track()) {
                tracks.push(item.track());
            }
        }
        if tracks.is_empty() {
            tracks.push(MAIN);
        }
        let (from, to) = self.time().span_on_line(&self.entity.span, code, false);
        // Existence is read on the span's timeline (C51).
        let span_timeline = self.context.span_timeline(self.name, self.entity);
        let (_, readings) = self.context.on_timeline(span_timeline.as_deref(), &self.q);
        let existence = combine_status(
            readings
                .into_iter()
                .map(|(_, reading)| match reading {
                    // `t` lends its order terms on its own timeline (C66).
                    Ok((time, q)) => time.holds_given_at(
                        from,
                        to,
                        &q,
                        (time.code == self.time().code).then_some(self.t),
                    ),
                    Err(why) => Comparison::Unknown(why),
                })
                .collect(),
        );
        if existence == Comparison::No {
            return Position(
                tracks
                    .into_iter()
                    .map(|track| (track.to_string(), PlaceAnswer::NotExisting))
                    .collect(),
            );
        }
        Position(
            tracks
                .into_iter()
                .map(|track| {
                    let in_track: Vec<&Placement> = items
                        .iter()
                        .copied()
                        .filter(|item| item.track() == track)
                        .collect();
                    // A track is read on its items' timeline, with t
                    // converted there (C51).
                    let mut timelines: Vec<Option<String>> = Vec::new();
                    for item in &in_track {
                        let timeline =
                            self.context
                                .placement_timeline(item, self.name, self.entity);
                        if !timelines.contains(&timeline) {
                            timelines.push(timeline);
                        }
                    }
                    if timelines.len() > 1 {
                        return (
                            track.to_string(),
                            PlaceAnswer::Unsupported("mixed timelines in a track".to_string()),
                        );
                    }
                    let timeline = timelines.into_iter().next().flatten();
                    let (_, readings) = self.context.on_timeline(timeline.as_deref(), &self.q);
                    let answers = readings
                        .into_iter()
                        .map(|(_, reading)| match reading {
                            Ok((time, q)) => {
                                let closed = time.close_track(
                                    &in_track,
                                    &self.entity.type_name,
                                    self.entity.span.to.as_ref(),
                                );
                                self.track_answer(&closed, code, &time, &q)
                                    .unwrap_or(PlaceAnswer::Unplaced)
                            }
                            Err(why) => PlaceAnswer::Unknown(why),
                        })
                        .collect();
                    (track.to_string(), combine_places(answers))
                })
                .collect(),
        )
    }

    /// Selection (C29) and the place answer of a track.
    fn track_answer(
        &self,
        closed: &[Closed<'_, Placement>],
        code: Option<&str>,
        time: &TimeContext<'_>,
        q: &Bounds,
    ) -> Option<PlaceAnswer> {
        let candidates = time.select(closed, q);
        if candidates.is_empty() {
            return None;
        }
        let places: Vec<PlaceAnswer> = candidates
            .iter()
            .map(|(entry, _)| self.place(entry.item, code))
            .collect();
        if places.len() == 1 && candidates[0].1 == Comparison::Yes {
            return places.into_iter().next();
        }
        let reason = conflict_or_validity(&candidates);
        let mut readings = Vec::new();
        for place in places {
            match place {
                PlaceAnswer::Value { value, .. } => readings.push(Reading {
                    value,
                    reason: reason.to_string(),
                }),
                PlaceAnswer::Possibly(inner) => readings.extend(inner),
                other => return Some(other),
            }
        }
        Some(PlaceAnswer::Possibly(readings))
    }

    /// The frame of a coordinate placement (C28).
    fn frame_for(&self, item: &Placement) -> Option<String> {
        if let Some(frame) = &item.frame {
            return Some(name_of(frame).to_string());
        }
        let kind = if item.lat.is_some() || item.lon.is_some() {
            FrameKind::Sphere
        } else {
            FrameKind::Plane
        };
        let world = name_of(self.entity.world.as_deref()?);
        self.context
            .frames
            .iter()
            .find(|(_, frame)| {
                frame.frame_kind == kind && frame.world.as_deref().map(name_of) == Some(world)
            })
            .map(|(name, _)| name.clone())
    }

    /// An item's place (C28).
    fn place(&self, item: &Placement, code: Option<&str>) -> PlaceAnswer {
        let confidence = item
            .confidence
            .clone()
            .filter(|confidence| confidence != "certain");
        if item.has_coordinates() {
            let Some(frame) = self.frame_for(item) else {
                return missing();
            };
            return PlaceAnswer::Value {
                value: Place {
                    frame: Some(frame),
                    x: item.x,
                    y: item.y,
                    lat: item.lat,
                    lon: item.lon,
                    within: item
                        .within
                        .iter()
                        .map(|within| name_of(within).to_string())
                        .collect(),
                    confidence,
                },
                approximate: false,
            };
        }
        if let Some(within) = &item.within {
            let target = name_of(within).to_string();
            let bare = PlaceAnswer::Value {
                value: Place {
                    frame: None,
                    x: None,
                    y: None,
                    lat: None,
                    lon: None,
                    within: vec![target.clone()],
                    confidence: confidence.clone(),
                },
                approximate: false,
            };
            if self.seen.contains(&target) || !self.time().entities.contains_key(&target) {
                return bare;
            }
            let inner = self.context.position_in(&target, self.t, code, self.seen);
            let wrap = |mut place: Place| {
                place.within.insert(0, target.clone());
                if confidence.is_some() {
                    place.confidence.clone_from(&confidence);
                }
                place
            };
            return match inner.main().cloned() {
                Some(PlaceAnswer::Value { value, approximate }) => PlaceAnswer::Value {
                    value: wrap(value),
                    approximate,
                },
                Some(PlaceAnswer::Possibly(readings)) => PlaceAnswer::Possibly(
                    readings
                        .into_iter()
                        .map(|reading| Reading {
                            value: wrap(reading.value),
                            reason: reading.reason,
                        })
                        .collect(),
                ),
                Some(unknown @ PlaceAnswer::Unknown(_)) => unknown,
                _ => bare,
            };
        }
        if let Some(frame) = &item.frame {
            return PlaceAnswer::Value {
                value: Place {
                    frame: Some(name_of(frame).to_string()),
                    x: None,
                    y: None,
                    lat: None,
                    lon: None,
                    within: Vec::new(),
                    confidence,
                },
                approximate: false,
            };
        }
        missing()
    }
}

/// The name a reference names, or the text itself.
fn name_of(reference: &str) -> &str {
    reference_name(reference)
}

/// `conflict` when two or more candidates hold `yes`, else `validity`.
pub(crate) fn conflict_or_validity<I>(candidates: &[(&Closed<'_, I>, Comparison)]) -> &'static str {
    let yes = candidates
        .iter()
        .filter(|(_, answer)| *answer == Comparison::Yes)
        .count();
    if yes > 1 {
        "conflict"
    } else {
        "validity"
    }
}

impl TimeContext<'_> {
    fn era_edge(&self, era: &str, edge: EraEdge) -> Bounds {
        let value = TimeValue::Era {
            era: era.to_string(),
            edge,
        };
        self.window(Some(&value), None).0
    }

    /// The start of a dated item: its `from`, or its era's start.
    fn start<I: Dated>(&self, item: &I) -> Bounds {
        match item.era() {
            Some(era) => self.era_edge(era, EraEdge::Start),
            None => self.window(item.from(), None).0,
        }
    }

    /// Closes a track's items (spec 6.4, C27) of an entity of `type_name`
    /// whose existence ends at `span_to`.
    pub(crate) fn close_track<'p, I: Dated>(
        &self,
        items: &[&'p I],
        type_name: &str,
        span_to: Option<&TimeValue>,
    ) -> Vec<Closed<'p, I>> {
        let sort_key = |item: &I| match item.from() {
            None => f64::NEG_INFINITY,
            Some(from) => match self.resolve(from) {
                Resolution::Bounds(bounds) => bounds.core.unwrap_or(bounds.lo),
                _ => f64::NEG_INFINITY,
            },
        };
        let mut dated: Vec<(&'p I, f64)> = items
            .iter()
            .filter(|item| item.is_dated() && item.recur().is_none())
            .map(|item| (*item, sort_key(item)))
            .collect();
        dated.sort_by(|a, b| a.1.total_cmp(&b.1));
        let mut closed = Vec::new();
        for (index, &(item, _)) in dated.iter().enumerate() {
            let from = self.start(item);
            let next = dated.get(index + 1).map(|(next, _)| self.start(*next));
            let (to, closed_by) = if let Some(era) = item.era() {
                (self.era_edge(era, EraEdge::End), "era")
            } else if matches!(item.to(), Some(TimeValue::Unknown { .. })) {
                (
                    between(from.lo, next.map_or(f64::INFINITY, |next| next.hi)),
                    "unknown_end",
                )
            } else if item.to().is_some() {
                (self.window(None, item.to()).1, "stated")
            } else if dated.get(index + 1).is_some_and(|(following, _)| {
                // An item closed by an SL item whose implied `from` is
                // written exactly as its own holds nowhere (C67).
                following.implied_from()
                    && following
                        .source()
                        .is_some_and(|source| source.layer == "sl")
                    && following.from().is_some()
                    && following.from() == item.from()
            }) {
                (empty_end(), "next_item")
            } else if let Some(next) = next {
                (next, "next_item")
            } else if span_to.is_some() {
                (self.window(None, span_to).1, "existence_end")
            } else if OPEN_END_TYPES.contains(&type_name) || type_name == "event" {
                (infinite_end(), "open")
            } else {
                // An npc without an end: possibly, after the last stated bound.
                (between(from.hi, f64::INFINITY), "open_npc")
            };
            closed.push(Closed {
                item,
                from,
                to,
                how: closed_by,
            });
        }
        for &item in items.iter().filter(|item| item.recur().is_some()) {
            let (to, closed_by) = if item.to().is_some() {
                (self.window(None, item.to()).1, "stated")
            } else if span_to.is_some() {
                (self.window(None, span_to).1, "existence_end")
            } else {
                (infinite_end(), "open")
            };
            closed.push(Closed {
                item,
                from: self.window(item.from(), None).0,
                to,
                how: closed_by,
            });
        }
        for &item in items
            .iter()
            .filter(|item| !item.is_dated() && item.recur().is_none())
        {
            closed.push(Closed {
                item,
                from: between(f64::NEG_INFINITY, f64::NEG_INFINITY),
                to: infinite_end(),
                how: "undated",
            });
        }
        closed
    }

    /// The candidates among a slot's closed items at `q` (A.7 step 6 with
    /// the precedence of A.8): an SL item that holds `yes` drops subject
    /// items, a dated item drops undated ones, and among items that hold
    /// `yes` lower canon drops out.
    pub(crate) fn select<'c, 'p, I: Dated>(
        &self,
        closed: &'c [Closed<'p, I>],
        q: &Bounds,
    ) -> Vec<(&'c Closed<'p, I>, Comparison)> {
        self.select_trace(closed, q).candidates()
    }

    /// The selection with each entry's answer and the rule that dropped
    /// it, if one did (A.9).
    pub(crate) fn select_trace<'c, 'p, I: Dated>(
        &self,
        closed: &'c [Closed<'p, I>],
        q: &Bounds,
    ) -> Selection<'c, 'p, I> {
        let status = |entry: &Closed<'_, I>| {
            let base = holds_bounds(&entry.from, &entry.to, q);
            let Some(recur) = entry.item.recur() else {
                return base;
            };
            match self.recur_window(recur, q) {
                None => Comparison::Possibly,
                Some(windows) => match (base, windows) {
                    (Comparison::No, _) | (_, Comparison::No) => Comparison::No,
                    (Comparison::Yes, Comparison::Yes) => Comparison::Yes,
                    _ => Comparison::Possibly,
                },
            }
        };
        let entries: Vec<(&Closed<'p, I>, Comparison)> =
            closed.iter().map(|entry| (entry, status(entry))).collect();
        let mut why: Vec<Option<&'static str>> = vec![None; entries.len()];
        let mut live: Vec<usize> = Vec::new();
        for (index, (_, answer)) in entries.iter().enumerate() {
            if *answer == Comparison::No {
                why[index] = Some("not_valid");
            } else {
                live.push(index);
            }
        }
        let mut drop =
            |live: &mut Vec<usize>, keep: &dyn Fn(usize) -> bool, reason: &'static str| {
                live.retain(|&index| {
                    let kept = keep(index);
                    if !kept {
                        why[index] = Some(reason);
                    }
                    kept
                });
            };
        let is_sl = |index: usize| {
            entries[index]
                .0
                .item
                .source()
                .is_some_and(|source| source.layer == "sl")
        };
        if live
            .iter()
            .any(|&index| is_sl(index) && entries[index].1 == Comparison::Yes)
        {
            drop(&mut live, &is_sl, "sl_over_subject");
        }
        let dated = |index: usize| entries[index].0.item.is_dated();
        if live.iter().any(|&index| dated(index)) {
            drop(&mut live, &dated, "dated_over_undated");
        }
        let rank = |index: usize| {
            entries[index]
                .0
                .item
                .source()
                .and_then(|source| source.canon.as_deref())
                .and_then(canon_rank)
        };
        let ranked_yes: Vec<u8> = live
            .iter()
            .filter(|&&index| entries[index].1 == Comparison::Yes)
            .filter_map(|&index| rank(index))
            .collect();
        if ranked_yes.len() > 1 {
            let top = ranked_yes.iter().copied().max().unwrap_or(0);
            let keep = |index: usize| {
                !(entries[index].1 == Comparison::Yes && rank(index).is_some_and(|rank| rank < top))
            };
            drop(&mut live, &keep, "lower_canon");
        }
        Selection { entries, live, why }
    }
}

/// A selection's log (A.9): every entry with its answer, the candidates,
/// and why each other entry dropped out.
pub(crate) struct Selection<'c, 'p, I> {
    pub entries: Vec<(&'c Closed<'p, I>, Comparison)>,
    pub live: Vec<usize>,
    pub why: Vec<Option<&'static str>>,
}

impl<'c, 'p, I> Selection<'c, 'p, I> {
    pub(crate) fn candidates(&self) -> Vec<(&'c Closed<'p, I>, Comparison)> {
        self.live
            .iter()
            .map(|&index| (self.entries[index].0, self.entries[index].1.clone()))
            .collect()
    }
}

impl PositionContext<'_> {
    /// An item's place as A.7 resolves it, for entity `name` on `branch`.
    pub(crate) fn place_of(
        &self,
        name: &str,
        item: &Placement,
        t: &TimeValue,
        branch: Option<&str>,
    ) -> PlaceAnswer {
        let Some(entity) = self.time.entities.get(name) else {
            return missing();
        };
        let q = match self.time.resolve(t) {
            Resolution::Bounds(q) => q,
            Resolution::Unknown(why) => return PlaceAnswer::Unknown(why),
            Resolution::Unsupported(what) => return PlaceAnswer::Unsupported(what),
        };
        let seen: BTreeSet<String> = [name.to_string()].into_iter().collect();
        Walk {
            context: self,
            name,
            entity,
            t,
            q,
            seen: &seen,
        }
        .place(item, branch)
    }
}
