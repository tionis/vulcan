//! Numbers as the worldbuilding answers write them in JSON: whole numbers
//! JavaScript holds exactly as integers, other finite numbers as floats, and
//! the infinities as the strings `"Infinity"` and `"-Infinity"` (the golden
//! vectors' convention, algorithms A.0).

use serde::Serializer;

/// The largest integer a binary64 holds exactly (`Number.MAX_SAFE_INTEGER`).
const SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

pub(crate) fn serialize_number<S: Serializer>(
    value: f64,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if value.is_nan() {
        serializer.serialize_unit()
    } else if value.is_infinite() {
        serializer.serialize_str(if value > 0.0 { "Infinity" } else { "-Infinity" })
    } else if value.fract() == 0.0 && value.abs() <= SAFE_INTEGER {
        #[allow(clippy::cast_possible_truncation)] // Whole and within the safe range.
        serializer.serialize_i64(value as i64)
    } else {
        serializer.serialize_f64(value)
    }
}

/// A number field: `#[serde(serialize_with = "js::number")]`.
#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes fields by reference.
pub(crate) fn number<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    serialize_number(*value, serializer)
}

/// An optional number field, `null` when absent.
#[allow(clippy::ref_option)] // serde passes fields by reference.
pub(crate) fn optional_number<S: Serializer>(
    value: &Option<f64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => serialize_number(*value, serializer),
        None => serializer.serialize_unit(),
    }
}
