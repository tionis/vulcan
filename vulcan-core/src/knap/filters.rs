//! The filter interface and registry (`docs/design/knap.md` §4.8). The
//! filters themselves are roadmap KNP.3; [`standard_filters`] stays empty
//! until they land, so every standard filter is an `UNKNOWN_FILTER` for now.
//!
//! A filter receives what upstream's filters receive: the value's text form
//! with the typed value beside it, the re-serialized parameter string, and
//! the evaluated arguments before serialization.

use std::collections::BTreeMap;

use super::limits::{Budget, Fault};
use super::value::{is_js_whitespace, Value};
use super::{ErrorCode, WarningCode};

/// The value a filter is applied to.
pub struct FilterInput<'a> {
    /// The value's text form (upstream's string argument).
    pub text: &'a str,
    /// The typed value before stringification (upstream's `rawValue`).
    pub value: &'a Value,
}

/// What a filter may use besides its input and parameter string.
pub struct FilterContext<'a> {
    /// The evaluated arguments, quoted strings decoded (upstream's
    /// `rawArguments`).
    pub raw_arguments: &'a [Value],
    /// `false` makes `split` literal and disables regex replacements.
    pub allow_regex: bool,
    budget: &'a mut Budget,
    warnings: Vec<(WarningCode, String)>,
}

impl FilterContext<'_> {
    /// Reports a non-fatal fallback as a warning.
    pub fn warn(&mut self, code: WarningCode, message: impl Into<String>) {
        self.warnings.push((code, message.into()));
    }

    /// Checks an intermediate value against the render's size, depth, and
    /// operation limits.
    pub fn check_value(&mut self, value: &Value) -> Result<(), FilterFailure> {
        self.budget.value(value).map_err(FilterFailure::from_fault)
    }

    /// Checks a length in UTF-16 code units against `max_value_length`.
    pub fn check_length(&mut self, length: usize) -> Result<(), FilterFailure> {
        self.budget
            .length(length)
            .map_err(FilterFailure::from_fault)
    }
}

/// Why a filter failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterFailure {
    pub code: ErrorCode,
    pub message: String,
    /// Whether the message gets upstream's `Filter "name" failed: ` prefix.
    prefixed: bool,
}

impl FilterFailure {
    /// A `FILTER_ERROR`, reported as `Filter "name" failed: <message>`.
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::FilterError,
            message: message.into(),
            prefixed: true,
        }
    }

    /// A failure with its own code and message, reported verbatim.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            prefixed: false,
        }
    }

    fn from_fault(fault: Fault) -> Self {
        Self::new(fault.code, fault.message)
    }
}

/// A filter: input, parameter string (`None` when empty), and context.
pub type FilterFn =
    fn(&FilterInput<'_>, Option<&str>, &mut FilterContext<'_>) -> Result<Value, FilterFailure>;

/// Checks a parameter string; the error completes `Filter "name" …`.
pub type ParamValidator = fn(Option<&str>) -> Result<(), String>;

#[derive(Clone, Copy)]
pub struct Filter {
    pub apply: FilterFn,
    pub validate: Option<ParamValidator>,
}

/// Filters by name.
#[derive(Clone, Default)]
pub struct FilterRegistry {
    filters: BTreeMap<String, Filter>,
}

impl FilterRegistry {
    pub fn insert(&mut self, name: impl Into<String>, filter: Filter) {
        self.filters.insert(name.into(), filter);
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Filter> {
        self.filters.get(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.filters.keys().map(String::as_str)
    }
}

/// The standard filter preset. Empty until KNP.3 implements the filters.
#[must_use]
pub fn standard_filters() -> FilterRegistry {
    FilterRegistry::default()
}

/// A filter's result (`None` when it is unknown) and the warnings it
/// reported.
pub(crate) type Applied = (Option<Result<Value, Fault>>, Vec<(WarningCode, String)>);

/// Runs one filter. `Ok(None)` when the registry has no such filter: the
/// renderer then passes the text form through (validation has already
/// reported `UNKNOWN_FILTER`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply(
    registry: &FilterRegistry,
    name: &str,
    input: &FilterInput<'_>,
    param: Option<&str>,
    raw_arguments: &[Value],
    validate_resolved: bool,
    allow_regex: bool,
    budget: &mut Budget,
) -> Applied {
    let Some(filter) = registry.get(name) else {
        return (None, Vec::new());
    };
    if validate_resolved {
        if let Some(Err(error)) = filter.validate.map(|validate| validate(param)) {
            let message = if error.is_empty() {
                "has invalid arguments".to_owned()
            } else {
                error
            };
            let fault = Fault::new(
                ErrorCode::InvalidFilterArguments,
                format!("Filter \"{name}\" {message}"),
            );
            return (Some(Err(fault)), Vec::new());
        }
    }
    let mut context = FilterContext {
        raw_arguments,
        allow_regex,
        budget,
        warnings: Vec::new(),
    };
    let param = param.filter(|param| !param.is_empty());
    let result = (filter.apply)(input, param, &mut context).map_err(|failure| {
        let message = if failure.prefixed {
            format!("Filter \"{name}\" failed: {}", failure.message)
        } else {
            failure.message
        };
        Fault::new(failure.code, message)
    });
    let result = result.and_then(|value| context.budget.value(&value).map(|()| value));
    (Some(result), context.warnings)
}

/// Upstream's runtime argument formatting: strings quoted unless already
/// quoted, arrow-shaped, or simple; other values as JavaScript's `String`.
pub(crate) fn format_argument(argument: &Value) -> String {
    match argument {
        Value::String(text) => {
            let quoted =
                text.len() >= 2 && text.starts_with(['"', '\'']) && text.ends_with(['"', '\'']);
            if quoted || contains_quoted_pair(text) || is_arrow(text) || is_simple(text) {
                text.to_string()
            } else {
                format!("\"{text}\"")
            }
        }
        other => other.to_js_string(),
    }
}

/// Upstream's validation-time quoting (`expressionToString`), which differs
/// from [`format_argument`] only in rejecting line terminators inside an
/// already quoted string.
pub(crate) fn quote_parameter(text: &str) -> String {
    let quoted = text.chars().count() >= 2
        && text.starts_with(['"', '\''])
        && text.ends_with(['"', '\''])
        && !text
            .chars()
            .any(|char| matches!(char, '\n' | '\r' | '\u{2028}' | '\u{2029}'));
    if quoted || contains_quoted_pair(text) || is_arrow(text) || is_simple(text) {
        text.to_owned()
    } else {
        format!("\"{text}\"")
    }
}

fn contains_quoted_pair(text: &str) -> bool {
    text.contains("\":\"") || text.contains("':'")
}

/// `/\s*\w+\s*=>/`: a word character, optional whitespace, then `=>`.
fn is_arrow(text: &str) -> bool {
    text.match_indices("=>").any(|(index, _)| {
        text[..index]
            .trim_end_matches(is_js_whitespace)
            .chars()
            .next_back()
            .is_some_and(|char| char.is_ascii_alphanumeric() || char == '_')
    })
}

/// `/^[\w.:+\-*/]+$/`.
fn is_simple(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|char| {
            char.is_ascii_alphanumeric() || matches!(char, '_' | '.' | ':' | '+' | '-' | '*' | '/')
        })
}

/// Levenshtein distance over UTF-16 code units, for filter suggestions.
fn levenshtein(left: &str, right: &str) -> usize {
    let left: Vec<u16> = left.encode_utf16().collect();
    let right: Vec<u16> = right.encode_utf16().collect();
    let mut previous: Vec<usize> = (0..=left.len()).collect();
    for (row, right_unit) in right.iter().enumerate() {
        let mut current = vec![row + 1; left.len() + 1];
        for (column, left_unit) in left.iter().enumerate() {
            current[column + 1] = if left_unit == right_unit {
                previous[column]
            } else {
                1 + previous[column]
                    .min(previous[column + 1])
                    .min(current[column])
            };
        }
        previous = current;
    }
    previous[left.len()]
}

/// The closest registered name, if it is within half the longer name.
pub(crate) fn similar_filter<'a>(
    name: &str,
    names: impl Iterator<Item = &'a str>,
) -> Option<&'a str> {
    let lowered = name.to_lowercase();
    let mut best: Option<(&str, usize)> = None;
    for candidate in names {
        let distance = levenshtein(&lowered, &candidate.to_lowercase());
        let longest = name
            .encode_utf16()
            .count()
            .max(candidate.encode_utf16().count());
        if 2 * distance < longest && best.is_none_or(|(_, best)| distance < best) {
            best = Some((candidate, distance));
        }
    }
    best.map(|(candidate, _)| candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_quoted_like_upstream() {
        let string = |text: &str| format_argument(&Value::from(text));
        assert_eq!(string("YYYY-MM-DD"), "YYYY-MM-DD");
        assert_eq!(string(", "), "\", \"");
        assert_eq!(string("\"a\":\"b\""), "\"a\":\"b\"");
        assert_eq!(string("item => item.name"), "item => item.name");
        assert_eq!(string("'x'"), "'x'");
        assert_eq!(string("a\"b"), "\"a\"b\"");
        assert_eq!(format_argument(&Value::Number(2.0)), "2");
        assert_eq!(format_argument(&Value::Bool(true)), "true");
        assert_eq!(format_argument(&Value::Null), "null");
        assert_eq!(quote_parameter("\"a\nb\""), "\"\"a\nb\"\"");
    }

    #[test]
    fn suggestions_need_a_close_name() {
        let names = ["upper", "lower", "trim"];
        assert_eq!(similar_filter("uper", names.into_iter()), Some("upper"));
        assert_eq!(similar_filter("toString", names.into_iter()), None);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
    }
}
