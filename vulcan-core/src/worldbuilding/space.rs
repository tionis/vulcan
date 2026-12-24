//! Space across frames (algorithms A.6.1–A.6.3, C36–C42): converting
//! places through embeddings, measured distance between entities, and the
//! cheapest paths over connections, network frames and measured legs.

use super::distance::{DistanceAnswer, Frame, Point};
use super::position::{PlaceAnswer, Placement, Position, PositionContext, ShapeGap, TrackGap};
use super::time::{reference_name, Bounds, Comparison, Line, Recur, Resolution, Span, TimeValue};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// An answer of the space computations (spec 7.2); values are JSON
/// objects: places, distances or path lists.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Value {
        value: Value,
        approximate: bool,
        indicative: bool,
    },
    Possibly(Vec<(Value, String)>),
    No,
    Unplaced,
    NotExisting,
    Unknown(String),
    Unsupported(String),
    NotApplicable(String),
    ByBranch(BTreeMap<String, Answer>),
}

impl Serialize for Answer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Value {
                value,
                approximate,
                indicative,
            } => {
                map.serialize_entry("status", "value")?;
                map.serialize_entry("value", value)?;
                map.serialize_entry("approximate", approximate)?;
                if *indicative {
                    map.serialize_entry("indicative", &true)?;
                }
            }
            Self::Possibly(readings) => {
                map.serialize_entry("status", "possibly")?;
                let readings: Vec<Value> = readings
                    .iter()
                    .map(|(value, reason)| json!({"value": value, "reason": reason}))
                    .collect();
                map.serialize_entry("readings", &readings)?;
            }
            Self::No => map.serialize_entry("status", "no")?,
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
            Self::NotApplicable(reason) => {
                map.serialize_entry("status", "not_applicable")?;
                map.serialize_entry("reason", reason)?;
            }
            Self::ByBranch(answers) => {
                map.serialize_entry("status", "by_branch")?;
                map.serialize_entry("answers", answers)?;
            }
        }
        map.end()
    }
}

impl Answer {
    fn value(value: Value) -> Self {
        Self::Value {
            value,
            approximate: false,
            indicative: false,
        }
    }

    fn is_placed(&self) -> bool {
        matches!(self, Self::Value { .. } | Self::Possibly(_))
    }

    /// Combines an answer with a function on its values, reading by
    /// reading.
    fn map(self, mut f: impl FnMut(&Value) -> Answer) -> Answer {
        match self {
            Self::Value {
                value, approximate, ..
            } => match f(&value) {
                Self::Value {
                    value, indicative, ..
                } if approximate => Self::Value {
                    value,
                    approximate: true,
                    indicative,
                },
                other => other,
            },
            Self::Possibly(readings) => {
                let mut out = Vec::new();
                for (value, reason) in readings {
                    match f(&value) {
                        Self::Value { value, .. } => out.push((value, reason)),
                        Self::Possibly(inner) => out.extend(inner),
                        other => return other,
                    }
                }
                Self::Possibly(out)
            }
            other => other,
        }
    }
}

impl From<&PlaceAnswer> for Answer {
    fn from(answer: &PlaceAnswer) -> Self {
        let place =
            |value: &super::position::Place| serde_json::to_value(value).unwrap_or(Value::Null);
        match answer {
            PlaceAnswer::Value { value, approximate } => Self::Value {
                value: place(value),
                approximate: *approximate,
                indicative: false,
            },
            PlaceAnswer::Possibly(readings) => Self::Possibly(
                readings
                    .iter()
                    .map(|reading| (place(&reading.value), reading.reason.clone()))
                    .collect(),
            ),
            PlaceAnswer::Unplaced => Self::Unplaced,
            PlaceAnswer::NotExisting => Self::NotExisting,
            PlaceAnswer::Unknown(why) => Self::Unknown(why.clone()),
            PlaceAnswer::Unsupported(what) => Self::Unsupported(what.clone()),
            PlaceAnswer::ByBranch(answers) => Self::ByBranch(
                answers
                    .iter()
                    .map(|(code, answer)| (code.clone(), Self::from(answer)))
                    .collect(),
            ),
        }
    }
}

/// The answers of a track's conversion readings, combined as for
/// placements (A.7 step 8): equal answers collapse; otherwise each `value`
/// counts with reason `correlation`, a `possibly` keeps its readings and
/// their reasons, and a reading with nothing selected adds nothing. No
/// value reading: `unknown(missing)`. `None` leaves the track out.
fn combine_readings(answers: Vec<Option<Answer>>) -> Option<Answer> {
    match answers.as_slice() {
        [] => return None,
        [first, rest @ ..] if rest.iter().all(|answer| answer == first) => return first.clone(),
        _ => {}
    }
    let mut values = Vec::new();
    for answer in answers.into_iter().flatten() {
        match answer {
            Answer::Value { value, .. } => values.push((value, "correlation".to_string())),
            Answer::Possibly(inner) => values.extend(inner),
            _ => {}
        }
    }
    Some(if values.is_empty() {
        missing()
    } else {
        Answer::Possibly(values)
    })
}

fn missing() -> Answer {
    Answer::Unknown("missing".to_string())
}

fn unsupported(what: impl Into<String>) -> Answer {
    Answer::Unsupported(what.into())
}

/// A unit of the pack's registry (spec 6.6).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Unit {
    pub dimension: String,
    pub factor: f64,
}

/// What the space computations need: positions (with their timeline and
/// typed frames), the frame and map notes and the entities as written,
/// and the unit registry.
#[derive(Debug, Clone, Copy)]
pub struct SpaceContext<'a> {
    pub place: PositionContext<'a>,
    pub frames: &'a BTreeMap<String, Value>,
    pub entities: &'a BTreeMap<String, Value>,
    pub units: &'a BTreeMap<String, Unit>,
}

const POS_KEYS: [&str; 4] = ["x", "y", "lat", "lon"];

fn num(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn text<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

fn has_coordinates(place: &Value) -> bool {
    POS_KEYS.iter().any(|key| num(place, key).is_some())
}

fn has_bounds(value: &Value) -> bool {
    ["x_min", "x_max", "y_min", "y_max"]
        .iter()
        .all(|key| num(value, key).is_some())
}

fn number(x: f64) -> Value {
    json!(x)
}

/// A place with a disc radius, unless it is 0 or missing.
fn with_radius(mut place: Map<String, Value>, radius: Option<f64>) -> Value {
    if let Some(radius) = radius.filter(|radius| *radius != 0.0) {
        place.insert("radius".to_string(), number(radius));
    }
    Value::Object(place)
}

fn xy(x: f64, y: f64) -> Map<String, Value> {
    let mut place = Map::new();
    place.insert("x".to_string(), number(x));
    place.insert("y".to_string(), number(y));
    place
}

fn rad(degrees: f64) -> f64 {
    (degrees * std::f64::consts::PI) / 180.0
}

fn point(place: &Value) -> Point {
    Point {
        x: num(place, "x"),
        y: num(place, "y"),
        lat: num(place, "lat"),
        lon: num(place, "lon"),
    }
}

fn main_of(position: &Position) -> Answer {
    position
        .0
        .iter()
        .find(|(track, _)| track == "main")
        .or_else(|| position.0.first())
        .map_or_else(missing, |(_, answer)| Answer::from(answer))
}

struct Scale {
    big_w: f64,
    big_h: f64,
    w: f64,
    h: f64,
    kx: f64,
    ky: f64,
}

fn bbox_scale(child: &Value, embedding: &Value) -> Scale {
    let get = |value: &Value, key: &str| num(value, key).unwrap_or(0.0);
    let big_w = get(embedding, "x_max") - get(embedding, "x_min");
    let big_h = get(embedding, "y_max") - get(embedding, "y_min");
    let w = get(child, "x_max") - get(child, "x_min");
    let h = get(child, "y_max") - get(child, "y_min");
    Scale {
        big_w,
        big_h,
        w,
        h,
        kx: (big_w / w).abs(),
        ky: (big_h / h).abs(),
    }
}

impl SpaceContext<'_> {
    fn frame(&self, name: &str) -> Option<&Value> {
        self.frames.get(name)
    }

    /// A map that renders a frame stands for that frame (spec 6.2).
    fn frame_of(&self, name: &str) -> String {
        let mut name = name.to_string();
        for _ in 0..8 {
            match self.frame(&name).and_then(|frame| text(frame, "frame")) {
                Some(next) => name = reference_name(next).to_string(),
                None => break,
            }
        }
        name
    }

    fn kind(&self, name: &str) -> Option<&str> {
        self.frame(name).and_then(|frame| text(frame, "frame_kind"))
    }

    fn axis(&self, name: &str) -> &str {
        match self.frame(name) {
            Some(frame) if text(frame, "frame_kind") == Some("sphere") => "up",
            Some(frame) => text(frame, "y_axis").unwrap_or("down"),
            None => "down",
        }
    }

    /// `[frame, parent, …]`; `None` when the embeddings form a cycle.
    fn frame_chain(&self, name: &str) -> Option<Vec<String>> {
        let mut chain: Vec<String> = Vec::new();
        let mut current = Some(self.frame_of(name));
        while let Some(name) = current {
            if chain.contains(&name) {
                return None;
            }
            current = self
                .frame(&name)
                .and_then(|frame| frame.get("embedding"))
                .filter(|embedding| text(embedding, "transform") != Some("none"))
                .and_then(|embedding| text(embedding, "in"))
                .map(|parent| self.frame_of(reference_name(parent)));
            chain.push(name);
        }
        Some(chain)
    }

    fn position(&self, name: &str, t: &TimeValue, seen: &BTreeSet<String>) -> Position {
        self.place.position_in(name, t, None, seen)
    }

    /// The origin of a point embedding: its anchor's position at `t` in
    /// the parent frame, else `(x, y)`.
    fn origin_of(
        &self,
        embedding: &Value,
        parent: &str,
        t: &TimeValue,
        seen: &BTreeSet<String>,
    ) -> Answer {
        let Some(anchor) = text(embedding, "anchor") else {
            return match (num(embedding, "x"), num(embedding, "y")) {
                (Some(x), Some(y)) => Answer::value(Value::Object(xy(x, y))),
                _ => missing(),
            };
        };
        let anchor = reference_name(anchor).to_string();
        if seen.contains(&anchor) || !self.place.time.entities.contains_key(&anchor) {
            return missing();
        }
        let main = main_of(&self.position(&anchor, t, seen));
        if !main.is_placed() {
            return match main {
                Answer::Unknown(_) | Answer::Unsupported(_) => main,
                _ => missing(),
            };
        }
        let mut inner = seen.clone();
        inner.insert(anchor);
        main.map(|place| {
            self.convert_place(place, parent, t, &inner)
                .map(
                    |converted| match (num(converted, "x"), num(converted, "y")) {
                        (Some(x), Some(y)) => {
                            Answer::value(with_radius(xy(x, y), num(converted, "radius")))
                        }
                        _ => missing(),
                    },
                )
        })
    }

    /// One step from child frame `child` into its parent.
    #[allow(clippy::many_single_char_names)] // The names of A.6.1's formulas.
    fn step_up(&self, pt: &Value, child: &str, t: &TimeValue, seen: &BTreeSet<String>) -> Answer {
        let Some(c) = self.frame(child) else {
            return missing();
        };
        let embedding = &c["embedding"];
        let parent = self.frame_of(text(embedding, "in").map_or("", reference_name));
        let Some(p) = self.frame(&parent) else {
            return missing();
        };
        let transform = text(embedding, "transform").unwrap_or("");
        let (c_kind, p_kind) = (
            text(c, "frame_kind").unwrap_or(""),
            text(p, "frame_kind").unwrap_or(""),
        );
        if transform == "identity" {
            return if p_kind == c_kind {
                Answer::value(pt.clone())
            } else {
                unsupported("identity embedding between frame kinds")
            };
        }
        if c_kind != "plane" {
            return unsupported(format!("{transform} embedding of a {c_kind} frame"));
        }
        let radius = num(pt, "radius");
        match transform {
            "bbox" => {
                if !has_bounds(c) || !has_bounds(embedding) {
                    return missing();
                }
                let s = bbox_scale(c, embedding);
                let get = |value: &Value, key: &str| num(value, key).unwrap_or(0.0);
                let u = (get(pt, "x") - get(c, "x_min")) / s.w;
                let v = (get(pt, "y") - get(c, "y_min")) / s.h;
                let x = get(embedding, "x_min") + u * s.big_w;
                let y = if self.axis(child) == self.axis(&parent) {
                    get(embedding, "y_min") + v * s.big_h
                } else {
                    get(embedding, "y_max") - v * s.big_h
                };
                if p_kind == "sphere" {
                    return if radius.is_some() {
                        unsupported("disc on a sphere")
                    } else {
                        Answer::value(json!({"lat": y, "lon": x}))
                    };
                }
                if p_kind != "plane" {
                    return unsupported(format!("bbox embedding in a {p_kind} frame"));
                }
                Answer::value(with_radius(
                    xy(x, y),
                    radius.map(|radius| radius * s.kx.max(s.ky)),
                ))
            }
            "point" => {
                if p_kind != "plane" {
                    return unsupported(format!("point embedding in a {p_kind} frame"));
                }
                let same_axis = self.axis(child) == self.axis(&parent);
                self.origin_of(embedding, &parent, t, seen).map(|origin| {
                    let s = num(embedding, "scale").unwrap_or(1.0);
                    let x = num(pt, "x").unwrap_or(0.0);
                    let y = num(pt, "y").map_or(0.0, |y| if same_axis { y } else { -y });
                    let (ox, oy) = (
                        num(origin, "x").unwrap_or(0.0),
                        num(origin, "y").unwrap_or(0.0),
                    );
                    let origin_radius = num(origin, "radius");
                    let Some(rotation) = num(embedding, "rotation") else {
                        return Answer::value(with_radius(
                            xy(ox, oy),
                            Some(
                                s * ((x * x + y * y).sqrt() + radius.unwrap_or(0.0))
                                    + origin_radius.unwrap_or(0.0),
                            ),
                        ));
                    };
                    let theta = rad(rotation);
                    let (cs, sn) = (theta.cos(), theta.sin());
                    let r = (radius.is_some() || origin_radius.is_some())
                        .then(|| s * radius.unwrap_or(0.0) + origin_radius.unwrap_or(0.0));
                    Answer::value(with_radius(
                        xy(ox + s * (x * cs - y * sn), oy + s * (x * sn + y * cs)),
                        r,
                    ))
                })
            }
            _ => Answer::NotApplicable("frames not connected".to_string()),
        }
    }

    /// One step from the parent into child frame `child`.
    #[allow(clippy::many_single_char_names)] // The names of A.6.1's formulas.
    fn step_down(&self, pt: &Value, child: &str, t: &TimeValue, seen: &BTreeSet<String>) -> Answer {
        let Some(c) = self.frame(child) else {
            return missing();
        };
        let embedding = &c["embedding"];
        let parent = self.frame_of(text(embedding, "in").map_or("", reference_name));
        let Some(p) = self.frame(&parent) else {
            return missing();
        };
        let transform = text(embedding, "transform").unwrap_or("");
        let (c_kind, p_kind) = (
            text(c, "frame_kind").unwrap_or(""),
            text(p, "frame_kind").unwrap_or(""),
        );
        if transform == "identity" {
            return if p_kind == c_kind {
                Answer::value(pt.clone())
            } else {
                unsupported("identity embedding between frame kinds")
            };
        }
        if c_kind != "plane" {
            return unsupported(format!("{transform} embedding of a {c_kind} frame"));
        }
        let radius = num(pt, "radius");
        match transform {
            "bbox" => {
                if !has_bounds(c) || !has_bounds(embedding) {
                    return missing();
                }
                let s = bbox_scale(c, embedding);
                let get = |value: &Value, key: &str| num(value, key).unwrap_or(0.0);
                let (x, y) = if p_kind == "sphere" {
                    (get(pt, "lon"), get(pt, "lat"))
                } else {
                    (get(pt, "x"), get(pt, "y"))
                };
                let u = (x - get(embedding, "x_min")) / s.big_w;
                let v = if self.axis(child) == self.axis(&parent) {
                    (y - get(embedding, "y_min")) / s.big_h
                } else {
                    (get(embedding, "y_max") - y) / s.big_h
                };
                Answer::value(with_radius(
                    xy(get(c, "x_min") + u * s.w, get(c, "y_min") + v * s.h),
                    radius.map(|radius| radius / s.kx.min(s.ky)),
                ))
            }
            "point" => {
                if p_kind != "plane" {
                    return unsupported(format!("point embedding in a {p_kind} frame"));
                }
                let same_axis = self.axis(child) == self.axis(&parent);
                self.origin_of(embedding, &parent, t, seen).map(|origin| {
                    let s = num(embedding, "scale").unwrap_or(1.0);
                    let dx = num(pt, "x").unwrap_or(0.0) - num(origin, "x").unwrap_or(0.0);
                    let dy = num(pt, "y").unwrap_or(0.0) - num(origin, "y").unwrap_or(0.0);
                    let origin_radius = num(origin, "radius");
                    let extra = radius.unwrap_or(0.0) + origin_radius.unwrap_or(0.0);
                    let Some(rotation) = num(embedding, "rotation") else {
                        return Answer::value(with_radius(
                            xy(0.0, 0.0),
                            Some(((dx * dx + dy * dy).sqrt() + extra) / s),
                        ));
                    };
                    let theta = rad(rotation);
                    let (cs, sn) = (theta.cos(), theta.sin());
                    let x = (dx * cs + dy * sn) / s;
                    let y = (-dx * sn + dy * cs) / s;
                    Answer::value(with_radius(
                        xy(x, if same_axis { y } else { -y }),
                        (radius.is_some() || origin_radius.is_some()).then_some(extra / s),
                    ))
                })
            }
            _ => Answer::NotApplicable("frames not connected".to_string()),
        }
    }

    /// `convertPlace(place, frame, t)` (A.6.1, C36–C38).
    #[must_use]
    pub fn convert_place(
        &self,
        place: &Value,
        to: &str,
        t: &TimeValue,
        seen: &BTreeSet<String>,
    ) -> Answer {
        let Some(frame) = text(place, "frame") else {
            return missing();
        };
        let (from, target) = (self.frame_of(frame), self.frame_of(to));
        if self.frame(&from).is_none() || self.frame(&target).is_none() {
            return missing();
        }
        let (Some(a), Some(b)) = (self.frame_chain(&from), self.frame_chain(&target)) else {
            return missing();
        };
        let Some(common) = a.iter().find(|name| b.contains(name)).cloned() else {
            return Answer::NotApplicable("no common frame".to_string());
        };
        let mut rest = Map::new();
        rest.insert(
            "within".to_string(),
            place.get("within").cloned().unwrap_or_else(|| json!([])),
        );
        if let Some(confidence) = place.get("confidence").filter(|value| !value.is_null()) {
            rest.insert("confidence".to_string(), confidence.clone());
        }
        if !has_coordinates(place) {
            // Somewhere in a frame stays somewhere in it, seen from an
            // enclosing frame.
            let mut value = Map::new();
            value.insert("frame".to_string(), json!(target));
            if from != target {
                if b[0] != common {
                    return missing();
                }
                value.insert("somewhere_in".to_string(), json!(from));
            }
            value.extend(rest);
            return Answer::value(Value::Object(value));
        }
        let own: Map<String, Value> = ["x", "y", "lat", "lon", "radius"]
            .iter()
            .filter_map(|key| {
                place
                    .get(*key)
                    .filter(|value| !value.is_null())
                    .map(|value| ((*key).to_string(), value.clone()))
            })
            .collect();
        let mut answer = Answer::value(Value::Object(own));
        for child in a.iter().take_while(|name| **name != common) {
            answer = answer.map(|pt| self.step_up(pt, child, t, seen));
        }
        let down = b.iter().position(|name| *name == common).unwrap_or(0);
        for child in b[..down].iter().rev() {
            answer = answer.map(|pt| self.step_down(pt, child, t, seen));
        }
        answer.map(|pt| {
            let mut value = Map::new();
            value.insert("frame".to_string(), json!(target));
            if let Value::Object(pt) = pt {
                value.extend(pt.clone());
            }
            value.extend(rest.clone());
            Answer::value(Value::Object(value))
        })
    }

    /// `positionIn(entity, t, frame)` (spec 7.1 step 5): `position()` with
    /// every value converted, on `branch`'s line if given.
    #[must_use]
    pub fn position_in(
        &self,
        name: &str,
        t: &TimeValue,
        branch: Option<&str>,
        frame: &str,
    ) -> Vec<(String, Answer)> {
        let seen: BTreeSet<String> = [name.to_string()].into_iter().collect();
        self.place
            .position(name, t, branch)
            .0
            .iter()
            .map(|(track, answer)| {
                (
                    track.clone(),
                    self.convert_answer(Answer::from(answer), frame, t, &seen),
                )
            })
            .collect()
    }

    /// A position answer with every place converted into `frame`; a
    /// `by_branch` answer branch by branch (C73).
    fn convert_answer(
        &self,
        answer: Answer,
        frame: &str,
        t: &TimeValue,
        seen: &BTreeSet<String>,
    ) -> Answer {
        match answer {
            Answer::ByBranch(answers) => Answer::ByBranch(
                answers
                    .into_iter()
                    .map(|(code, answer)| (code, self.convert_answer(answer, frame, t, seen)))
                    .collect(),
            ),
            answer if answer.is_placed() => {
                answer.map(|place| self.convert_place(place, frame, t, seen))
            }
            answer => answer,
        }
    }

    /// `shapeAt(entity, frame, t, branch?)` (A.6.4, C72): the entity's
    /// outlines and lines in `frame` at `t`, per track and per line.
    #[must_use]
    pub fn shape_at(
        &self,
        name: &str,
        t: &TimeValue,
        frame: &str,
        branch: Option<&str>,
    ) -> Vec<(String, Answer)> {
        let main = |answer: Answer| vec![("main".to_string(), answer)];
        if !self.place.time.entities.contains_key(name) {
            return main(missing());
        }
        let q = match self.place.time.resolve(t) {
            Resolution::Bounds(q) => q,
            Resolution::Unknown(why) => return main(Answer::Unknown(why)),
            Resolution::Unsupported(what) => return main(Answer::Unsupported(what)),
        };
        if self.frame(frame).is_none() {
            return main(missing());
        }
        let target = self.frame_of(frame);
        if let Some(code) = branch {
            return match self.place.time.named_line(code, &q) {
                Some(line) => self.shape_line(name, t, &q, &target, line),
                None => main(missing()),
            };
        }
        let per: Vec<(String, Vec<(String, Answer)>)> = self
            .place
            .time
            .lines_at(&q)
            .into_iter()
            .map(|line| {
                (
                    line.code.unwrap_or("trunk").to_string(),
                    self.shape_line(name, t, &q, &target, line),
                )
            })
            .collect();
        let mut tracks: Vec<String> = Vec::new();
        for (_, result) in &per {
            for (track, _) in result {
                if !tracks.contains(track) {
                    tracks.push(track.clone());
                }
            }
        }
        let result: Vec<(String, Answer)> = tracks
            .into_iter()
            .map(|track| {
                let answers: Vec<(String, Answer)> = per
                    .iter()
                    .map(|(code, result)| {
                        let answer = result
                            .iter()
                            .find(|(name, _)| *name == track)
                            .map_or_else(missing, |(_, answer)| answer.clone());
                        (code.clone(), answer)
                    })
                    .collect();
                let answer = if answers.iter().all(|(_, answer)| *answer == answers[0].1) {
                    answers[0].1.clone()
                } else {
                    Answer::ByBranch(answers.into_iter().collect())
                };
                (track, answer)
            })
            .collect();
        if result.is_empty() {
            main(missing())
        } else {
            result
        }
    }

    /// A line's shapes; an uncertain line is compared with the full answer
    /// of the line it split from (C25).
    fn shape_line(
        &self,
        name: &str,
        t: &TimeValue,
        q: &Bounds,
        target: &str,
        line: Line<'_>,
    ) -> Vec<(String, Answer)> {
        let result = self.shape_on(name, t, q, target, line.code);
        let Some(code) = line.code.filter(|_| !line.certain) else {
            return result;
        };
        let time = &self.place.time;
        let parent = time.parent_of(code);
        let back = self.shape_line(
            name,
            t,
            q,
            target,
            Line {
                code: parent,
                certain: time.line_certain(parent, q),
            },
        );
        let mut tracks: Vec<String> = result.iter().map(|(track, _)| track.clone()).collect();
        for (track, _) in &back {
            if !tracks.contains(track) {
                tracks.push(track.clone());
            }
        }
        let get = |list: &[(String, Answer)], track: &str| {
            list.iter()
                .find(|(name, _)| name == track)
                .map_or_else(missing, |(_, answer)| answer.clone())
        };
        tracks
            .into_iter()
            .map(|track| {
                let (a, b) = (get(&result, &track), get(&back, &track));
                let answer = if a == b {
                    a
                } else {
                    let readings = [a, b]
                        .into_iter()
                        .flat_map(|answer| match answer {
                            Answer::Value { value, .. } => vec![(value, "branch".to_string())],
                            Answer::Possibly(readings) => readings,
                            _ => Vec::new(),
                        })
                        .collect();
                    Answer::Possibly(readings)
                };
                (track, answer)
            })
            .collect()
    }

    /// A.6.4 steps 3–5 on one line.
    fn shape_on(
        &self,
        name: &str,
        t: &TimeValue,
        q: &Bounds,
        target: &str,
        code: Option<&str>,
    ) -> Vec<(String, Answer)> {
        let tracks = match self.place.geometry_on_line(name, t, q, code) {
            Ok(tracks) => tracks,
            Err(ShapeGap::Missing) => return vec![("main".to_string(), missing())],
            Err(ShapeGap::NotExisting) => return vec![("main".to_string(), Answer::NotExisting)],
        };
        let mut out = Vec::new();
        for (track, readings) in tracks {
            let readings = match readings {
                Ok(readings) => readings,
                Err(TrackGap::Unsupported(what)) => {
                    out.push((track, Answer::Unsupported(what)));
                    continue;
                }
                Err(TrackGap::Unknown(why)) => {
                    out.push((track, Answer::Unknown(why)));
                    continue;
                }
            };
            // An answer per reading of the converted `t`, combined as for
            // placements (A.7 step 8, C74).
            let answers: Vec<Option<Answer>> = readings
                .iter()
                .map(|selected| self.shape_answer(selected, target, t))
                .collect();
            if let Some(answer) = combine_readings(answers) {
                out.push((track, answer));
            }
        }
        if out.is_empty() {
            vec![("main".to_string(), missing())]
        } else {
            out
        }
    }

    /// Whether a frame reference is `target` (a map standing for the frame
    /// it renders) or a frame embedded in it (A.6.4 step 4).
    pub(crate) fn in_or_embedded(&self, frame: &str, target: &str) -> bool {
        let frame = self.frame_of(reference_name(frame));
        let target = self.frame_of(reference_name(target));
        frame == target
            || self
                .frame_chain(&frame)
                .is_some_and(|chain| chain.contains(&target))
    }

    /// A.6.4 step 4 for one reading's selected items: those in `target` or
    /// a frame embedded in it; `None` when none is.
    fn shape_answer(
        &self,
        selected: &[(Placement, Comparison)],
        target: &str,
        t: &TimeValue,
    ) -> Option<Answer> {
        let kept: Vec<&(Placement, Comparison)> = selected
            .iter()
            .filter(|(item, _)| {
                item.frame
                    .as_deref()
                    .is_some_and(|frame| self.in_or_embedded(frame, target))
            })
            .collect();
        if kept.is_empty() {
            return None;
        }
        let answers: Vec<Answer> = kept
            .iter()
            .map(|(item, _)| self.shape_value(item, target, t))
            .collect();
        if kept.len() == 1 && kept[0].1 == Comparison::Yes {
            return answers.into_iter().next();
        }
        let yes = kept
            .iter()
            .filter(|(_, holds)| *holds == Comparison::Yes)
            .count();
        let reason = if yes >= 2 { "conflict" } else { "validity" };
        let mut readings = Vec::new();
        for answer in answers {
            match answer {
                Answer::Value { value, .. } => readings.push((value, reason.to_string())),
                Answer::Possibly(inner) => readings.extend(inner),
                other => return Some(other),
            }
        }
        Some(Answer::Possibly(readings))
    }

    /// One geometry item in `target`, converted point by point (A.6.4
    /// step 5).
    fn shape_value(&self, item: &Placement, target: &str, t: &TimeValue) -> Answer {
        let from = self.frame_of(reference_name(item.frame.as_deref().unwrap_or_default()));
        let seen = BTreeSet::new();
        let mut points = Vec::new();
        let mut approximate = false;
        for point in item.points.iter().flatten() {
            if from == target {
                points.push(point.clone());
                continue;
            }
            let mut place = point.as_object().cloned().unwrap_or_default();
            place.insert("frame".to_string(), json!(from));
            match self.convert_place(&Value::Object(place), target, t, &seen) {
                Answer::Value {
                    value,
                    approximate: fuzzy,
                    ..
                } => {
                    approximate |= fuzzy || value.get("radius").is_some();
                    let point: Map<String, Value> = POS_KEYS
                        .iter()
                        .filter_map(|key| {
                            value
                                .get(*key)
                                .map(|value| ((*key).to_string(), value.clone()))
                        })
                        .collect();
                    points.push(Value::Object(point));
                }
                other => return other,
            }
        }
        let mut value = Map::new();
        value.insert("frame".to_string(), json!(target));
        value.insert("shape".to_string(), json!(item.shape));
        value.insert("points".to_string(), Value::Array(points));
        if let Some(label) = &item.label {
            value.insert("label".to_string(), json!(label));
        }
        // The item's key and source, so a host can find it (C73).
        if let Some(key) = &item.key {
            value.insert("key".to_string(), key.clone());
        }
        if let Some(source) = &item.source {
            value.insert("source".to_string(), json!(source));
        }
        Answer::Value {
            value: Value::Object(value),
            approximate,
            indicative: false,
        }
    }

    fn typed_frame(&self, name: &str) -> Option<Frame> {
        self.frame(name)
            .and_then(|frame| serde_json::from_value(frame.clone()).ok())
    }

    fn measure_places(&self, a: &Value, b: &Value, t: &TimeValue) -> Answer {
        let (Some(frame_a), Some(frame_b)) = (text(a, "frame"), text(b, "frame")) else {
            return missing();
        };
        let (Some(chain_a), Some(chain_b)) = (self.frame_chain(frame_a), self.frame_chain(frame_b))
        else {
            return missing();
        };
        let Some(common) = chain_a.iter().find(|name| chain_b.contains(name)).cloned() else {
            return Answer::NotApplicable("no common frame".to_string());
        };
        if self.kind(&common) == Some("graph") {
            return Answer::NotApplicable("graph frame: no metric".to_string());
        }
        if !has_coordinates(a) || !has_coordinates(b) {
            return missing();
        }
        let Some(frame) = self.typed_frame(&common) else {
            return missing();
        };
        let up_a = chain_a.iter().position(|name| *name == common).unwrap_or(0);
        let up_b = chain_b.iter().position(|name| *name == common).unwrap_or(0);
        let indicative = chain_a[..=up_a]
            .iter()
            .chain(chain_b[..up_b].iter())
            .any(|name| {
                self.frame(name)
                    .and_then(|frame| frame.get("to_scale"))
                    .and_then(Value::as_bool)
                    == Some(false)
            });
        let none = BTreeSet::new();
        self.convert_place(a, &common, t, &none).map(|pa| {
            self.convert_place(b, &common, t, &none).map(|pb| {
                let (distance, unit, frame_indicative) =
                    match frame.distance(&point(pa), &point(pb)) {
                        DistanceAnswer::Value {
                            distance,
                            unit,
                            indicative,
                        } => (distance, unit, indicative),
                        DistanceAnswer::NotApplicable { reason } => {
                            return Answer::NotApplicable(reason)
                        }
                    };
                let r = num(pa, "radius").unwrap_or(0.0) + num(pb, "radius").unwrap_or(0.0);
                let indicative = indicative || frame_indicative;
                if r == 0.0 {
                    return Answer::Value {
                        value: json!({"distance": distance, "unit": unit, "frame": common}),
                        approximate: false,
                        indicative,
                    };
                }
                Answer::Value {
                    value: json!({
                        "distance": distance,
                        "min": (distance - r).max(0.0),
                        "max": distance + r,
                        "unit": unit,
                        "frame": common,
                    }),
                    approximate: true,
                    indicative,
                }
            })
        })
    }

    /// `measure(a, b, t)` (A.6.2).
    #[must_use]
    pub fn measure(&self, a: &str, b: &str, t: &TimeValue) -> Answer {
        let none = BTreeSet::new();
        let pa = main_of(&self.position(a, t, &none));
        let pb = main_of(&self.position(b, t, &none));
        for p in [&pa, &pb] {
            if !p.is_placed() {
                return p.clone();
            }
        }
        pa.map(|va| pb.clone().map(|vb| self.measure_places(va, vb, t)))
    }
}

/// `pathCost` parameters: per-category factors.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct PathParams {
    #[serde(default)]
    pub factors: BTreeMap<String, f64>,
}

#[derive(Debug, Clone)]
struct Edge {
    from: String,
    to: String,
    cost: Option<(String, f64)>,
    certain: bool,
    approx: bool,
    indicative: bool,
    via: String,
    frame: Option<String>,
}

#[derive(Debug, Clone)]
struct Label {
    node: String,
    frame: Option<String>,
    cost: BTreeMap<String, f64>,
    unknown: usize,
    certain: bool,
    approx: bool,
    indicative: bool,
    legs: Vec<(String, String, String)>,
}

impl Label {
    fn key(&self) -> String {
        self.legs
            .iter()
            .map(|(from, to, via)| format!("{from}>{to}@{via}"))
            .collect::<Vec<_>>()
            .join("|")
    }

    fn dominates(&self, other: &Label) -> bool {
        if !self.certain && other.certain {
            return false;
        }
        if self.unknown > other.unknown {
            return false;
        }
        self.cost.keys().chain(other.cost.keys()).all(|dimension| {
            self.cost.get(dimension).copied().unwrap_or(0.0)
                <= other.cost.get(dimension).copied().unwrap_or(0.0)
        })
    }

    fn better(&self, other: &Label) -> bool {
        self.dominates(other) && (!other.dominates(self) || self.key() < other.key())
    }

    fn to_value(&self) -> Value {
        let mut path = Map::new();
        path.insert("cost".to_string(), json!(self.cost));
        path.insert(
            "legs".to_string(),
            Value::Array(
                self.legs
                    .iter()
                    .map(|(from, to, via)| json!({"from": from, "to": to, "via": via}))
                    .collect(),
            ),
        );
        if self.unknown > 0 {
            path.insert("unknown_legs".to_string(), json!(self.unknown));
        }
        if !self.certain {
            path.insert("possibly".to_string(), Value::Bool(true));
        }
        if self.approx {
            path.insert("approximate".to_string(), Value::Bool(true));
        }
        if self.indicative {
            path.insert("indicative".to_string(), Value::Bool(true));
        }
        Value::Object(path)
    }
}

impl SpaceContext<'_> {
    fn exists(&self, name: &str, t: &TimeValue) -> bool {
        match self.place.time.entities.get(name) {
            None => true,
            Some(entity) => {
                self.place
                    .time
                    .holds(entity.span.from.as_ref(), entity.span.to.as_ref(), t)
                    != Comparison::No
            }
        }
    }

    fn base_cost(&self, value: f64, unit: Option<&str>) -> Option<(String, f64)> {
        let unit = unit?;
        Some(match self.units.get(unit) {
            Some(registered) => (registered.dimension.clone(), value * registered.factor),
            None => (unit.to_string(), value),
        })
    }

    /// `pathCost(a, b, t, params)` (A.6.3, C39–C42).
    #[must_use]
    #[allow(clippy::too_many_lines)] // One search, kept in the reference's order.
    pub fn path_cost(&self, from: &str, to: &str, t: &TimeValue, params: &PathParams) -> Answer {
        let time = &self.place.time;
        match time.resolve(t) {
            super::time::Resolution::Bounds(_) => {}
            super::time::Resolution::Unknown(why) => return Answer::Unknown(why),
            super::time::Resolution::Unsupported(what) => return Answer::Unsupported(what),
        }
        for name in [from, to] {
            let Some(entity) = time.entities.get(name) else {
                return missing();
            };
            if time.holds(entity.span.from.as_ref(), entity.span.to.as_ref(), t) == Comparison::No {
                return Answer::NotExisting;
            }
        }
        let factor = |category: Option<&str>| {
            category
                .and_then(|category| params.factors.get(category))
                .copied()
                .unwrap_or(1.0)
        };
        // Places: entities other than connections, with the position
        // values of all their tracks at t.
        let none = BTreeSet::new();
        let mut places: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for (name, entity) in self.entities {
            if text(entity, "type") == Some("connection") {
                continue;
            }
            let values: Vec<Value> = self
                .position(name, t, &none)
                .0
                .iter()
                .filter_map(|(_, answer)| match answer {
                    PlaceAnswer::Value { value, .. } if value.frame.is_some() => {
                        serde_json::to_value(value).ok()
                    }
                    _ => None,
                })
                .collect();
            if !values.is_empty() {
                places.insert(name.clone(), values);
            }
        }
        let in_frame = |name: &str, frame: &str| {
            places.get(name).is_some_and(|values| {
                values
                    .iter()
                    .any(|value| text(value, "frame").is_some_and(|f| self.frame_of(f) == frame))
            })
        };
        let point_in = |name: &str, frame: &str| -> Option<Value> {
            for value in places.get(name)? {
                if !has_coordinates(value) {
                    continue;
                }
                let on_chain = text(value, "frame")
                    .and_then(|f| self.frame_chain(f))
                    .is_some_and(|chain| chain.iter().any(|name| name == frame));
                if !on_chain {
                    continue;
                }
                if let Answer::Value { value, .. } = self.convert_place(value, frame, t, &none) {
                    if value.get("radius").is_none() {
                        return Some(value);
                    }
                }
            }
            None
        };
        let members_of = |frame: &str| -> Vec<String> {
            let f = &self.frames[frame];
            if text(f, "frame_kind") == Some("graph") {
                let mut members: Vec<String> = Vec::new();
                let listed = f
                    .get("members")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|member| reference_name(member).to_string());
                let located = places.keys().filter(|name| in_frame(name, frame)).cloned();
                for name in listed.chain(located) {
                    if !members.contains(&name) {
                        members.push(name);
                    }
                }
                members.retain(|name| self.exists(name, t));
                members
            } else {
                places
                    .keys()
                    .filter(|name| in_frame(name, frame) || point_in(name, frame).is_some())
                    .cloned()
                    .collect()
            }
        };
        let endpoints = |reference: &str| -> Vec<String> {
            let name = reference_name(reference);
            if self.frames.contains_key(name) {
                members_of(&self.frame_of(name))
            } else if self.exists(name, t) {
                vec![name.to_string()]
            } else {
                Vec::new()
            }
        };
        let valid = |item: &Value| -> Comparison {
            if item.get("retracted") == Some(&Value::Bool(true))
                || text(item, "stance").unwrap_or("truth") != "truth"
            {
                return Comparison::No;
            }
            let validity = if text(item, "type") == Some("connection") {
                item.get("span").cloned().unwrap_or_else(|| json!({}))
            } else {
                item.clone()
            };
            let span: Span = serde_json::from_value(validity.clone()).unwrap_or_default();
            let recur: Option<Recur> = validity
                .get("recur")
                .and_then(|recur| serde_json::from_value(recur.clone()).ok());
            match recur {
                Some(recur) => {
                    time.holds_recurring(span.from.as_ref(), span.to.as_ref(), t, &recur)
                }
                None => time.holds(span.from.as_ref(), span.to.as_ref(), t),
            }
        };
        let mut edges: Vec<Edge> = Vec::new();
        let add_connection = |origin: &str, item: &Value, via: &str, edges: &mut Vec<Edge>| {
            let holds = valid(item);
            if holds == Comparison::No {
                return;
            }
            let cost = num(item, "cost").and_then(|cost| {
                self.base_cost(
                    cost * factor(text(item, "category")),
                    text(item, "cost_unit"),
                )
            });
            for o in endpoints(origin) {
                for d in endpoints(text(item, "destination").unwrap_or("")) {
                    if o == d {
                        continue;
                    }
                    let edge = Edge {
                        from: o.clone(),
                        to: d.clone(),
                        cost: cost.clone(),
                        certain: holds == Comparison::Yes,
                        approx: item
                            .get("cost_approx")
                            .is_some_and(|approx| approx.as_bool().unwrap_or(!approx.is_null())),
                        indicative: false,
                        via: via.to_string(),
                        frame: None,
                    };
                    let both = text(item, "direction").unwrap_or("both") != "forward";
                    if both {
                        let mut back = edge.clone();
                        back.from.clone_from(&d);
                        back.to.clone_from(&o);
                        edges.push(edge);
                        edges.push(back);
                    } else {
                        edges.push(edge);
                    }
                }
            }
        };
        for (name, entity) in self.entities {
            if text(entity, "type") == Some("connection") {
                add_connection(
                    text(entity, "origin").unwrap_or(""),
                    entity,
                    name,
                    &mut edges,
                );
            }
            for item in entity
                .get("connections")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                add_connection(&format!("[[{name}]]"), item, name, &mut edges);
            }
        }
        for (name, frame) in self.frames {
            if self.frame_of(name) != *name {
                continue;
            }
            for item in frame
                .get("connections")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                add_connection(&format!("[[{name}]]"), item, name, &mut edges);
            }
        }
        for (name, frame) in self.frames {
            if self.frame_of(name) != *name {
                continue;
            }
            let kind = text(frame, "frame_kind");
            if kind == Some("graph") && frame.get("complete").and_then(Value::as_bool) == Some(true)
            {
                let members = members_of(name);
                let cost = num(frame, "edge_cost").and_then(|cost| {
                    self.base_cost(
                        cost * factor(text(frame, "category")),
                        text(frame, "edge_cost_unit"),
                    )
                });
                for a in &members {
                    for b in &members {
                        if a != b {
                            edges.push(Edge {
                                from: a.clone(),
                                to: b.clone(),
                                cost: cost.clone(),
                                certain: true,
                                approx: false,
                                indicative: false,
                                via: name.clone(),
                                frame: Some(name.clone()),
                            });
                        }
                    }
                }
            }
            if let (Some(rate), Some("plane" | "sphere")) = (num(frame, "travel_rate"), kind) {
                let Some(typed) = self.typed_frame(name) else {
                    continue;
                };
                let members: Vec<(String, Value)> = places
                    .keys()
                    .filter_map(|place| point_in(place, name).map(|point| (place.clone(), point)))
                    .collect();
                for (a, pa) in &members {
                    for (b, pb) in &members {
                        if a == b {
                            continue;
                        }
                        let DistanceAnswer::Value { distance, .. } =
                            typed.distance(&point(pa), &point(pb))
                        else {
                            continue;
                        };
                        let cost = self.base_cost(
                            ((distance / rate) * num(frame, "cost_factor").unwrap_or(1.0))
                                * factor(text(frame, "category")),
                            text(frame, "travel_rate_unit"),
                        );
                        edges.push(Edge {
                            from: a.clone(),
                            to: b.clone(),
                            cost,
                            certain: true,
                            approx: false,
                            indicative: frame.get("to_scale").and_then(Value::as_bool)
                                == Some(false),
                            via: name.clone(),
                            frame: Some(name.clone()),
                        });
                    }
                }
            }
        }
        // Pareto label search over simple paths; state = (place, frame of
        // the last leg).
        let start = Label {
            node: from.to_string(),
            frame: None,
            cost: BTreeMap::new(),
            unknown: 0,
            certain: true,
            approx: false,
            indicative: false,
            legs: Vec::new(),
        };
        let mut results: Vec<Label> = Vec::new();
        if from == to {
            results.push(start.clone());
        }
        let mut labels: BTreeMap<(String, Option<String>), Vec<Label>> = BTreeMap::new();
        let mut queue: VecDeque<(Label, Vec<String>)> = VecDeque::new();
        queue.push_back((start, vec![from.to_string()]));
        while let Some((label, seen)) = queue.pop_front() {
            if label.node == to {
                continue;
            }
            for edge in &edges {
                if edge.from != label.node || seen.contains(&edge.to) {
                    continue;
                }
                let mut cost = label.cost.clone();
                let mut unknown = label.unknown;
                let mut add = |part: Option<(String, f64)>| match part {
                    None => unknown += 1,
                    Some((dimension, value)) => *cost.entry(dimension).or_insert(0.0) += value,
                };
                if let (Some(last), Some(next)) = (&label.frame, &edge.frame) {
                    if last != next {
                        let junction = self.entities.get(&label.node);
                        if let Some(transfer) = junction
                            .and_then(|junction| num(junction, "transfer_cost"))
                            .filter(|transfer| *transfer != 0.0)
                        {
                            let unit =
                                junction.and_then(|junction| text(junction, "transfer_cost_unit"));
                            add(Some(
                                self.base_cost(transfer, unit)
                                    .unwrap_or_else(|| ("unknown".to_string(), 0.0)),
                            ));
                        }
                    }
                }
                add(edge.cost.clone());
                let mut legs = label.legs.clone();
                legs.push((edge.from.clone(), edge.to.clone(), edge.via.clone()));
                let next = Label {
                    node: edge.to.clone(),
                    frame: edge.frame.clone(),
                    cost,
                    unknown,
                    certain: label.certain && edge.certain,
                    approx: label.approx || edge.approx,
                    indicative: label.indicative || edge.indicative,
                    legs,
                };
                if results.iter().any(|result| {
                    result.better(&next) || (result.dominates(&next) && next.dominates(result))
                }) {
                    continue;
                }
                let key = (next.node.clone(), next.frame.clone());
                let here = labels.get(&key).cloned().unwrap_or_default();
                if here.iter().any(|other| {
                    other.better(&next)
                        || (other.dominates(&next)
                            && next.dominates(other)
                            && other.key() <= next.key())
                }) {
                    continue;
                }
                let mut kept: Vec<Label> = here
                    .into_iter()
                    .filter(|other| !next.better(other))
                    .collect();
                kept.push(next.clone());
                labels.insert(key, kept);
                if next.node == to {
                    results.retain(|result| !next.better(result));
                    results.push(next);
                } else {
                    let mut seen = seen.clone();
                    seen.push(next.node.clone());
                    queue.push_back((next, seen));
                }
            }
        }
        if results.is_empty() {
            return Answer::No;
        }
        results.sort_by(|a, b| {
            b.certain
                .cmp(&a.certain)
                .then(a.unknown.cmp(&b.unknown))
                .then_with(|| a.key().cmp(&b.key()))
        });
        let paths: Vec<Value> = results.iter().map(Label::to_value).collect();
        if results.iter().any(|result| result.certain) {
            Answer::value(json!({"paths": paths}))
        } else {
            Answer::Possibly(
                paths
                    .into_iter()
                    .map(|path| (json!({"paths": [path]}), "validity".to_string()))
                    .collect(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_keep_possibly_reasons_and_mark_values() {
        let value = |x: i32| Answer::Value {
            value: json!({"x": x}),
            approximate: false,
            indicative: false,
        };
        let possibly = Answer::Possibly(vec![(json!({"x": 2}), "conflict".to_string())]);
        assert_eq!(
            combine_readings(vec![Some(value(1)), Some(possibly), None]),
            Some(Answer::Possibly(vec![
                (json!({"x": 1}), "correlation".to_string()),
                (json!({"x": 2}), "conflict".to_string()),
            ]))
        );
        assert_eq!(combine_readings(vec![None, None]), None);
        assert_eq!(
            combine_readings(vec![Some(value(1)), Some(value(1))]),
            Some(value(1))
        );
        assert_eq!(
            combine_readings(vec![Some(missing()), Some(Answer::NotExisting)]),
            Some(missing())
        );
    }
}
