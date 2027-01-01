//! Number filters: `calc`, `number_format`, and `round`.

use std::sync::LazyLock;

use super::params::{clean_scalar_param, js_trim, parse_float, parse_int, unquoted_params};
use super::regex::{self, JsRegex, Replacement};
use super::text::compiled;
use super::{
    collection_input_value, filter, finite_number, text_result, validated, FilterContext,
    FilterFailure, FilterInput, FilterRegistry,
};
use crate::knap::value::{format_number, Map, Value};
use crate::knap::WarningCode;

pub(super) fn register(registry: &mut FilterRegistry) {
    registry.insert("calc", validated(calc, validate_calc));
    registry.insert("number_format", filter(number_format));
    registry.insert("round", validated(round, validate_round));
}

type Result<T> = std::result::Result<T, FilterFailure>;

/// JavaScript's `Number.prototype.toFixed`; `None` for more than 100
/// digits, where JavaScript throws.
pub(super) fn to_fixed(number: f64, digits: usize) -> Option<String> {
    if digits > 100 {
        return None;
    }
    if !number.is_finite() || number.abs() >= 1e21 {
        return Some(format_number(number));
    }
    if number < 0.0 {
        return to_fixed(-number, digits).map(|fixed| format!("-{fixed}"));
    }
    // The exact decimal expansion, rounded half up as the specification
    // picks the larger of two equally close results.
    let exact = format!("{number:.1100}");
    let (whole, fraction) = exact.split_once('.').unwrap_or((&exact, ""));
    let mut digits_kept: Vec<u8> = whole
        .bytes()
        .chain(fraction.bytes().take(digits))
        .map(|byte| byte - b'0')
        .collect();
    if fraction
        .as_bytes()
        .get(digits)
        .is_some_and(|byte| *byte >= b'5')
    {
        let mut index = digits_kept.len();
        loop {
            if index == 0 {
                digits_kept.insert(0, 1);
                break;
            }
            index -= 1;
            if digits_kept[index] == 9 {
                digits_kept[index] = 0;
            } else {
                digits_kept[index] += 1;
                break;
            }
        }
    }
    let text: String = digits_kept
        .iter()
        .map(|digit| char::from(b'0' + digit))
        .collect();
    let split = text.len() - digits;
    Some(if digits == 0 {
        text
    } else {
        format!("{}.{}", &text[..split], &text[split..])
    })
}

/// The operator and operand of a `calc` parameter.
fn calc_operation(param: Option<&str>) -> (String, String) {
    let operation = js_trim(&clean_scalar_param(param).unwrap_or_default()).to_owned();
    let operator = if operation.starts_with("**") {
        "**".to_owned()
    } else {
        operation
            .chars()
            .next()
            .map_or_else(String::new, String::from)
    };
    let operand = operation[operator.len()..].to_owned();
    (operator, operand)
}

fn validate_calc(param: Option<&str>) -> std::result::Result<(), String> {
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Err("requires an operation (e.g., calc:\"+10\", calc:\"*2\")".to_owned());
    };
    let (operator, operand) = calc_operation(Some(param));
    if operator.is_empty() {
        return Err("operation cannot be empty".to_owned());
    }
    if !["+", "-", "*", "/", "^", "**"].contains(&operator.as_str()) {
        return Err(format!(
            "invalid operator \"{operator}\". Use +, -, *, /, ^ or **"
        ));
    }
    if operand.is_empty() || Value::from(operand.as_str()).to_number().is_nan() {
        return Err("requires a number after the operator (e.g., \"+10\")".to_owned());
    }
    Ok(())
}

#[allow(clippy::unnecessary_wraps)]
fn calc(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let original = input.value.clone();
    if param.is_none() || original.is_nullish() {
        return Ok(original);
    }
    // A scalar filter: the text form, so a singleton array counts as its
    // element.
    let Some(number) = finite_number(&input.text_value()) else {
        context.warn(
            WarningCode::InvalidFilterInput,
            format!("Could not parse \"{}\" as a number", input.text),
        );
        return Ok(original);
    };
    let (operator, operand) = calc_operation(param);
    let operand = Value::from(operand.as_str()).to_number();
    if operand.is_nan() {
        return Ok(original);
    }
    let result = match operator.as_str() {
        "+" => number + operand,
        "-" => number - operand,
        "*" => number * operand,
        "/" => number / operand,
        "**" | "^" => js_pow(number, operand),
        _ => return Ok(original),
    };
    if !result.is_finite() {
        context.warn(
            WarningCode::InvalidFilterInput,
            format!(
                "Calculation produced a non-finite result for \"{}\"",
                input.text
            ),
        );
        return Ok(original);
    }
    let fixed = to_fixed(result, 10).unwrap_or_default();
    Ok(Value::Number(Value::from(fixed).to_number()))
}

/// `Math.pow`, which differs from `powf` where the result is `NaN`:
/// `1 ** ±Infinity` and `(-1) ** ±Infinity`.
#[allow(clippy::float_cmp)]
fn js_pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_infinite() && base.abs() == 1.0 {
        return f64::NAN;
    }
    base.powf(exponent)
}

fn number_format(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    static UNESCAPE: LazyLock<JsRegex> = LazyLock::new(|| compiled("\\\\(.)", "g"));
    let mut decimals = 0i64;
    let mut point = ".".to_owned();
    let mut separator = ",".to_owned();
    if let Some(param) = param {
        let params = unquoted_params(param);
        if let Some(first) = params.first() {
            decimals = parse_int(first).unwrap_or(0);
        }
        if let Some(second) = params.get(1) {
            point = regex::replace(&UNESCAPE, second, Replacement::Pattern("$1"), context)?;
        }
        if let Some(third) = params.get(2) {
            separator = regex::replace(&UNESCAPE, third, Replacement::Pattern("$1"), context)?;
        }
    }
    let Some(digits) = usize::try_from(decimals)
        .ok()
        .filter(|digits| *digits <= 100)
    else {
        context.warn(
            WarningCode::FilterWarning,
            "Could not format number: toFixed() digits argument must be between 0 and 100",
        );
        return Ok(input.text_value());
    };
    let parsed = context
        .parse_json(input.text)?
        .unwrap_or_else(|| input.text_value());
    let formatted = format_numbers(&parsed, digits, &point, &separator, context)?;
    match formatted {
        Value::String(text) => Ok(Value::String(text)),
        other => {
            let json = other.to_json();
            context.charge(json.len())?;
            text_result(json)
        }
    }
}

fn format_numbers(
    value: &Value,
    digits: usize,
    point: &str,
    separator: &str,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    context.step()?;
    let number = match value {
        Value::Number(number) => Some(*number),
        Value::String(text) => Some(parse_float(text)).filter(|number| !number.is_nan()),
        _ => None,
    };
    if let Some(number) = number {
        return text_result(format_number_with(
            number, digits, point, separator, context,
        )?);
    }
    Ok(match value {
        Value::Array(items) => {
            let mut formatted = Vec::with_capacity(items.len());
            for item in items.iter() {
                formatted.push(format_numbers(item, digits, point, separator, context)?);
            }
            Value::array(formatted)
        }
        Value::Object(map) => {
            let mut formatted = Map::with_capacity(map.len());
            for (key, item) in map.iter() {
                formatted.insert(
                    key.clone(),
                    format_numbers(item, digits, point, separator, context)?,
                );
            }
            Value::object(formatted)
        }
        other => other.clone(),
    })
}

fn format_number_with(
    number: f64,
    digits: usize,
    point: &str,
    separator: &str,
    context: &mut FilterContext<'_>,
) -> Result<String> {
    static THOUSANDS: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("\\B(?=(\\d{3})+(?!\\d))", "g"));
    let fixed = to_fixed(number, digits).unwrap_or_default();
    let mut parts: Vec<String> = fixed.split('.').map(str::to_owned).collect();
    parts[0] = regex::replace(
        &THOUSANDS,
        &parts[0],
        Replacement::Pattern(separator),
        context,
    )?;
    Ok(parts.join(point))
}

fn validate_round(param: Option<&str>) -> std::result::Result<(), String> {
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Ok(());
    };
    match parse_int(&clean_scalar_param(Some(param)).unwrap_or_default()) {
        None => Err("decimal places must be a number (e.g., round:2)".to_owned()),
        Some(places) if places < 0 => {
            Err("decimal places must be non-negative (e.g., round:2)".to_owned())
        }
        Some(_) => Ok(()),
    }
}

/// `Math.round`: halves round toward positive infinity.
fn js_round(number: f64) -> f64 {
    let floor = number.floor();
    if number - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

#[allow(clippy::cast_precision_loss)]
fn round_number(number: f64, places: Option<i64>) -> Option<f64> {
    let result = match places {
        None => js_round(number),
        Some(places) => {
            let factor = js_pow(10.0, places as f64);
            js_round(number * factor) / factor
        }
    };
    result.is_finite().then_some(result)
}

fn round(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let clean = clean_scalar_param(param);
    let places = clean
        .as_deref()
        .filter(|clean| !clean.is_empty())
        .and_then(parse_int);
    if clean
        .as_deref()
        .is_some_and(|clean| Value::from(clean).to_number().is_nan())
    {
        return collection_input_value(input, context, true);
    }
    // `parseInt` returned `NaN` for a parameter `Number` accepts, such as
    // `"Infinity"`: every rounding is then `NaN`.
    let places_nan = clean.as_deref().is_some_and(|clean| !clean.is_empty()) && places.is_none();
    let value = collection_input_value(input, context, true)?;
    if value.is_nullish() {
        return Ok(value);
    }
    let round_one = |number: f64| {
        if places_nan {
            None
        } else {
            round_number(number, places)
        }
    };
    if !matches!(value, Value::Array(_) | Value::Object(_)) {
        let Some(number) = finite_number(&value) else {
            context.warn(
                WarningCode::InvalidFilterInput,
                format!("Could not parse \"{}\" as a number", input.text),
            );
            return Ok(value);
        };
        if let Some(result) = round_one(number) {
            return Ok(Value::Number(result));
        }
        context.warn(
            WarningCode::InvalidFilterInput,
            format!(
                "Rounding produced a non-finite result for \"{}\"",
                input.text
            ),
        );
        return Ok(value);
    }
    let mut non_finite = false;
    let result = round_values(&value, &round_one, &mut non_finite, context)?;
    if non_finite {
        context.warn(
            WarningCode::InvalidFilterInput,
            "Could not round one or more non-finite collection values",
        );
    }
    Ok(result)
}

fn round_values(
    value: &Value,
    round_one: &dyn Fn(f64) -> Option<f64>,
    non_finite: &mut bool,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    context.step()?;
    Ok(match value {
        Value::Number(number) if !number.is_finite() => {
            *non_finite = true;
            value.clone()
        }
        Value::Number(number) => round_one(*number).map_or_else(
            || {
                *non_finite = true;
                value.clone()
            },
            Value::Number,
        ),
        Value::String(_) => match finite_number(value) {
            None => value.clone(),
            Some(number) => round_one(number).map_or_else(
                || {
                    *non_finite = true;
                    value.clone()
                },
                Value::Number,
            ),
        },
        Value::Array(items) => {
            let mut rounded = Vec::with_capacity(items.len());
            for item in items.iter() {
                rounded.push(round_values(item, round_one, non_finite, context)?);
            }
            Value::array(rounded)
        }
        Value::Object(map) => {
            let mut rounded = Map::with_capacity(map.len());
            for (key, item) in map.iter() {
                rounded.insert(
                    key.clone(),
                    round_values(item, round_one, non_finite, context)?,
                );
            }
            Value::object(rounded)
        }
        other => other.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_fixed_rounds_the_exact_value_half_up() {
        assert_eq!(to_fixed(1.005, 2).as_deref(), Some("1.00"));
        assert_eq!(
            to_fixed(0.000_488_281_25, 10).as_deref(),
            Some("0.0004882813")
        );
        assert_eq!(to_fixed(1234.5, 0).as_deref(), Some("1235"));
        assert_eq!(to_fixed(-0.001, 2).as_deref(), Some("-0.00"));
        assert_eq!(to_fixed(9.999, 2).as_deref(), Some("10.00"));
        assert_eq!(to_fixed(1e21, 2).as_deref(), Some("1e+21"));
        assert_eq!(to_fixed(f64::NAN, 2).as_deref(), Some("NaN"));
        assert_eq!(to_fixed(1.0, 101), None);
    }

    #[test]
    fn math_round_rounds_halves_up() {
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(0.499_999_999_999_999_94), 0.0);
    }
}
