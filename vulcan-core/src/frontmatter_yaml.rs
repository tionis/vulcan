//! YAML writer that lays out frontmatter the way Obsidian does.
//!
//! Obsidian re-serializes the whole frontmatter on every `processFrontMatter`
//! call and link rewrite with eemeli's `yaml` 2.x:
//! `stringify(data, null, { nullStr: "", lineWidth: 0, aliasDuplicateObjects: false })`
//! over the plain JavaScript object it parsed. This module ports the parts of
//! that serializer that plain frontmatter data reaches (block collections,
//! the core-schema scalar rules, plain/double/single quoting, block literals,
//! no line folding), together with the JavaScript object semantics in front of
//! it (string keys, integer-like keys first, JavaScript number formatting), so
//! that Vulcan writes byte-identical frontmatter for the same data and the two
//! tools stop churning each other's diffs.
//!
//! Values the JavaScript side cannot represent (collection or tagged keys,
//! tagged values) fall back to `yaml_serde`, which keeps the data intact.

use serde::Serialize;
use std::fmt::Write as _;
use yaml_serde::Value as YamlValue;

const INDENT_STEP: &str = "  ";
/// `doubleQuotedMinMultiLineLength` in `yaml`'s defaults.
const DOUBLE_QUOTED_MIN_MULTI_LINE_LENGTH: usize = 40;

/// Serializes any value as Obsidian would write it into frontmatter.
///
/// The result ends with a newline, like `stringifyYaml`. An empty mapping is
/// `{}\n`; callers that write a frontmatter block normally drop the block
/// instead.
///
/// # Errors
///
/// Returns an error when `value` cannot be represented as YAML.
pub fn to_string<T: Serialize + ?Sized>(value: &T) -> Result<String, yaml_serde::Error> {
    let value = yaml_serde::to_value(value)?;
    to_string_value(&value)
}

/// Serializes a YAML value as Obsidian would write it into frontmatter.
///
/// # Errors
///
/// Returns an error only for the `yaml_serde` fallback (see the module docs).
pub fn to_string_value(value: &YamlValue) -> Result<String, yaml_serde::Error> {
    if !representable(value) {
        return yaml_serde::to_string(value);
    }
    let ctx = Ctx {
        indent: String::new(),
        implicit_key: false,
    };
    let mut out = stringify(value, &ctx);
    out.push('\n');
    Ok(out)
}

/// Formats one value the way it appears after `key: ` (or `- `) in
/// Obsidian's output, with nested lines indented for a top-level key.
/// Collections start with a newline. Used by surgical edits that replace a
/// single top-level property.
#[must_use]
pub fn format_top_level_entry(key: &str, value: &YamlValue) -> Option<String> {
    if !representable(value) {
        return None;
    }
    let mut mapping = yaml_serde::Mapping::new();
    mapping.insert(YamlValue::String(key.to_string()), value.clone());
    to_string_value(&YamlValue::Mapping(mapping)).ok()
}

/// Whether every key is a scalar and no value carries a YAML tag.
fn representable(value: &YamlValue) -> bool {
    match value {
        YamlValue::Tagged(_) => false,
        YamlValue::Sequence(items) => items.iter().all(representable),
        YamlValue::Mapping(mapping) => mapping.iter().all(|(key, value)| {
            matches!(
                key,
                YamlValue::Null | YamlValue::Bool(_) | YamlValue::Number(_) | YamlValue::String(_)
            ) && representable(value)
        }),
        YamlValue::Null | YamlValue::Bool(_) | YamlValue::Number(_) | YamlValue::String(_) => true,
    }
}

#[derive(Clone)]
struct Ctx {
    indent: String,
    implicit_key: bool,
}

fn stringify(value: &YamlValue, ctx: &Ctx) -> String {
    match value {
        YamlValue::Null | YamlValue::Tagged(_) => String::new(),
        YamlValue::Bool(true) => "true".to_string(),
        YamlValue::Bool(false) => "false".to_string(),
        YamlValue::Number(number) => format_number(number),
        YamlValue::String(text) => stringify_string(text, ctx),
        YamlValue::Sequence(items) => stringify_sequence(items, ctx),
        YamlValue::Mapping(mapping) => stringify_mapping(mapping, ctx),
    }
}

fn stringify_sequence(items: &[YamlValue], ctx: &Ctx) -> String {
    if items.is_empty() {
        return "[]".to_string();
    }
    let item_ctx = Ctx {
        indent: format!("{}  ", ctx.indent),
        implicit_key: false,
    };
    let lines = items
        .iter()
        .map(|item| format!("- {}", stringify(item, &item_ctx)))
        .collect::<Vec<_>>();
    join_block_lines(&lines, &ctx.indent)
}

fn stringify_mapping(mapping: &yaml_serde::Mapping, ctx: &Ctx) -> String {
    let entries = javascript_object_entries(mapping);
    if entries.is_empty() {
        return "{}".to_string();
    }
    let item_ctx = Ctx {
        indent: ctx.indent.clone(),
        implicit_key: false,
    };
    let lines = entries
        .iter()
        .map(|(key, value)| stringify_pair(key, value, &item_ctx))
        .collect::<Vec<_>>();
    join_block_lines(&lines, &ctx.indent)
}

fn join_block_lines(lines: &[String], indent: &str) -> String {
    let mut out = lines[0].clone();
    for line in &lines[1..] {
        out.push('\n');
        out.push_str(indent);
        out.push_str(line);
    }
    out
}

fn stringify_pair(key: &str, value: &YamlValue, ctx: &Ctx) -> String {
    let pair_ctx = Ctx {
        indent: format!("{}{INDENT_STEP}", ctx.indent),
        implicit_key: true,
    };
    let key_str = stringify_string(key, &pair_ctx);
    let mut out = if key_str.chars().count() > 1024 {
        format!("? {key_str}\n{}:", ctx.indent)
    } else {
        format!("{key_str}:")
    };
    let value_ctx = Ctx {
        implicit_key: false,
        ..pair_ctx
    };
    let value_str = stringify(value, &value_ctx);
    let non_empty_collection = match value {
        YamlValue::Sequence(items) => !items.is_empty(),
        YamlValue::Mapping(mapping) => !mapping.is_empty(),
        _ => false,
    };
    if non_empty_collection {
        out.push('\n');
        out.push_str(&value_ctx.indent);
    } else if !(value_str.is_empty() || value_str.starts_with('\n')) {
        out.push(' ');
    }
    out.push_str(&value_str);
    out
}

/// The entries of the JavaScript object Obsidian builds from a mapping: keys
/// become strings, a repeated key keeps its first position and its last
/// value, and integer-like keys come first in ascending order
/// (`Object.keys` order).
pub(crate) fn javascript_object_entries(
    mapping: &yaml_serde::Mapping,
) -> Vec<(String, &YamlValue)> {
    let mut entries: Vec<(String, &YamlValue)> = Vec::with_capacity(mapping.len());
    for (key, value) in mapping {
        let key = javascript_key(key);
        if let Some(entry) = entries.iter_mut().find(|(existing, _)| *existing == key) {
            entry.1 = value;
        } else {
            entries.push((key, value));
        }
    }
    let (mut indices, named): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|(key, _)| array_index(key).is_some());
    indices.sort_by_key(|(key, _)| array_index(key));
    indices.extend(named);
    indices
}

pub(crate) fn javascript_key(key: &YamlValue) -> String {
    match key {
        YamlValue::Null => "null".to_string(),
        YamlValue::Bool(value) => value.to_string(),
        YamlValue::Number(number) => format_number(number),
        YamlValue::String(text) => text.clone(),
        // Excluded by `representable`.
        YamlValue::Sequence(_) | YamlValue::Mapping(_) | YamlValue::Tagged(_) => String::new(),
    }
}

/// A canonical array index (`0` to `2^32 - 2`), which JavaScript orders
/// before every other property key.
pub(crate) fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    if !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    key.parse::<u32>().ok().filter(|index| *index != u32::MAX)
}

/// `yaml`'s `stringifyNumber` over a JavaScript number.
fn format_number(number: &yaml_serde::Number) -> String {
    if let Some(value) = number.as_i64() {
        return value.to_string();
    }
    if let Some(value) = number.as_u64() {
        return value.to_string();
    }
    let value = number.as_f64().unwrap_or(f64::NAN);
    if value.is_nan() {
        return ".nan".to_string();
    }
    if value.is_infinite() {
        return if value < 0.0 { "-.inf" } else { ".inf" }.to_string();
    }
    if value == 0.0 && value.is_sign_negative() {
        return "-0".to_string();
    }
    javascript_number_to_string(value)
}

/// `Number.prototype.toString()` for a finite, non-negative-zero double.
pub(crate) fn javascript_number_to_string(value: f64) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    // `{:e}` gives the shortest round-trip digits, e.g. `1.25e-7`.
    let exponential = format!("{:e}", value.abs());
    let (mantissa, exponent) = exponential
        .split_once('e')
        .expect("exponential notation has an exponent");
    let digits = mantissa.replace('.', "");
    let exponent: i32 = exponent.parse().expect("exponent is an integer");
    let k = i32::try_from(digits.len()).expect("few digits");
    // value = 0.d1d2...dk * 10^n
    let n = exponent + 1;
    let body = if k <= n && n <= 21 {
        format!(
            "{digits}{}",
            "0".repeat(usize::try_from(n - k).unwrap_or(0))
        )
    } else if 0 < n && n <= 21 {
        let split = usize::try_from(n).unwrap_or(0);
        format!("{}.{}", &digits[..split], &digits[split..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat(usize::try_from(-n).unwrap_or(0)))
    } else {
        let exponent_sign = if n - 1 < 0 { '-' } else { '+' };
        let magnitude = (n - 1).abs();
        if k == 1 {
            format!("{digits}e{exponent_sign}{magnitude}")
        } else {
            format!(
                "{}.{}e{exponent_sign}{magnitude}",
                &digits[..1],
                &digits[1..]
            )
        }
    };
    format!("{sign}{body}")
}

/// `yaml`'s `stringifyString` for a string node without a preset style.
fn stringify_string(value: &str, ctx: &Ctx) -> String {
    if value.chars().any(forces_double_quotes) {
        return double_quoted_string(value, ctx);
    }
    plain_string(value, ctx)
}

fn forces_double_quotes(ch: char) -> bool {
    matches!(ch, '\u{00}'..='\u{08}' | '\u{0b}'..='\u{1f}' | '\u{7f}'..='\u{9f}')
}

fn plain_string(value: &str, ctx: &Ctx) -> String {
    if ctx.implicit_key && value.contains('\n') {
        return quoted_string(value, ctx);
    }
    if value.is_empty() || not_plain_safe(value) {
        return if ctx.implicit_key || !value.contains('\n') {
            quoted_string(value, ctx)
        } else {
            block_string(value, ctx)
        };
    }
    if !ctx.implicit_key && value.contains('\n') {
        return block_string(value, ctx);
    }
    if contains_document_marker(value) {
        if ctx.indent.is_empty() {
            return block_string(value, ctx);
        }
        if ctx.implicit_key && ctx.indent == INDENT_STEP {
            return quoted_string(value, ctx);
        }
    }
    if resolves_as_other_core_type(value) {
        return quoted_string(value, ctx);
    }
    value.to_string()
}

/// The plain-scalar exclusions from `yaml`'s `plainString`: a value may not
/// start with an indicator (whitespace, ``,[]{}#&*!|>'"%@` ``), be or start
/// with `?` or `-` followed by whitespace, contain `: ` or `\n ` or ` \n`,
/// have a `#` after whitespace, or end with whitespace or `:`.
fn not_plain_safe(value: &str) -> bool {
    let chars = value.chars().collect::<Vec<_>>();
    let first = chars[0];
    if matches!(
        first,
        '\n' | '\t'
            | ' '
            | ','
            | '['
            | ']'
            | '{'
            | '}'
            | '#'
            | '&'
            | '*'
            | '!'
            | '|'
            | '>'
            | '\''
            | '"'
            | '%'
            | '@'
            | '`'
    ) {
        return true;
    }
    if matches!(first, '?' | '-') && chars.get(1).is_none_or(|next| matches!(next, ' ' | '\t')) {
        return true;
    }
    for pair in chars.windows(2) {
        let (current, next) = (pair[0], pair[1]);
        if matches!(current, '\n' | ':') && matches!(next, ' ' | '\t')
            || matches!(current, ' ' | '\t') && next == '\n'
            || matches!(current, '\n' | '\t' | ' ') && next == '#'
        {
            return true;
        }
    }
    matches!(chars[chars.len() - 1], '\n' | '\t' | ' ' | ':')
}

/// `/^(%|---|\.\.\.)/m`
fn contains_document_marker(value: &str) -> bool {
    value
        .split('\n')
        .any(|line| line.starts_with('%') || line.starts_with("---") || line.starts_with("..."))
}

/// Whether a plain scalar would be read back as null, a boolean or a number
/// under the YAML 1.2 core schema.
fn resolves_as_other_core_type(value: &str) -> bool {
    let is_null = matches!(value, "" | "~" | "null" | "Null" | "NULL");
    let is_bool = matches!(
        value,
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE"
    );
    is_null
        || is_bool
        || is_core_octal(value)
        || is_core_integer(value)
        || is_core_hex(value)
        || is_core_special_float(value)
        || is_core_exponent_float(value)
        || is_core_float(value)
}

fn strip_sign(value: &str) -> &str {
    value.strip_prefix(['-', '+']).unwrap_or(value)
}

fn all_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// `/^0o[0-7]+$/`
fn is_core_octal(value: &str) -> bool {
    value
        .strip_prefix("0o")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| (b'0'..=b'7').contains(&b)))
}

/// `/^[-+]?[0-9]+$/`
fn is_core_integer(value: &str) -> bool {
    all_digits(strip_sign(value))
}

/// `/^0x[0-9a-fA-F]+$/`
fn is_core_hex(value: &str) -> bool {
    value
        .strip_prefix("0x")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `/^(?:[-+]?\.(?:inf|Inf|INF)|\.nan|\.NaN|\.NAN)$/`
fn is_core_special_float(value: &str) -> bool {
    matches!(strip_sign(value), ".inf" | ".Inf" | ".INF")
        || matches!(value, ".nan" | ".NaN" | ".NAN")
}

/// `/^[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)[eE][-+]?[0-9]+$/`
fn is_core_exponent_float(value: &str) -> bool {
    let Some((mantissa, exponent)) = strip_sign(value).split_once(['e', 'E']) else {
        return false;
    };
    let mantissa_ok = match mantissa.split_once('.') {
        Some(("", fraction)) => all_digits(fraction),
        Some((int, fraction)) => all_digits(int) && (fraction.is_empty() || all_digits(fraction)),
        None => all_digits(mantissa),
    };
    mantissa_ok && all_digits(strip_sign(exponent))
}

/// `/^[-+]?(?:\.[0-9]+|[0-9]+\.[0-9]*)$/`
fn is_core_float(value: &str) -> bool {
    match strip_sign(value).split_once('.') {
        Some(("", fraction)) => all_digits(fraction),
        Some((int, fraction)) => all_digits(int) && (fraction.is_empty() || all_digits(fraction)),
        None => false,
    }
}

fn quoted_string(value: &str, ctx: &Ctx) -> String {
    let has_double = value.contains('"');
    let has_single = value.contains('\'');
    if has_double && !has_single {
        single_quoted_string(value, ctx)
    } else {
        double_quoted_string(value, ctx)
    }
}

fn single_quoted_string(value: &str, ctx: &Ctx) -> String {
    let whitespace_around_newline = value
        .as_bytes()
        .windows(2)
        .any(|pair| matches!(pair, [b' ' | b'\t', b'\n'] | [b'\n', b' ' | b'\t']));
    if (ctx.implicit_key && value.contains('\n')) || whitespace_around_newline {
        return double_quoted_string(value, ctx);
    }
    let indent = quoted_indent(value, ctx);
    let escaped = value.replace('\'', "''");
    format!(
        "'{}'",
        indent_newline_runs(&escaped, &format!("\n{indent}"))
    )
}

fn quoted_indent(value: &str, ctx: &Ctx) -> String {
    if !ctx.indent.is_empty() {
        ctx.indent.clone()
    } else if contains_document_marker(value) {
        INDENT_STEP.to_string()
    } else {
        String::new()
    }
}

/// `text.replace(/\n+/g, "$&" + suffix)`
fn indent_newline_runs(text: &str, suffix: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        out.push(ch);
        if ch == '\n' && chars.peek() != Some(&'\n') {
            out.push_str(suffix);
        }
    }
    out
}

/// `JSON.stringify` for a string.
fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// `yaml`'s `doubleQuotedString` (folding is a no-op at `lineWidth: 0`).
fn double_quoted_string(value: &str, ctx: &Ctx) -> String {
    let json = json_string(value);
    let bytes = json.as_bytes();
    let json_length: usize = json.chars().map(char::len_utf16).sum();
    let indent = quoted_indent(value, ctx);
    let mut out = String::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let mut ch = bytes[i];
        if ch == b' ' && bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 2) == Some(&b'n') {
            // A space before a newline is escaped so that it is not folded.
            out.push_str(&json[start..i]);
            out.push_str("\\ ");
            i += 1;
            start = i;
            ch = b'\\';
        }
        if ch == b'\\' {
            match bytes.get(i + 1) {
                Some(b'u') => {
                    out.push_str(&json[start..i]);
                    let code = &json[i + 2..i + 6];
                    match code {
                        "0000" => out.push_str("\\0"),
                        "0007" => out.push_str("\\a"),
                        "000b" => out.push_str("\\v"),
                        "001b" => out.push_str("\\e"),
                        "0085" => out.push_str("\\N"),
                        "00a0" => out.push_str("\\_"),
                        "2028" => out.push_str("\\L"),
                        "2029" => out.push_str("\\P"),
                        _ if code.starts_with("00") => {
                            out.push_str("\\x");
                            out.push_str(&code[2..]);
                        }
                        _ => out.push_str(&json[i..i + 6]),
                    }
                    i += 5;
                    start = i + 1;
                }
                Some(b'n') => {
                    if ctx.implicit_key
                        || bytes.get(i + 2) == Some(&b'"')
                        || json_length < DOUBLE_QUOTED_MIN_MULTI_LINE_LENGTH
                    {
                        i += 1;
                    } else {
                        // Folding eats the first newline.
                        out.push_str(&json[start..i]);
                        out.push_str("\n\n");
                        while bytes.get(i + 2) == Some(&b'\\')
                            && bytes.get(i + 3) == Some(&b'n')
                            && bytes.get(i + 4) != Some(&b'"')
                        {
                            out.push('\n');
                            i += 2;
                        }
                        out.push_str(&indent);
                        // A space after a newline is escaped so that it is not folded.
                        if bytes.get(i + 2) == Some(&b' ') {
                            out.push('\\');
                        }
                        i += 1;
                        start = i + 1;
                    }
                }
                _ => i += 1,
            }
        }
        i += 1;
    }
    if start == 0 {
        json
    } else {
        out.push_str(&json[start..]);
        out
    }
}

/// `yaml`'s `blockString` in literal style (`lineWidth: 0` never folds).
fn block_string(value: &str, ctx: &Ctx) -> String {
    if ends_with_whitespace_only_line(value) {
        return quoted_string(value, ctx);
    }
    let indent = if ctx.indent.is_empty() {
        // Only reached for a root scalar, which frontmatter never is.
        INDENT_STEP.to_string()
    } else {
        ctx.indent.clone()
    };

    // Chomping from the whitespace at the end.
    let end_start = value
        .char_indices()
        .rev()
        .find(|(_, ch)| !matches!(ch, '\n' | '\t' | ' '))
        .map_or(0, |(index, ch)| index + ch.len_utf8());
    let mut end = value[end_start..].to_string();
    let chomp = match end.find('\n') {
        None => "-",
        Some(position) if end.len() == value.len() || position != end.len() - 1 => "+",
        Some(_) => "",
    };
    let mut body = &value[..end_start];
    if !end.is_empty() {
        if end.ends_with('\n') {
            end.pop();
        }
        end = indent_inner_newline_runs(&end, &indent);
    }

    // Indentation indicator from the whitespace at the start.
    let mut starts_with_space = false;
    let mut last_newline = None;
    for (index, ch) in body.char_indices() {
        match ch {
            ' ' => starts_with_space = true,
            '\n' => last_newline = Some(index),
            _ => break,
        }
    }
    let start = match last_newline {
        Some(index) => {
            let start = &body[..=index];
            body = &body[index + 1..];
            indent_newline_runs(start, &indent)
        }
        None => String::new(),
    };
    let header = format!("{}{chomp}", if starts_with_space { "2" } else { "" });
    let body = indent_newline_runs(body, &indent);
    format!("|{header}\n{indent}{start}{body}{end}")
}

/// `/\n[\t ]+$/`
fn ends_with_whitespace_only_line(value: &str) -> bool {
    let trimmed = value.trim_end_matches([' ', '\t']);
    trimmed.len() < value.len() && trimmed.ends_with('\n')
}

/// `text.replace(/(^|(?<!\n))\n+(?!\n|$)/g, "$&" + indent)`: indents after
/// every run of newlines that does not end the text.
fn indent_inner_newline_runs(text: &str, indent: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        out.push(ch);
        if ch == '\n' {
            match chars.peek() {
                Some('\n') | None => {}
                Some(_) => out.push_str(indent),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(source: &str) -> String {
        let value: YamlValue = yaml_serde::from_str(source).expect("valid yaml");
        to_string_value(&value).expect("serializes")
    }

    #[test]
    fn writes_block_collections_and_minimal_quotes() {
        let output = roundtrip(
            "tags: [a, b]\nzeit: {kind: approx, year: 280}\nname: \"Baalthasar\"\nmap: '[[Karte]]'\nempty:\nlist: []\nmap2: {}\n",
        );
        assert_eq!(
            output,
            "tags:\n  - a\n  - b\nzeit:\n  kind: approx\n  year: 280\nname: Baalthasar\nmap: \"[[Karte]]\"\nempty:\nlist: []\nmap2: {}\n"
        );
    }

    #[test]
    fn quotes_strings_that_read_back_as_other_types() {
        let output = roundtrip(
            "a: \"123\"\nb: \"true\"\nc: \"null\"\nd: \"1e3\"\ne: \".5\"\nf: \"0x1F\"\ng: \"yes\"\nh: \"\"\ni: \"~\"\nj: \"1.\"\n",
        );
        assert_eq!(
            output,
            "a: \"123\"\nb: \"true\"\nc: \"null\"\nd: \"1e3\"\ne: \".5\"\nf: \"0x1F\"\ng: yes\nh: \"\"\ni: \"~\"\nj: \"1.\"\n"
        );
    }

    #[test]
    fn formats_numbers_like_javascript() {
        let output = roundtrip("a: 1.0\nb: 12.5\nc: 1e21\nd: 0.0000001\ne: .inf\nf: -.inf\ng: .nan\nh: 0x1F\ni: -0.0\nj: 123456789.25\n");
        assert_eq!(
            output,
            "a: 1\nb: 12.5\nc: 1e+21\nd: 1e-7\ne: .inf\nf: -.inf\ng: .nan\nh: 31\ni: -0\nj: 123456789.25\n"
        );
    }

    #[test]
    fn orders_integer_like_keys_first_and_quotes_them() {
        let output = roundtrip("b: 1\n10: ten\na: 2\n2: two\n007: bond\n");
        assert_eq!(
            output,
            "\"2\": two\n\"10\": ten\nb: 1\na: 2\n\"007\": bond\n"
        );
    }

    #[test]
    fn null_list_items_keep_the_dash_and_space() {
        assert_eq!(roundtrip("a: [~, null]\n"), "a:\n  - \n  - \n");
    }

    #[test]
    fn multiline_strings_become_literal_blocks() {
        let output = roundtrip(
            "a: \"x\\ny\\n\"\nb: \"x\\ny\"\nc: \"line1\\n\\nline3\"\nd: \"\\n\"\ne: \"  lead\\nx\"\nf:\n  - \"one\\ntwo\"\n",
        );
        assert_eq!(
            output,
            "a: |\n  x\n  y\nb: |-\n  x\n  y\nc: |-\n  line1\n\n  line3\nd: |+\n  \ne: |2-\n    lead\n  x\nf:\n  - |-\n    one\n    two\n"
        );
    }

    #[test]
    fn quoting_style_depends_on_the_quotes_inside() {
        let output = roundtrip(
            "a: \"say \\\"hi\\\": now\"\nb: \"it's: here\"\nc: \"both ' and \\\": x\"\nd: \"a #b\"\ne: \"@x\"\nf: \"- x\"\ng: \"tab\\tx\"\nh: \"ctl\\u0001x\"\ni: \"x\\r\"\n",
        );
        assert_eq!(
            output,
            "a: 'say \"hi\": now'\nb: \"it's: here\"\nc: \"both ' and \\\": x\"\nd: \"a #b\"\ne: \"@x\"\nf: \"- x\"\ng: tab\tx\nh: \"ctl\\x01x\"\ni: \"x\\r\"\n"
        );
    }

    #[test]
    fn document_markers_quote_top_level_keys_only() {
        let output = roundtrip("\"---k\": 1\nv: \"---\"\nn:\n  \"---k\": 2\n");
        assert_eq!(output, "\"---k\": 1\nv: ---\nn:\n  ---k: 2\n");
    }

    #[test]
    fn nested_sequences_and_maps_in_sequences() {
        let output = roundtrip("a: [[x]]\nb: [{m: 1, n: [1, 2]}, {c: ~}]\n");
        assert_eq!(
            output,
            "a:\n  - - x\nb:\n  - m: 1\n    n:\n      - 1\n      - 2\n  - c:\n"
        );
    }

    #[test]
    fn tagged_values_fall_back_to_yaml_serde() {
        let value: YamlValue = yaml_serde::from_str("a: !custom x\n").expect("valid yaml");
        let output = to_string_value(&value).expect("serializes");
        assert_eq!(output, yaml_serde::to_string(&value).unwrap());
    }

    #[test]
    fn top_level_entry_formats_one_property() {
        let value: YamlValue = yaml_serde::from_str("[1, \"[[x]]\"]").expect("valid yaml");
        assert_eq!(
            format_top_level_entry("k", &value).as_deref(),
            Some("k:\n  - 1\n  - \"[[x]]\"\n")
        );
    }
}
