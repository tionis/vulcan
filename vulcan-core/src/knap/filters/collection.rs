//! Collection filters: selecting (`first`, `last`, `nth`, `slice`,
//! `where`, `compact`, `unique`), reshaping (`map`, `merge`, `object`,
//! `reverse`, `sort`, `split`, `join`, `template`), and measuring
//! (`length`, `sum`), plus `parse_json`. Several return JSON text rather
//! than a typed collection, exactly where upstream's do; the next filter or
//! loop reads it back (§3).

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::LazyLock;

use super::params::{
    clean_param_token, clean_scalar_param, js_trim, parse_int, split_param_list, split_param_pair,
    split_params, unquote_param_token, unquote_scalar_param, unwrap_param_list,
};
use super::regex::{next_boundary, JsRegex, RegexError, Replacement};
use super::text::{compiled, slice_bounds};
use super::{
    array_input_value, collection_input_value, filter, finite_number, input_value, own_property,
    own_property_at_path, regex, text_result, validated, FilterContext, FilterFailure, FilterInput,
    FilterRegistry,
};
use crate::knap::value::{count, format_number, utf16_len, Map, Value};
use crate::knap::WarningCode;

pub(super) fn register(registry: &mut FilterRegistry) {
    registry.insert("compact", filter(compact));
    registry.insert("first", filter(first));
    registry.insert("join", filter(join));
    registry.insert("last", filter(last));
    registry.insert("length", filter(length));
    registry.insert("map", validated(map, validate_map));
    registry.insert("merge", filter(merge));
    registry.insert("nth", validated(nth, validate_nth));
    registry.insert("object", validated(object, validate_object));
    registry.insert("parse_json", filter(parse_json));
    registry.insert("reverse", filter(reverse));
    registry.insert("slice", validated(slice, validate_slice));
    registry.insert("sort", validated(sort, validate_sort));
    registry.insert("split", filter(split));
    registry.insert("sum", validated(sum, validate_sum));
    registry.insert("template", validated(template, validate_template));
    registry.insert("unique", filter(unique));
    registry.insert("where", validated(where_filter, validate_where));
}

type Result<T> = std::result::Result<T, FilterFailure>;

/// `JSON.stringify` of a value built by a filter, charged.
fn json_result(value: &Value, context: &mut FilterContext<'_>) -> Result<Value> {
    context.check_value(value)?;
    let json = value.to_json();
    context.charge(json.len())?;
    text_result(json)
}

/// Whether the text is empty or reads `undefined` or `null`, which several
/// filters treat as no input.
fn is_blank_input(text: &str) -> bool {
    text.is_empty() || text == "undefined" || text == "null"
}

fn first(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    Ok(match array_input_value(input, context)? {
        Value::Array(items) => items.first().cloned().unwrap_or(Value::Null),
        other => other,
    })
}

fn last(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    Ok(match array_input_value(input, context)? {
        Value::Array(items) => items.last().cloned().unwrap_or(Value::Null),
        other => other,
    })
}

fn length(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    Ok(match input_value(input, context, true)? {
        Value::Array(items) => count(items.len()),
        Value::Object(map) => count(map.len()),
        _ => count(utf16_len(input.text)),
    })
}

fn compact(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let empty = |value: &Value| match value {
        Value::Undefined | Value::Null => true,
        Value::String(text) => js_trim(text).is_empty(),
        _ => false,
    };
    Ok(match input_value(input, context, false)? {
        Value::Array(items) => {
            Value::array(items.iter().filter(|item| !empty(item)).cloned().collect())
        }
        Value::Object(map) => Value::object(
            map.iter()
                .filter(|(_, item)| !empty(item))
                .map(|(key, item)| (key.clone(), item.clone()))
                .collect(),
        ),
        other => other,
    })
}

fn join(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    if is_blank_input(input.text) {
        return text_result("");
    }
    let Some(Value::Array(items)) = context.parse_json(input.text)? else {
        return Ok(input.text_value());
    };
    let separator = match param {
        Some(param) => unquote_scalar_param(Some(param))
            .unwrap_or(",")
            .replace("\\n", "\n"),
        None => ",".to_owned(),
    };
    let mut out = context.builder();
    for (index, item) in items.iter().enumerate() {
        context.step()?;
        if index > 0 {
            out.push(&separator)?;
        }
        if !item.is_nullish() {
            out.push(&item.to_js_string())?;
        }
    }
    text_result(context.finish(out)?)
}

fn split(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let text: &str = input.text;
    let Some(param) = param else {
        let parts = characters(text, context)?;
        return json_result(&parts, context);
    };
    let separator = unquote_scalar_param(Some(param)).unwrap_or("");
    let parts = if utf16_len(separator) == 1 || !context.allow_regex {
        if separator.is_empty() {
            characters(text, context)?
        } else {
            let mut parts = Vec::new();
            for part in text.split(separator) {
                context.step()?;
                parts.push(Value::from(part));
            }
            Value::array(parts)
        }
    } else {
        let regex = JsRegex::new(separator, "").map_err(|error| match error {
            RegexError::Invalid(message) => FilterFailure::failed(message),
            RegexError::Unsupported(message) => FilterFailure::failed(format!(
                "unsupported regular expression /{separator}/: {message}"
            )),
        })?;
        split_regex(&regex, text, context)?
    };
    json_result(&parts, context)
}

/// `text.split('')`, by characters rather than UTF-16 code units (a Rust
/// string cannot hold the halves of a surrogate pair). Each part costs a
/// step before it is allocated, so a long text runs out of operations
/// instead of building millions of strings first.
fn characters(text: &str, context: &mut FilterContext<'_>) -> Result<Value> {
    let mut parts = Vec::new();
    for (index, char) in text.char_indices() {
        context.step()?;
        parts.push(Value::from(&text[index..index + char.len_utf8()]));
    }
    Ok(Value::array(parts))
}

/// `String.prototype.split` with a regular expression: captures are spliced
/// into the result, and an empty match at the start of the remaining text
/// does not split.
fn split_regex(regex: &JsRegex, text: &str, context: &mut FilterContext<'_>) -> Result<Value> {
    context.charge(text.len())?;
    if text.is_empty() {
        let matched = regex
            .captures_from(text, 0)
            .map_err(FilterFailure::failed)?
            .is_some_and(|captures| captures.get(0).is_some_and(|whole| whole.end() == 0));
        return Ok(Value::array(if matched {
            Vec::new()
        } else {
            vec![Value::from("")]
        }));
    }
    let mut parts = Vec::new();
    let mut start = 0;
    let mut position = 0;
    while position < text.len() {
        let found = regex
            .captures_from(text, position)
            .map_err(FilterFailure::failed)?;
        let stop = found
            .as_ref()
            .and_then(|captures| captures.get(0))
            .map_or(text.len(), |whole| whole.start());
        regex.charge_search(text, position, stop, context)?;
        let Some(captures) = found else {
            break;
        };
        context.step()?;
        let Some(whole) = captures.get(0) else {
            break;
        };
        if whole.start() >= text.len() {
            break;
        }
        if whole.end() == start {
            position = next_boundary(text, whole.start());
            continue;
        }
        parts.push(Value::from(&text[start..whole.start()]));
        for index in 1..captures.len() {
            parts.push(
                captures
                    .get(index)
                    .map_or(Value::Undefined, |group| Value::from(group.as_str())),
            );
        }
        start = whole.end();
        position = if whole.end() == whole.start() {
            next_boundary(text, whole.end())
        } else {
            whole.end()
        };
    }
    parts.push(Value::from(&text[start..]));
    Ok(Value::array(parts))
}

fn merge(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    if is_blank_input(input.text) {
        return text_result("[]");
    }
    let mut values = match input.value {
        Value::Array(items) => items.to_vec(),
        _ => match context.parse_json(input.text)? {
            Some(Value::Array(items)) => items.to_vec(),
            _ => vec![input.text_value()],
        },
    };
    let Some(param) = param else {
        return json_result(&Value::array(values), context);
    };
    let list = match context.raw_arguments {
        [Value::String(single)] if single.contains(',') => single.to_string(),
        _ => param.to_owned(),
    };
    for item in split_param_list(&list) {
        context.step()?;
        values.push(Value::from(unquote_param_token(&item)));
    }
    json_result(&Value::array(values), context)
}

/// The positive positions and the group size of `nth:1,2:5`.
fn nth_basis(param: &str) -> (Vec<i64>, Option<i64>) {
    let mut parts = param.split(':').map(js_trim);
    let positions = parts.next().unwrap_or("");
    let basis = parts.next().unwrap_or("");
    let positions = positions
        .split(',')
        .filter_map(|position| parse_int(js_trim(position)))
        .filter(|position| *position > 0)
        .collect();
    (positions, parse_int(basis))
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn validate_nth(param: Option<&str>) -> std::result::Result<(), String> {
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Ok(());
    };
    if param.contains(':') {
        let mut parts = param.split(':').map(js_trim);
        let positions = parts.next().unwrap_or("");
        let basis = parts.next().unwrap_or("");
        let invalid = positions
            .split(',')
            .map(|position| parse_int(js_trim(position)))
            .any(|n| n.is_none_or(|n| n < 1));
        if invalid {
            return Err("positions must be positive numbers (e.g., nth:1,2,3:7)".to_owned());
        }
        if parse_int(basis).is_none_or(|basis| basis < 1) {
            return Err("basis must be a positive number (e.g., nth:1,2,3:7)".to_owned());
        }
        return Ok(());
    }
    let expression = js_trim(param);
    let multiplier = expression.strip_suffix('n').is_some_and(is_digits);
    let offset = expression.strip_prefix("n+").is_some_and(is_digits);
    if is_digits(expression) || multiplier || offset {
        Ok(())
    } else {
        Err(
            "invalid syntax. Use number (2), multiplier (5n), offset (n+7), or basis (1,2:5)"
                .to_owned(),
        )
    }
}

fn nth(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let data = array_input_value(input, context)?;
    let Value::Array(items) = &data else {
        if let Value::String(text) = &data {
            if !is_blank_input(text) && Value::from_json(input.text).is_err() {
                context.warn(
                    WarningCode::InvalidFilterInput,
                    "Could not parse value as a JSON array",
                );
            }
        }
        return Ok(data);
    };
    let Some(param) = param else {
        return Ok(data);
    };
    let keep = |predicate: &dyn Fn(i64) -> bool| -> Value {
        Value::array(
            items
                .iter()
                .enumerate()
                .filter(|(index, _)| {
                    predicate(i64::try_from(*index).map_or(i64::MAX, |index| index + 1))
                })
                .map(|(_, item)| item.clone())
                .collect(),
        )
    };
    if param.contains(':') {
        let (positions, basis) = nth_basis(param);
        return Ok(match basis.filter(|basis| *basis != 0) {
            // `index % basis` takes the sign of the index, never negative.
            Some(basis) => {
                keep(&|position| positions.contains(&((position - 1) % basis.abs() + 1)))
            }
            None => Value::array(Vec::new()),
        });
    }
    let expression = js_trim(param);
    if is_digits(expression) {
        let target = parse_int(expression);
        return Ok(keep(&|position| Some(position) == target));
    }
    if let Some(multiplier) = expression
        .strip_suffix('n')
        .filter(|digits| is_digits(digits))
    {
        let multiplier = parse_int(multiplier).unwrap_or(0);
        return Ok(if multiplier == 0 {
            Value::array(Vec::new())
        } else {
            keep(&|position| position % multiplier == 0)
        });
    }
    if let Some(offset) = expression
        .strip_prefix("n+")
        .filter(|digits| is_digits(digits))
    {
        let offset = parse_int(offset).unwrap_or(0);
        return Ok(keep(&|position| position >= offset));
    }
    Ok(data)
}

const OBJECT_OPTIONS: [&str; 3] = ["array", "keys", "values"];

fn validate_object(param: Option<&str>) -> std::result::Result<(), String> {
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Err("requires a parameter: \"array\", \"keys\", or \"values\"".to_owned());
    };
    let option = clean_scalar_param(Some(param)).unwrap_or_default();
    if OBJECT_OPTIONS.contains(&option.as_str()) {
        Ok(())
    } else {
        Err(format!(
            "invalid parameter \"{option}\". Use \"array\", \"keys\", or \"values\""
        ))
    }
}

/// `Object.entries` of an array or object.
fn entries(value: &Value) -> Vec<(String, Value)> {
    match value {
        Value::Object(map) => map
            .iter()
            .map(|(key, item)| (key.clone(), item.clone()))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, item)| (index.to_string(), item.clone()))
            .collect(),
        _ => Vec::new(),
    }
}

fn object(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let option = clean_scalar_param(param);
    match Value::from_json(input.text) {
        Ok(parsed @ (Value::Array(_) | Value::Object(_))) => {
            context.charge(input.text.len())?;
            let pairs = entries(&parsed);
            let result = match option.as_deref() {
                Some("array") => Value::array(
                    pairs
                        .into_iter()
                        .map(|(key, item)| Value::array(vec![Value::from(key), item]))
                        .collect(),
                ),
                Some("keys") => {
                    Value::array(pairs.into_iter().map(|(key, _)| Value::from(key)).collect())
                }
                Some("values") => Value::array(pairs.into_iter().map(|(_, item)| item).collect()),
                _ => return Ok(input.text_value()),
            };
            json_result(&result, context)
        }
        Ok(_) => Ok(input.text_value()),
        Err(_) => {
            context.warn(
                WarningCode::InvalidFilterInput,
                "Could not parse value as JSON",
            );
            Ok(input.text_value())
        }
    }
}

fn parse_json(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    if !matches!(input.value, Value::String(_)) {
        return Ok(input.value.clone());
    }
    if let Some(parsed) = context.parse_json(input.text)? {
        return Ok(parsed);
    }
    context.warn(
        WarningCode::InvalidFilterInput,
        "Could not parse value as JSON",
    );
    Ok(input.text_value())
}

fn reverse(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    if is_blank_input(input.text) {
        return text_result("");
    }
    match context.parse_json(input.text)? {
        Some(Value::Array(items)) => json_result(
            &Value::array(items.iter().rev().cloned().collect()),
            context,
        ),
        Some(Value::Object(map)) => json_result(
            &Value::object(
                map.iter()
                    .rev()
                    .map(|(key, item)| (key.clone(), item.clone()))
                    .collect(),
            ),
            context,
        ),
        Some(_) => Ok(input.text_value()),
        None => text_result(input.text.chars().rev().collect::<String>()),
    }
}

fn slice_parts(param: &str) -> Vec<String> {
    split_params(unwrap_param_list(param))
        .iter()
        .map(|part| clean_param_token(part))
        .collect()
}

fn validate_slice(param: Option<&str>) -> std::result::Result<(), String> {
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Err("requires at least a start index (e.g., slice:0,5)".to_owned());
    };
    let parts = slice_parts(param);
    if parts.len() > 2 {
        return Err("accepts at most 2 parameters: start and end".to_owned());
    }
    for part in &parts {
        if !part.is_empty() && parse_int(part).is_none() {
            return Err(format!("\"{part}\" is not a valid number"));
        }
    }
    Ok(())
}

fn slice(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let Some(param) = param else {
        return Ok(input.text_value());
    };
    let text: &str = input.text;
    if text.is_empty() {
        return Ok(input.text_value());
    }
    let bounds: Vec<Option<i64>> = slice_parts(param)
        .iter()
        .map(|part| {
            if part.is_empty() {
                None
            } else {
                parse_int(part)
            }
        })
        .collect();
    let start = bounds.first().copied().flatten();
    let end = bounds.get(1).copied().flatten();
    let parsed = context.parse_json(text)?;
    if parsed.is_none() && text.starts_with(['[', '{']) {
        context.warn(
            WarningCode::InvalidFilterInput,
            "Could not parse structured value as JSON",
        );
    }
    if let Some(Value::Array(items)) = parsed {
        let (from, to) = slice_bounds(items.len(), start, end);
        let sliced = &items[from..to];
        if let [only] = sliced {
            return text_result(if only.is_nullish() {
                String::new()
            } else {
                only.to_js_string()
            });
        }
        return json_result(&Value::array(sliced.to_vec()), context);
    }
    text_result(slice_utf16_range(text, start, end))
}

/// `text.slice(start, end)` in UTF-16 code units, moved inward to character
/// boundaries.
fn slice_utf16_range(text: &str, start: Option<i64>, end: Option<i64>) -> String {
    let (from, to) = slice_bounds(utf16_len(text), start, end);
    let mut units = 0;
    let mut out = String::new();
    for char in text.chars() {
        let width = char.len_utf16();
        if units >= from && units + width <= to {
            out.push(char);
        }
        units += width;
        if units >= to {
            break;
        }
    }
    out
}

fn sort_params(param: Option<&str>) -> (Option<String>, String) {
    let Some(param) = param else {
        return (None, "asc".to_owned());
    };
    let parts: Vec<String> = split_params(unwrap_param_list(param))
        .iter()
        .map(|part| clean_param_token(part))
        .collect();
    if parts.len() == 1 && (parts[0] == "asc" || parts[0] == "desc") {
        return (None, parts[0].clone());
    }
    let property = parts.first().filter(|part| !part.is_empty()).cloned();
    let direction = parts
        .get(1)
        .filter(|part| !part.is_empty())
        .cloned()
        .unwrap_or_else(|| "asc".to_owned());
    (property, direction)
}

fn validate_sort(param: Option<&str>) -> std::result::Result<(), String> {
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Ok(());
    };
    let parts: Vec<String> = split_params(unwrap_param_list(param))
        .iter()
        .map(|part| clean_param_token(part))
        .collect();
    if parts.len() > 2 {
        return Err("accepts at most a property and direction".to_owned());
    }
    if parts.len() == 2 && parts[0].is_empty() {
        return Err("property cannot be empty".to_owned());
    }
    let direction = if parts.len() == 1 && (parts[0] == "asc" || parts[0] == "desc") {
        parts[0].clone()
    } else {
        parts
            .get(1)
            .filter(|part| !part.is_empty())
            .cloned()
            .unwrap_or_else(|| "asc".to_owned())
    };
    if direction == "asc" || direction == "desc" {
        Ok(())
    } else {
        Err(format!(
            "invalid direction \"{direction}\". Use \"asc\" or \"desc\""
        ))
    }
}

/// Upstream's `propertyValue`: plain property reads through objects and
/// arrays along a dotted path.
fn sort_property(value: &Value, property: Option<&str>) -> Value {
    let Some(property) = property else {
        return value.clone();
    };
    let mut current = value.clone();
    for key in property.split('.') {
        current = match &current {
            Value::Array(_) | Value::Object(_) => current.property_str(key),
            _ => Value::Undefined,
        };
    }
    current
}

/// Upstream's `compareValues`, made total: two missing values are equal,
/// and `NaN` differences count as equal, where JavaScript's sort would be
/// inconsistent.
#[allow(clippy::float_cmp)]
fn compare_values(left: &Value, right: &Value) -> Ordering {
    let strictly_equal = match (left, right) {
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => a == b,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Array(a), Value::Array(b)) => std::sync::Arc::ptr_eq(a, b),
        (Value::Object(a), Value::Object(b)) => std::sync::Arc::ptr_eq(a, b),
        _ => false,
    };
    if strictly_equal {
        return Ordering::Equal;
    }
    match (left.is_nullish(), right.is_nullish()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    if let (Value::Number(a), Value::Number(b)) = (left, right) {
        return a.partial_cmp(b).unwrap_or(Ordering::Equal);
    }
    let text = |value: &Value| match value {
        Value::String(text) => text.to_string(),
        other => other.to_json(),
    };
    text(left).encode_utf16().cmp(text(right).encode_utf16())
}

fn sort(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let value = input_value(input, context, false)?;
    let Value::Array(items) = &value else {
        return Ok(value);
    };
    let (property, direction) = sort_params(param);
    let keyed: Vec<(Value, Value)> = items
        .iter()
        .map(|item| (sort_property(item, property.as_deref()), item.clone()))
        .collect();
    let mut comparisons = 0usize;
    let mut compared_bytes = 0usize;
    let mut sorted = keyed;
    sorted.sort_by(|(left, _), (right, _)| {
        comparisons += 1;
        for side in [left, right] {
            if let Value::String(text) = side {
                compared_bytes = compared_bytes.saturating_add(text.len());
            }
        }
        let comparison = compare_values(left, right);
        if left.is_nullish() || right.is_nullish() || direction != "desc" {
            comparison
        } else {
            comparison.reverse()
        }
    });
    for _ in 0..comparisons {
        context.step()?;
    }
    context.charge(compared_bytes)?;
    Ok(Value::array(
        sorted.into_iter().map(|(_, item)| item).collect(),
    ))
}

fn path_param(param: Option<&str>, exact: usize, what: &str) -> std::result::Result<(), String> {
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Ok(());
    };
    let parts = split_params(unwrap_param_list(param));
    if parts.len() != exact {
        return Err(what.to_owned());
    }
    let path = unquote_param_token(&parts[0]);
    if path.is_empty() {
        return Err("property path cannot be empty".to_owned());
    }
    if path.split('.').any(str::is_empty) {
        return Err("property path cannot contain empty segments".to_owned());
    }
    Ok(())
}

fn validate_sum(param: Option<&str>) -> std::result::Result<(), String> {
    path_param(param, 1, "accepts at most one property path")
}

fn validate_where(param: Option<&str>) -> std::result::Result<(), String> {
    if param.is_none_or(str::is_empty) {
        return Err("requires a property path and value".to_owned());
    }
    path_param(param, 2, "requires exactly a property path and value")
}

fn sum(input: &FilterInput<'_>, _: Option<&str>, context: &mut FilterContext<'_>) -> Result<Value> {
    let value = collection_input_value(input, context, false)?;
    let Value::Array(items) = &value else {
        return Ok(value);
    };
    let path = match context.raw_arguments.first() {
        None => None,
        Some(Value::String(path)) if !path.is_empty() => Some(path.to_string()),
        Some(_) => return Ok(value),
    };
    let mut total = 0.0;
    for item in items.iter() {
        context.step()?;
        let candidate = match &path {
            Some(path) => match own_property_at_path(item, path) {
                Some(found) => found,
                None => continue,
            },
            None => item.clone(),
        };
        if let Some(number) = finite_number(&candidate) {
            total += number;
        }
    }
    Ok(Value::Number(total))
}

/// JavaScript's `===` between scalars.
#[allow(clippy::float_cmp)]
fn strictly_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => a == b,
        (Value::String(a), Value::String(b)) => a == b,
        _ => false,
    }
}

fn where_filter(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let value = collection_input_value(input, context, false)?;
    let Value::Array(items) = &value else {
        return Ok(value);
    };
    let (Some(Value::String(path)), Some(expected)) =
        (context.raw_arguments.first(), context.raw_arguments.get(1))
    else {
        return Ok(value);
    };
    let scalar = matches!(
        expected,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
    );
    if path.is_empty() || !scalar {
        return Ok(value);
    }
    let (path, expected) = (path.clone(), expected.clone());
    let mut kept = Vec::new();
    for item in items.iter() {
        context.step()?;
        if own_property_at_path(item, &path).is_some_and(|found| strictly_equal(&found, &expected))
        {
            kept.push(item.clone());
        }
    }
    Ok(Value::array(kept))
}

/// `/^\s*(\w+)\s*=>\s*(.+)$/`: the argument name and body of an arrow.
fn arrow(param: &str) -> Option<(&str, &str)> {
    static ARROW: LazyLock<JsRegex> = LazyLock::new(|| compiled("^\\s*(\\w+)\\s*=>\\s*(.+)$", ""));
    let captures = ARROW.captures_from(param, 0).ok()??;
    Some((captures.get(1)?.as_str(), captures.get(2)?.as_str()))
}

fn validate_map(param: Option<&str>) -> std::result::Result<(), String> {
    const USAGE: &str = "requires a property path or arrow function (e.g., map:\"name\")";
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Err(USAGE.to_owned());
    };
    if arrow(param).is_some() {
        return Ok(());
    }
    let parts = split_params(unwrap_param_list(param));
    if parts.len() != 1 || unquote_param_token(&parts[0]).is_empty() {
        return Err(USAGE.to_owned());
    }
    if unquote_param_token(&parts[0]).split('.').any(str::is_empty) {
        return Err("property path cannot contain empty segments".to_owned());
    }
    Ok(())
}

fn map(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let Some(param) = param else {
        return Ok(input.text_value());
    };
    if let Some((name, body)) = arrow(param) {
        return map_with_arrow(input, name, body, context);
    }
    let path = match context.raw_arguments.first() {
        Some(Value::String(path)) => Some(path.to_string()),
        Some(_) => None,
        None => Some(unquote_param_token(unwrap_param_list(param)).to_owned()),
    };
    let value = collection_input_value(input, context, false)?;
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return Ok(value);
    };
    let Value::Array(items) = &value else {
        return Ok(value);
    };
    let mut mapped = Vec::with_capacity(items.len());
    for item in items.iter() {
        context.step()?;
        mapped.push(own_property_at_path(item, &path).unwrap_or(Value::Null));
    }
    Ok(Value::array(mapped))
}

fn map_with_arrow(
    input: &FilterInput<'_>,
    name: &str,
    body: &str,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let items = match context.parse_json(input.text)? {
        Some(Value::Array(items)) => items.to_vec(),
        Some(_) => return Ok(input.text_value()),
        None => vec![input.text_value()],
    };
    let placeholder = compile_dynamic(&format!("\\$\\{{{name}\\}}"), "g")?;
    let member = compile_dynamic(&format!("{name}\\.([\\w.\\[\\]]+)"), "g")?;
    let mut mapped = Vec::with_capacity(items.len());
    for item in &items {
        context.step()?;
        let mut expression = js_trim(body);
        if expression.starts_with('(') && expression.ends_with(')') && expression.len() >= 2 {
            expression = js_trim(&expression[1..expression.len() - 1]);
        }
        let object_literal = expression.starts_with('{') && expression.ends_with('}');
        let string_literal = expression.len() >= 2
            && ((expression.starts_with('"') && expression.ends_with('"'))
                || (expression.starts_with('\'') && expression.ends_with('\'')));
        if object_literal && expression.len() >= 2 {
            let mut object = Map::new();
            for assignment in split_params(&expression[1..expression.len() - 1]) {
                let (key, value) = split_param_pair(&assignment);
                let Some(value) = value else {
                    continue;
                };
                let key = strip_quotes_once(key);
                let evaluated = evaluate_expression(value, item, &member, context)?;
                object.insert(key.to_owned(), evaluated);
            }
            mapped.push(Value::object(object));
        } else if string_literal {
            let literal = &expression[1..expression.len() - 1];
            let replacement = item.to_js_string();
            mapped.push(Value::from(regex::replace(
                &placeholder,
                literal,
                Replacement::Pattern(&replacement),
                context,
            )?));
        } else {
            mapped.push(evaluate_expression(body, item, &member, context)?);
        }
    }
    json_result(&Value::array(mapped), context)
}

fn compile_dynamic(pattern: &str, flags: &str) -> Result<JsRegex> {
    JsRegex::new(pattern, flags).map_err(|error| match error {
        RegexError::Invalid(message) | RegexError::Unsupported(message) => {
            FilterFailure::failed(message)
        }
    })
}

/// `key.replace(/^['"](.+)['"]$/, '$1')`.
fn strip_quotes_once(key: &str) -> &str {
    let quoted = key.len() >= 3
        && key.starts_with(['"', '\''])
        && key.ends_with(['"', '\''])
        && !key[1..key.len() - 1].contains(['\n', '\r', '\u{2028}', '\u{2029}']);
    if quoted {
        &key[1..key.len() - 1]
    } else {
        key
    }
}

/// Upstream's `evaluateExpression`: a string item stands for itself;
/// otherwise `name.path` references become the JSON of what they read, and
/// the result is parsed as JSON or kept as text without one pair of quotes.
fn evaluate_expression(
    expression: &str,
    item: &Value,
    member: &JsRegex,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    if matches!(item, Value::String(_)) {
        return Ok(item.clone());
    }
    let mut replacer = |captures: &super::regex::Captures<'_>| {
        let path = captures.get(1).map_or("", |found| found.as_str());
        let mut current = item.clone();
        for key in path.split(['.', '[', ']']).filter(|key| !key.is_empty()) {
            current = own_property(&current, key).unwrap_or(Value::Undefined);
        }
        match current {
            Value::Undefined => "undefined".to_owned(),
            other => other.to_json(),
        }
    };
    let result = regex::replace(
        member,
        expression,
        Replacement::With(&mut replacer),
        context,
    )?;
    if let Some(parsed) = context.parse_json(&result)? {
        return Ok(parsed);
    }
    Ok(Value::from(strip_quotes_once(&result)))
}

fn validate_template(param: Option<&str>) -> std::result::Result<(), String> {
    if param.is_none_or(str::is_empty) {
        Err("requires a template string (e.g., template:\"${name}\")".to_owned())
    } else {
        Ok(())
    }
}

fn template(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let Some(param) = param else {
        return Ok(input.text_value());
    };
    let template = unquote_scalar_param(Some(param)).unwrap_or("").to_owned();
    let items = match context.parse_json(input.text)? {
        Some(Value::Array(items)) => items.to_vec(),
        Some(other) => vec![other],
        None => vec![input.text_value()],
    };
    let mut out = context.builder();
    for (index, item) in items.iter().enumerate() {
        context.step()?;
        if index > 0 {
            out.push("\n\n")?;
        }
        let rendered = fill_template(item, &template, context)?;
        out.push(&rendered)?;
    }
    text_result(context.finish(out)?)
}

/// Upstream's `replaceTemplateVariables`.
fn fill_template(item: &Value, template: &str, context: &mut FilterContext<'_>) -> Result<String> {
    static VARIABLE: LazyLock<JsRegex> = LazyLock::new(|| compiled("\\$\\{([\\w.]+)\\}", "g"));
    let object = match item {
        Value::String(text) => {
            let mut object = parse_object_string(text, context)?;
            if matches!(object.get("str"), None | Some(Value::Undefined)) {
                object.insert("str".to_owned(), item.clone());
            }
            Value::object(object)
        }
        other => other.clone(),
    };
    let mut replacer = |captures: &super::regex::Captures<'_>| {
        let path = captures.get(1).map_or("", |found| found.as_str());
        match own_property_at_path(&object, path) {
            None | Some(Value::Undefined) => String::new(),
            Some(Value::String(text)) if &*text == "undefined" => String::new(),
            Some(value) => value.to_js_string(),
        }
    };
    let filled = regex::replace(
        &VARIABLE,
        template,
        Replacement::With(&mut replacer),
        context,
    )?;
    let filled = filled.replace("\\n", "\n");
    let lines: Vec<&str> = filled
        .split('\n')
        .filter(|line| !js_trim(line).is_empty())
        .collect();
    Ok(js_trim(&lines.join("\n")).to_owned())
}

/// Upstream's `parseObjectString`: `key: value` pairs read out of a string.
fn parse_object_string(text: &str, context: &mut FilterContext<'_>) -> Result<Map> {
    static PAIR: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("(\\w+):\\s*(\"(?:\\\\.|[^\"\\\\])*\"|[^,}]+)", "g"));
    let mut object = Map::new();
    let mut position = 0;
    context.charge(text.len())?;
    while position <= text.len() {
        let Some(captures) = PAIR
            .captures_from(text, position)
            .map_err(FilterFailure::failed)?
        else {
            break;
        };
        context.step()?;
        let (Some(whole), Some(key), Some(value)) =
            (captures.get(0), captures.get(1), captures.get(2))
        else {
            break;
        };
        let mut value = value.as_str();
        if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            value = &value[1..value.len() - 1];
        }
        object.insert(
            key.as_str().to_owned(),
            if value == "undefined" {
                Value::Undefined
            } else {
                Value::from(value)
            },
        );
        position = if whole.end() == whole.start() {
            next_boundary(text, whole.end())
        } else {
            whole.end()
        };
    }
    Ok(object)
}

fn unique(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    match context.parse_json(input.text)? {
        Some(Value::Array(items)) => {
            let primitives = items
                .iter()
                .all(|item| !matches!(item, Value::Null | Value::Array(_) | Value::Object(_)));
            let mut seen = HashSet::new();
            let mut kept = Vec::new();
            for item in items.iter() {
                context.step()?;
                let key = if primitives {
                    primitive_key(item)
                } else {
                    let json = item.to_json();
                    context.charge(json.len())?;
                    json
                };
                if seen.insert(key) {
                    kept.push(item.clone());
                }
            }
            json_result(&Value::array(kept), context)
        }
        Some(Value::Object(map)) => {
            let mut seen = HashSet::new();
            let mut kept = Vec::new();
            for (key, item) in map.iter().rev() {
                context.step()?;
                let json = item.to_json();
                context.charge(json.len())?;
                if seen.insert(json) {
                    kept.push((key.clone(), item.clone()));
                }
            }
            kept.reverse();
            json_result(&Value::object(kept.into_iter().collect()), context)
        }
        _ => Ok(input.text_value()),
    }
}

/// A `Set` key for a JSON primitive: the type and the value.
fn primitive_key(value: &Value) -> String {
    match value {
        Value::Number(number) => format!("n{}", format_number(*number)),
        Value::String(text) => format!("s{text}"),
        Value::Bool(value) => format!("b{value}"),
        _ => String::from("u"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_slices_follow_javascript_indexes() {
        assert_eq!(slice_utf16_range("hello", Some(1), Some(4)), "ell");
        assert_eq!(slice_utf16_range("hello", Some(-3), None), "llo");
        assert_eq!(slice_utf16_range("a😀b", Some(1), Some(3)), "😀");
        assert_eq!(slice_utf16_range("a😀b", Some(2), None), "b");
    }

    #[test]
    fn comparisons_are_total() {
        assert_eq!(
            compare_values(&Value::Null, &Value::Undefined),
            Ordering::Equal
        );
        assert_eq!(
            compare_values(&Value::Null, &Value::from(1.0)),
            Ordering::Greater
        );
        assert_eq!(
            compare_values(&Value::from(f64::NAN), &Value::from(1.0)),
            Ordering::Equal
        );
        assert_eq!(
            compare_values(&Value::from("10"), &Value::from(9.0)),
            Ordering::Less
        );
    }
}
