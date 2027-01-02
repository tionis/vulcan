//! Knap's value model (`docs/design/knap.md` §3): JSON values plus
//! JavaScript's `undefined`, with objects in insertion order and collections
//! shared by reference so `==` can compare them by identity.
//!
//! Truthiness, loose equality, relational comparison, `contains`, and
//! stringification follow JavaScript as upstream uses it. They are Knap's
//! own and deliberately separate from the Bases/Dataview evaluator in
//! `crate::expression`, so neither dialect drifts toward the other.

use std::cmp::Ordering;
use std::fmt::{self, Write as _};
use std::sync::Arc;

use indexmap::IndexMap;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

/// An object's properties in insertion order. A repeated key keeps its first
/// position and its last value, as `JSON.parse` does.
pub type Map = IndexMap<String, Value>;

/// A Knap value.
///
/// Arrays and objects are reference-counted: cloning a value shares it, and
/// two values are identical for `==` only when they share the same
/// allocation. A value read twice through the same binding is therefore
/// equal to itself, while two separately supplied equal objects are not.
#[derive(Clone, Debug, Default)]
pub enum Value {
    /// JavaScript's `undefined`: a missing variable, property, or index.
    #[default]
    Undefined,
    Null,
    Bool(bool),
    /// An IEEE double, printed the way JavaScript prints numbers.
    Number(f64),
    String(Arc<str>),
    Array(Arc<Vec<Value>>),
    Object(Arc<Map>),
}

impl Value {
    /// Reads JSON text with object keys in document order.
    pub fn from_json(text: &str) -> Result<Value, serde_json::Error> {
        serde_json::from_str(text)
    }

    #[must_use]
    pub fn array(items: Vec<Value>) -> Value {
        Value::Array(Arc::new(items))
    }

    #[must_use]
    pub fn object(map: Map) -> Value {
        Value::Object(Arc::new(map))
    }

    #[must_use]
    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    /// JavaScript's `typeof value === 'object'`, which includes `null`.
    fn is_js_object(&self) -> bool {
        matches!(self, Value::Null | Value::Array(_) | Value::Object(_))
    }

    /// Knap truthiness (§4.4): `undefined`, `null`, `false`, `0`, `""`, and
    /// the empty array are false; everything else, `NaN` and `{}` included,
    /// is true.
    #[must_use]
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(value) => *value,
            Value::Number(number) => *number != 0.0,
            Value::String(text) => !text.is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Object(_) => true,
        }
    }

    /// What `{{ }}` prints and what a filter receives as its text input:
    /// `undefined` and `null` print nothing, an array of one non-object
    /// element prints that element, other collections print compact JSON.
    #[must_use]
    pub fn to_output(&self) -> String {
        match self {
            Value::Undefined | Value::Null => String::new(),
            Value::Array(items) if items.len() == 1 && !items[0].is_js_object() => {
                items[0].to_js_string()
            }
            Value::Array(_) | Value::Object(_) => self.to_json(),
            other => other.to_js_string(),
        }
    }

    /// Whether [`Value::to_output`] serializes this value as JSON.
    pub(crate) fn prints_as_json(&self) -> bool {
        match self {
            Value::Array(items) => items.len() != 1 || items[0].is_js_object(),
            Value::Object(_) => true,
            _ => false,
        }
    }

    /// JavaScript's `String(value)`.
    #[must_use]
    pub fn to_js_string(&self) -> String {
        match self {
            Value::Undefined => "undefined".to_owned(),
            Value::Null => "null".to_owned(),
            Value::Bool(value) => value.to_string(),
            Value::Number(number) => format_number(*number),
            Value::String(text) => text.to_string(),
            Value::Array(items) => items
                .iter()
                .map(|item| {
                    if item.is_nullish() {
                        String::new()
                    } else {
                        item.to_js_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(","),
            Value::Object(_) => "[object Object]".to_owned(),
        }
    }

    /// Compact `JSON.stringify`. `undefined` is omitted from objects and
    /// written as `null` in arrays; non-finite numbers are `null`. A bare
    /// `undefined` (which JavaScript stringifies to `undefined`, not a
    /// string) yields an empty string.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        write_json(self, &mut out);
        out
    }

    /// JavaScript's `ToNumber`.
    #[must_use]
    pub fn to_number(&self) -> f64 {
        match self {
            Value::Undefined => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(value) => f64::from(u8::from(*value)),
            Value::Number(number) => *number,
            Value::String(text) => string_to_number(text),
            Value::Array(_) | Value::Object(_) => string_to_number(&self.to_js_string()),
        }
    }

    /// `ToPrimitive` for comparisons: collections become their string form.
    fn to_primitive(&self) -> Value {
        match self {
            Value::Array(_) | Value::Object(_) => Value::from(self.to_js_string()),
            other => other.clone(),
        }
    }

    /// JavaScript loose equality (`==`), comparing collections by identity.
    #[must_use]
    pub fn loose_eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
            (Value::Bool(left), Value::Bool(right)) => left == right,
            (Value::Number(left), Value::Number(right)) => left == right,
            (Value::String(left), Value::String(right)) => left == right,
            (Value::Array(left), Value::Array(right)) => Arc::ptr_eq(left, right),
            (Value::Object(left), Value::Object(right)) => Arc::ptr_eq(left, right),
            (Value::Undefined | Value::Null, _)
            | (_, Value::Undefined | Value::Null)
            | (Value::Array(_) | Value::Object(_), Value::Array(_) | Value::Object(_)) => false,
            (Value::Bool(_), _) => Value::Number(self.to_number()).loose_eq(other),
            (_, Value::Bool(_)) => self.loose_eq(&Value::Number(other.to_number())),
            (Value::Number(left), Value::String(_)) => *left == other.to_number(),
            (Value::String(_), Value::Number(right)) => self.to_number() == *right,
            (Value::Array(_) | Value::Object(_), _) => self.to_primitive().loose_eq(other),
            (_, Value::Array(_) | Value::Object(_)) => self.loose_eq(&other.to_primitive()),
        }
    }

    /// JavaScript's abstract relational comparison: two strings compare by
    /// UTF-16 code units, anything else numerically; `None` when either side
    /// is `NaN`.
    #[must_use]
    pub fn js_compare(&self, other: &Value) -> Option<Ordering> {
        let (left, right) = (self.to_primitive(), other.to_primitive());
        if let (Value::String(left), Value::String(right)) = (&left, &right) {
            return Some(left.encode_utf16().cmp(right.encode_utf16()));
        }
        left.to_number().partial_cmp(&right.to_number())
    }

    /// Knap's `contains` operator (§4.5).
    #[must_use]
    pub fn contains(&self, needle: &Value) -> bool {
        if self.is_nullish() || needle.is_nullish() {
            return false;
        }
        match self {
            Value::Array(items) => items.iter().any(|item| match (item, needle) {
                (Value::String(item), Value::String(needle)) => {
                    item.to_lowercase() == needle.to_lowercase()
                }
                _ => item.loose_eq(needle),
            }),
            Value::String(text) => text
                .to_lowercase()
                .contains(&needle.to_js_string().to_lowercase()),
            _ => false,
        }
    }

    /// Reads an own data property (upstream's `ownProperty`): object keys,
    /// and for arrays and strings their indexes and `length`. Keys are
    /// strings or numbers; anything else reads nothing.
    #[must_use]
    pub fn property(&self, key: &Value) -> Value {
        let key = match key {
            Value::String(key) => return self.property_str(key),
            Value::Number(number) => format_number(*number),
            _ => return Value::Undefined,
        };
        self.property_str(&key)
    }

    /// [`Value::property`] with a string key.
    #[must_use]
    pub fn property_str(&self, key: &str) -> Value {
        match self {
            Value::Object(map) => map.get(key).cloned().unwrap_or_default(),
            Value::Array(items) => {
                if key == "length" {
                    return count(items.len());
                }
                array_index(key)
                    .and_then(|index| items.get(index).cloned())
                    .unwrap_or_default()
            }
            Value::String(text) => {
                if key == "length" {
                    return count(utf16_len(text));
                }
                array_index(key)
                    .and_then(|index| text.encode_utf16().nth(index))
                    .map_or(Value::Undefined, |unit| {
                        Value::from(String::from_utf16_lossy(&[unit]))
                    })
            }
            _ => Value::Undefined,
        }
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Value::String(value.into())
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Value::String(value.into())
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Value::Number(value)
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Value::Bool(value)
    }
}

/// Converts a `serde_json` value. `serde_json::Value` sorts object keys
/// unless its `preserve_order` feature is on, so callers that need the
/// document's key order read the text with [`Value::from_json`] instead.
impl From<&serde_json::Value> for Value {
    fn from(value: &serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(value) => Value::Bool(*value),
            serde_json::Value::Number(number) => Value::Number(number.as_f64().unwrap_or(f64::NAN)),
            serde_json::Value::String(text) => Value::from(text.as_str()),
            serde_json::Value::Array(items) => {
                Value::array(items.iter().map(Value::from).collect())
            }
            serde_json::Value::Object(map) => Value::object(
                map.iter()
                    .map(|(key, value)| (key.clone(), Value::from(value)))
                    .collect(),
            ),
        }
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ValueVisitor)
    }
}

struct ValueVisitor;

impl<'de> Visitor<'de> for ValueVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        Deserialize::deserialize(deserializer)
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    #[allow(clippy::cast_precision_loss)]
    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value as f64))
    }

    #[allow(clippy::cast_precision_loss)]
    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value as f64))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Ok(Value::Number(value))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Value::array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some((key, value)) = access.next_entry::<String, Value>()? {
            map.insert(key, value);
        }
        Ok(Value::object(map))
    }
}

/// A count as a number value; counts stay far below 2^53.
#[allow(clippy::cast_precision_loss)]
pub(crate) fn count(count: usize) -> Value {
    Value::Number(count as f64)
}

/// The length JavaScript reports for a string: UTF-16 code units.
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// A canonical array index (`"0"`, `"12"`, not `"01"` or `"-1"`).
fn array_index(key: &str) -> Option<usize> {
    let canonical = !key.is_empty()
        && key.bytes().all(|byte| byte.is_ascii_digit())
        && (key == "0" || !key.starts_with('0'));
    if !canonical {
        return None;
    }
    key.parse::<u32>()
        .ok()
        .filter(|index| *index < u32::MAX)
        .map(|index| index as usize)
}

/// JavaScript's `Number.prototype.toString()`.
#[must_use]
pub fn format_number(number: f64) -> String {
    if number == 0.0 {
        return "0".to_owned();
    }
    ryu_js::Buffer::new().format(number).to_owned()
}

/// JavaScript's `StringToNumber`.
fn string_to_number(text: &str) -> f64 {
    let text = text.trim_matches(is_js_whitespace);
    if text.is_empty() {
        return 0.0;
    }
    let radix = |digits: &str, radix: u32| {
        if digits.is_empty() || !digits.chars().all(|char| char.is_digit(radix)) {
            return f64::NAN;
        }
        digits.chars().fold(0.0, |total, char| {
            total * f64::from(radix) + f64::from(char.to_digit(radix).unwrap_or(0))
        })
    };
    if let Some(prefix) = text.get(..2) {
        match prefix {
            "0x" | "0X" => return radix(&text[2..], 16),
            "0o" | "0O" => return radix(&text[2..], 8),
            "0b" | "0B" => return radix(&text[2..], 2),
            _ => {}
        }
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if unsigned == "Infinity" {
        return if text.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if is_decimal_literal(unsigned) {
        text.parse().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

/// `StrUnsignedDecimalLiteral` without `Infinity`: digits with an optional
/// fraction (at least one digit overall) and an optional exponent.
fn is_decimal_literal(text: &str) -> bool {
    // Most strings that are not numbers fail on their first character;
    // checking it first keeps converting a large page cheap.
    if !text.starts_with(|char: char| char.is_ascii_digit() || char == '.') {
        return false;
    }
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(index) => (&text[..index], Some(&text[index + 1..])),
        None => (text, None),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(whole) || !digits(fraction) || (whole.is_empty() && fraction.is_empty()) {
        return false;
    }
    match exponent {
        None => true,
        Some(exponent) => {
            let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
            !exponent.is_empty() && digits(exponent)
        }
    }
}

/// JavaScript's `WhiteSpace` and `LineTerminator`, which `String.prototype.trim`
/// and `ToNumber` strip.
pub(crate) fn is_js_whitespace(char: char) -> bool {
    matches!(
        char,
        '\u{9}' | '\u{a}' | '\u{b}' | '\u{c}' | '\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn write_json(value: &Value, out: &mut String) {
    match value {
        Value::Undefined => {}
        Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        Value::Number(number) if number.is_finite() => out.push_str(&format_number(*number)),
        Value::Null | Value::Number(_) => out.push_str("null"),
        Value::String(text) => write_json_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                if matches!(item, Value::Undefined) {
                    out.push_str("null");
                } else {
                    write_json(item, out);
                }
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut first = true;
            for (key, item) in map.iter() {
                if matches!(item, Value::Undefined) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                write_json_string(key, out);
                out.push(':');
                write_json(item, out);
            }
            out.push('}');
        }
    }
}

/// `JSON.stringify`'s string quoting.
pub(crate) fn write_json_string(text: &str, out: &mut String) {
    out.push('"');
    for char in text.chars() {
        match char {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            char if u32::from(char) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(char));
            }
            char => out.push(char),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(text: &str) -> Value {
        Value::from_json(text).expect("valid JSON")
    }

    #[test]
    fn numbers_print_like_javascript() {
        let cases = [
            (1.0, "1"),
            (-0.0, "0"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1e21, "1e+21"),
            (1.5e-7, "1.5e-7"),
            (123_456_789.0, "123456789"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
        ];
        for (number, printed) in cases {
            assert_eq!(format_number(number), printed, "{number}");
        }
    }

    #[test]
    fn json_keeps_document_key_order() {
        let value = json(r#"{"b": 1, "a": {"z": true, "y": null}, "b": 2}"#);
        assert_eq!(value.to_json(), r#"{"b":2,"a":{"z":true,"y":null}}"#);
    }

    #[test]
    fn output_follows_upstream_stringification() {
        assert_eq!(Value::Undefined.to_output(), "");
        assert_eq!(Value::Null.to_output(), "");
        assert_eq!(json(r#"["only"]"#).to_output(), "only");
        assert_eq!(json("[null]").to_output(), "[null]");
        assert_eq!(json(r#"[["a"]]"#).to_output(), r#"[["a"]]"#);
        assert_eq!(
            json(r#"[1, "a\n\u0001"]"#).to_output(),
            r#"[1,"a\n\u0001"]"#
        );
        assert_eq!(Value::Number(2.50).to_output(), "2.5");
    }

    #[test]
    fn truthiness_is_javascripts_with_empty_arrays_false() {
        for falsy in ["null", "false", "0", "-0", r#""""#, "[]"] {
            assert!(!json(falsy).is_truthy(), "{falsy}");
        }
        assert!(!Value::Undefined.is_truthy());
        for truthy in [r#""0""#, r#""false""#, "{}", "[0]", "0.5"] {
            assert!(json(truthy).is_truthy(), "{truthy}");
        }
        assert!(Value::Number(f64::NAN).is_truthy());
    }

    #[test]
    fn loose_equality_matches_javascript() {
        let equal = [
            ("1", r#""1""#),
            ("null", "null"),
            ("true", "1"),
            (r#""""#, "0"),
            (r#"" 1 ""#, "1"),
            ("[1]", r#""1""#),
            ("[1]", "1"),
            (r#"["a","b"]"#, r#""a,b""#),
            ("{}", r#""[object Object]""#),
        ];
        for (left, right) in equal {
            assert!(json(left).loose_eq(&json(right)), "{left} == {right}");
            assert!(json(right).loose_eq(&json(left)), "{right} == {left}");
        }
        let unequal = [
            ("null", "0"),
            ("null", "false"),
            (r#""a""#, r#""A""#),
            ("{}", "{}"),
            ("[]", "[]"),
        ];
        for (left, right) in unequal {
            assert!(!json(left).loose_eq(&json(right)), "{left} != {right}");
        }
        assert!(Value::Undefined.loose_eq(&Value::Null));
        assert!(!Value::Number(f64::NAN).loose_eq(&Value::Number(f64::NAN)));
    }

    #[test]
    fn collections_compare_by_identity() {
        let object = json(r#"{"k": 1}"#);
        assert!(object.loose_eq(&object.clone()));
        assert!(!object.loose_eq(&json(r#"{"k": 1}"#)));
    }

    #[test]
    fn relational_comparison_matches_javascript() {
        let compare = |left: &str, right: &str| json(left).js_compare(&json(right));
        assert_eq!(compare(r#""10""#, "2"), Some(Ordering::Greater));
        assert_eq!(compare(r#""10""#, r#""2""#), Some(Ordering::Less));
        assert_eq!(compare("null", "0"), Some(Ordering::Equal));
        assert_eq!(compare(r#""a""#, "1"), None);
        assert_eq!(compare("[5]", "4"), Some(Ordering::Greater));
        // U+FF5E sorts after U+1F600 by UTF-16 code units, not by scalar value.
        assert_eq!(compare(r#""～""#, r#""😀""#), Some(Ordering::Greater));
        assert_eq!(Value::Undefined.js_compare(&Value::Number(1.0)), None);
    }

    #[test]
    fn strings_convert_to_numbers_like_javascript() {
        for (text, number) in [
            ("", 0.0),
            ("  42 ", 42.0),
            ("0x1f", 31.0),
            ("0b11", 3.0),
            ("-1.5e2", -150.0),
            (".5", 0.5),
            ("5.", 5.0),
            ("-Infinity", f64::NEG_INFINITY),
        ] {
            assert_eq!(string_to_number(text), number, "{text:?}");
        }
        for text in ["abc", "1,5", "inf", "nan", "-0x1", ".", "1e", "infinity"] {
            assert!(string_to_number(text).is_nan(), "{text:?}");
        }
    }

    #[test]
    fn contains_is_case_insensitive_for_strings() {
        assert!(json(r#""Version 2""#).contains(&json("2")));
        assert!(json(r#""ÄRGER""#).contains(&json(r#""ärg""#)));
        assert!(json(r#"["Rust", 3]"#).contains(&json(r#""rust""#)));
        assert!(json(r#"["Rust", 3]"#).contains(&json(r#""3""#)));
        assert!(!json(r#"{"a": 1}"#).contains(&json(r#""a""#)));
        assert!(!json(r#""text""#).contains(&Value::Null));
    }

    #[test]
    fn properties_are_own_data_only() {
        let value = json(r#"{"name": "Ada", "tags": ["a", "b"]}"#);
        assert_eq!(value.property_str("name").to_output(), "Ada");
        assert!(matches!(value.property_str("length"), Value::Undefined));
        let tags = value.property_str("tags");
        assert_eq!(tags.property_str("length").to_output(), "2");
        assert_eq!(tags.property(&Value::Number(1.0)).to_output(), "b");
        assert!(matches!(tags.property_str("01"), Value::Undefined));
        let text = Value::from("a😀");
        assert_eq!(text.property_str("length").to_output(), "3");
        assert_eq!(text.property(&Value::Number(0.0)).to_output(), "a");
        assert!(matches!(
            Value::Number(5.0).property_str("x"),
            Value::Undefined
        ));
        assert!(matches!(
            value.property(&Value::Bool(true)),
            Value::Undefined
        ));
    }
}
