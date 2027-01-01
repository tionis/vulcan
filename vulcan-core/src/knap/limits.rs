//! Render limits (`docs/design/knap.md` §4.13), ported from upstream's
//! `src/limits.ts`: one budget shared by every branch, loop iteration, and
//! filter of a render. Lengths count UTF-16 code units, as upstream's do.

use serde::{Deserialize, Serialize};

use super::value::{utf16_len, Map, Value};
use super::ErrorCode;

pub(crate) const LIMIT_EXCEEDED_MAX_DEPTH: &str = "Template exceeded maxDepth";

/// The largest `max_depth` upstream accepts.
pub const MAX_DEPTH_CEILING: u32 = 256;

/// Bounds on one parse and render. Every limit is at least 1; there is no
/// unbounded setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Template length.
    pub max_template_length: usize,
    /// Rendered output length, checked as output accumulates.
    pub max_output_length: usize,
    /// Size of any one value (variables, `set` results, filter arguments
    /// and results): string lengths plus a fixed cost per key and scalar.
    pub max_value_length: usize,
    /// Evaluation steps: nodes, expressions, loop iterations, and value
    /// entries visited by the size checks.
    pub max_operations: usize,
    /// Nesting depth of the template and of values, at most
    /// [`MAX_DEPTH_CEILING`].
    pub max_depth: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_template_length: 1_000_000,
            max_output_length: 5_000_000,
            max_value_length: 5_000_000,
            max_operations: 100_000,
            max_depth: 100,
        }
    }
}

impl Limits {
    /// Upstream's `resolveLimits`: every limit at least 1 and within
    /// JavaScript's safe integers, `max_depth` at most 256.
    pub(crate) fn validate(&self) -> Result<(), String> {
        const SAFE_INTEGER: usize = (1 << 53) - 1;
        let sizes = [
            ("maxTemplateLength", self.max_template_length),
            ("maxOutputLength", self.max_output_length),
            ("maxValueLength", self.max_value_length),
            ("maxOperations", self.max_operations),
        ];
        for (name, value) in sizes {
            if !(1..=SAFE_INTEGER).contains(&value) {
                return Err(format!("Invalid {name} limit"));
            }
        }
        if self.max_depth < 1 || self.max_depth > MAX_DEPTH_CEILING {
            return Err("Invalid maxDepth limit".to_owned());
        }
        Ok(())
    }
}

/// A failure that stops a statement, or with [`ErrorCode::LimitExceeded`]
/// the whole render. Without a position, the enclosing filter or statement
/// supplies one.
#[derive(Clone, Debug)]
pub(crate) struct Fault {
    pub code: ErrorCode,
    pub message: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

impl Fault {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            line: None,
            column: None,
        }
    }

    fn limit(name: &str) -> Self {
        Self::new(
            ErrorCode::LimitExceeded,
            format!("Template exceeded {name}"),
        )
    }
}

/// Lengths above `limit` in UTF-16 code units. A string's UTF-8 length is
/// never below its UTF-16 length, so the byte count decides most checks.
fn exceeds(text_bytes: usize, limit: usize, utf16: impl FnOnce() -> usize) -> bool {
    text_bytes > limit && utf16() > limit
}

/// Bytes of string data one operation pays for. Work proportional to a
/// string's length (comparing, searching, converting, parsing, serializing,
/// or building it in a filter) charges its length in these units on top of
/// upstream's per-step count, so `max_operations` bounds the work a render
/// does on large strings, not just its step count. Plain reads are free:
/// strings are shared, so reading one copies nothing. Strings under this
/// size cost nothing extra, which keeps the counts of ordinary templates
/// identical to upstream's.
pub(crate) const BYTES_PER_OPERATION: usize = 256;

pub(crate) struct Budget {
    pub limits: Limits,
    operations: usize,
}

impl Budget {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            operations: 0,
        }
    }

    pub(crate) fn step(&mut self) -> Result<(), Fault> {
        self.operations += 1;
        if self.operations > self.limits.max_operations {
            return Err(Fault::limit("maxOperations"));
        }
        Ok(())
    }

    /// Charges for touching `bytes` of string data (see
    /// [`BYTES_PER_OPERATION`]).
    pub(crate) fn touch(&mut self, bytes: usize) -> Result<(), Fault> {
        self.operations = self.operations.saturating_add(bytes / BYTES_PER_OPERATION);
        if self.operations > self.limits.max_operations {
            return Err(Fault::limit("maxOperations"));
        }
        Ok(())
    }

    /// Checks an output length already counted in UTF-16 code units.
    pub(crate) fn output_length(&self, length: usize) -> Result<(), Fault> {
        if length > self.limits.max_output_length {
            return Err(Fault::limit("maxOutputLength"));
        }
        Ok(())
    }

    /// Checks one length against `max_value_length`.
    pub(crate) fn length(&self, length: usize) -> Result<(), Fault> {
        if length > self.limits.max_value_length {
            return Err(Fault::limit("maxValueLength"));
        }
        Ok(())
    }

    /// Walks a value, counting a step per entry, and checks its size and
    /// depth. Repeated references count each time, since serialization
    /// repeats them.
    ///
    /// A string's UTF-8 length bounds its UTF-16 length from above, so the
    /// walk sums byte lengths, which costs nothing per string, and counts
    /// code units only once that sum passes `max_value_length`. Only then
    /// does measuring a string cost operations.
    pub(crate) fn value(&mut self, value: &Value) -> Result<(), Fault> {
        self.walk(vec![(value, 0)], 0, 0)
    }

    /// [`Budget::value`] for the variables object, without copying it into
    /// a [`Value`].
    pub(crate) fn variables(&mut self, map: &Map) -> Result<(), Fault> {
        self.step()?;
        let mut size = 0;
        let mut pending = Vec::with_capacity(map.len());
        for (key, item) in map {
            size += utf16_len(key) + 4;
            if pending.len() + 1 >= self.limits.max_operations {
                return Err(Fault::limit("maxOperations"));
            }
            pending.push((item, 1));
        }
        if size > self.limits.max_value_length {
            return Err(Fault::limit("maxValueLength"));
        }
        self.walk(pending, size, 1)
    }

    fn walk(
        &mut self,
        pending: Vec<(&Value, u32)>,
        size: usize,
        entries: usize,
    ) -> Result<(), Fault> {
        let operations = self.operations;
        match self.walk_pass(pending.clone(), size, entries, false) {
            Err(None) => {
                // The byte sum passed the limit: measure again in code units.
                self.operations = operations;
                self.walk_pass(pending, size, entries, true)
                    .map_err(|fault| fault.unwrap_or_else(|| Fault::limit("maxValueLength")))
            }
            result => {
                result.map_err(|fault| fault.unwrap_or_else(|| Fault::limit("maxValueLength")))
            }
        }
    }

    /// One pass of [`Budget::walk`]. Without `exact`, strings count their
    /// bytes, and a size over the limit fails with `None` so the caller can
    /// measure again.
    fn walk_pass(
        &mut self,
        mut pending: Vec<(&Value, u32)>,
        mut size: usize,
        mut entries: usize,
        exact: bool,
    ) -> Result<(), Option<Fault>> {
        // Whether `size` counts some string in bytes, so may overstate it.
        let mut approximate = false;
        while let Some((value, depth)) = pending.pop() {
            self.step().map_err(Some)?;
            entries += 1;
            if entries > self.limits.max_operations {
                return Err(Some(Fault::limit("maxOperations")));
            }
            if depth > self.limits.max_depth {
                return Err(Some(Fault::limit("maxDepth")));
            }
            match value {
                Value::String(text) if exact => {
                    self.touch(text.len()).map_err(Some)?;
                    size += utf16_len(text);
                }
                Value::String(text) => {
                    approximate |= !text.is_empty();
                    size += text.len();
                }
                Value::Array(items) => {
                    for (index, item) in items.iter().enumerate() {
                        size += decimal_digits(index) + 4;
                        if pending.len() + entries >= self.limits.max_operations {
                            return Err(Some(Fault::limit("maxOperations")));
                        }
                        pending.push((item, depth + 1));
                    }
                }
                Value::Object(map) => {
                    for (key, item) in map.iter() {
                        size += utf16_len(key) + 4;
                        if pending.len() + entries >= self.limits.max_operations {
                            return Err(Some(Fault::limit("maxOperations")));
                        }
                        pending.push((item, depth + 1));
                    }
                }
                _ => size += 8,
            }
            if size > self.limits.max_value_length {
                return Err((!approximate).then(|| Fault::limit("maxValueLength")));
            }
        }
        Ok(())
    }

    /// [`Budget::value`] for a string.
    pub(crate) fn text(&mut self, text: &str) -> Result<(), Fault> {
        self.step()?;
        self.touch(text.len())?;
        if exceeds(text.len(), self.limits.max_value_length, || utf16_len(text)) {
            return Err(Fault::limit("maxValueLength"));
        }
        Ok(())
    }
}

fn decimal_digits(mut number: usize) -> usize {
    let mut digits = 1;
    while number >= 10 {
        number /= 10;
        digits += 1;
    }
    digits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_upstreams() {
        let limits = Limits::default();
        assert_eq!(limits.max_template_length, 1_000_000);
        assert_eq!(limits.max_output_length, 5_000_000);
        assert_eq!(limits.max_value_length, 5_000_000);
        assert_eq!(limits.max_operations, 100_000);
        assert_eq!(limits.max_depth, 100);
        assert!(limits.validate().is_ok());
    }

    #[test]
    fn rejects_zero_and_oversized_limits() {
        let zero = Limits {
            max_operations: 0,
            ..Limits::default()
        };
        assert_eq!(
            zero.validate(),
            Err("Invalid maxOperations limit".to_owned())
        );
        let deep = Limits {
            max_depth: 257,
            ..Limits::default()
        };
        assert_eq!(deep.validate(), Err("Invalid maxDepth limit".to_owned()));
    }

    #[test]
    fn values_count_size_depth_and_steps() {
        let value = Value::from_json(r#"{"ab": ["x", 1]}"#).expect("json");
        // Object key 2+4, array indexes (1+4)*2, "x" 1, the number 8.
        let mut budget = Budget::new(Limits {
            max_value_length: 25,
            ..Limits::default()
        });
        assert!(budget.value(&value).is_ok());
        let mut tight = Budget::new(Limits {
            max_value_length: 24,
            ..Limits::default()
        });
        assert!(tight.value(&value).is_err());
        let mut shallow = Budget::new(Limits {
            max_depth: 1,
            ..Limits::default()
        });
        assert_eq!(
            shallow.value(&value).expect_err("too deep").message,
            "Template exceeded maxDepth"
        );
        let mut counted = Budget::new(Limits {
            max_operations: 3,
            ..Limits::default()
        });
        assert!(counted.value(&value).is_err());
    }

    #[test]
    fn large_strings_cost_operations() {
        let mut budget = Budget::new(Limits {
            max_operations: 10,
            ..Limits::default()
        });
        assert!(budget.touch(BYTES_PER_OPERATION - 1).is_ok());
        assert!(budget.touch(BYTES_PER_OPERATION * 10).is_ok());
        assert!(budget.touch(BYTES_PER_OPERATION).is_err());
    }

    #[test]
    fn measuring_strings_is_free_until_the_size_limit_is_near() {
        let text = Value::from("x".repeat(BYTES_PER_OPERATION * 10));
        let mut walked = Budget::new(Limits {
            max_operations: 10,
            ..Limits::default()
        });
        assert!(walked.value(&text).is_ok());
        // Over the limit in bytes, so measured in code units, which costs.
        let mut near = Budget::new(Limits {
            max_operations: 10,
            max_value_length: BYTES_PER_OPERATION * 10 - 1,
            ..Limits::default()
        });
        assert_eq!(
            near.value(&text).expect_err("measured").message,
            "Template exceeded maxOperations"
        );
        // Three bytes per code unit: over the limit in bytes, not in units.
        let wide = Value::array(vec![Value::from("中".repeat(10)), Value::from("a")]);
        let mut units = Budget::new(Limits {
            max_value_length: 11 + 2 * 5,
            ..Limits::default()
        });
        assert!(units.value(&wide).is_ok());
        let mut tight = Budget::new(Limits {
            max_value_length: 10 + 2 * 5,
            ..Limits::default()
        });
        assert_eq!(
            tight.value(&wide).expect_err("too long").message,
            "Template exceeded maxValueLength"
        );
    }
}
