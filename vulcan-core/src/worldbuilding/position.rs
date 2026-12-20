//! Where an entity is at a time (algorithms A.7, C27–C30): one answer per
//! track of its placements, on an entity already assembled and on one
//! timeline.

use super::distance::{Frame, FrameKind};
use super::time::{
    holds_bounds, reference_name, Bounds, Comparison, Entity, Line, Recur, Resolution, TimeContext,
    TimeValue, OPEN_END_TYPES,
};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};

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
}

impl Placement {
    fn is_dated(&self) -> bool {
        self.from.is_some() || self.to.is_some() || self.era.is_some()
    }

    fn track(&self) -> &str {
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
}

/// An item of a track with its closed validity `[F, T)`.
struct Closed<'p> {
    item: &'p Placement,
    from: Bounds,
    to: Bounds,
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

    fn position_in(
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

/// One query on one entity.
struct Walk<'w, 'a> {
    context: &'w PositionContext<'a>,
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
        if self.time().holds(from, to, self.t) == Comparison::No {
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
                    let closed = self.close(&in_track);
                    (
                        track.to_string(),
                        self.track_answer(&closed, code)
                            .unwrap_or(PlaceAnswer::Unplaced),
                    )
                })
                .collect(),
        )
    }

    /// The start of a dated item: its `from`, or its era's start.
    fn start(&self, item: &Placement) -> Bounds {
        match &item.era {
            Some(era) => self.era_edge(era, super::time::EraEdge::Start),
            None => self.time().window(item.from.as_ref(), None).0,
        }
    }

    fn era_edge(&self, era: &str, edge: super::time::EraEdge) -> Bounds {
        let value = TimeValue::Era {
            era: era.to_string(),
            edge,
        };
        self.time().window(Some(&value), None).0
    }

    /// Closes a track's items (spec 6.4, C27).
    fn close<'p>(&self, items: &[&'p Placement]) -> Vec<Closed<'p>> {
        let sort_key = |item: &Placement| match &item.from {
            None => f64::NEG_INFINITY,
            Some(from) => match self.time().resolve(from) {
                Resolution::Bounds(bounds) => bounds.core.unwrap_or(bounds.lo),
                _ => f64::NEG_INFINITY,
            },
        };
        let mut dated: Vec<(&Placement, f64)> = items
            .iter()
            .filter(|item| item.is_dated() && item.recur.is_none())
            .map(|item| (*item, sort_key(item)))
            .collect();
        dated.sort_by(|a, b| a.1.total_cmp(&b.1));
        let span_to = self.entity.span.to.as_ref();
        let mut closed = Vec::new();
        for (index, (item, _)) in dated.iter().enumerate() {
            let from = self.start(item);
            let next = dated.get(index + 1).map(|(next, _)| self.start(next));
            let to = if let Some(era) = &item.era {
                self.era_edge(era, super::time::EraEdge::End)
            } else if matches!(item.to, Some(TimeValue::Unknown { .. })) {
                between(from.lo, next.map_or(f64::INFINITY, |next| next.hi))
            } else if item.to.is_some() {
                self.time().window(None, item.to.as_ref()).1
            } else if let Some(next) = next {
                next
            } else if span_to.is_some() {
                self.time().window(None, span_to).1
            } else if OPEN_END_TYPES.contains(&self.entity.type_name.as_str())
                || self.entity.type_name == "event"
            {
                infinite_end()
            } else {
                // An npc without an end: possibly, after the last stated bound.
                between(from.hi, f64::INFINITY)
            };
            closed.push(Closed { item, from, to });
        }
        for item in items.iter().filter(|item| item.recur.is_some()) {
            let to = if item.to.is_some() {
                self.time().window(None, item.to.as_ref()).1
            } else if span_to.is_some() {
                self.time().window(None, span_to).1
            } else {
                infinite_end()
            };
            closed.push(Closed {
                item,
                from: self.time().window(item.from.as_ref(), None).0,
                to,
            });
        }
        for item in items
            .iter()
            .filter(|item| !item.is_dated() && item.recur.is_none())
        {
            closed.push(Closed {
                item,
                from: between(f64::NEG_INFINITY, f64::NEG_INFINITY),
                to: infinite_end(),
            });
        }
        closed
    }

    /// Selection (C29).
    fn track_answer(&self, closed: &[Closed<'_>], code: Option<&str>) -> Option<PlaceAnswer> {
        let status = |entry: &Closed<'_>| {
            let base = holds_bounds(&entry.from, &entry.to, &self.q);
            let Some(recur) = &entry.item.recur else {
                return base;
            };
            match self.time().recur_window(recur, &self.q) {
                None => Comparison::Possibly,
                Some(windows) => match (base, windows) {
                    (Comparison::No, _) | (_, Comparison::No) => Comparison::No,
                    (Comparison::Yes, Comparison::Yes) => Comparison::Yes,
                    _ => Comparison::Possibly,
                },
            }
        };
        let mut candidates: Vec<(&Closed<'_>, Comparison)> = closed
            .iter()
            .map(|entry| (entry, status(entry)))
            .filter(|(_, answer)| *answer != Comparison::No)
            .collect();
        if candidates.iter().any(|(entry, _)| entry.item.is_dated()) {
            candidates.retain(|(entry, _)| entry.item.is_dated());
        }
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
        let yes = candidates
            .iter()
            .filter(|(_, answer)| *answer == Comparison::Yes)
            .count();
        let reason = if yes > 1 { "conflict" } else { "validity" };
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
