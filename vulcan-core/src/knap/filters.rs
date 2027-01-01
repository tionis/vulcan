//! The filter interface, the registry, and the standard filters
//! (`docs/design/knap.md` §4.8), ported from upstream's `src/filters/` at
//! [`super::REVIEWED_COMMIT`].
//!
//! A filter receives what upstream's filters receive: the value's text form
//! with the typed value beside it, the re-serialized parameter string, and
//! the evaluated arguments before serialization. Each filter charges the
//! work it does in proportion to its input and output (§4.13) and checks
//! values it builds against `max_value_length` as they grow.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::limits::{Budget, Fault};
use super::value::{is_js_whitespace, utf16_len, Map, Value};
use super::{ErrorCode, WarningCode};

mod collection;
mod date;
mod markdown;
mod number;
pub(crate) mod params;
mod regex;
mod text;

pub use date::Clock;

/// The value a filter is applied to.
pub struct FilterInput<'a> {
    /// The value's text form (upstream's string argument).
    pub text: &'a Arc<str>,
    /// The typed value before stringification (upstream's `rawValue`).
    pub value: &'a Value,
}

impl FilterInput<'_> {
    /// The text form as a string value, shared rather than copied.
    #[must_use]
    pub fn text_value(&self) -> Value {
        Value::String(Arc::clone(self.text))
    }
}

/// What a filter may use besides its input and parameter string.
pub struct FilterContext<'a> {
    /// The evaluated arguments, quoted strings decoded (upstream's
    /// `rawArguments`).
    pub raw_arguments: &'a [Value],
    /// `false` makes `split` literal and disables regex replacements.
    pub allow_regex: bool,
    /// The time zone and current time of the render, for the date filters.
    pub(crate) clock: &'a Clock,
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

    /// Charges for work on `bytes` of string data.
    pub fn charge(&mut self, bytes: usize) -> Result<(), FilterFailure> {
        self.budget.touch(bytes).map_err(FilterFailure::from_fault)
    }

    /// Charges one operation.
    pub fn step(&mut self) -> Result<(), FilterFailure> {
        self.budget.step().map_err(FilterFailure::from_fault)
    }

    /// A string builder that fails once it passes `max_value_length`.
    pub(crate) fn builder(&self) -> Builder {
        Builder {
            out: String::new(),
            units: 0,
            limit: self.budget.limits.max_value_length,
        }
    }

    /// `JSON.parse`, charged for the text it reads; `None` where JavaScript
    /// would throw.
    pub(crate) fn parse_json(&mut self, text: &str) -> Result<Option<Value>, FilterFailure> {
        let rest = text.trim_start_matches([' ', '\t', '\n', '\r']);
        let json_start = rest.starts_with(['[', '{', '"', '-', 't', 'f', 'n'])
            || rest.starts_with(|char: char| char.is_ascii_digit());
        if !json_start {
            return Ok(None);
        }
        self.charge(text.len())?;
        Ok(Value::from_json(text).ok())
    }

    /// Finishes a builder, charging for what it built.
    pub(crate) fn finish(&mut self, builder: Builder) -> Result<String, FilterFailure> {
        self.charge(builder.out.len())?;
        Ok(builder.out)
    }
}

/// A string under construction, checked against `max_value_length` in
/// UTF-16 code units as it grows, so a filter never builds far more than
/// the limit allows before failing.
pub(crate) struct Builder {
    out: String,
    units: usize,
    limit: usize,
}

impl Builder {
    pub(crate) fn push(&mut self, text: &str) -> Result<(), FilterFailure> {
        self.grow(utf16_len(text))?;
        self.out.push_str(text);
        Ok(())
    }

    /// Appends `text` `count` times, checking the size before building it.
    pub(crate) fn repeat(&mut self, text: &str, count: usize) -> Result<(), FilterFailure> {
        self.grow(utf16_len(text).saturating_mul(count))?;
        for _ in 0..count {
            self.out.push_str(text);
        }
        Ok(())
    }

    fn grow(&mut self, units: usize) -> Result<(), FilterFailure> {
        self.units = self.units.saturating_add(units);
        if self.units > self.limit {
            return Err(FilterFailure::new(
                ErrorCode::LimitExceeded,
                "Template exceeded maxValueLength",
            ));
        }
        Ok(())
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

fn filter(apply: FilterFn) -> Filter {
    Filter {
        apply,
        validate: None,
    }
}

fn validated(apply: FilterFn, validate: ParamValidator) -> Filter {
    Filter {
        apply,
        validate: Some(validate),
    }
}

/// The standard filter preset: upstream's `standardFilters`. The HTML
/// cleanup filters are registered but fail with `UNSUPPORTED_FILTER` until
/// KNP.5 implements them on an HTML parser (§4.12).
#[must_use]
pub fn standard_filters() -> FilterRegistry {
    let mut registry = FilterRegistry::default();
    text::register(&mut registry);
    number::register(&mut registry);
    collection::register(&mut registry);
    markdown::register(&mut registry);
    date::register(&mut registry);
    for name in [
        "remove_attr",
        "remove_tags",
        "replace_tags",
        "strip_attr",
        "strip_tags",
    ] {
        registry.insert(name, filter(unsupported_html));
    }
    registry
}

/// The HTML cleanup filters before KNP.5: failing is better than rendering
/// with the markup they should have removed.
fn unsupported_html(
    _: &FilterInput<'_>,
    _: Option<&str>,
    _: &mut FilterContext<'_>,
) -> Result<Value, FilterFailure> {
    Err(FilterFailure::new(
        ErrorCode::UnsupportedFilter,
        "HTML cleanup filters are not supported yet",
    ))
}

// Upstream's `value_utils.ts`: the shapes a filter reads its input as.

/// `inputValue`: the typed collection, else the text parsed as a JSON
/// collection when it looks like one, else the text.
pub(crate) fn input_value(
    input: &FilterInput<'_>,
    context: &mut FilterContext<'_>,
    allow_leading_whitespace: bool,
) -> Result<Value, FilterFailure> {
    if matches!(input.value, Value::Array(_) | Value::Object(_)) {
        return Ok(input.value.clone());
    }
    parsed_collection(input, context, allow_leading_whitespace)
}

/// `collectionInputValue`: like [`input_value`], but a typed value that is
/// not a string stays as it is.
pub(crate) fn collection_input_value(
    input: &FilterInput<'_>,
    context: &mut FilterContext<'_>,
    allow_leading_whitespace: bool,
) -> Result<Value, FilterFailure> {
    match input.value {
        Value::String(_) => parsed_collection(input, context, allow_leading_whitespace),
        other => Ok(other.clone()),
    }
}

fn parsed_collection(
    input: &FilterInput<'_>,
    context: &mut FilterContext<'_>,
    allow_leading_whitespace: bool,
) -> Result<Value, FilterFailure> {
    let text = if allow_leading_whitespace {
        input.text.trim_start_matches(is_js_whitespace)
    } else {
        input.text
    };
    if text.starts_with(['[', '{']) {
        if let Some(parsed @ (Value::Array(_) | Value::Object(_))) =
            context.parse_json(input.text)?
        {
            return Ok(parsed);
        }
    }
    Ok(input.text_value())
}

/// `arrayInputValue`: the typed array, a typed non-string as it is, else
/// the text parsed as a JSON array, else the text.
pub(crate) fn array_input_value(
    input: &FilterInput<'_>,
    context: &mut FilterContext<'_>,
) -> Result<Value, FilterFailure> {
    match input.value {
        Value::String(_) => {}
        other => return Ok(other.clone()),
    }
    if input
        .text
        .trim_start_matches(is_js_whitespace)
        .starts_with('[')
    {
        if let Some(parsed @ Value::Array(_)) = context.parse_json(input.text)? {
            return Ok(parsed);
        }
    }
    Ok(input.text_value())
}

/// `mapStringValues`: applies `format` to every string in a value, keys
/// excepted.
pub(crate) fn map_string_values(
    value: &Value,
    context: &mut FilterContext<'_>,
    format: &mut dyn FnMut(&str, &mut FilterContext<'_>) -> Result<String, FilterFailure>,
) -> Result<Value, FilterFailure> {
    context.step()?;
    Ok(match value {
        Value::String(text) => Value::from(format(text, context)?),
        Value::Array(items) => {
            let mut mapped = Vec::with_capacity(items.len());
            for item in items.iter() {
                mapped.push(map_string_values(item, context, format)?);
            }
            Value::array(mapped)
        }
        Value::Object(map) => {
            let mut mapped = Map::with_capacity(map.len());
            for (key, item) in map.iter() {
                mapped.insert(key.clone(), map_string_values(item, context, format)?);
            }
            Value::object(mapped)
        }
        other => other.clone(),
    })
}

/// `finiteNumber`: a finite number, or a non-blank string that converts to
/// one.
pub(crate) fn finite_number(value: &Value) -> Option<f64> {
    let number = match value {
        Value::Number(number) => *number,
        Value::String(text) if !params::js_trim(text).is_empty() => value.to_number(),
        _ => return None,
    };
    number.is_finite().then_some(number)
}

/// Upstream's `ownPropertyAtPath`: own data properties along a dotted path;
/// `None` when a segment is missing or the path has an empty segment.
pub(crate) fn own_property_at_path(value: &Value, path: &str) -> Option<Value> {
    if path.is_empty() || path.split('.').any(str::is_empty) {
        return None;
    }
    let mut current = value.clone();
    for segment in path.split('.') {
        current = own_property(&current, segment)?;
    }
    Some(current)
}

/// Upstream's `ownProperty` with a string key: `None` when the property does
/// not exist (as opposed to existing with the value `undefined`).
pub(crate) fn own_property(value: &Value, key: &str) -> Option<Value> {
    match value {
        Value::Object(map) => map.get(key).cloned(),
        Value::Array(_) | Value::String(_) => {
            let property = value.property_str(key);
            (!matches!(property, Value::Undefined)).then_some(property)
        }
        _ => None,
    }
}

/// A string result.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn text_result(text: impl Into<Arc<str>>) -> Result<Value, FilterFailure> {
    Ok(Value::String(text.into()))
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
    clock: &Clock,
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
    // Every filter reads its input at least once.
    if let Err(fault) = budget.touch(input.text.len()) {
        return (Some(Err(fault)), Vec::new());
    }
    let mut context = FilterContext {
        raw_arguments,
        allow_regex,
        clock,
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
