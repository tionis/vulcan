//! Time values: precision and unit lengths (algorithms A.1), calendars
//! (A.2), resolution to bounds (A.3) and comparison (A.4).

use super::js;

mod branch;
mod cycle;
mod order;
mod table;
pub(crate) use branch::Line;
pub use branch::{Branch, BranchOverride, Existence};
pub use cycle::{Intercalary, LeapRule, Month};
use regex::Regex;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;
pub use table::{Epoch, YearLength};

/// A precision code (A.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Precision {
    A,
    Month,
    D,
    H,
    Min,
    /// Seconds: a plain length only, never calendar arithmetic.
    S,
    /// A code the table does not have: length 1, no calendar arithmetic
    /// (C57).
    #[serde(other)]
    Unknown,
}

impl Precision {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::Month => "month",
            Self::D => "d",
            Self::H => "h",
            Self::Min => "min",
            Self::S => "s",
            Self::Unknown => "unknown",
        }
    }
}

/// The seconds of a unit code in the table of A.1.2, or `None` for abstract
/// units and `ordinal`.
fn seconds(code: &str) -> Option<f64> {
    Some(match code {
        "a" => 31_557_600.0,
        "month" => 2_629_800.0,
        "d" => 86_400.0,
        "h" => 3_600.0,
        "min" => 60.0,
        "s" => 1.0,
        _ => return None,
    })
}

/// `length(p, u)` (A.1.2): the length of precision `p` in timeline units `u`.
fn length(precision: Option<Precision>, unit: &str) -> f64 {
    let Some(precision) = precision else {
        return 1.0;
    };
    if precision.code() == unit {
        return 1.0;
    }
    match (seconds(precision.code()), seconds(unit)) {
        (Some(p), Some(u)) => p / u,
        _ => 1.0,
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if passes a reference.
fn is_false(value: &bool) -> bool {
    !*value
}

/// Which edge of an era a value means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EraEdge {
    Start,
    End,
    #[default]
    Within,
}

/// A time value (spec 5.4). Keys the computations do not read, such as
/// `display`, are ignored. `calendar` names a calendar of the context.
/// A `kind` the algorithms do not know is kept as [`TimeValue::Unsupported`]
/// and answered `{unsupported: <kind>}` (A.10, C58–C59).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(remote = "Self", tag = "kind", rename_all = "snake_case")]
pub enum TimeValue {
    Exact {
        #[serde(serialize_with = "js::number")]
        t: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        precision: Option<Precision>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        calendar: Option<String>,
    },
    Approx {
        #[serde(serialize_with = "js::number")]
        t: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pm: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        precision: Option<Precision>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        calendar: Option<String>,
    },
    Range {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sort: Option<f64>,
        #[serde(default, skip_serializing_if = "is_false")]
        approx: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        precision: Option<Precision>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        calendar: Option<String>,
    },
    Era {
        era: String,
        #[serde(default)]
        edge: EraEdge,
    },
    Open,
    Unknown {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
    },
    /// A value relative to another note's span (A.3.2).
    Relative {
        /// A reference to the note: `[[Name]]` or `[[Name|shown]]`.
        #[serde(rename = "ref")]
        reference: String,
        rel: Rel,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset_unit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset_calendar: Option<String>,
    },
    /// A kind these algorithms do not know, read so that it can be answered
    /// unsupported instead of refused.
    #[serde(skip)]
    Unsupported {
        kind: String,
    },
}

/// The kinds of spec 5.4.
const TIME_KINDS: &[&str] = &[
    "exact", "approx", "range", "era", "open", "unknown", "relative",
];

impl Serialize for TimeValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unsupported { kind } => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("kind", kind)?;
                map.end()
            }
            known => Self::serialize(known, serializer),
        }
    }
}

impl<'de> Deserialize<'de> for TimeValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value.get("kind").and_then(serde_json::Value::as_str) {
            Some(kind) if !TIME_KINDS.contains(&kind) => Ok(Self::Unsupported {
                kind: kind.to_string(),
            }),
            _ => Self::deserialize(value).map_err(serde::de::Error::custom),
        }
    }
}

/// How a relative value relates to its note's span (A.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rel {
    StartOf,
    EndOf,
    Before,
    After,
    At,
    During,
}

/// A note a relative value may name: its type, span and timeline (absent:
/// the value's timeline).
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct Entity {
    /// The note's type; empty when not given.
    #[serde(rename = "type", default)]
    pub type_name: String,
    #[serde(default)]
    pub span: Span,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<String>,
    /// The world it belongs to, a reference (for default frames).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placements: Vec<super::position::Placement>,
    /// Outlines and lines (spec 6.8, C72): placement-shaped items with
    /// `shape`, `points` and `label`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub geometry: Vec<super::position::Placement>,
}

/// Types whose missing end is `open` (spec 12 `existence_default_end`).
pub(crate) const OPEN_END_TYPES: &[&str] = &["location", "faction", "frame", "map", "connection"];
/// The type whose missing end is its start (C17, C79).
pub(crate) const EVENT_TYPE: &str = "event";

/// The name a reference names: the part before any `|`, without brackets.
pub(crate) fn reference_name(reference: &str) -> &str {
    let inner = reference
        .trim()
        .strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
        .unwrap_or(reference);
    inner.split('|').next().unwrap_or(inner).trim()
}

/// `year_zero` of a linear calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum YearZero {
    #[default]
    Yes,
    No,
    Unknown,
}

impl<'de> Deserialize<'de> for YearZero {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Flag(bool),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Flag(true) => Ok(Self::Yes),
            Raw::Flag(false) => Ok(Self::No),
            Raw::Text(text) if text == "unknown" => Ok(Self::Unknown),
            Raw::Text(text) => Err(serde::de::Error::custom(format!(
                "year_zero must be true, false or \"unknown\", not {text:?}"
            ))),
        }
    }
}

impl Serialize for YearZero {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Yes => serializer.serialize_bool(true),
            Self::No => serializer.serialize_bool(false),
            Self::Unknown => serializer.serialize_str("unknown"),
        }
    }
}

/// A calendar's rules (spec 5.3): its `model` and the keys of that model.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct Calendar {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approx_prefix: Option<String>,
    /// Absent reads as `true` for linear years (`year_zero()`); an
    /// `era_prefixed` calendar counts from 0 only when it is `true` (C54).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year_zero: Option<YearZero>,
    #[serde(default)]
    pub epoch: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_positive: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_negative: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_zero: Option<String>,
    /// Further approximate prefixes, parsed but never written (C16).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approx_prefixes: Vec<String>,
    /// Prefixes of a range with only `max` (C16); the first is written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub max_prefixes: Vec<String>,
    /// Prefixes of a range with only `min` (C16); the first is written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub min_prefixes: Vec<String>,
    /// Range separators (C16), by default `" – "` and `"–"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_separators: Option<Vec<String>>,
    /// `cycle`: the months (A.2.5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub months: Vec<Month>,
    /// `cycle`: intercalary periods.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub intercalary: Vec<Intercalary>,
    /// `cycle`: leap rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leap: Vec<LeapRule>,
    /// `cycle`: the length of a common year, a check only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_per_year: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_day: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_month: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_intercalary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_intercalary_day: Option<String>,
    /// `table`: the lengths of listed years (A.2.6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub year_lengths: Vec<YearLength>,
    /// `table`: the length of a year not listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicted_length: Option<f64>,
    /// `table`: the uncertainty of a predicted length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicted_pm: Option<f64>,
    /// `era_prefixed`: the eras (A.2.7).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub epochs: Vec<Epoch>,
}

/// Which bound a bound prefix gives (C16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bound {
    Min,
    Max,
}

/// The lower and upper value and the precision of a parsed point.
fn point_bounds(value: &TimeValue) -> (f64, f64, Option<Precision>) {
    match value {
        TimeValue::Exact { t, precision, .. } | TimeValue::Approx { t, precision, .. } => {
            (*t, *t, *precision)
        }
        TimeValue::Range {
            min,
            max,
            precision,
            ..
        } => (
            min.unwrap_or(f64::NEG_INFINITY),
            max.unwrap_or(f64::INFINITY),
            *precision,
        ),
        _ => (f64::NAN, f64::NAN, None),
    }
}

fn strip_first<'a>(display: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes
        .iter()
        .filter(|prefix| !prefix.is_empty())
        .find_map(|prefix| display.strip_prefix(prefix))
}

/// Why a display could not be parsed (A.2). [`CalendarError::code`] is the
/// diagnostic code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarError {
    Syntax,
    Range,
    NotConvertible,
    UnsupportedModel,
}

impl CalendarError {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Syntax => "calendar.syntax",
            Self::Range => "calendar.range",
            Self::NotConvertible => "calendar.notConvertible",
            Self::UnsupportedModel => "calendar.unsupportedModel",
        }
    }
}

impl fmt::Display for CalendarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for CalendarError {}

impl Calendar {
    /// `parse(display)` (A.2): a time value carrying `t` (or `min`/`max`)
    /// and `precision`.
    ///
    /// # Errors
    ///
    /// Returns the [`CalendarError`] the algorithms name.
    pub fn parse(&self, display: &str) -> Result<TimeValue, CalendarError> {
        match self.model.as_str() {
            "none" => return Err(CalendarError::NotConvertible),
            "gregorian" | "linear" | "cycle" | "table" | "era_prefixed" => {}
            _ => return Err(CalendarError::UnsupportedModel),
        }
        // A bound prefix, then an approximate prefix (A.2.1, C16).
        let mut rest = display;
        let max_prefixes: Vec<&str> = self.max_prefixes.iter().map(String::as_str).collect();
        let min_prefixes: Vec<&str> = self.min_prefixes.iter().map(String::as_str).collect();
        let bound = if let Some(stripped) = strip_first(rest, &max_prefixes) {
            rest = stripped;
            Some(Bound::Max)
        } else if let Some(stripped) = strip_first(rest, &min_prefixes) {
            rest = stripped;
            Some(Bound::Min)
        } else {
            None
        };
        let approx_prefixes: Vec<&str> = self
            .approx_prefix
            .iter()
            .chain(&self.approx_prefixes)
            .map(String::as_str)
            .collect();
        let approx = match strip_first(rest, &approx_prefixes) {
            Some(stripped) => {
                rest = stripped;
                true
            }
            None => false,
        };
        if let Some(bound) = bound {
            let (lower, upper, precision) = point_bounds(&self.parse_point(rest)?);
            let (min, max) = match bound {
                Bound::Min => (Some(lower), None),
                Bound::Max => (None, Some(upper)),
            };
            return Ok(TimeValue::Range {
                min,
                max,
                sort: None,
                approx,
                precision,
                calendar: None,
            });
        }
        if let Some((left, right)) = self.split_range(rest) {
            let right_value = self.parse_point(right)?;
            let left = self.complete_left(left, right);
            let (min, _, precision) = point_bounds(&self.parse_point(&left)?);
            let (_, max, _) = point_bounds(&right_value);
            if min > max {
                return Err(CalendarError::Range);
            }
            return Ok(TimeValue::Range {
                min: Some(min),
                max: Some(max),
                sort: None,
                approx,
                precision,
                calendar: None,
            });
        }
        Ok(match self.parse_point(rest)? {
            TimeValue::Exact {
                t,
                precision,
                calendar,
            } if approx => TimeValue::Approx {
                t,
                pm: None,
                precision,
                calendar,
            },
            TimeValue::Range {
                min,
                max,
                sort,
                precision,
                calendar,
                ..
            } if approx => TimeValue::Range {
                min,
                max,
                sort,
                approx: true,
                precision,
                calendar,
            },
            value => value,
        })
    }

    /// One point without prefixes.
    fn parse_point(&self, body: &str) -> Result<TimeValue, CalendarError> {
        match self.model.as_str() {
            "gregorian" => {
                let (t, precision) = gregorian::parse(body)?;
                Ok(point_value(false, t, precision))
            }
            "cycle" => self.parse_cycle(body),
            "table" => self.parse_table(body),
            "era_prefixed" => self.parse_era_prefixed(body),
            _ => self.parse_linear(false, body),
        }
    }

    /// Splits at the first range separator that occurs (C16).
    fn split_range<'d>(&self, display: &'d str) -> Option<(&'d str, &'d str)> {
        const DEFAULT: [&str; 2] = [" – ", "–"];
        let separators: Vec<&str> = match &self.range_separators {
            Some(separators) => separators.iter().map(String::as_str).collect(),
            None => DEFAULT.to_vec(),
        };
        separators
            .into_iter()
            .filter(|separator| !separator.is_empty())
            .find_map(|separator| display.split_once(separator))
    }

    /// Under `linear`, a left side of bare digits takes the right side's
    /// form (`450–570 n. A.`).
    fn complete_left(&self, left: &str, right: &str) -> String {
        let bare = !left.is_empty() && left.bytes().all(|byte| byte.is_ascii_digit());
        if self.model != "linear" || !bare {
            return left.to_string();
        }
        for format in [self.positive_format(), self.negative_format()] {
            if matches!(match_year(format, right), Ok(Some(_))) {
                return format.replacen("{y}", left, 1);
            }
        }
        left.to_string()
    }

    /// `format(value)` (A.2): the display, or `None` when none can be
    /// written.
    #[must_use]
    pub fn format(&self, value: &TimeValue) -> Option<String> {
        let default_precision = match self.model.as_str() {
            "gregorian" | "cycle" | "table" => Precision::D,
            "linear" | "era_prefixed" => Precision::A,
            _ => return None,
        };
        let prefix = self.approx_prefix.as_deref().unwrap_or("");
        match value {
            TimeValue::Exact { t, precision, .. } => {
                self.point(*t, precision.unwrap_or(default_precision))
            }
            TimeValue::Approx { t, precision, .. } => self
                .point(*t, precision.unwrap_or(default_precision))
                .map(|point| format!("{prefix}{point}")),
            TimeValue::Range {
                min,
                max,
                approx,
                precision,
                ..
            } => {
                let precision = precision.unwrap_or(default_precision);
                let approx = if *approx { prefix } else { "" };
                match (min, max) {
                    (Some(min), Some(max)) => Some(format!(
                        "{approx}{} – {}",
                        self.point(*min, precision)?,
                        self.point(*max, precision)?
                    )),
                    (None, Some(bound)) | (Some(bound), None) => {
                        let prefixes = if max.is_some() {
                            &self.max_prefixes
                        } else {
                            &self.min_prefixes
                        };
                        let bound_prefix = prefixes.first()?;
                        Some(format!(
                            "{bound_prefix}{approx}{}",
                            self.point(*bound, precision)?
                        ))
                    }
                    (None, None) => None,
                }
            }
            _ => None,
        }
    }

    fn point(&self, t: f64, precision: Precision) -> Option<String> {
        match self.model.as_str() {
            "gregorian" => gregorian::format(t, precision),
            "linear" => self.format_linear(t, precision),
            "cycle" => self.format_cycle(t, precision),
            "table" => self.format_table(t, precision),
            "era_prefixed" => self.format_era_prefixed(t, precision),
            _ => None,
        }
    }

    /// `year_zero` of the linear years: `true` when absent.
    #[must_use]
    pub fn year_zero(&self) -> YearZero {
        self.year_zero.unwrap_or_default()
    }

    fn positive_format(&self) -> &str {
        self.format_positive.as_deref().unwrap_or("{y}")
    }

    fn negative_format(&self) -> &str {
        self.format_negative.as_deref().unwrap_or("-{y}")
    }

    fn zero_format(&self) -> Option<String> {
        match (&self.format_zero, self.year_zero()) {
            (Some(zero), _) => Some(zero.clone()),
            (None, YearZero::No) => None,
            (None, _) => Some(self.positive_format().replacen("{y}", "0", 1)),
        }
    }

    fn parse_linear(&self, approx: bool, body: &str) -> Result<TimeValue, CalendarError> {
        let epoch = self.epoch;
        let zero = || match self.year_zero() {
            YearZero::No => Err(CalendarError::Range),
            YearZero::Yes | YearZero::Unknown => Ok(point_value(approx, epoch, Precision::A)),
        };
        if self.zero_format().as_deref() == Some(body) {
            return zero();
        }
        if let Some(n) = match_year(self.positive_format(), body)? {
            if n == 0 {
                return zero();
            }
            return Ok(point_value(approx, epoch + year_number(n), Precision::A));
        }
        if let Some(n) = match_year(self.negative_format(), body)? {
            if n == 0 {
                return Err(CalendarError::Range);
            }
            let n = year_number(n);
            return Ok(match self.year_zero() {
                YearZero::Yes => point_value(approx, epoch - n, Precision::A),
                YearZero::No => point_value(approx, epoch - n + 1.0, Precision::A),
                YearZero::Unknown => TimeValue::Range {
                    min: Some(epoch - n),
                    max: Some(epoch - n + 1.0),
                    sort: None,
                    approx,
                    precision: Some(Precision::A),
                    calendar: None,
                },
            });
        }
        Err(CalendarError::Syntax)
    }

    fn format_linear(&self, t: f64, precision: Precision) -> Option<String> {
        if precision != Precision::A || !t.is_finite() {
            return None;
        }
        let k = t.floor() - self.epoch;
        let write = |format: &str, n: f64| format.replacen("{y}", &whole_number(n), 1);
        Some(if k > 0.0 {
            write(self.positive_format(), k)
        } else if k == 0.0 {
            match (self.year_zero(), self.zero_format()) {
                (YearZero::No, _) => write(self.negative_format(), 1.0),
                (_, Some(zero)) => zero,
                (_, None) => write(self.positive_format(), 0.0),
            }
        } else if self.year_zero() == YearZero::No {
            write(self.negative_format(), 1.0 - k)
        } else {
            write(self.negative_format(), -k)
        })
    }
}

fn point_value(approx: bool, t: f64, precision: Precision) -> TimeValue {
    if approx {
        TimeValue::Approx {
            t,
            pm: None,
            precision: Some(precision),
            calendar: None,
        }
    } else {
        TimeValue::Exact {
            t,
            precision: Some(precision),
            calendar: None,
        }
    }
}

#[allow(clippy::cast_precision_loss)] // Year numbers are far below 2^53.
fn year_number(n: u64) -> f64 {
    n as f64
}

/// A whole number written without a fraction.
fn whole_number(n: f64) -> String {
    format!("{n:.0}")
}

/// Matches `body` against a format with one `{y}`; the year number, `None`
/// when the format does not match.
fn match_year(format: &str, body: &str) -> Result<Option<u64>, CalendarError> {
    let Some((before, after)) = format.split_once("{y}") else {
        return Ok(None);
    };
    let Some(digits) = body
        .strip_prefix(before)
        .and_then(|rest| rest.strip_suffix(after))
    else {
        return Ok(None);
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(None);
    }
    digits
        .parse::<u64>()
        .map(Some)
        .map_err(|_| CalendarError::Range)
}

/// The proleptic Gregorian calendar with astronomical year numbering on
/// year-unit timelines (A.2.3).
mod gregorian {
    use super::{CalendarError, LazyLock, Precision, Regex};
    use std::fmt::Write as _;

    static FORM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(-?\d{4,})(?:-(\d{2})(?:-(\d{2})(?:T(\d{2})(?::(\d{2}))?)?)?)?$")
            .expect("gregorian pattern is valid")
    });

    const MINUTES_PER_DAY: i64 = 1440;

    fn leap(year: i64) -> bool {
        year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
    }

    fn year_length(year: i64) -> i64 {
        if leap(year) {
            366
        } else {
            365
        }
    }

    fn month_length(year: i64, month: i64) -> i64 {
        match month {
            2 if leap(year) => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        }
    }

    /// `D(Y, m, d)`: the zero-based day index.
    fn day_index(year: i64, month: i64, day: i64) -> i64 {
        (1..month).map(|m| month_length(year, m)).sum::<i64>() + day - 1
    }

    /// `T(Y, D, minutes) = Y + (D × 1440 + minutes) ÷ (L(Y) × 1440)`, one
    /// division of two integers.
    #[allow(clippy::cast_precision_loss)] // Every operand is far below 2^53.
    pub(super) fn timeline_value(year: i64, day: i64, minutes: i64) -> f64 {
        let numerator = (day * MINUTES_PER_DAY + minutes) as f64;
        let denominator = (year_length(year) * MINUTES_PER_DAY) as f64;
        year as f64 + numerator / denominator
    }

    pub(super) fn parse(display: &str) -> Result<(f64, Precision), CalendarError> {
        let captures = FORM.captures(display).ok_or(CalendarError::Syntax)?;
        let number = |index: usize| {
            captures
                .get(index)
                .map(|part| {
                    part.as_str()
                        .parse::<i64>()
                        .map_err(|_| CalendarError::Range)
                })
                .transpose()
        };
        let year = number(1)?.ok_or(CalendarError::Syntax)?;
        let (month, day, hour, minute) = (number(2)?, number(3)?, number(4)?, number(5)?);
        if let Some(month) = month {
            if !(1..=12).contains(&month) {
                return Err(CalendarError::Range);
            }
            if let Some(day) = day {
                if !(1..=month_length(year, month)).contains(&day) {
                    return Err(CalendarError::Range);
                }
            }
        }
        if hour.is_some_and(|hour| hour > 23) || minute.is_some_and(|minute| minute > 59) {
            return Err(CalendarError::Range);
        }
        Ok(match (month, day, hour, minute) {
            (None, ..) => (timeline_value(year, 0, 0), Precision::A),
            (Some(month), None, ..) => (
                timeline_value(year, day_index(year, month, 1), 0),
                Precision::Month,
            ),
            (Some(month), Some(day), None, _) => (
                timeline_value(year, day_index(year, month, day), 0),
                Precision::D,
            ),
            (Some(month), Some(day), Some(hour), None) => (
                timeline_value(year, day_index(year, month, day), hour * 60),
                Precision::H,
            ),
            (Some(month), Some(day), Some(hour), Some(minute)) => (
                timeline_value(year, day_index(year, month, day), hour * 60 + minute),
                Precision::Min,
            ),
        })
    }

    /// The decomposed parts of a timeline value.
    struct Parts {
        year: i64,
        month: i64,
        day: i64,
        /// Zero-based day of the year.
        day_index: i64,
        /// Minute of the day.
        minutes: i64,
    }

    /// Decompose (A.2.3); `None` for values too large to decompose.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn decompose(t: f64) -> Option<Parts> {
        if !t.is_finite() || t.abs() > 1e15 {
            return None;
        }
        let mut year = t.floor() as i64;
        let minutes_in_year = (year_length(year) * MINUTES_PER_DAY) as f64;
        let mut n = ((t - year as f64) * minutes_in_year).round() as i64;
        if n >= year_length(year) * MINUTES_PER_DAY {
            year += 1;
            n = 0;
        }
        let day_index = n.div_euclid(MINUTES_PER_DAY);
        let minutes = n - day_index * MINUTES_PER_DAY;
        let mut month = 1;
        let mut day = day_index;
        while day >= month_length(year, month) {
            day -= month_length(year, month);
            month += 1;
        }
        Some(Parts {
            year,
            month,
            day: day + 1,
            day_index,
            minutes,
        })
    }

    pub(super) fn format(t: f64, precision: Precision) -> Option<String> {
        let parts = decompose(t)?;
        let sign = if parts.year < 0 { "-" } else { "" };
        let mut out = format!("{sign}{:04}", parts.year.unsigned_abs());
        if precision == Precision::A {
            return Some(out);
        }
        let _ = write!(out, "-{:02}", parts.month);
        if precision == Precision::Month {
            return Some(out);
        }
        let _ = write!(out, "-{:02}", parts.day);
        if precision == Precision::D {
            return Some(out);
        }
        let _ = write!(out, "T{:02}", parts.minutes.div_euclid(60));
        if precision == Precision::H {
            return Some(out);
        }
        let _ = write!(out, ":{:02}", parts.minutes.rem_euclid(60));
        Some(out)
    }

    /// The start of the next calendar unit (A.2.3); `None` when `t` cannot
    /// be decomposed.
    pub(super) fn next_start(t: f64, precision: Precision) -> Option<f64> {
        let parts = decompose(t)?;
        let Parts {
            year,
            month,
            day_index,
            minutes,
            ..
        } = parts;
        let next_year = || timeline_value(year + 1, 0, 0);
        let year_minutes = year_length(year) * MINUTES_PER_DAY;
        Some(match precision {
            // Seconds and unknown codes take the plain length (A.1.2, C57).
            Precision::S | Precision::Unknown => return None,
            Precision::A => next_year(),
            Precision::Month if month == 12 => next_year(),
            Precision::Month => timeline_value(year, day_index_of(year, month + 1), 0),
            Precision::D if day_index + 1 == year_length(year) => next_year(),
            Precision::D => timeline_value(year, day_index + 1, 0),
            Precision::H => {
                let k = day_index * MINUTES_PER_DAY + (minutes.div_euclid(60)) * 60 + 60;
                if k >= year_minutes {
                    next_year()
                } else {
                    timeline_value(year, 0, k)
                }
            }
            Precision::Min => {
                let k = day_index * MINUTES_PER_DAY + minutes + 1;
                if k >= year_minutes {
                    next_year()
                } else {
                    timeline_value(year, 0, k)
                }
            }
        })
    }

    fn day_index_of(year: i64, month: i64) -> i64 {
        day_index(year, month, 1)
    }
}

/// A timeline (spec 5.2): its unit, defaults and inline notation.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct Timeline {
    #[serde(default)]
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_precision: Option<Precision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present: Option<f64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub present_approx: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approx_margin: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notation: Option<Calendar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<f64>,
    /// Alternative lines of history (spec 5.8).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<Branch>,
    /// The world whose timeline this is, a reference (spec 5.2 step 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world: Option<String>,
}

/// A span: `from` and `to`, each optional, and their overrides on branches.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(try_from = "RawSpan")]
pub struct Span {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<TimeValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<TimeValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_branch: Vec<BranchOverride>,
    /// The `timeline` written on `from`, the span's timeline (spec 5.2
    /// step 1).
    #[serde(skip)]
    pub from_timeline: Option<String>,
}

impl Span {
    /// The span existence reads (algorithms A.4.2, C79): on an event without
    /// `to`, a missing `to` is the `from`, on the trunk and in each
    /// `by_branch` item, so the event lasts its start's unit (C17). An event
    /// that goes on states `to: {kind: open}`.
    #[must_use]
    pub fn for_existence(&self, type_name: &str) -> std::borrow::Cow<'_, Span> {
        if type_name != EVENT_TYPE || self.to.is_some() {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut span = self.clone();
        span.to.clone_from(&span.from);
        for item in &mut span.by_branch {
            if item.to.is_none() {
                item.to.clone_from(&item.from);
            }
        }
        std::borrow::Cow::Owned(span)
    }
}

/// A span as written, before `from`'s own `timeline` is taken apart.
#[derive(Deserialize)]
struct RawSpan {
    #[serde(default)]
    from: Option<serde_json::Value>,
    #[serde(default)]
    to: Option<TimeValue>,
    #[serde(default)]
    by_branch: Vec<BranchOverride>,
}

impl TryFrom<RawSpan> for Span {
    type Error = serde_json::Error;

    fn try_from(raw: RawSpan) -> Result<Self, Self::Error> {
        let from_timeline = raw
            .from
            .as_ref()
            .and_then(|from| from.get("timeline"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        Ok(Self {
            from: raw.from.map(serde_json::from_value).transpose()?,
            to: raw.to,
            by_branch: raw.by_branch,
            from_timeline,
        })
    }
}

/// A recurring validity (A.4.1, C24): windows of `open_for` every `every`,
/// from `phase` on, all in `unit`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Recur {
    pub every: f64,
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_for: Option<f64>,
}

/// An era on a timeline (spec 5.5).
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct Era {
    #[serde(default)]
    pub span: Span,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approx_margin: Option<f64>,
}

/// The bounds a value resolves to (A.3): `[lo, hi)` with its core.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Bounds {
    #[serde(serialize_with = "js::number")]
    pub lo: f64,
    #[serde(serialize_with = "js::number")]
    pub hi: f64,
    #[serde(serialize_with = "js::optional_number")]
    pub core: Option<f64>,
    pub approximate: bool,
    pub open: bool,
}

impl Bounds {
    /// A missing edge: both bounds at `at` (±∞), no core.
    fn edge(at: f64) -> Self {
        Self {
            lo: at,
            hi: at,
            core: None,
            approximate: false,
            open: false,
        }
    }
}

/// `resolve(v)` (A.3): bounds, or an unknown with its `why`.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolution {
    Bounds(Bounds),
    Unknown(String),
    /// A form these algorithms do not cover yet (A.3).
    Unsupported(String),
}

impl Serialize for Resolution {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Bounds(bounds) => bounds.serialize(serializer),
            Self::Unknown(why) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("unknown", why)?;
                map.end()
            }
            Self::Unsupported(what) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("unsupported", what)?;
                map.end()
            }
        }
    }
}

/// A three-valued answer (A.4): `yes`, `no`, `possibly`, or `unknown` with
/// its `why`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Comparison {
    Yes,
    No,
    Possibly,
    Unknown(String),
    /// A value of a form these algorithms do not cover yet.
    Unsupported(String),
}

impl Serialize for Comparison {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (status, detail) = match self {
            Self::Yes => ("yes", None),
            Self::No => ("no", None),
            Self::Possibly => ("possibly", None),
            Self::Unknown(why) => ("unknown", Some(("why", why))),
            Self::Unsupported(what) => ("unsupported", Some(("what", what))),
        };
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("status", status)?;
        if let Some((key, value)) = detail {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

/// A root edge of an order term (A.3.2, C19): the start or end of a note.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Edge {
    start: bool,
    note: String,
}

/// `edge + x`, or strictly before or after it.
#[derive(Debug, Clone, PartialEq)]
struct Term {
    edge: Edge,
    x: f64,
    strict: bool,
}

/// A value's lower and upper order terms; an exact term is both.
#[derive(Debug, Clone, Default)]
struct Terms {
    lower: Option<Term>,
    upper: Option<Term>,
}

impl Terms {
    fn exact(term: Term) -> Self {
        Self {
            lower: Some(term.clone()),
            upper: Some(term),
        }
    }

    fn as_exact(&self) -> Option<Term> {
        match (&self.lower, &self.upper) {
            (Some(lower), Some(upper)) if lower == upper && !lower.strict => Some(lower.clone()),
            _ => None,
        }
    }
}

/// `shift(B, x)` (A.3.2).
fn shift(bounds: Bounds, x: f64) -> Bounds {
    Bounds {
        lo: bounds.lo + x,
        hi: bounds.hi + x,
        core: bounds.core.map(|core| core + x),
        ..bounds
    }
}

/// An era's `within`, or a relative value's `at` and `during`.
fn within(from: Bounds, to: Bounds) -> Bounds {
    let core = match (from.core, to.core) {
        (Some(start), Some(end)) if start.is_finite() && end.is_finite() => {
            Some((start + end) / 2.0)
        }
        _ => from.core,
    };
    Bounds {
        lo: from.lo,
        hi: to.hi,
        core,
        approximate: from.approximate || to.approximate,
        open: to.open,
    }
}

/// `holds` over bounds (A.4): does `[from, to)` hold over `at`?
pub(crate) fn holds_bounds(from: &Bounds, to: &Bounds, at: &Bounds) -> Comparison {
    if from.hi <= at.lo && at.hi <= to.lo {
        Comparison::Yes
    } else if at.hi <= from.lo || to.hi <= at.lo {
        Comparison::No
    } else {
        Comparison::Possibly
    }
}

/// Whether `q` lies in a window `[phase + n × every, + open_for)` (A.4.1).
fn recurring_windows(every: f64, phase: f64, open_for: f64, q: &Bounds) -> Comparison {
    if !q.lo.is_finite() || !q.hi.is_finite() {
        return Comparison::Possibly;
    }
    let n = ((q.lo - phase) / every).floor();
    let start = phase + n * every;
    let end = start + open_for;
    if start <= q.lo && q.hi <= end {
        Comparison::Yes
    } else if end <= q.lo && q.hi <= start + every {
        Comparison::No
    } else {
        Comparison::Possibly
    }
}

/// What a computation on one timeline needs: the timeline and its code,
/// the calendars values may name, the timeline's eras, and the notes
/// relative values may name.
#[derive(Debug, Clone, Copy)]
pub struct TimeContext<'a> {
    pub timeline: &'a Timeline,
    /// The timeline's code: a note on another timeline is not resolved.
    pub code: &'a str,
    pub calendars: &'a BTreeMap<String, Calendar>,
    pub eras: &'a BTreeMap<String, Era>,
    pub entities: &'a BTreeMap<String, Entity>,
}

/// The seconds of the time units of the unit registry (A.3.2, C18).
pub(crate) fn time_unit_seconds(unit: &str) -> Option<f64> {
    match unit {
        "week" => Some(604_800.0),
        "month" => None,
        other => seconds(other),
    }
}

impl TimeContext<'_> {
    /// `resolve(v)` (A.3).
    #[must_use]
    pub fn resolve(&self, value: &TimeValue) -> Resolution {
        self.resolve_with(value, true)
    }

    /// `before(a, b)` (A.4), with the order terms of C19.
    #[must_use]
    pub fn before(&self, a: &TimeValue, b: &TimeValue) -> Comparison {
        let (resolved_a, resolved_b) = (self.resolve(a), self.resolve(b));
        for resolution in [&resolved_a, &resolved_b] {
            if let Resolution::Unsupported(what) = resolution {
                return Comparison::Unsupported(what.clone());
            }
        }
        if let (Resolution::Bounds(a), Resolution::Bounds(b)) = (&resolved_a, &resolved_b) {
            if a.hi <= b.lo {
                return Comparison::Yes;
            }
            if a.lo >= b.hi {
                return Comparison::No;
            }
        }
        // Note edges decide what the bounds leave open (C19), through
        // chains of notes (C65), also where a value has no date (C66).
        let (terms_a, terms_b) = (self.terms(a), self.terms(b));
        if self.order_before(terms_a.upper.as_ref(), terms_b.lower.as_ref()) {
            return Comparison::Yes;
        }
        if self.order_not_after(terms_b.upper.as_ref(), terms_a.lower.as_ref()) {
            return Comparison::No;
        }
        for resolution in [resolved_a, resolved_b] {
            if let Resolution::Unknown(why) = resolution {
                return Comparison::Unknown(why);
            }
        }
        Comparison::Possibly
    }

    /// `holds(from, to, at)` (A.4): a missing `from` or `to` is open on its
    /// side. Callers apply the closing rules of spec 6.4 first.
    #[must_use]
    pub fn holds(
        &self,
        from: Option<&TimeValue>,
        to: Option<&TimeValue>,
        at: &TimeValue,
    ) -> Comparison {
        self.holds_with(from, to, at, true)
    }

    /// `holds`, consulting order chains (C66) when `chains` is set: when
    /// the bounds answer `possibly`, and when `at` has no bounds.
    fn holds_with(
        &self,
        from: Option<&TimeValue>,
        to: Option<&TimeValue>,
        at: &TimeValue,
        chains: bool,
    ) -> Comparison {
        let resolved_at = self.resolve(at);
        for value in [from, to].into_iter().flatten() {
            if let Resolution::Unsupported(what) = self.resolve(value) {
                return Comparison::Unsupported(what);
            }
        }
        match resolved_at {
            Resolution::Bounds(q) if chains => self.holds_given_at(from, to, &q, Some(at)),
            Resolution::Bounds(q) => self.holds_given(from, to, &q),
            Resolution::Unknown(why) => chains
                .then(|| self.holds_by_terms(from, to, at))
                .flatten()
                .unwrap_or(Comparison::Unknown(why)),
            Resolution::Unsupported(what) => Comparison::Unsupported(what),
        }
    }

    /// `holds` on resolved bounds of `at`, with `at` itself (when given)
    /// for its order terms: a `possibly` from the bounds is decided by
    /// order chains where they can (C66).
    #[must_use]
    pub fn holds_given_at(
        &self,
        from: Option<&TimeValue>,
        to: Option<&TimeValue>,
        q: &Bounds,
        at: Option<&TimeValue>,
    ) -> Comparison {
        let answer = self.holds_given(from, to, q);
        match (answer, at) {
            (Comparison::Possibly, Some(at)) => self
                .holds_by_terms(from, to, at)
                .unwrap_or(Comparison::Possibly),
            (answer, _) => answer,
        }
    }

    /// `holds` on resolved bounds of `at`.
    #[must_use]
    pub fn holds_given(
        &self,
        from: Option<&TimeValue>,
        to: Option<&TimeValue>,
        at: &Bounds,
    ) -> Comparison {
        for value in [from, to].into_iter().flatten() {
            if let Resolution::Unsupported(what) = self.resolve(value) {
                return Comparison::Unsupported(what);
            }
        }
        let (from, to) = self.window(from, to);
        holds_bounds(&from, &to, at)
    }

    /// `holds(from, to, at, recur)` (A.4.1, C24): the plain `holds` of
    /// `[from, to)` combined with the recurrence's windows.
    #[must_use]
    pub fn holds_recurring(
        &self,
        from: Option<&TimeValue>,
        to: Option<&TimeValue>,
        at: &TimeValue,
        recur: &Recur,
    ) -> Comparison {
        // Recurring validity uses bounds only (A.3.4).
        let plain = self.holds_with(from, to, at, false);
        if !matches!(
            plain,
            Comparison::Yes | Comparison::No | Comparison::Possibly
        ) {
            return plain;
        }
        let windows = match self.resolve(at) {
            Resolution::Bounds(q) => match self.recur_window(recur, &q) {
                Some(windows) => windows,
                None => return Comparison::Unknown("missing".to_string()),
            },
            Resolution::Unknown(why) => return Comparison::Unknown(why),
            Resolution::Unsupported(what) => return Comparison::Unsupported(what),
        };
        match (plain, windows) {
            (Comparison::No, _) | (_, Comparison::No) => Comparison::No,
            (Comparison::Yes, Comparison::Yes) => Comparison::Yes,
            _ => Comparison::Possibly,
        }
    }

    /// Whether `q` lies in a recurrence's windows (A.4.1); `None` when its
    /// unit cannot be converted.
    pub(crate) fn recur_window(&self, recur: &Recur, q: &Bounds) -> Option<Comparison> {
        let unit = Some(recur.unit.as_str());
        let every = self.offset(recur.every, unit)?;
        let phase = self.offset(recur.phase.unwrap_or(0.0), unit)?;
        let open_for = self.offset(recur.open_for.unwrap_or(1.0), unit)?;
        Some(if open_for >= every {
            Comparison::Yes
        } else {
            recurring_windows(every, phase, open_for, q)
        })
    }

    /// The bounds of a validity's edges as `holds` reads them: a missing
    /// edge at ±∞, an unknown (or unsupported) edge anywhere.
    pub(crate) fn window(
        &self,
        from: Option<&TimeValue>,
        to: Option<&TimeValue>,
    ) -> (Bounds, Bounds) {
        let edge = |value: Option<&TimeValue>, missing: f64| match value
            .map(|value| self.resolve(value))
        {
            None => Bounds::edge(missing),
            Some(Resolution::Bounds(bounds)) => bounds,
            Some(Resolution::Unknown(_) | Resolution::Unsupported(_)) => Bounds {
                lo: f64::NEG_INFINITY,
                hi: f64::INFINITY,
                core: None,
                approximate: false,
                open: false,
            },
        };
        (edge(from, f64::NEG_INFINITY), edge(to, f64::INFINITY))
    }

    /// The offset of a relative value in timeline units (C18); `None` when
    /// the units cannot be converted.
    fn offset(&self, offset: f64, unit: Option<&str>) -> Option<f64> {
        match unit {
            None => Some(offset),
            Some(unit) if unit == self.timeline.unit => Some(offset),
            Some(unit) => {
                let from = time_unit_seconds(unit)?;
                let to = time_unit_seconds(&self.timeline.unit)?;
                Some((offset * from) / to)
            }
        }
    }

    /// The note a relative value names, if it is on this timeline.
    fn entity<'r>(&self, reference: &'r str) -> Result<(&'r str, &Entity), Resolution> {
        let name = reference_name(reference);
        let entity = self
            .entities
            .get(name)
            .ok_or_else(|| Resolution::Unknown("missing".to_string()))?;
        if entity
            .timeline
            .as_deref()
            .is_some_and(|timeline| timeline != self.code)
        {
            return Err(Resolution::Unsupported(
                "relative across timelines".to_string(),
            ));
        }
        Ok((name, entity))
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_relative(
        &self,
        reference: &str,
        rel: Rel,
        offset: Option<f64>,
        offset_unit: Option<&str>,
        offset_calendar: Option<&str>,
        era_margins: bool,
        stack: &mut Vec<String>,
    ) -> Resolution {
        let (name, entity) = match self.entity(reference) {
            Ok(found) => found,
            Err(answer) => return answer,
        };
        if offset_calendar.is_some() {
            return Resolution::Unsupported("offset_calendar".to_string());
        }
        let offset = match offset {
            None => None,
            Some(offset) => match self.offset(offset, offset_unit) {
                Some(offset) => Some(offset),
                None => return Resolution::Unknown("missing".to_string()),
            },
        };
        if stack.iter().any(|visited| visited == name) {
            return Resolution::Unknown("missing".to_string());
        }
        stack.push(name.to_string());
        let start = match &entity.span.from {
            Some(value) => self.resolve_in(value, era_margins, stack),
            None => Resolution::Unknown("missing".to_string()),
        };
        let end = match &entity.span.to {
            Some(value) => self.resolve_in(value, era_margins, stack),
            None if OPEN_END_TYPES.contains(&entity.type_name.as_str()) => {
                self.resolve_in(&TimeValue::Open, era_margins, stack)
            }
            None if entity.type_name == "event" => start.clone(),
            None => Resolution::Unknown("missing".to_string()),
        };
        stack.pop();
        let need = |resolution: Resolution| match resolution {
            Resolution::Bounds(bounds) => Ok(bounds),
            other => Err(other),
        };
        let result = match rel {
            Rel::StartOf => need(start).map(|s| offset.map_or(s, |d| shift(s, d))),
            Rel::EndOf => need(end).map(|e| offset.map_or(e, |d| shift(e, d))),
            Rel::Before => need(start).map(|s| match offset {
                Some(d) => shift(s, -d),
                None => Bounds {
                    lo: f64::NEG_INFINITY,
                    hi: s.hi,
                    core: None,
                    approximate: s.approximate,
                    open: false,
                },
            }),
            Rel::After => need(end).map(|e| match offset {
                Some(d) => shift(e, d),
                None => Bounds {
                    lo: e.lo,
                    hi: f64::INFINITY,
                    core: None,
                    approximate: e.approximate,
                    open: false,
                },
            }),
            Rel::At | Rel::During => need(start).and_then(|s| {
                need(end).map(|e| {
                    let both = within(s, e);
                    offset.map_or(both, |d| shift(both, d))
                })
            }),
        };
        match result {
            Ok(bounds) => Resolution::Bounds(bounds),
            Err(answer) => answer,
        }
    }

    /// A value's order terms (A.3.2, C19).
    fn terms(&self, value: &TimeValue) -> Terms {
        self.terms_in(value, &mut Vec::new())
    }

    fn terms_in(&self, value: &TimeValue, visited: &mut Vec<String>) -> Terms {
        match value {
            TimeValue::Relative {
                reference,
                rel,
                offset,
                offset_unit,
                offset_calendar: None,
            } => {
                let Ok((name, _)) = self.entity(reference) else {
                    return Terms::default();
                };
                let offset = match offset {
                    None => None,
                    Some(offset) => match self.offset(*offset, offset_unit.as_deref()) {
                        Some(offset) => Some(offset),
                        None => return Terms::default(),
                    },
                };
                let plus = |term: Term, d: f64| Term {
                    x: term.x + d,
                    ..term
                };
                let start = self.root(name, true, visited);
                let end = self.root(name, false, visited);
                match (rel, offset) {
                    (Rel::StartOf, d) => Terms::exact(plus(start, d.unwrap_or(0.0))),
                    (Rel::EndOf, d) => Terms::exact(plus(end, d.unwrap_or(0.0))),
                    (Rel::Before, Some(d)) => Terms::exact(plus(start, -d)),
                    (Rel::Before, None) => Terms {
                        lower: None,
                        upper: Some(Term {
                            strict: true,
                            ..start
                        }),
                    },
                    (Rel::After, Some(d)) => Terms::exact(plus(end, d)),
                    (Rel::After, None) => Terms {
                        lower: Some(Term {
                            strict: true,
                            ..end
                        }),
                        upper: None,
                    },
                    (Rel::At | Rel::During, d) => Terms {
                        lower: Some(plus(start, d.unwrap_or(0.0))),
                        upper: Some(plus(end, d.unwrap_or(0.0))),
                    },
                }
            }
            TimeValue::Era {
                era,
                edge: edge @ (EraEdge::Start | EraEdge::End),
            } => {
                let Some(era) = self.eras.get(era) else {
                    return Terms::default();
                };
                let value = if *edge == EraEdge::Start {
                    era.span.from.as_ref()
                } else {
                    era.span.to.as_ref()
                };
                value.map_or_else(Terms::default, |value| self.terms_in(value, visited))
            }
            _ => Terms::default(),
        }
    }

    /// `root_start(R)` or `root_end(R)` (C19): the exact term of the note's
    /// span edge, followed through further notes at most once each, else
    /// the edge itself.
    fn root(&self, name: &str, start: bool, visited: &mut Vec<String>) -> Term {
        let own = Term {
            edge: Edge {
                start,
                note: name.to_string(),
            },
            x: 0.0,
            strict: false,
        };
        let key = format!("{}:{name}", if start { "start" } else { "end" });
        if visited.contains(&key) {
            return own;
        }
        let Some(entity) = self.entities.get(name) else {
            return own;
        };
        visited.push(key);
        let value = if start {
            entity.span.from.as_ref()
        } else {
            entity.span.to.as_ref()
        };
        let term = match value {
            Some(value) => self.terms_in(value, visited).as_exact(),
            None if !start && entity.type_name == "event" => Some(self.root(name, true, visited)),
            None => None,
        };
        term.unwrap_or(own)
    }

    fn calendar(&self, name: Option<&str>) -> Option<&Calendar> {
        match name {
            Some(name) => self.calendars.get(name),
            None => self.timeline.notation.as_ref(),
        }
    }

    /// `end(t, v)` (A.1.1).
    fn end(&self, t: f64, precision: Option<Precision>, calendar: Option<&str>) -> f64 {
        let precision = precision.or(self.timeline.default_precision);
        if let (Some(calendar), Some(precision)) = (self.calendar(calendar), precision) {
            match calendar.model.as_str() {
                "gregorian" => {
                    if let Some(next) = gregorian::next_start(t, precision) {
                        return next;
                    }
                }
                "linear" if precision == Precision::A => return t.floor() + 1.0,
                "cycle" => {
                    if let Some(next) = calendar.cycle_next_start(t, precision) {
                        return next;
                    }
                }
                "table" => {
                    if let Some(next) = calendar.table_next_start(t, precision) {
                        return next;
                    }
                }
                "era_prefixed" if precision == Precision::A => {
                    return calendar.era_prefixed_next_start(t);
                }
                _ => {}
            }
        }
        t + length(precision, &self.timeline.unit)
    }

    fn resolve_with(&self, value: &TimeValue, era_margins: bool) -> Resolution {
        self.resolve_in(value, era_margins, &mut Vec::new())
    }

    fn resolve_in(
        &self,
        value: &TimeValue,
        era_margins: bool,
        stack: &mut Vec<String>,
    ) -> Resolution {
        match value {
            TimeValue::Exact {
                t,
                precision,
                calendar,
            } => Resolution::Bounds(Bounds {
                lo: *t,
                hi: self.end(*t, *precision, calendar.as_deref()),
                core: Some(*t),
                approximate: false,
                open: false,
            }),
            TimeValue::Approx {
                t,
                pm,
                precision,
                calendar,
            } => {
                let margin = self.margin(*t, *pm, era_margins);
                Resolution::Bounds(Bounds {
                    lo: t - margin,
                    hi: self.end(*t, *precision, calendar.as_deref()) + margin,
                    core: Some(*t),
                    approximate: true,
                    open: false,
                })
            }
            TimeValue::Range {
                min,
                max,
                sort,
                approx,
                precision,
                calendar,
            } => Resolution::Bounds(Bounds {
                lo: min.unwrap_or(f64::NEG_INFINITY),
                hi: max.map_or(f64::INFINITY, |max| {
                    self.end(max, *precision, calendar.as_deref())
                }),
                core: sort.or(match (min, max) {
                    (Some(min), Some(max)) => Some((min + max) / 2.0),
                    (Some(bound), None) | (None, Some(bound)) => Some(*bound),
                    (None, None) => None,
                }),
                approximate: *approx,
                open: false,
            }),
            TimeValue::Era { era, edge } => self.resolve_era(era, *edge, stack),
            TimeValue::Relative {
                reference,
                rel,
                offset,
                offset_unit,
                offset_calendar,
            } => self.resolve_relative(
                reference,
                *rel,
                *offset,
                offset_unit.as_deref(),
                offset_calendar.as_deref(),
                era_margins,
                stack,
            ),
            TimeValue::Open => {
                let present = self.timeline.present;
                Resolution::Bounds(Bounds {
                    lo: present.unwrap_or(f64::INFINITY),
                    hi: f64::INFINITY,
                    core: present,
                    approximate: self.timeline.present_approx,
                    open: true,
                })
            }
            TimeValue::Unsupported { kind } => Resolution::Unsupported(kind.clone()),
            TimeValue::Unknown { why } => {
                Resolution::Unknown(why.clone().unwrap_or_else(|| "undecided".to_string()))
            }
        }
    }

    /// An era's edges, resolved without era margins (A.3.1); a missing edge
    /// at ±∞.
    fn era_edges(&self, era: &Era, stack: &mut Vec<String>) -> (Resolution, Resolution) {
        let mut edge = |value: Option<&TimeValue>, missing: f64| match value {
            Some(value) => self.resolve_in(value, false, stack),
            None => Resolution::Bounds(Bounds::edge(missing)),
        };
        let from = edge(era.span.from.as_ref(), f64::NEG_INFINITY);
        let to = edge(era.span.to.as_ref(), f64::INFINITY);
        (from, to)
    }

    fn resolve_era(&self, name: &str, edge: EraEdge, stack: &mut Vec<String>) -> Resolution {
        let Some(era) = self.eras.get(name) else {
            return Resolution::Unknown("missing".to_string());
        };
        // An era met again while resolving its own span is unknown(missing),
        // as a relative cycle is (C61). Eras and notes share the stack, so
        // a cycle through both is caught too.
        let key = format!("era:{name}");
        if stack.contains(&key) {
            return Resolution::Unknown("missing".to_string());
        }
        stack.push(key);
        let (from, to) = self.era_edges(era, stack);
        stack.pop();
        match edge {
            EraEdge::Start => from,
            EraEdge::End => to,
            EraEdge::Within => match (from, to) {
                (Resolution::Bounds(from), Resolution::Bounds(to)) => {
                    Resolution::Bounds(within(from, to))
                }
                (Resolution::Bounds(_), other) | (other, _) => other,
            },
        }
    }

    /// The margin of an approximate value at `t` (A.3.1).
    fn margin(&self, t: f64, pm: Option<f64>, era_margins: bool) -> f64 {
        if let Some(pm) = pm {
            return pm;
        }
        if era_margins {
            if let Some((_, margin)) = self.innermost_eras(t).first() {
                return *margin;
            }
        }
        self.timeline.approx_margin.unwrap_or(0.0)
    }

    /// `(width, margin)` of the innermost eras with a margin that certainly
    /// contain `t`: the shortest, smallest margin first (A.3.1).
    fn innermost_eras(&self, t: f64) -> Vec<(f64, f64)> {
        let mut found: Vec<(f64, f64)> = Vec::new();
        for era in self.eras.values() {
            let Some(margin) = era.approx_margin else {
                continue;
            };
            let (Resolution::Bounds(from), Resolution::Bounds(to)) =
                self.era_edges(era, &mut Vec::new())
            else {
                continue;
            };
            if from.hi <= t && t < to.lo {
                found.push((to.lo - from.hi, margin));
            }
        }
        found.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        found
    }

    /// Whether two innermost eras at `t` are equally long with different
    /// margins (`time.eraMarginTie`).
    pub(crate) fn era_margin_tie(&self, t: f64) -> bool {
        let found = self.innermost_eras(t);
        #[allow(clippy::float_cmp)] // A tie is an exact tie (A.3.1).
        let tie = found.len() > 1 && found[0].0 == found[1].0 && found[0].1 != found[1].1;
        tie
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_keeps_the_timeline_written_on_from() {
        let span: Span = serde_json::from_value(serde_json::json!({
            "from": {"kind": "exact", "t": 100, "timeline": "[[traum]]"},
            "to": {"kind": "exact", "t": 200},
        }))
        .expect("span");
        assert_eq!(span.from_timeline.as_deref(), Some("[[traum]]"));
        assert!(
            matches!(span.from, Some(TimeValue::Exact { t, .. }) if t.to_bits() == 100f64.to_bits())
        );
        // The timeline is not written back into the value.
        assert_eq!(
            serde_json::to_value(&span).expect("serialize")["from"],
            serde_json::json!({"kind": "exact", "t": 100})
        );
        let plain: Span =
            serde_json::from_value(serde_json::json!({"from": {"kind": "open"}})).expect("span");
        assert_eq!(plain.from_timeline, None);
    }

    #[test]
    fn adjacent_gregorian_days_hand_over_bit_for_bit() {
        let mut t = gregorian::timeline_value(2075, 0, 0);
        for day in 1..365 {
            let next = gregorian::next_start(t, Precision::D).expect("decomposable");
            assert_eq!(
                next.to_bits(),
                gregorian::timeline_value(2075, day, 0).to_bits()
            );
            t = next;
        }
        assert_eq!(
            gregorian::next_start(t, Precision::D).expect("decomposable"),
            2076.0
        );
    }

    #[test]
    fn year_zero_accepts_booleans_and_unknown() {
        let calendar: Calendar =
            serde_json::from_str(r#"{"model":"linear","year_zero":"unknown"}"#).expect("calendar");
        assert_eq!(calendar.year_zero(), YearZero::Unknown);
        let plain: Calendar = serde_json::from_str(r#"{"model":"linear"}"#).expect("calendar");
        assert_eq!((plain.year_zero, plain.year_zero()), (None, YearZero::Yes));
        assert!(
            serde_json::from_str::<Calendar>(r#"{"model":"linear","year_zero":"maybe"}"#).is_err()
        );
    }

    #[test]
    fn unsupported_models_are_reported() {
        let calendar = Calendar {
            model: "lunisolar".to_string(),
            ..Calendar::default()
        };
        assert_eq!(calendar.parse("x"), Err(CalendarError::UnsupportedModel));
        assert_eq!(
            calendar.format(&TimeValue::Exact {
                t: 1.0,
                precision: None,
                calendar: None
            }),
            None
        );
    }
}
