//! Correlations between timelines (algorithms A.5): converting values and
//! durations through affine, anchor and unknown pieces.

use super::js;
use super::time::{
    holds_bounds, Bounds, Calendar, Comparison, Entity, Era, Resolution, TimeContext, TimeValue,
    Timeline,
};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use std::collections::BTreeMap;

/// The side of a correlation a piece's window is written on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    #[default]
    A,
    B,
}

/// How a piece maps values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mapping {
    Affine,
    Anchors,
    Unknown,
}

/// How anchors interpolate between two anchor points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Interpolate {
    #[default]
    Monotonic,
    Linear,
}

/// One piece of a correlation (spec 5.9).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Piece {
    pub key: String,
    #[serde(default)]
    pub on: Side,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<TimeValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<TimeValue>,
    pub mapping: Mapping,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default)]
    pub interpolate: Interpolate,
}

/// One anchor pair: the same moment on `a` and on `b`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Anchor {
    pub a: f64,
    pub b: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// A correlation between timelines `a` and `b`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Correlation {
    pub a: String,
    pub b: String,
    #[serde(default)]
    pub pieces: Vec<Piece>,
    /// Anchors with a `scope` belong to the piece of that key; the others
    /// to every anchor piece.
    #[serde(default)]
    pub anchors: Vec<Anchor>,
}

/// Converted bounds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Converted {
    #[serde(serialize_with = "js::number")]
    pub lo: f64,
    #[serde(serialize_with = "js::number")]
    pub hi: f64,
    #[serde(serialize_with = "js::optional_number")]
    pub core: Option<f64>,
}

/// An answer of spec 7.2: a value, several readings, or unknown.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer<T> {
    Value { value: T, approximate: bool },
    Possibly { readings: Vec<Reading<T>> },
    Unknown { why: String },
}

/// One reading of a `possibly` answer: the piece it came from and its own
/// answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading<T> {
    pub piece: String,
    pub answer: Answer<T>,
}

impl<T> Answer<T> {
    fn unknown(why: impl Into<String>) -> Self {
        Self::Unknown { why: why.into() }
    }
}

/// A duration as an answer value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Duration(pub f64);

impl Serialize for Duration {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        js::serialize_number(self.0, serializer)
    }
}

fn serialize_answer_entries<T: Serialize, M: SerializeMap>(
    answer: &Answer<T>,
    map: &mut M,
) -> Result<(), M::Error> {
    match answer {
        Answer::Value { value, approximate } => {
            map.serialize_entry("status", "value")?;
            map.serialize_entry("value", value)?;
            map.serialize_entry("approximate", approximate)?;
        }
        Answer::Possibly { readings } => {
            map.serialize_entry("status", "possibly")?;
            map.serialize_entry("readings", readings)?;
        }
        Answer::Unknown { why } => {
            map.serialize_entry("status", "unknown")?;
            map.serialize_entry("why", why)?;
        }
    }
    Ok(())
}

impl<T: Serialize> Serialize for Answer<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        serialize_answer_entries(self, &mut map)?;
        map.end()
    }
}

impl<T: Serialize> Serialize for Reading<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("piece", &self.piece)?;
        serialize_answer_entries(&self.answer, &mut map)?;
        map.end()
    }
}

/// The timelines, calendars, eras (per timeline) and correlations a
/// conversion can use.
#[derive(Debug, Clone, Copy)]
pub struct TimeWorld<'a> {
    pub timelines: &'a BTreeMap<String, Timeline>,
    pub calendars: &'a BTreeMap<String, Calendar>,
    pub eras: &'a BTreeMap<String, BTreeMap<String, Era>>,
    pub correlations: &'a [Correlation],
    /// Notes relative values may name.
    pub entities: &'a BTreeMap<String, Entity>,
}

static NO_ERAS: BTreeMap<String, Era> = BTreeMap::new();

/// A correlation in the direction of a conversion.
struct Directed<'a> {
    correlation: std::borrow::Cow<'a, Correlation>,
    /// `a = X, b = Y`.
    forward: bool,
}

impl<'a> TimeWorld<'a> {
    /// The context of one timeline; `None` when the timeline is unknown.
    #[must_use]
    pub fn context(&self, timeline: &str) -> Option<TimeContext<'a>> {
        let (code, timeline_rules) = self.timelines.get_key_value(timeline)?;
        Some(TimeContext {
            timeline: timeline_rules,
            code,
            calendars: self.calendars,
            eras: self.eras.get(timeline).unwrap_or(&NO_ERAS),
            entities: self.entities,
        })
    }

    /// `convert(v, X, Y)` (A.5).
    #[must_use]
    pub fn convert(&self, value: &TimeValue, from: &str, to: &str) -> Answer<Converted> {
        let Some(context) = self.context(from) else {
            return Answer::unknown("missing");
        };
        let bounds = match context.resolve(value) {
            Resolution::Bounds(bounds) => bounds,
            Resolution::Unknown(why) | Resolution::Unsupported(why) => return Answer::unknown(why),
        };
        if from == to {
            return Answer::Value {
                value: Converted {
                    lo: bounds.lo,
                    hi: bounds.hi,
                    core: bounds.core,
                },
                approximate: bounds.approximate,
            };
        }
        let Some(directed) = self.correlation(from, to) else {
            return Answer::unknown("missing");
        };
        self.answer(&directed, &bounds, from, to, |piece| {
            convert_through(piece, &directed, &bounds)
        })
    }

    /// `duration(d, at, X, Y)` (A.5).
    #[must_use]
    pub fn duration(
        &self,
        duration: f64,
        at: &TimeValue,
        from: &str,
        to: &str,
    ) -> Answer<Duration> {
        let Some(context) = self.context(from) else {
            return Answer::unknown("missing");
        };
        let bounds = match context.resolve(at) {
            Resolution::Bounds(bounds) => bounds,
            Resolution::Unknown(why) | Resolution::Unsupported(why) => return Answer::unknown(why),
        };
        if from == to {
            return Answer::Value {
                value: Duration(duration),
                approximate: false,
            };
        }
        let Some(directed) = self.correlation(from, to) else {
            return Answer::unknown("missing");
        };
        let forward = directed.forward;
        self.answer(&directed, &bounds, from, to, |piece| match piece.mapping {
            Mapping::Affine => match piece.rate {
                Some(rate) => Answer::Value {
                    value: Duration(if forward {
                        rate.abs() * duration
                    } else {
                        duration / rate.abs()
                    }),
                    approximate: false,
                },
                None => Answer::unknown(piece.rate_why.as_deref().unwrap_or("missing")),
            },
            Mapping::Anchors => Answer::unknown("missing"),
            Mapping::Unknown => Answer::unknown(piece.why.as_deref().unwrap_or("missing")),
        })
    }

    /// Selects pieces (A.5 step 4) and assembles the answer (step 5).
    fn answer<T>(
        &self,
        directed: &Directed<'_>,
        bounds: &Bounds,
        from: &str,
        to: &str,
        convert: impl Fn(&Piece) -> Answer<T>,
    ) -> Answer<T> {
        let mut selected: Vec<(&Piece, Comparison)> = Vec::new();
        let mut unmappable: Vec<&Piece> = Vec::new();
        for piece in &directed.correlation.pieces {
            match self.window(piece, directed, from, to) {
                Some((start, end)) => match holds_bounds(&start, &end, bounds) {
                    answer @ (Comparison::Yes | Comparison::Possibly) => {
                        selected.push((piece, answer));
                    }
                    Comparison::No | Comparison::Unknown(_) | Comparison::Unsupported(_) => {}
                },
                None => unmappable.push(piece),
            }
        }
        if selected.is_empty() {
            match unmappable.as_slice() {
                [] => {}
                [piece] => selected.push((piece, Comparison::Yes)),
                pieces => {
                    selected.extend(pieces.iter().map(|piece| (*piece, Comparison::Possibly)));
                }
            }
        }
        match selected.as_slice() {
            [] => Answer::unknown("missing"),
            [(piece, Comparison::Yes)] => convert(piece),
            pieces => Answer::Possibly {
                readings: pieces
                    .iter()
                    .map(|(piece, _)| Reading {
                        piece: piece.key.clone(),
                        answer: convert(piece),
                    })
                    .collect(),
            },
        }
    }

    /// The correlation between X and Y in either direction, else the one a
    /// `derived_from` timeline contributes.
    fn correlation(&self, from: &str, to: &str) -> Option<Directed<'a>> {
        for correlation in self.correlations {
            if correlation.a == from && correlation.b == to {
                return Some(Directed {
                    correlation: std::borrow::Cow::Borrowed(correlation),
                    forward: true,
                });
            }
            if correlation.a == to && correlation.b == from {
                return Some(Directed {
                    correlation: std::borrow::Cow::Borrowed(correlation),
                    forward: false,
                });
            }
        }
        let derived = |parent: &str, child: &str| {
            let timeline = self.timelines.get(child)?;
            (timeline.derived_from.as_deref() == Some(parent)).then(|| Correlation {
                a: parent.to_string(),
                b: child.to_string(),
                pieces: vec![Piece {
                    key: "derived_from".to_string(),
                    on: Side::A,
                    from: None,
                    to: None,
                    mapping: Mapping::Affine,
                    rate: Some(timeline.rate.unwrap_or(1.0)),
                    offset: Some(timeline.offset.unwrap_or(0.0)),
                    rate_why: None,
                    offset_why: None,
                    why: None,
                    interpolate: Interpolate::Monotonic,
                }],
                anchors: Vec::new(),
            })
        };
        if let Some(correlation) = derived(from, to) {
            return Some(Directed {
                correlation: std::borrow::Cow::Owned(correlation),
                forward: true,
            });
        }
        derived(to, from).map(|correlation| Directed {
            correlation: std::borrow::Cow::Owned(correlation),
            forward: false,
        })
    }

    /// A piece's window on X, or `None` when it is written on Y and cannot
    /// be mapped to X. A piece without `from` and `to` holds everywhere.
    fn window(
        &self,
        piece: &Piece,
        directed: &Directed<'_>,
        from: &str,
        to: &str,
    ) -> Option<(Bounds, Bounds)> {
        let on_x = (piece.on == Side::A) == directed.forward;
        let everywhere = piece.from.is_none() && piece.to.is_none();
        if on_x || everywhere {
            let context = self.context(from)?;
            return Some(context.window(piece.from.as_ref(), piece.to.as_ref()));
        }
        let context = self.context(to)?;
        let (start, end) = context.window(piece.from.as_ref(), piece.to.as_ref());
        let inverse = inverse_map(piece, directed)?;
        let map = |bounds: Bounds| {
            let (lo, hi) = (inverse(bounds.lo), inverse(bounds.hi));
            Bounds {
                lo: lo.min(hi),
                hi: lo.max(hi),
                ..bounds
            }
        };
        Some((map(start), map(end)))
    }
}

/// The inverse of a piece's directed map (Y to X), when it has one.
fn inverse_map(piece: &Piece, directed: &Directed<'_>) -> Option<Box<dyn Fn(f64) -> f64>> {
    match piece.mapping {
        Mapping::Affine => {
            let (rate, offset) = (piece.rate?, piece.offset?);
            Some(if directed.forward {
                Box::new(move |y| (y - offset) / rate)
            } else {
                Box::new(move |x| rate * x + offset)
            })
        }
        Mapping::Anchors => {
            let pairs = anchor_pairs(piece, directed);
            let (&(x_f, y_f), &(x_l, y_l)) = (pairs.first()?, pairs.last()?);
            #[allow(clippy::float_cmp)] // Two equal anchors cannot define a line.
            if y_l == y_f {
                return None;
            }
            Some(Box::new(move |y| {
                x_f + ((y - y_f) * (x_l - x_f)) / (y_l - y_f)
            }))
        }
        Mapping::Unknown => None,
    }
}

/// The piece's anchors as (x, y) pairs in the conversion's direction,
/// sorted by x.
fn anchor_pairs(piece: &Piece, directed: &Directed<'_>) -> Vec<(f64, f64)> {
    let mut pairs = directed
        .correlation
        .anchors
        .iter()
        .filter(|anchor| {
            anchor
                .scope
                .as_deref()
                .is_none_or(|scope| scope == piece.key)
        })
        .map(|anchor| {
            if directed.forward {
                (anchor.a, anchor.b)
            } else {
                (anchor.b, anchor.a)
            }
        })
        .collect::<Vec<_>>();
    pairs.sort_by(|left, right| left.0.total_cmp(&right.0));
    pairs
}

/// Converting bounds through one piece (A.5).
fn convert_through(piece: &Piece, directed: &Directed<'_>, bounds: &Bounds) -> Answer<Converted> {
    match piece.mapping {
        Mapping::Affine => {
            let (Some(rate), Some(offset)) = (piece.rate, piece.offset) else {
                let why = piece
                    .rate_why
                    .as_deref()
                    .or(piece.offset_why.as_deref())
                    .unwrap_or("missing");
                return Answer::unknown(why);
            };
            let map = |value: f64| {
                if directed.forward {
                    rate * value + offset
                } else {
                    (value - offset) / rate
                }
            };
            let (mut lo, mut hi) = (map(bounds.lo), map(bounds.hi));
            if rate < 0.0 {
                std::mem::swap(&mut lo, &mut hi);
            }
            Answer::Value {
                value: Converted {
                    lo,
                    hi,
                    core: bounds.core.map(map),
                },
                approximate: bounds.approximate,
            }
        }
        Mapping::Anchors => {
            let pairs = anchor_pairs(piece, directed);
            let (Some(low), Some(high)) = (
                anchor_image(&pairs, piece.interpolate, bounds.lo),
                anchor_image(&pairs, piece.interpolate, bounds.hi),
            ) else {
                return Answer::unknown("missing");
            };
            let core = bounds
                .core
                .and_then(|core| anchor_image(&pairs, piece.interpolate, core));
            let between = low.between || high.between || core.is_some_and(|core| core.between);
            Answer::Value {
                value: Converted {
                    lo: low.lo.min(high.lo),
                    hi: low.hi.max(high.hi),
                    core: core.map(|core| core.core),
                },
                approximate: bounds.approximate || between,
            }
        }
        Mapping::Unknown => Answer::unknown(piece.why.as_deref().unwrap_or("missing")),
    }
}

/// A point converted through anchors.
#[derive(Debug, Clone, Copy)]
struct AnchorImage {
    lo: f64,
    hi: f64,
    core: f64,
    /// The point fell strictly between two anchors.
    between: bool,
}

/// Converts one point through sorted anchor pairs; `None` when it lies
/// outside them (no extrapolation) or is infinite.
fn anchor_image(pairs: &[(f64, f64)], interpolate: Interpolate, x: f64) -> Option<AnchorImage> {
    let (&(x_first, _), &(x_last, _)) = (pairs.first()?, pairs.last()?);
    if !x.is_finite() || x < x_first || x > x_last {
        return None;
    }
    #[allow(clippy::float_cmp)] // An anchor's exact x maps to its exact y.
    if let Some(&(_, y)) = pairs.iter().find(|(anchor_x, _)| *anchor_x == x) {
        return Some(AnchorImage {
            lo: y,
            hi: y,
            core: y,
            between: false,
        });
    }
    let index = pairs
        .windows(2)
        .position(|pair| pair[0].0 < x && x < pair[1].0)?;
    let ((x_i, y_i), (x_next, y_next)) = (pairs[index], pairs[index + 1]);
    Some(match interpolate {
        Interpolate::Monotonic => AnchorImage {
            lo: y_i.min(y_next),
            hi: y_i.max(y_next),
            core: (y_i + y_next) / 2.0,
            between: true,
        },
        Interpolate::Linear => {
            let y = y_i + ((x - x_i) * (y_next - y_i)) / (x_next - x_i);
            AnchorImage {
                lo: y,
                hi: y,
                core: y,
                between: true,
            }
        }
    })
}
