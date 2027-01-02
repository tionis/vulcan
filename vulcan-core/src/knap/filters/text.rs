//! Text filters: case conversion, `replace`, `trim`, `truncate`, `indent`,
//! URI coding, `safe_name`, `unescape`, and `strip_md`. Where upstream uses
//! a regular expression, the port runs the same expression through
//! [`super::regex`], so matching details (ASCII classes, greedy runs,
//! non-overlapping matches) stay upstream's.

use std::fmt::Write as _;
use std::sync::LazyLock;

use unicode_segmentation::UnicodeSegmentation;

use super::params::{
    clean_param_token, clean_scalar_param, js_trim, parse_int, split_params, unquote_param_token,
    unwrap_param_list,
};
use super::regex::{self, JsRegex, RegexError, Replacement};
use super::{
    filter, input_value, map_string_values, text_result, validated, FilterContext, FilterFailure,
    FilterInput, FilterRegistry,
};
use crate::knap::value::{is_js_whitespace, Value};
use crate::knap::{ErrorCode, WarningCode};

pub(super) fn register(registry: &mut FilterRegistry) {
    registry.insert("camel", filter(camel));
    registry.insert("capitalize", filter(capitalize));
    registry.insert("decode_uri", filter(decode_uri));
    registry.insert("encode_uri", filter(encode_uri));
    registry.insert("indent", validated(indent, validate_indent));
    registry.insert("kebab", filter(kebab));
    registry.insert("lower", filter(lower));
    registry.insert("pascal", filter(pascal));
    registry.insert("replace", validated(replace, validate_replace));
    registry.insert("safe_name", validated(safe_name, validate_safe_name));
    registry.insert("snake", filter(snake));
    registry.insert("strip_md", filter(strip_md_filter));
    registry.insert("stripmd", filter(strip_md_filter));
    registry.insert("title", filter(title));
    registry.insert("trim", filter(trim));
    registry.insert("truncate", validated(truncate, validate_truncate));
    registry.insert(
        "truncatewords",
        validated(truncatewords, validate_truncatewords),
    );
    registry.insert("uncamel", filter(uncamel));
    registry.insert("unescape", filter(unescape));
    registry.insert("upper", filter(upper));
}

type Result<T> = std::result::Result<T, FilterFailure>;

/// A regular expression from upstream's source, compiled once.
pub(super) fn compiled(pattern: &str, flags: &str) -> JsRegex {
    match JsRegex::new(pattern, flags) {
        Ok(regex) => regex,
        Err(RegexError::Invalid(message) | RegexError::Unsupported(message)) => {
            panic!("built-in pattern /{pattern}/{flags}: {message}")
        }
    }
}

/// `text.replace(regex, pattern)` for a built-in expression.
pub(super) fn replace_pattern(
    regex: &JsRegex,
    text: &str,
    pattern: &str,
    context: &mut FilterContext<'_>,
) -> Result<String> {
    regex::replace(regex, text, Replacement::Pattern(pattern), context)
}

/// `text.replace(regex, function)` for a built-in expression.
pub(super) fn replace_with(
    regex: &JsRegex,
    text: &str,
    context: &mut FilterContext<'_>,
    mut function: impl FnMut(&super::regex::Captures<'_>) -> String,
) -> Result<String> {
    regex::replace(regex, text, Replacement::With(&mut function), context)
}

fn group<'t>(captures: &super::regex::Captures<'t>, index: usize) -> &'t str {
    captures.get(index).map_or("", |found| found.as_str())
}

/// JavaScript's `toUpperCase` of the first UTF-16 unit and `toLowerCase`
/// of the rest (`charAt(0).toUpperCase() + slice(1).toLowerCase()`).
fn capitalize_string(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first
            .to_uppercase()
            .chain(chars.as_str().to_lowercase().chars())
            .collect(),
        None => String::new(),
    }
}

fn camel(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    static INITIALS: LazyLock<JsRegex> = LazyLock::new(|| compiled("(?:^\\w|[A-Z]|\\b\\w)", "g"));
    static SEPARATORS: LazyLock<JsRegex> = LazyLock::new(|| compiled("[\\s_-]+", "g"));
    let cased = replace_with(&INITIALS, input.text, context, |captures| {
        let letter = group(captures, 0);
        match captures.get(0) {
            Some(found) if found.start() == 0 => letter.to_lowercase(),
            _ => letter.to_uppercase(),
        }
    })?;
    text_result(replace_pattern(&SEPARATORS, &cased, "", context)?)
}

fn kebab(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    static BOUNDARIES: LazyLock<JsRegex> = LazyLock::new(|| compiled("([a-z])([A-Z])", "g"));
    static SEPARATORS: LazyLock<JsRegex> = LazyLock::new(|| compiled("[\\s_]+", "g"));
    let split = replace_pattern(&BOUNDARIES, input.text, "$1-$2", context)?;
    text_result(replace_pattern(&SEPARATORS, &split, "-", context)?.to_lowercase())
}

fn snake(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    static BOUNDARIES: LazyLock<JsRegex> = LazyLock::new(|| compiled("([a-z])([A-Z])", "g"));
    static SEPARATORS: LazyLock<JsRegex> = LazyLock::new(|| compiled("[\\s-]+", "g"));
    let split = replace_pattern(&BOUNDARIES, input.text, "$1_$2", context)?;
    text_result(replace_pattern(&SEPARATORS, &split, "_", context)?.to_lowercase())
}

fn pascal(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    static SEPARATED: LazyLock<JsRegex> = LazyLock::new(|| compiled("[\\s_-]+(.)", "g"));
    static FIRST: LazyLock<JsRegex> = LazyLock::new(|| compiled("^(.)", ""));
    let joined = replace_with(&SEPARATED, input.text, context, |captures| {
        group(captures, 1).to_uppercase()
    })?;
    text_result(replace_with(&FIRST, &joined, context, |captures| {
        group(captures, 1).to_uppercase()
    })?)
}

fn uncamel(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    static WORDS: LazyLock<JsRegex> = LazyLock::new(|| compiled("([a-z0-9])([A-Z])", "g"));
    static INITIALISMS: LazyLock<JsRegex> = LazyLock::new(|| compiled("([A-Z])([A-Z][a-z])", "g"));
    let spaced = replace_pattern(&WORDS, input.text, "$1 $2", context)?;
    text_result(replace_pattern(&INITIALISMS, &spaced, "$1 $2", context)?.to_lowercase())
}

fn lower(input: &FilterInput<'_>, _: Option<&str>, _: &mut FilterContext<'_>) -> Result<Value> {
    text_result(input.text.to_lowercase())
}

fn upper(input: &FilterInput<'_>, _: Option<&str>, _: &mut FilterContext<'_>) -> Result<Value> {
    text_result(input.text.to_uppercase())
}

fn trim(input: &FilterInput<'_>, _: Option<&str>, _: &mut FilterContext<'_>) -> Result<Value> {
    text_result(js_trim(input.text))
}

fn unescape(input: &FilterInput<'_>, _: Option<&str>, _: &mut FilterContext<'_>) -> Result<Value> {
    text_result(input.text.replace("\\\"", "\"").replace("\\n", "\n"))
}

/// Applies `format` to every string of the value `JSON.parse` reads from
/// the text, keys included, and serializes the result; `None` when the
/// text is not JSON. Shared by `capitalize` and `title`.
fn map_parsed(
    input: &FilterInput<'_>,
    context: &mut FilterContext<'_>,
    format: &dyn Fn(&str) -> String,
) -> Result<Option<String>> {
    fn walk(value: &Value, format: &dyn Fn(&str) -> String) -> Value {
        match value {
            Value::String(text) => Value::from(format(text)),
            Value::Array(items) => {
                Value::array(items.iter().map(|item| walk(item, format)).collect())
            }
            Value::Object(map) => Value::object(
                map.iter()
                    .map(|(key, item)| (format(key), walk(item, format)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    let Some(parsed) = context.parse_json(input.text)? else {
        return Ok(None);
    };
    let mapped = walk(&parsed, format);
    context.check_value(&mapped)?;
    let json = mapped.to_json();
    context.charge(json.len())?;
    // `JSON.stringify(undefined)` cannot arise: parsed JSON has no
    // `undefined`.
    Ok(Some(json))
}

fn capitalize(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    match map_parsed(input, context, &capitalize_string)? {
        Some(json) => text_result(json),
        None => text_result(capitalize_string(input.text)),
    }
}

const TITLE_LOWERCASE: [&str; 15] = [
    "a", "an", "the", "and", "but", "or", "for", "nor", "on", "at", "to", "from", "by", "in", "of",
];

fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // `str.split(/\s+/)`: separators are runs of JavaScript whitespace.
    for (index, word) in split_js_whitespace(text).into_iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let lowered = word.to_lowercase();
        if index != 0 && TITLE_LOWERCASE.contains(&lowered.as_str()) {
            out.push_str(&lowered);
        } else {
            out.push_str(&capitalize_string(word));
        }
    }
    out
}

/// `text.split(/\s+/)`.
fn split_js_whitespace(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_run = false;
    for (index, char) in text.char_indices() {
        if is_js_whitespace(char) {
            if !in_run {
                parts.push(&text[start..index]);
                in_run = true;
            }
        } else if in_run {
            start = index;
            in_run = false;
        }
    }
    parts.push(if in_run { "" } else { &text[start..] });
    parts
}

fn title(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    match map_parsed(input, context, &title_case)? {
        Some(json) => text_result(json),
        None => text_result(title_case(input.text)),
    }
}

/// `encodeURIComponent`.
pub(super) fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// `decodeURIComponent`; `None` where JavaScript throws a `URIError`.
fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        let hex = |at: usize| -> Option<u8> {
            let pair = text.get(at + 1..at + 3)?;
            u8::from_str_radix(pair, 16).ok()
        };
        let lead = hex(index)?;
        let width = match lead {
            0x00..=0x7f => 1,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return None,
        };
        let mut sequence = vec![lead];
        for continuation in 1..width {
            let at = index + 3 * continuation;
            if bytes.get(at) != Some(&b'%') {
                return None;
            }
            sequence.push(hex(at)?);
        }
        std::str::from_utf8(&sequence).ok()?;
        out.extend_from_slice(&sequence);
        index += 3 * width;
    }
    String::from_utf8(out).ok()
}

fn decode_uri(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let value = input_value(input, context, false)?;
    map_string_values(&value, context, &mut |text, _| {
        Ok(decode_uri_component(text).unwrap_or_else(|| text.to_owned()))
    })
}

fn encode_uri(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let value = input_value(input, context, false)?;
    map_string_values(&value, context, &mut |text, context| {
        context.charge(text.len() * 3)?;
        Ok(encode_uri_component(text))
    })
}

const MAX_INDENT_WIDTH: usize = 1000;

fn indent_width(param: Option<&str>) -> Option<usize> {
    let Some(param) = param else {
        return Some(2);
    };
    let width = clean_scalar_param(Some(param)).unwrap_or_default();
    if width.is_empty() || !width.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    width
        .parse::<usize>()
        .ok()
        .filter(|width| *width <= MAX_INDENT_WIDTH)
}

fn validate_indent(param: Option<&str>) -> std::result::Result<(), String> {
    match param.filter(|param| !param.is_empty()) {
        None => Ok(()),
        Some(param) if indent_width(Some(param)).is_some() => Ok(()),
        Some(_) => Err(format!(
            "requires an integer from 0 to {MAX_INDENT_WIDTH} spaces (e.g., indent:2)"
        )),
    }
}

/// Indents every non-empty line (`/[^\r\n]+/g`), keeping line endings.
fn indent(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let Some(width) = indent_width(param) else {
        return Ok(input.text_value());
    };
    let prefix = " ".repeat(width);
    let mut out = context.builder();
    let mut rest: &str = input.text;
    while !rest.is_empty() {
        let line_end = rest.find(['\r', '\n']).unwrap_or(rest.len());
        if line_end > 0 {
            out.push(&prefix)?;
            out.push(&rest[..line_end])?;
        }
        let breaks = rest[line_end..]
            .find(|char| char != '\r' && char != '\n')
            .unwrap_or(rest.len() - line_end);
        out.push(&rest[line_end..line_end + breaks])?;
        rest = &rest[line_end + breaks..];
    }
    text_result(context.finish(out)?)
}

fn validate_replace(param: Option<&str>) -> std::result::Result<(), String> {
    static QUOTED: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("^(?:\"(?:\\\\.|[^\"\\\\])*\"|'(?:\\\\.|[^'\\\\])*')$", ""));
    static REGEX: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("^\\/(?:\\\\.|[^/\\\\])+\\/[gimsuy]*$", ""));
    static LEGACY: LazyLock<[JsRegex; 3]> = LazyLock::new(|| {
        [
            compiled("[\"'][^\"']*[\"']\\s*:\\s*[\"'][^\"']*[\"']", ""),
            compiled("[\"'][^\"']*[\"']\\s*:", ""),
            compiled("\\/[^/]+\\/[gimsuy]*\\s*:", ""),
        ]
    });
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Err("requires search and replacement (e.g., replace:\"old\":\"new\")".to_owned());
    };
    let test = |regex: &JsRegex, text: &str| {
        regex
            .captures_from(text, 0)
            .is_ok_and(|found| found.is_some())
    };
    let list = unwrap_param_list(param);
    let replacements = split_params(list);
    let all_valid = replacements.iter().all(|replacement| {
        let Some((search, value)) = split_replacement_pair(replacement) else {
            return false;
        };
        let search = js_trim(search);
        let value = js_trim(value);
        (test(&QUOTED, search) || test(&REGEX, search))
            && (value.is_empty() || test(&QUOTED, value))
    });
    let legacy_valid = LEGACY.iter().any(|regex| test(regex, list));
    if all_valid || legacy_valid {
        Ok(())
    } else {
        Err(
            "values must be quoted (e.g., replace:\"old\":\"new\" or replace:\"text\":\"\")"
                .to_owned(),
        )
    }
}

/// Upstream's `splitReplacementPair`: the first colon outside quotes and a
/// leading regular expression.
fn split_replacement_pair(value: &str) -> Option<(&str, &str)> {
    let mut quote = None;
    let mut in_regex = false;
    let mut escaped = false;
    for (index, char) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if char == '\\' {
            escaped = true;
        } else if let Some(open) = quote {
            if char == open {
                quote = None;
            }
        } else if in_regex {
            if char == '/' {
                in_regex = false;
            }
        } else if char == '"' || char == '\'' {
            quote = Some(char);
        } else if char == '/' && js_trim(&value[..index]).is_empty() {
            in_regex = true;
        } else if char == ':' {
            return Some((&value[..index], &value[index + 1..]));
        }
    }
    None
}

/// `replacement.split(/(?<=[^\\]["']):(?=["'])/)`, joined back after the
/// first part: upstream's fallback for pairs the scanner rejects.
fn split_legacy_pair(value: &str) -> Option<(String, String)> {
    let bytes = value.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    for index in 0..bytes.len() {
        let splits = bytes[index] == b':'
            && index >= 2
            && matches!(bytes[index - 1], b'"' | b'\'')
            && bytes[index - 2] != b'\\'
            && matches!(bytes.get(index + 1), Some(b'"' | b'\''));
        if splits {
            parts.push(&value[start..index]);
            start = index + 1;
        }
    }
    parts.push(&value[start..]);
    (parts.len() >= 2).then(|| (parts[0].to_owned(), parts[1..].join(":")))
}

/// Upstream's `processEscapedCharacters`: `\n`, `\r`, `\t` decode, any
/// other escaped character stands for itself.
fn process_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(char) = chars.next() {
        if char != '\\' {
            out.push(char);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn replace(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let Some(param) = param else {
        return Ok(input.text_value());
    };
    let mut current = input.text.to_string();
    for replacement in split_params(unwrap_param_list(param)) {
        context.step()?;
        let pair = split_replacement_pair(&replacement)
            .map(|(search, value)| (search.to_owned(), value.to_owned()))
            .or_else(|| split_legacy_pair(&replacement));
        let Some((search, value)) = pair else {
            continue;
        };
        let search = unquote_param_token(&search);
        let value = unquote_param_token(&value);
        if let Some((pattern, flags)) = crate::knap::parser::regex_literal(search) {
            if !context.allow_regex {
                return Err(FilterFailure::new(
                    ErrorCode::InvalidFilterArguments,
                    "Regex replacements are disabled",
                ));
            }
            let regex = match JsRegex::new(pattern, flags) {
                Ok(regex) => regex,
                Err(RegexError::Invalid(message)) => {
                    context.warn(WarningCode::InvalidFilterInput, message);
                    continue;
                }
                Err(RegexError::Unsupported(message)) => {
                    return Err(FilterFailure::failed(format!(
                        "unsupported regular expression /{pattern}/{flags}: {message}"
                    )))
                }
            };
            let value = process_escapes(value);
            current = regex::replace(&regex, &current, Replacement::Pattern(&value), context)?;
            continue;
        }
        let search = process_escapes(search);
        let value = process_escapes(value);
        // Upstream splits and joins for `|`, `:`, and searches with line
        // breaks or tabs, and otherwise replaces through an escaped global
        // regular expression; both replace every occurrence, but only the
        // second expands `$` patterns in the replacement.
        let literal = search == "|" || search == ":" || search.contains(['\n', '\r', '\t']);
        current = replace_literal(&current, &search, &value, !literal, context)?;
    }
    text_result(current)
}

/// Replaces every occurrence of `search`. With `expand`, the replacement is
/// a JavaScript replacement pattern, as with upstream's escaped regular
/// expression; an empty search matches between every character.
fn replace_literal(
    text: &str,
    search: &str,
    value: &str,
    expand: bool,
    context: &mut FilterContext<'_>,
) -> Result<String> {
    if expand {
        let escaped: String = search
            .chars()
            .flat_map(|char| {
                let special = ".*+?^${}()|[]\\/".contains(char);
                special.then_some('\\').into_iter().chain([char])
            })
            .collect();
        let regex = match JsRegex::new(&escaped, "g") {
            Ok(regex) => regex,
            Err(RegexError::Invalid(message) | RegexError::Unsupported(message)) => {
                return Err(FilterFailure::failed(message))
            }
        };
        return regex::replace(&regex, text, Replacement::Pattern(value), context);
    }
    context.charge(text.len())?;
    let mut out = context.builder();
    let mut pieces = text.split(search);
    if let Some(first) = pieces.next() {
        out.push(first)?;
    }
    for piece in pieces {
        context.step()?;
        out.push(value)?;
        out.push(piece)?;
    }
    context.finish(out)
}

const SAFE_NAME_SYSTEMS: [&str; 3] = ["windows", "mac", "linux"];

fn validate_safe_name(param: Option<&str>) -> std::result::Result<(), String> {
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Ok(());
    };
    let os = clean_scalar_param(Some(param))
        .unwrap_or_default()
        .to_lowercase();
    if SAFE_NAME_SYSTEMS.contains(&os.as_str()) {
        Ok(())
    } else {
        Err(format!(
            "invalid OS \"{os}\". Use \"windows\", \"mac\", or \"linux\""
        ))
    }
}

fn safe_name(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    static OBSIDIAN: LazyLock<JsRegex> = LazyLock::new(|| compiled("[#|\\^\\[\\]]", "g"));
    static WINDOWS: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("[<>:\"\\/\\\\|?*\\x00-\\x1F]", "g"));
    static MAC: LazyLock<JsRegex> = LazyLock::new(|| compiled("[\\/:\\x00-\\x1F]", "g"));
    static LINUX: LazyLock<JsRegex> = LazyLock::new(|| compiled("[\\/\\x00-\\x1F]", "g"));
    static DEFAULT: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("[<>:\"\\/\\\\|?*:\\x00-\\x1F]", "g"));
    static RESERVED: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("^(con|prn|aux|nul|com[0-9]|lpt[0-9])(\\..*)?$", "i"));
    static TRAILING: LazyLock<JsRegex> = LazyLock::new(|| compiled("[\\s.]+$", ""));
    static LEADING_DOT: LazyLock<JsRegex> = LazyLock::new(|| compiled("^\\.", ""));
    static LEADING_DOTS: LazyLock<JsRegex> = LazyLock::new(|| compiled("^\\.+", ""));
    let os = clean_scalar_param(param).map_or_else(|| "default".to_owned(), |os| os.to_lowercase());
    let mut name = replace_pattern(&OBSIDIAN, input.text, "", context)?;
    let steps: &[(&JsRegex, &str)] = match os.as_str() {
        "windows" => &[(&WINDOWS, ""), (&RESERVED, "_$1$2"), (&TRAILING, "")],
        "mac" => &[(&MAC, ""), (&LEADING_DOT, "_")],
        "linux" => &[(&LINUX, ""), (&LEADING_DOT, "_")],
        _ => &[
            (&DEFAULT, ""),
            (&RESERVED, "_$1$2"),
            (&TRAILING, ""),
            (&LEADING_DOT, "_"),
        ],
    };
    for (regex, pattern) in steps {
        name = replace_pattern(regex, &name, pattern, context)?;
    }
    name = replace_pattern(&LEADING_DOTS, &name, "", context)?;
    let name = slice_utf16(&name, 245);
    text_result(if name.is_empty() { "Untitled" } else { name })
}

/// The first `units` UTF-16 code units, ending at a character boundary.
fn slice_utf16(text: &str, units: usize) -> &str {
    let mut count = 0;
    for (index, char) in text.char_indices() {
        count += char.len_utf16();
        if count > units {
            return &text[..index];
        }
    }
    text
}

struct TruncateOptions {
    /// `Number.parseInt` of the limit; `None` is `NaN`.
    limit: Option<i64>,
    suffix: String,
}

fn truncate_parts(param: Option<&str>) -> Vec<String> {
    param.map_or_else(Vec::new, |param| {
        split_params(unwrap_param_list(param))
            .iter()
            .map(|part| clean_param_token(part))
            .collect()
    })
}

fn truncate_options(param: Option<&str>) -> TruncateOptions {
    let parts = truncate_parts(param);
    TruncateOptions {
        limit: parse_int(parts.first().map_or("0", String::as_str)),
        suffix: parts.get(1).cloned().unwrap_or_else(|| "…".to_owned()),
    }
}

fn validate_truncate_parts(param: Option<&str>, example: &str) -> std::result::Result<(), String> {
    let parts = truncate_parts(param.filter(|param| !param.is_empty()));
    if parts.is_empty() || parts[0].is_empty() {
        return Err(format!("requires a non-negative limit (e.g., {example})"));
    }
    if parts.len() > 2 {
        return Err("accepts at most a limit and suffix".to_owned());
    }
    if !parts[0].bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("limit must be a non-negative integer".to_owned());
    }
    Ok(())
}

fn validate_truncate(param: Option<&str>) -> std::result::Result<(), String> {
    validate_truncate_parts(param, "truncate:100")
}

fn validate_truncatewords(param: Option<&str>) -> std::result::Result<(), String> {
    validate_truncate_parts(param, "truncatewords:20")
}

/// JavaScript's `Array.prototype.slice(start, end)` bounds for `length`.
pub(super) fn slice_bounds(length: usize, start: Option<i64>, end: Option<i64>) -> (usize, usize) {
    let length = i64::try_from(length).unwrap_or(i64::MAX);
    let clamp = |index: i64| {
        let index = if index < 0 {
            (length + index).max(0)
        } else {
            index.min(length)
        };
        usize::try_from(index).unwrap_or(0)
    };
    let start = clamp(start.unwrap_or(0));
    let end = clamp(end.unwrap_or(length));
    (start, end.max(start))
}

fn truncate_string(text: &str, options: &TruncateOptions) -> String {
    let Some(limit) = options.limit else {
        // `slice(0, NaN)` keeps nothing of the text or the suffix.
        return String::new();
    };
    if limit == 0 {
        return String::new();
    }
    let characters: Vec<&str> = text.graphemes(true).collect();
    if i64::try_from(characters.len()).is_ok_and(|length| length <= limit) {
        return text.to_owned();
    }
    let suffix: Vec<&str> = options.suffix.graphemes(true).collect();
    let (start, end) = slice_bounds(suffix.len(), Some(0), Some(limit));
    let suffix = &suffix[start..end];
    let content = usize::try_from((limit - i64::try_from(suffix.len()).unwrap_or(i64::MAX)).max(0))
        .unwrap_or(0);
    let mut out: String = characters[..content.min(characters.len())].concat();
    out.push_str(&suffix.concat());
    out
}

fn truncate_words_string(text: &str, options: &TruncateOptions) -> Result<String> {
    let limit = match options.limit {
        Some(0) => return Ok(String::new()),
        Some(limit) => limit,
        None => -1,
    };
    let mut count = 0i64;
    let mut final_end = None;
    let mut in_word = false;
    let mut word_count_total = 0i64;
    for (index, char) in text.char_indices() {
        let space = is_js_whitespace(char);
        if !space && !in_word {
            in_word = true;
            count += 1;
            word_count_total += 1;
        }
        if space && in_word {
            in_word = false;
            if count == limit {
                final_end.get_or_insert(index);
            }
        }
    }
    if in_word && count == limit {
        final_end.get_or_insert(text.len());
    }
    if word_count_total <= limit {
        return Ok(text.to_owned());
    }
    match final_end {
        Some(end) => Ok(format!("{}{}", &text[..end], options.suffix)),
        // `words[limit - 1]` is undefined for a negative or `NaN` limit.
        None => Err(FilterFailure::failed(
            "Cannot read properties of undefined (reading 'index')",
        )),
    }
}

fn truncate(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let options = truncate_options(param);
    let value = input_value(input, context, false)?;
    map_string_values(&value, context, &mut |text, _| {
        Ok(truncate_string(text, &options))
    })
}

fn truncatewords(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let options = truncate_options(param);
    let value = input_value(input, context, false)?;
    map_string_values(&value, context, &mut |text, _| {
        truncate_words_string(text, &options)
    })
}

fn strip_md_filter(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    text_result(strip_md(input.text, context)?)
}

/// Upstream's `strip_md`, expression by expression.
pub(super) fn strip_md(text: &str, context: &mut FilterContext<'_>) -> Result<String> {
    static STEPS: LazyLock<Vec<(JsRegex, &'static str)>> = LazyLock::new(|| {
        [
            ("!\\[([^\\]]*)\\]\\([^\\)]+\\)", "g", ""),
            ("!\\[\\[([^\\]]+)\\]\\]", "g", ""),
            ("\\[([^\\]]+)\\]\\([^\\)]+\\)", "g", "$1"),
            ("https?:\\/\\/\\S+", "g", ""),
            // Upstream's `(\*\*|__)(.*?)\1` and `(\*|_)(.*?)\1`, spelled as
            // alternatives so they run on the linear engine.
            ("\\*\\*(.*?)\\*\\*|__(.*?)__", "g", "$1$2"),
            ("\\*(.*?)\\*|_(.*?)_", "g", "$1$2"),
            ("==(.*?)==", "g", "$1"),
            ("^#+\\s+", "gm", ""),
            ("`([^`]+)`", "g", "$1"),
            ("```[\\s\\S]*?```", "g", ""),
            ("~~(.*?)~~", "g", "$1"),
            ("^[-*+] (\\[[x ]\\] )?", "gm", ""),
            ("^([-*_]){3,}\\s*$", "gm", ""),
            ("^>\\s+", "gm", ""),
            ("\\|.*\\|", "g", ""),
            // `([~^])(\w+)\1`.
            ("~(\\w+)~|\\^(\\w+)\\^", "g", "$1$2"),
            (":[a-z_]+:", "g", ""),
            ("<[^>]+>", "g", ""),
            ("\\[\\s*\\]", "g", ""),
            ("\\[\\^[^\\]]+\\]", "g", ""),
            ("^\\*\\[[^\\]]+\\]:.+$", "gm", ""),
        ]
        .into_iter()
        .map(|(pattern, flags, replacement)| (compiled(pattern, flags), replacement))
        .collect()
    });
    static WIKILINKS: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("\\[\\[([^\\]|]+)\\|?([^\\]]*)\\]\\]", "g"));
    static BLANK_LINES: LazyLock<JsRegex> = LazyLock::new(|| compiled("\\n{3,}", "g"));
    let mut text = text.to_owned();
    for (regex, replacement) in STEPS.iter() {
        text = replace_pattern(regex, &text, replacement, context)?;
    }
    text = replace_with(&WIKILINKS, &text, context, |captures| {
        let alias = group(captures, 2);
        if alias.is_empty() {
            group(captures, 1).to_owned()
        } else {
            alias.to_owned()
        }
    })?;
    text = replace_pattern(&BLANK_LINES, &text, "\n\n", context)?;
    Ok(js_trim(&text).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_coding_matches_javascript() {
        assert_eq!(encode_uri_component("a b/ä!'()*~"), "a%20b%2F%C3%A4!'()*~");
        assert_eq!(
            decode_uri_component("a%20b%2F%C3%A4").as_deref(),
            Some("a b/ä")
        );
        assert_eq!(decode_uri_component("%E0%A4%A"), None);
        assert_eq!(decode_uri_component("%C3"), None);
        assert_eq!(decode_uri_component("%FF"), None);
        assert_eq!(decode_uri_component("100%"), None);
    }

    #[test]
    fn words_split_on_javascript_whitespace() {
        assert_eq!(
            split_js_whitespace("  a b\u{a0}c "),
            ["", "a", "b", "c", ""]
        );
        assert_eq!(title_case("the lord of the rings"), "The Lord of the Rings");
        assert_eq!(slice_utf16("a😀b", 2), "a");
        assert_eq!(slice_bounds(5, Some(-3), None), (2, 5));
        assert_eq!(slice_bounds(5, Some(4), Some(1)), (4, 4));
    }
}
