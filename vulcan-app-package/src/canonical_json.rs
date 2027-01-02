//! Strict canonical JSON for `manifest.json` and signature records
//! (SPEC §3.4): UTF-8 without BOM, I-JSON, no duplicate keys, floats, or
//! `null`, integers within ±(2^53 − 1), and bytes exactly equal to their
//! RFC 8785 serialization.

use std::cell::Cell;
use std::fmt;

use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

use super::error::{AppPackageError, AppPackageErrorCode};

/// Largest integer magnitude that round-trips through every I-JSON reader.
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Parse strict canonical JSON, rejecting anything the v1 manifest forbids.
///
/// The value is built by a visitor that refuses duplicate keys, floats, and
/// `null` while parsing, so no generic JSON value ever silently drops a
/// repeated member. `label` names the document in error messages.
///
/// # Errors
///
/// Returns a [`AppPackageErrorCode`] naming the first violation found, in
/// the order encoding, syntax/duplicate/float/range/null, canonical form.
pub fn parse_canonical_json(bytes: &[u8], label: &str) -> Result<Value, AppPackageError> {
    let value = parse_strict_json(bytes, label)?;
    let canonical = to_canonical_vec(&value).map_err(|error| error.at(label.to_owned()))?;
    if canonical != bytes {
        return Err(AppPackageError::new(
            AppPackageErrorCode::ManifestNotCanonical,
            "bytes differ from the RFC 8785 canonical serialization",
        )
        .at(label.to_owned()));
    }
    Ok(value)
}

/// Parse strict JSON without requiring canonical bytes (authoring input).
///
/// # Errors
///
/// Same as [`parse_canonical_json`] except for the canonical comparison.
pub fn parse_strict_json(bytes: &[u8], label: &str) -> Result<Value, AppPackageError> {
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Err(AppPackageError::new(
            AppPackageErrorCode::ManifestEncoding,
            "starts with a UTF-8 byte order mark",
        )
        .at(label.to_owned()));
    }
    if let Err(error) = std::str::from_utf8(bytes) {
        return Err(AppPackageError::new(
            AppPackageErrorCode::ManifestEncoding,
            format!("is not valid UTF-8: {error}"),
        )
        .at(label.to_owned()));
    }
    let violation = Cell::new(None);
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let parsed = StrictSeed {
        violation: &violation,
    }
    .deserialize(&mut deserializer)
    .and_then(|value| deserializer.end().map(|()| value));
    parsed.map_err(|error| {
        let code = violation.get().unwrap_or(AppPackageErrorCode::ManifestJson);
        AppPackageError::new(code, error.to_string()).at(label.to_owned())
    })
}

/// Serialize `value` in RFC 8785 canonical form.
///
/// # Errors
///
/// Fails only for values outside JSON (never for values from [`parse_strict_json`]).
pub fn to_canonical_vec(value: &Value) -> Result<Vec<u8>, AppPackageError> {
    serde_json_canonicalizer::to_vec(value).map_err(|error| {
        AppPackageError::new(
            AppPackageErrorCode::ManifestJson,
            format!("has no canonical serialization: {error}"),
        )
    })
}

#[derive(Clone, Copy)]
struct StrictSeed<'a> {
    violation: &'a Cell<Option<AppPackageErrorCode>>,
}

impl StrictSeed<'_> {
    fn reject<E: serde::de::Error>(self, code: AppPackageErrorCode, message: &str) -> E {
        self.violation.set(Some(code));
        E::custom(message)
    }

    fn integer<E: serde::de::Error>(self, value: i128) -> Result<Value, E> {
        if value.unsigned_abs() > MAX_SAFE_INTEGER as u128 {
            return Err(self.reject(
                AppPackageErrorCode::ManifestIntegerRange,
                "integer outside ±9007199254740991",
            ));
        }
        let value = i64::try_from(value).expect("a safe integer fits i64");
        Ok(Value::Number(Number::from(value)))
    }
}

impl<'de> DeserializeSeed<'de> for StrictSeed<'_> {
    type Value = Value;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for StrictSeed<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("strict JSON without floats, nulls, or duplicate keys")
    }

    fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Value, E> {
        self.integer(i128::from(value))
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Value, E> {
        self.integer(i128::from(value))
    }

    fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Value, E> {
        // serde_json hands integers beyond u64/i64 over as floats.
        // 2^53 − 1 is exactly representable as f64.
        #[allow(clippy::cast_precision_loss)]
        let max_safe = MAX_SAFE_INTEGER as f64;
        if value.fract() == 0.0 && value.abs() > max_safe {
            return Err(self.reject(
                AppPackageErrorCode::ManifestIntegerRange,
                "integer outside ±9007199254740991",
            ));
        }
        Err(self.reject(
            AppPackageErrorCode::ManifestFloat,
            "floating-point numbers are not allowed",
        ))
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
        Err(self.reject(AppPackageErrorCode::ManifestNull, "`null` is not allowed"))
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Value, E> {
        self.visit_unit()
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(self)? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(self.reject(
                    AppPackageErrorCode::ManifestDuplicateKey,
                    &format!("duplicate object key {key:?}"),
                ));
            }
            let value = map.next_value_seed(self)?;
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(bytes: &[u8]) -> AppPackageErrorCode {
        parse_canonical_json(bytes, "manifest.json")
            .unwrap_err()
            .code
    }

    #[test]
    fn accepts_canonical_documents() {
        let value =
            parse_canonical_json(br#"{"a":[1,-2,true],"b":"\u0001x","c":{}}"#, "m").unwrap();
        assert_eq!(value["a"][1], -2);
        parse_canonical_json(b"9007199254740991", "m").unwrap();
        parse_canonical_json(b"-9007199254740991", "m").unwrap();
    }

    #[test]
    fn rejects_each_strict_violation_with_its_code() {
        use AppPackageErrorCode::*;
        assert_eq!(code(b"\xef\xbb\xbf{}"), ManifestEncoding);
        assert_eq!(code(b"{\"a\":\"\xff\"}"), ManifestEncoding);
        assert_eq!(code(br#"{"a":1,"a":1}"#), ManifestDuplicateKey);
        assert_eq!(code(br#"{"a":{"b":1,"b":2}}"#), ManifestDuplicateKey);
        assert_eq!(code(br#"{"a":1.0}"#), ManifestFloat);
        assert_eq!(code(br#"{"a":1e2}"#), ManifestFloat);
        assert_eq!(code(br#"{"a":-0.0}"#), ManifestFloat);
        assert_eq!(code(b"9007199254740992"), ManifestIntegerRange);
        assert_eq!(code(b"-9007199254740992"), ManifestIntegerRange);
        assert_eq!(code(b"18446744073709551616"), ManifestIntegerRange);
        assert_eq!(code(br#"{"a":null}"#), ManifestNull);
        assert_eq!(code(br#"{"a":1} "#), ManifestNotCanonical);
        assert_eq!(code(br#"{"b":1,"a":1}"#), ManifestNotCanonical);
        assert_eq!(code(br#"{"a":"\u0041"}"#), ManifestNotCanonical);
        assert_eq!(code(br#"{"a":"\/"}"#), ManifestNotCanonical);
        assert_eq!(code(b"{\"a\":1}\n"), ManifestNotCanonical);
        // serde_json reads `-0` as the float negative zero.
        assert_eq!(code(b"-0"), ManifestFloat);
        assert_eq!(code(br#"{"a":1}{"#), ManifestJson);
        assert_eq!(code(br#"{"a":01}"#), ManifestJson);
        assert_eq!(code(br#"{"a":"\ud800"}"#), ManifestJson);
        assert_eq!(code(br#"{"a":"unterminated}"#), ManifestJson);
        assert_eq!(code(b""), ManifestJson);
        assert_eq!(code(&[b'['; 4096]), ManifestJson);
    }

    #[test]
    fn canonical_key_order_is_utf16_code_unit_order() {
        // U+E000 sorts before U+1F600 by code point but after it in UTF-16.
        let value = serde_json::json!({"\u{e000}": 1, "\u{1f600}": 2});
        let canonical = to_canonical_vec(&value).unwrap();
        assert_eq!(parse_canonical_json(&canonical, "m").unwrap(), value);
        assert!(String::from_utf8(canonical)
            .unwrap()
            .starts_with("{\"\u{1f600}\""));
    }
}
