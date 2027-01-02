//! Markdown-producing filters: inline and block formatting, headings,
//! links, images, wikilinks and embeds, lists, callouts, footnotes,
//! tables, and YAML. Their output is meant to be indexed as the Markdown it
//! looks like; `knap/markdown_index.rs` renders through them and checks
//! what Vulcan's parser and indexer make of the result.

use std::fmt::Write as _;
use std::sync::LazyLock;

use super::params::{
    clean_param_token, clean_scalar_param, js_trim, split_params, unquote_scalar_param,
    unquoted_params, unwrap_param_list,
};
use super::regex::JsRegex;
use super::text::{compiled, encode_uri_component, replace_pattern, replace_with, strip_md};
use super::{
    filter, input_value, map_string_values, text_result, validated, Builder, FilterContext,
    FilterFailure, FilterInput, FilterRegistry,
};
use crate::knap::value::{write_json_string, Value};
use crate::knap::WarningCode;

pub(super) fn register(registry: &mut FilterRegistry) {
    registry.insert("blockquote", filter(blockquote));
    registry.insert("bold", validated(bold, validate_marker));
    registry.insert("callout", filter(callout));
    registry.insert("code", validated(code, validate_code));
    registry.insert("code_block", validated(code_block, validate_code));
    registry.insert("comment", filter(comment));
    registry.insert("embed", filter(embed));
    registry.insert("escape_md", filter(escape_md));
    registry.insert("footnote", filter(footnote));
    registry.insert("fragment_link", filter(fragment_link));
    registry.insert("h1", filter(h1));
    registry.insert("h2", filter(h2));
    registry.insert("h3", filter(h3));
    registry.insert("h4", filter(h4));
    registry.insert("h5", filter(h5));
    registry.insert("h6", filter(h6));
    registry.insert("hard_break", filter(hard_break));
    registry.insert("highlight", validated(highlight, validate_highlight));
    registry.insert("hr", validated(hr, validate_hr));
    registry.insert("image", filter(image));
    registry.insert("italic", validated(italic, validate_marker));
    registry.insert("link", filter(link));
    registry.insert("list", validated(list, validate_list));
    registry.insert("math", filter(math));
    registry.insert("math_block", filter(math_block));
    registry.insert("strike", filter(strike));
    registry.insert("table", filter(table));
    registry.insert("table_pretty", filter(table_pretty));
    registry.insert("wikilink", filter(wikilink));
    registry.insert("yaml", validated(yaml, validate_yaml));
    registry.insert(
        "yaml_property",
        validated(yaml_property, validate_yaml_property),
    );
}

type Result<T> = std::result::Result<T, FilterFailure>;
type Format<'a> = &'a mut dyn FnMut(&str, &mut FilterContext<'_>) -> Result<String>;

/// Upstream's `markdownFilter`: formats every string of the input.
fn each_string(
    input: &FilterInput<'_>,
    context: &mut FilterContext<'_>,
    format: Format<'_>,
) -> Result<Value> {
    let value = input_value(input, context, false)?;
    map_string_values(&value, context, format)
}

/// `wrapInline`: wraps the trimmed text, keeping surrounding whitespace.
fn wrap_inline(value: &str, open: &str, close: &str) -> String {
    let content = js_trim(value);
    if content.is_empty() {
        return value.to_owned();
    }
    let start = value.len()
        - value
            .trim_start_matches(super::super::value::is_js_whitespace)
            .len();
    let end = start + content.len();
    format!("{}{open}{content}{close}{}", &value[..start], &value[end..])
}

/// `splitBlankLinePadding`: leading and trailing blank lines around the
/// content.
fn split_blank_line_padding(value: &str) -> (&str, &str, &str) {
    let mut leading = 0;
    loop {
        let rest = &value[leading..];
        let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        let after = &rest[spaces..];
        let line_break = if after.starts_with("\r\n") {
            2
        } else if after.starts_with('\n') {
            1
        } else {
            break;
        };
        leading += spaces + line_break;
    }
    let rest = &value[leading..];
    let mut trailing_start = rest.len();
    loop {
        let before = &rest[..trailing_start];
        let spaces = before.len() - before.trim_end_matches([' ', '\t']).len();
        let head = &before[..before.len() - spaces];
        let Some(head) = head.strip_suffix('\n') else {
            break;
        };
        trailing_start = head.strip_suffix('\r').unwrap_or(head).len();
    }
    (
        &value[..leading],
        &rest[..trailing_start],
        &rest[trailing_start..],
    )
}

fn is_multiline(value: &str) -> bool {
    value.contains(['\r', '\n'])
}

fn heading(
    level: usize,
    input: &FilterInput<'_>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let prefix = format!("{} ", "#".repeat(level));
    each_string(input, context, &mut |value, _| {
        if value.is_empty() {
            return Ok(String::new());
        }
        // `value.split(/(\r?\n)/)`, prefixing the parts with content.
        let mut out = String::with_capacity(value.len() + prefix.len());
        let mut rest = value;
        loop {
            let (line, separator, next) = match rest.find('\n') {
                Some(index) => {
                    let line_end = if rest[..index].ends_with('\r') {
                        index - 1
                    } else {
                        index
                    };
                    (
                        &rest[..line_end],
                        &rest[line_end..=index],
                        Some(&rest[index + 1..]),
                    )
                }
                None => (rest, "", None),
            };
            if !js_trim(line).is_empty() {
                out.push_str(&prefix);
            }
            out.push_str(line);
            out.push_str(separator);
            match next {
                Some(next) => rest = next,
                None => break,
            }
        }
        Ok(out)
    })
}

macro_rules! heading_filter {
    ($name:ident, $level:expr) => {
        fn $name(
            input: &FilterInput<'_>,
            _: Option<&str>,
            context: &mut FilterContext<'_>,
        ) -> Result<Value> {
            heading($level, input, context)
        }
    };
}

heading_filter!(h1, 1);
heading_filter!(h2, 2);
heading_filter!(h3, 3);
heading_filter!(h4, 4);
heading_filter!(h5, 5);
heading_filter!(h6, 6);

fn escape_md(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    each_string(input, context, &mut |value, _| {
        let mut out = String::with_capacity(value.len() * 2);
        for char in value.chars() {
            if "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~".contains(char) {
                out.push('\\');
            }
            out.push(char);
        }
        Ok(out)
    })
}

fn hard_break(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    // Upstream's `/^([^\r\n]*\S)[\t ]*(\r?\n)(?=[^\r\n]*\S)/gm`, with the
    // look-ahead (the next line has content) checked here, so the pattern
    // runs on the linear engine.
    static BREAKS: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("^([^\\r\\n]*\\S)[\\t ]*(\\r?\\n)", "gm"));
    each_string(input, context, &mut |value, context| {
        replace_with(&BREAKS, value, context, |captures| {
            let whole = captures.get(0).map_or("", |found| found.as_str());
            let end = captures.get(0).map_or(0, |found| found.end());
            let next_line = value[end..].split(['\r', '\n']).next().unwrap_or("");
            if next_line.chars().any(|char| !char.is_whitespace()) {
                let line = captures.get(1).map_or("", |found| found.as_str());
                let newline = captures.get(2).map_or("", |found| found.as_str());
                format!("{line}  {newline}")
            } else {
                whole.to_owned()
            }
        })
    })
}

fn validate_marker(param: Option<&str>) -> std::result::Result<(), String> {
    match clean_scalar_param(param.filter(|param| !param.is_empty())) {
        None => Ok(()),
        Some(marker) if marker == "*" || marker == "_" => Ok(()),
        Some(marker) => Err(format!("invalid marker \"{marker}\". Use \"*\" or \"_\"")),
    }
}

fn bold(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let marker = clean_scalar_param(param)
        .unwrap_or_else(|| "*".to_owned())
        .repeat(2);
    each_string(input, context, &mut |value, _| {
        Ok(wrap_inline(value, &marker, &marker))
    })
}

fn italic(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let marker = clean_scalar_param(param).unwrap_or_else(|| "*".to_owned());
    each_string(input, context, &mut |value, _| {
        Ok(wrap_inline(value, &marker, &marker))
    })
}

fn strike(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    each_string(input, context, &mut |value, _| {
        Ok(wrap_inline(value, "~~", "~~"))
    })
}

/// The marker a highlight color adds; `None` for an unknown color.
fn highlight_marker(param: Option<&str>) -> Option<&'static str> {
    let Some(color) = clean_scalar_param(param) else {
        return Some("");
    };
    Some(match color.as_str() {
        "red" => "🔴",
        "orange" => "🟠",
        "yellow" => "🟡",
        "green" => "🟢",
        "blue" => "🔵",
        "purple" => "🟣",
        _ => return None,
    })
}

fn validate_highlight(param: Option<&str>) -> std::result::Result<(), String> {
    let param = param.filter(|param| !param.is_empty());
    if highlight_marker(param).is_some() {
        return Ok(());
    }
    Err(format!(
        "invalid color \"{}\". Use red, orange, yellow, green, blue, or purple",
        clean_scalar_param(param).unwrap_or_default()
    ))
}

fn highlight(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let open = format!("=={}", highlight_marker(param).unwrap_or(""));
    each_string(input, context, &mut |value, _| {
        Ok(wrap_inline(value, &open, "=="))
    })
}

/// Lines ending the text: `/(?:\r?\n[\t ]*){n,}$/` for `n` = 2 or 1.
fn trailing_line_breaks(value: &str) -> usize {
    let mut count = 0;
    let mut rest = value;
    loop {
        let head = rest.trim_end_matches([' ', '\t']);
        let Some(head) = head.strip_suffix('\n') else {
            return count;
        };
        count += 1;
        rest = head.strip_suffix('\r').unwrap_or(head);
    }
}

fn leading_line_breaks(value: &str) -> usize {
    let mut count = 0;
    let mut rest = value;
    loop {
        let after = rest.trim_start_matches([' ', '\t']);
        let after = after
            .strip_prefix('\r')
            .filter(|after| after.starts_with('\n'))
            .unwrap_or(after);
        let Some(after) = after.strip_prefix('\n') else {
            return count;
        };
        count += 1;
        rest = after;
    }
}

fn append_block(value: &str, block: &str) -> String {
    match (value.is_empty(), trailing_line_breaks(value)) {
        (true, _) => block.to_owned(),
        (false, 2..) => format!("{value}{block}"),
        (false, 1) => format!("{value}\n{block}"),
        (false, _) => format!("{value}\n\n{block}"),
    }
}

fn prepend_block(value: &str, block: &str) -> String {
    match (value.is_empty(), leading_line_breaks(value)) {
        (true, _) => block.to_owned(),
        (false, 2..) => format!("{block}{value}"),
        (false, 1) => format!("{block}\n{value}"),
        (false, _) => format!("{block}\n\n{value}"),
    }
}

fn validate_hr(param: Option<&str>) -> std::result::Result<(), String> {
    match clean_scalar_param(param.filter(|param| !param.is_empty())) {
        None => Ok(()),
        Some(position) if ["after", "before", "both"].contains(&position.as_str()) => Ok(()),
        Some(position) => Err(format!(
            "invalid position \"{position}\". Use \"after\", \"before\", or \"both\""
        )),
    }
}

fn hr(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let position = clean_scalar_param(param).unwrap_or_else(|| "after".to_owned());
    each_string(input, context, &mut |value, _| {
        Ok(match position.as_str() {
            "before" => prepend_block(value, "---"),
            "both" => append_block(&prepend_block(value, "---"), "---"),
            _ => append_block(value, "---"),
        })
    })
}

fn longest_backtick_run(value: &str) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for byte in value.bytes() {
        if byte == b'`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest
}

fn inline_code(value: &str) -> String {
    let content = js_trim(value);
    if content.is_empty() {
        return value.to_owned();
    }
    let fence = "`".repeat((longest_backtick_run(content) + 1).max(1));
    let padding = if content.starts_with('`') || content.ends_with('`') {
        " "
    } else {
        ""
    };
    wrap_inline(
        value,
        &format!("{fence}{padding}"),
        &format!("{padding}{fence}"),
    )
}

fn code_fence(value: &str, language: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let (leading, content, trailing) = split_blank_line_padding(value);
    if content.is_empty() {
        return value.to_owned();
    }
    let fence = "`".repeat((longest_backtick_run(content) + 1).max(3));
    format!("{leading}{fence}{language}\n{content}\n{fence}{trailing}")
}

fn validate_code(param: Option<&str>) -> std::result::Result<(), String> {
    match clean_scalar_param(param.filter(|param| !param.is_empty())) {
        Some(language) if language.contains(['\r', '\n', '`']) => {
            Err("language cannot contain newlines or backticks".to_owned())
        }
        _ => Ok(()),
    }
}

fn code(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let language = clean_scalar_param(param);
    each_string(input, context, &mut |value, _| {
        Ok(if language.is_some() || is_multiline(value) {
            code_fence(value, language.as_deref().unwrap_or(""))
        } else {
            inline_code(value)
        })
    })
}

fn code_block(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let language = clean_scalar_param(param).unwrap_or_default();
    each_string(input, context, &mut |value, _| {
        Ok(code_fence(value, &language))
    })
}

fn math_fence(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let (leading, content, trailing) = split_blank_line_padding(value);
    if content.is_empty() {
        return value.to_owned();
    }
    format!("{leading}$$\n{content}\n$${trailing}")
}

fn math(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    each_string(input, context, &mut |value, _| {
        Ok(if is_multiline(value) {
            math_fence(value)
        } else {
            wrap_inline(value, "$", "$")
        })
    })
}

fn math_block(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    each_string(input, context, &mut |value, _| Ok(math_fence(value)))
}

fn comment(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    each_string(input, context, &mut |value, _| {
        if value.is_empty() {
            return Ok(String::new());
        }
        if !is_multiline(value) {
            return Ok(wrap_inline(value, "%%", "%%"));
        }
        let (leading, body, trailing) = split_blank_line_padding(value);
        Ok(if body.is_empty() {
            value.to_owned()
        } else {
            format!("{leading}%%\n{body}\n%%{trailing}")
        })
    })
}

/// `JSON.stringify(value, null, 2)`.
fn pretty_json(value: &Value, indent: usize, out: &mut Builder) -> Result<()> {
    let pad = |depth: usize| "  ".repeat(depth);
    match value {
        Value::Array(items) if !items.is_empty() => {
            out.push("[\n")?;
            for (index, item) in items.iter().enumerate() {
                out.push(&pad(indent + 1))?;
                if matches!(item, Value::Undefined) {
                    out.push("null")?;
                } else {
                    pretty_json(item, indent + 1, out)?;
                }
                out.push(if index + 1 < items.len() { ",\n" } else { "\n" })?;
            }
            out.push(&pad(indent))?;
            out.push("]")
        }
        Value::Object(map) if map.values().any(|item| !matches!(item, Value::Undefined)) => {
            out.push("{\n")?;
            let entries: Vec<_> = map
                .iter()
                .filter(|(_, item)| !matches!(item, Value::Undefined))
                .collect();
            for (index, (key, item)) in entries.iter().enumerate() {
                out.push(&pad(indent + 1))?;
                let mut quoted = String::new();
                write_json_string(key, &mut quoted);
                out.push(&quoted)?;
                out.push(": ")?;
                pretty_json(item, indent + 1, out)?;
                out.push(if index + 1 < entries.len() {
                    ",\n"
                } else {
                    "\n"
                })?;
            }
            out.push(&pad(indent))?;
            out.push("}")
        }
        other => out.push(&other.to_json()),
    }
}

/// `'> '.repeat(depth)` before every line.
fn quote_lines(text: &str, depth: usize, out: &mut Builder) -> Result<()> {
    let prefix = "> ".repeat(depth);
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push("\n")?;
        }
        out.push(&prefix)?;
        out.push(line)?;
    }
    Ok(())
}

fn quote_array(
    items: &[Value],
    depth: usize,
    out: &mut Builder,
    context: &mut FilterContext<'_>,
) -> Result<()> {
    for (index, item) in items.iter().enumerate() {
        context.step()?;
        if index > 0 {
            out.push("\n")?;
        }
        match item {
            Value::Array(nested) => quote_array(nested, depth + 1, out, context)?,
            other => quote_lines(&other.to_js_string(), depth, out)?,
        }
    }
    Ok(())
}

fn blockquote(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let mut out = context.builder();
    match context.parse_json(input.text)? {
        Some(Value::Array(items)) => quote_array(&items, 1, &mut out, context)?,
        Some(object @ Value::Object(_)) => {
            let mut json = context.builder();
            pretty_json(&object, 0, &mut json)?;
            let json = context.finish(json)?;
            quote_lines(&json, 1, &mut out)?;
        }
        Some(other) => quote_lines(&other.to_js_string(), 1, &mut out)?,
        None => quote_lines(input.text, 1, &mut out)?,
    }
    text_result(context.finish(out)?)
}

fn callout(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let mut kind = "info".to_owned();
    let mut title = String::new();
    let mut fold = "";
    if let Some(param) = param {
        let params = unquoted_params(param);
        if let Some(first) = params.first().filter(|first| !first.is_empty()) {
            kind.clone_from(first);
        }
        if let Some(second) = params.get(1).filter(|second| !second.is_empty()) {
            title.clone_from(second);
        }
        match params.get(2).map(|third| third.to_lowercase()).as_deref() {
            Some("true") => fold = "-",
            Some("false") => fold = "+",
            _ => {}
        }
    }
    let mut out = context.builder();
    out.push(&format!("> [!{kind}]{fold}"))?;
    if !title.is_empty() {
        out.push(" ")?;
        out.push(&title)?;
    }
    out.push("\n")?;
    quote_lines(input.text, 1, &mut out)?;
    text_result(context.finish(out)?)
}

fn footnote(
    input: &FilterInput<'_>,
    _: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    static BOUNDARIES: LazyLock<JsRegex> = LazyLock::new(|| compiled("([a-z])([A-Z])", "g"));
    static SEPARATORS: LazyLock<JsRegex> = LazyLock::new(|| compiled("[\\s_]+", "g"));
    if input.text.is_empty() {
        return Ok(input.text_value());
    }
    let mut out = context.builder();
    match context.parse_json(input.text)? {
        Some(Value::Array(items)) => {
            for (index, item) in items.iter().enumerate() {
                context.step()?;
                if index > 0 {
                    out.push("\n\n")?;
                }
                out.push(&format!("[^{}]: {}", index + 1, item.to_js_string()))?;
            }
        }
        Some(Value::Object(map)) => {
            for (index, (key, item)) in map.iter().enumerate() {
                context.step()?;
                if index > 0 {
                    out.push("\n\n")?;
                }
                let id = replace_pattern(&BOUNDARIES, key, "$1-$2", context)?;
                let id = replace_pattern(&SEPARATORS, &id, "-", context)?.to_lowercase();
                out.push(&format!("[^{id}]: {}", item.to_js_string()))?;
            }
        }
        _ => return Ok(input.text_value()),
    }
    text_result(context.finish(out)?)
}

fn fragment_link(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    static SOURCE: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("^(.*?):?((https?:\\/\\/|file:\\/\\/).*$)", ""));
    let unchanged = || Value::array(vec![input.text_value()]);
    let Some(param) = param else {
        return Ok(unchanged());
    };
    if js_trim(input.text).is_empty() {
        return Ok(unchanged());
    }
    // `param.replace(/^(['"])([\s\S]*)\1$/, '$2')`.
    let quoted = param.len() >= 2
        && param.starts_with(['\'', '"'])
        && param.as_bytes()[param.len() - 1] == param.as_bytes()[0];
    let param = if quoted {
        param[1..param.len() - 1].to_owned()
    } else {
        param.to_owned()
    };
    let found = SOURCE
        .captures_from(&param, 0)
        .map_err(FilterFailure::failed)?;
    let group = |index: usize| {
        found
            .as_ref()
            .and_then(|captures| captures.get(index))
            .map(|found| found.as_str().to_owned())
    };
    let link_text = group(1)
        .map(|text| js_trim(&text).replace(['\'', '"'], ""))
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "link".to_owned());
    let source = group(2)
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| param.clone());
    let fragment = |text: &str, context: &mut FilterContext<'_>| -> Result<String> {
        let stripped = strip_md(text, context)?;
        let words: Vec<&str> = stripped
            .split(super::super::value::is_js_whitespace)
            .filter(|word| !word.is_empty())
            .collect();
        let (start, end) = if words.len() > 10 {
            (
                words[..5].join(" "),
                Some(words[words.len() - 5..].join(" ")),
            )
        } else {
            (words.join(" "), None)
        };
        let mut url = format!("#:~:text={}", encode_uri_component(&start));
        if let Some(end) = end {
            url.push(',');
            url.push_str(&encode_uri_component(&end));
        }
        Ok(url)
    };
    let linked =
        |text: &str, source_text: &str, context: &mut FilterContext<'_>| -> Result<String> {
            let fragment = fragment(source_text, context)?;
            Ok(format!("{text} [{link_text}]({source}{fragment})"))
        };
    match context.parse_json(input.text)? {
        Some(Value::Array(items)) => {
            let mut mapped = Vec::with_capacity(items.len());
            for item in items.iter() {
                context.step()?;
                match item {
                    Value::Object(map) if map.contains_key("text") => {
                        let text = map.get("text").cloned().unwrap_or_default();
                        // Upstream's `strip_md` throws on anything but a
                        // string, and its `try` returns the input unchanged.
                        let Value::String(source_text) = &text else {
                            return Ok(unchanged());
                        };
                        let mut object = (**map).clone();
                        object.insert(
                            "text".to_owned(),
                            Value::from(linked(source_text, source_text, context)?),
                        );
                        mapped.push(Value::object(object));
                    }
                    other => {
                        let text = other.to_js_string();
                        mapped.push(Value::from(linked(&text, &text, context)?));
                    }
                }
            }
            Ok(Value::array(mapped))
        }
        Some(Value::Object(map)) => {
            let mut mapped = Vec::with_capacity(map.len());
            for item in map.values() {
                context.step()?;
                let text = item.to_js_string();
                mapped.push(Value::from(linked(&text, &text, context)?));
            }
            Ok(Value::array(mapped))
        }
        Some(Value::String(text)) => Ok(Value::array(vec![Value::from(linked(
            &text, &text, context,
        )?)])),
        _ => Ok(unchanged()),
    }
}

/// `escapeMarkdown`: literal text inside link and image labels.
fn escape_label(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(char) = chars.next() {
        match char {
            '&' => out.push_str("&amp;"),
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' => {
                out.push('\\');
                out.push(char);
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// `markdownDestination`: keeps a destination within one Markdown link and
/// drops script and data URLs.
fn destination(value: &str) -> String {
    static ENTITY: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("^&(?:#\\d+|#x[\\da-f]+|[a-z][a-z\\d]+);", "i"));
    let normalized: String = value
        .chars()
        .filter(|char| !matches!(char, '\u{0}'..='\u{20}' | '\u{7f}'))
        .collect();
    let lowered = normalized.to_ascii_lowercase();
    if ["javascript:", "vbscript:", "data:"]
        .iter()
        .any(|scheme| lowered.starts_with(scheme))
    {
        return String::new();
    }
    let mut out = String::with_capacity(value.len());
    for (index, char) in value.char_indices() {
        let entity = char == '&'
            && ENTITY
                .captures_from(&value[index..], 0)
                .is_ok_and(|found| found.is_some());
        if entity {
            out.push_str("%26");
        } else if matches!(
            char,
            '\u{0}'..='\u{20}' | '\u{7f}' | '(' | ')' | '[' | ']' | '<' | '>' | '\\' | '"' | '`'
        ) {
            let _ = write!(out, "%{:02X}", u32::from(char));
        } else {
            out.push(char);
        }
    }
    out
}

/// `Object.entries` flattened into `format(key, value)` strings, recursing
/// into nested collections (upstream's `processObject`).
fn object_entries(
    value: &Value,
    context: &mut FilterContext<'_>,
    format: &dyn Fn(&str, &Value) -> String,
    out: &mut Vec<Value>,
) -> Result<()> {
    let entries: Vec<(String, Value)> = match value {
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
    };
    for (key, item) in entries {
        context.step()?;
        if matches!(item, Value::Array(_) | Value::Object(_)) {
            object_entries(&item, context, format, out)?;
        } else {
            out.push(Value::from(format(&key, &item)));
        }
    }
    Ok(())
}

/// JavaScript truthiness, where an empty array is true.
fn js_truthy(value: &Value) -> bool {
    matches!(value, Value::Array(_)) || value.is_truthy()
}

/// The shared body of `image` and `link`: `None` when upstream returns its
/// input unchanged.
fn labelled_links(
    input: &FilterInput<'_>,
    label: &str,
    image: bool,
    context: &mut FilterContext<'_>,
) -> Result<std::result::Result<Vec<Value>, Value>> {
    let bang = if image { "!" } else { "" };
    let format =
        |text: &str, key: &str| format!("{bang}[{}]({})", escape_label(text), destination(key));
    match context.parse_json(input.text)? {
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for item in items.iter() {
                context.step()?;
                if matches!(item, Value::Array(_) | Value::Object(_)) {
                    object_entries(
                        item,
                        context,
                        &|key, value| format(&value.to_js_string(), key),
                        &mut out,
                    )?;
                } else if js_truthy(item) {
                    out.push(Value::from(format!(
                        "{bang}[{label}]({})",
                        destination(&item.to_js_string())
                    )));
                } else {
                    out.push(Value::from(""));
                }
            }
            Ok(Ok(out))
        }
        Some(object @ Value::Object(_)) => {
            let mut out = Vec::new();
            object_entries(
                &object,
                context,
                &|key, value| format(&value.to_js_string(), key),
                &mut out,
            )?;
            Ok(Ok(out))
        }
        Some(_) => Ok(Err(input.text_value())),
        None => Ok(Err(Value::from(format!(
            "{bang}[{label}]({})",
            destination(input.text)
        )))),
    }
}

fn image(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    if js_trim(input.text).is_empty() {
        return Ok(input.text_value());
    }
    let label = escape_label(
        param
            .and_then(|param| unquote_scalar_param(Some(param)))
            .unwrap_or(""),
    );
    Ok(match labelled_links(input, &label, true, context)? {
        Ok(items) => Value::array(items),
        Err(value) => value,
    })
}

fn link(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    if js_trim(input.text).is_empty() {
        return Ok(input.text_value());
    }
    let label = escape_label(
        param
            .and_then(|param| unquote_scalar_param(Some(param)))
            .unwrap_or("link"),
    );
    Ok(match labelled_links(input, &label, false, context)? {
        Ok(items) => {
            let mut out = context.builder();
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push("\n")?;
                }
                out.push(&item.to_js_string())?;
            }
            Value::from(context.finish(out)?)
        }
        Err(value) => value,
    })
}

fn wiki_reference(
    input: &FilterInput<'_>,
    param: Option<&str>,
    prefix: &str,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let text = match input.value {
        Value::Array(_) => input.value.to_json(),
        _ => input.text.to_string(),
    };
    if js_trim(&text).is_empty() {
        return text_result(text);
    }
    let alias = param
        .and_then(|param| unquote_scalar_param(Some(param)))
        .unwrap_or("");
    let reference = |target: &str| {
        if alias.is_empty() {
            format!("{prefix}[[{target}]]")
        } else {
            format!("{prefix}[[{target}|{alias}]]")
        }
    };
    let format = |key: &str, value: &Value| format!("{prefix}[[{key}|{}]]", value.to_js_string());
    let mut out = Vec::new();
    match context.parse_json(&text)? {
        Some(Value::Array(items)) => {
            for item in items.iter() {
                context.step()?;
                if matches!(item, Value::Array(_) | Value::Object(_)) {
                    object_entries(item, context, &format, &mut out)?;
                } else if js_truthy(item) {
                    out.push(Value::from(reference(&item.to_js_string())));
                } else {
                    out.push(Value::from(""));
                }
            }
        }
        Some(object @ Value::Object(_)) => object_entries(&object, context, &format, &mut out)?,
        Some(_) => return text_result(text),
        None => return text_result(reference(&text)),
    }
    let json = Value::array(out).to_json();
    context.charge(json.len())?;
    text_result(json)
}

fn wikilink(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    wiki_reference(input, param, "", context)
}

fn embed(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    wiki_reference(input, param, "!", context)
}

fn validate_list(param: Option<&str>) -> std::result::Result<(), String> {
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Ok(());
    };
    let option = clean_scalar_param(Some(param)).unwrap_or_default();
    if ["numbered", "task", "numbered-task"].contains(&option.as_str()) {
        Ok(())
    } else {
        Err(format!(
            "invalid list type \"{option}\". Use \"numbered\", \"task\", or \"numbered-task\""
        ))
    }
}

fn list_item(
    item: &Value,
    prefix: &str,
    numbered: bool,
    depth: usize,
    out: &mut Builder,
    context: &mut FilterContext<'_>,
) -> Result<()> {
    context.step()?;
    match item {
        Value::Array(items) => list_items(items, prefix, numbered, depth + 1, out, context),
        other => {
            out.push(&"\t".repeat(depth))?;
            out.push(prefix)?;
            out.push(&other.to_js_string())
        }
    }
}

fn list_items(
    items: &[Value],
    prefix: &str,
    numbered: bool,
    depth: usize,
    out: &mut Builder,
    context: &mut FilterContext<'_>,
) -> Result<()> {
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push("\n")?;
        }
        // Upstream renumbers `^\d+` of each item, which only an item at the
        // top level (no tab) and not itself a list starts with.
        if numbered && depth == 0 && !matches!(item, Value::Array(_)) {
            out.push(&(index + 1).to_string())?;
            list_item(item, &prefix[1..], numbered, depth, out, context)?;
        } else {
            list_item(item, prefix, numbered, depth, out, context)?;
        }
    }
    Ok(())
}

fn list(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    if input.text.is_empty() {
        return Ok(input.text_value());
    }
    let option = clean_scalar_param(param);
    let (prefix, numbered) = match option.as_deref() {
        Some("numbered") => ("1. ", true),
        Some("task") => ("- [ ] ", false),
        Some("numbered-task") => ("1. [ ] ", true),
        _ => ("- ", false),
    };
    let mut out = context.builder();
    match context.parse_json(input.text)? {
        Some(Value::Array(items)) => list_items(&items, prefix, numbered, 0, &mut out, context)?,
        Some(other) => list_items(&[other], prefix, numbered, 0, &mut out, context)?,
        None => list_item(&input.text_value(), prefix, numbered, 0, &mut out, context)?,
    }
    text_result(context.finish(out)?)
}

fn table_headers(param: Option<&str>) -> Vec<String> {
    param.map_or_else(Vec::new, unquoted_params)
}

/// `Array.from(cell).length`: code points.
fn cell_width(cell: &str) -> usize {
    cell.chars().count()
}

fn render_table(
    headers: &[String],
    rows: &[Vec<Value>],
    pretty: bool,
    context: &mut FilterContext<'_>,
) -> Result<String> {
    let escape = |cell: &str| cell.replace('|', "\\|");
    let columns = headers.len();
    let headers: Vec<String> = headers.iter().map(|header| escape(header)).collect();
    let mut cells: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    for row in rows {
        context.step()?;
        cells.push(
            (0..columns)
                .map(|column| {
                    escape(
                        &row.get(column)
                            .map_or_else(String::new, Value::to_js_string),
                    )
                })
                .collect(),
        );
    }
    let mut out = context.builder();
    let row_line = |out: &mut Builder, row: &[String], widths: Option<&[usize]>| -> Result<()> {
        out.push("| ")?;
        for (column, cell) in row.iter().enumerate() {
            if column > 0 {
                out.push(" | ")?;
            }
            out.push(cell)?;
            if let Some(widths) = widths {
                out.repeat(" ", widths[column].saturating_sub(cell_width(cell)))?;
            }
        }
        out.push(" |\n")
    };
    if pretty {
        let widths: Vec<usize> = (0..columns)
            .map(|column| {
                cells
                    .iter()
                    .map(|row| cell_width(&row[column]))
                    .chain([cell_width(&headers[column]).max(3)])
                    .max()
                    .unwrap_or(3)
            })
            .collect();
        row_line(&mut out, &headers, Some(&widths))?;
        let rule: Vec<String> = widths.iter().map(|width| "-".repeat(*width)).collect();
        row_line(&mut out, &rule, None)?;
        for row in &cells {
            row_line(&mut out, row, Some(&widths))?;
        }
    } else {
        row_line(&mut out, &headers, None)?;
        let rule: Vec<String> = headers.iter().map(|_| "-".to_owned()).collect();
        row_line(&mut out, &rule, None)?;
        for row in &cells {
            row_line(&mut out, row, None)?;
        }
    }
    let mut text = context.finish(out)?;
    text.pop();
    Ok(text)
}

fn format_table(
    input: &FilterInput<'_>,
    param: Option<&str>,
    pretty: bool,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let text: &str = input.text;
    if text.is_empty() || text == "undefined" || text == "null" {
        return Ok(input.text_value());
    }
    let Some(data) = context.parse_json(text)? else {
        context.warn(
            WarningCode::InvalidFilterInput,
            "Could not parse value as JSON table data",
        );
        return Ok(input.text_value());
    };
    let Some((headers, rows)) = table_rows(&data, &table_headers(param), context) else {
        return Ok(input.text_value());
    };
    text_result(render_table(&headers, &rows, pretty, context)?)
}

/// The headers and rows a value tabulates as; `None` where upstream
/// returns its input unchanged.
fn table_rows(
    data: &Value,
    custom: &[String],
    context: &mut FilterContext<'_>,
) -> Option<(Vec<String>, Vec<Vec<Value>>)> {
    Some(match data {
        Value::Object(map) => {
            let mut entries = map
                .iter()
                .map(|(key, item)| vec![Value::from(key.as_str()), item.clone()]);
            let first = entries.next()?;
            (
                first.iter().map(Value::to_js_string).collect(),
                entries.collect(),
            )
        }
        Value::Array(items) if matches!(items.first(), Some(Value::Array(_))) => {
            // A row that is neither an array nor a string has no length, and
            // upstream's `Array(NaN)` throws.
            if !items
                .iter()
                .all(|row| matches!(row, Value::Array(_) | Value::String(_)))
            {
                context.warn(
                    WarningCode::InvalidFilterInput,
                    "Could not parse value as JSON table data",
                );
                return None;
            }
            let width = items
                .iter()
                .map(|row| match row {
                    Value::Array(cells) => cells.len(),
                    Value::String(text) => super::super::value::utf16_len(text),
                    _ => 0,
                })
                .max()
                .unwrap_or(0);
            let mut headers = custom.to_vec();
            headers.resize(width.max(custom.len()), String::new());
            let rows = items
                .iter()
                .map(|row| match row {
                    Value::Array(cells) => cells.to_vec(),
                    Value::String(text) => text
                        .chars()
                        .map(|char| Value::from(char.to_string()))
                        .collect(),
                    _ => Vec::new(),
                })
                .collect();
            (headers, rows)
        }
        Value::Array(items) if matches!(items.first(), Some(Value::Object(_))) => {
            let headers = if custom.is_empty() {
                match &items[0] {
                    Value::Object(map) => map.keys().cloned().collect(),
                    _ => Vec::new(),
                }
            } else {
                custom.to_vec()
            };
            let mut rows = Vec::with_capacity(items.len());
            for row in items.iter() {
                if row.is_nullish() {
                    // `null[header]` throws, which upstream reports as
                    // unparsable table data.
                    context.warn(
                        WarningCode::InvalidFilterInput,
                        "Could not parse value as JSON table data",
                    );
                    return None;
                }
                rows.push(
                    headers
                        .iter()
                        .map(|header| match row.property_str(header) {
                            Value::Undefined | Value::Null => Value::from(""),
                            found => found,
                        })
                        .collect(),
                );
            }
            (headers, rows)
        }
        Value::Array(items) => {
            if custom.is_empty() {
                (
                    vec!["Value".to_owned()],
                    items.iter().map(|item| vec![item.clone()]).collect(),
                )
            } else {
                let rows = items.chunks(custom.len()).map(<[Value]>::to_vec).collect();
                (custom.to_vec(), rows)
            }
        }
        _ => return None,
    })
}

fn table(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    format_table(input, param, false, context)
}

fn table_pretty(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    format_table(input, param, true, context)
}

fn validate_yaml(param: Option<&str>) -> std::result::Result<(), String> {
    match param.filter(|param| !param.is_empty()) {
        None => Ok(()),
        Some(param) if clean_scalar_param(Some(param)).as_deref() == Some("flow") => Ok(()),
        Some(_) => Err("accepts only \"flow\"; omit the parameter for block YAML".to_owned()),
    }
}

fn property_key(param: Option<&str>) -> Option<String> {
    let parts = split_params(unwrap_param_list(param?));
    (parts.len() == 1).then(|| clean_param_token(&parts[0]))
}

fn validate_yaml_property(param: Option<&str>) -> std::result::Result<(), String> {
    match property_key(param.filter(|param| !param.is_empty())) {
        Some(key) if !js_trim(&key).is_empty() => Ok(()),
        _ => Err(
            "requires one non-empty property name (e.g., yaml_property:\"director\")".to_owned(),
        ),
    }
}

/// JSON, which YAML reads as flow style, with the characters YAML treats
/// as line breaks or disallows escaped.
fn flow(value: &Value) -> String {
    let json = value.to_json();
    let mut out = String::with_capacity(json.len());
    for char in json.chars() {
        if matches!(char, '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}') {
            let _ = write!(out, "\\u{:04x}", u32::from(char));
        } else {
            out.push(char);
        }
    }
    out
}

/// A key as a plain scalar when YAML reads it back as the same string.
fn key_text(key: &str) -> String {
    let plain = key
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && key
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '_' || char == '-');
    let reserved = ["true", "false", "null", "yes", "no", "on", "off", "y", "n"]
        .iter()
        .any(|word| key.eq_ignore_ascii_case(word));
    if plain && !reserved {
        key.to_owned()
    } else {
        flow(&Value::from(key))
    }
}

fn is_block(value: &Value) -> bool {
    match value {
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => false,
    }
}

/// Block-style YAML, indented two spaces per level.
fn block(value: &Value, out: &mut Builder, context: &mut FilterContext<'_>) -> Result<()> {
    context.step()?;
    let nested = |value: &Value, context: &mut FilterContext<'_>| -> Result<String> {
        let mut inner = context.builder();
        block(value, &mut inner, context)?;
        Ok(context.finish(inner)?.replace('\n', "\n  "))
    };
    match value {
        Value::Array(items) if items.is_empty() => out.push("[]"),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push("\n")?;
                }
                out.push("- ")?;
                out.push(&nested(item, context)?)?;
            }
            Ok(())
        }
        Value::Object(map) if map.is_empty() => out.push("{}"),
        Value::Object(map) => {
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push("\n")?;
                }
                out.push(&key_text(key))?;
                if is_block(item) {
                    out.push(":\n  ")?;
                } else {
                    out.push(": ")?;
                }
                out.push(&nested(item, context)?)?;
            }
            Ok(())
        }
        other => out.push(&flow(other)),
    }
}

fn contains_non_finite(value: &Value) -> bool {
    match value {
        Value::Number(number) => !number.is_finite(),
        Value::Array(items) => items.iter().any(contains_non_finite),
        Value::Object(map) => map.values().any(contains_non_finite),
        _ => false,
    }
}

/// Upstream's `collection`: the input as a JSON collection, read through
/// its JSON text so `undefined` drops out as `JSON.stringify` drops it.
fn yaml_collection(
    input: &FilterInput<'_>,
    context: &mut FilterContext<'_>,
) -> Result<Option<Value>> {
    if matches!(input.value, Value::Array(_) | Value::Object(_)) && contains_non_finite(input.value)
    {
        context.warn(
            WarningCode::InvalidFilterInput,
            "Could not serialize a collection containing a number outside the finite JavaScript range",
        );
        return Ok(None);
    }
    let text = match input.value {
        Value::Array(_) => input.value.to_json(),
        _ => input.text.to_string(),
    };
    match context.parse_json(&text)? {
        Some(parsed @ (Value::Array(_) | Value::Object(_))) => Ok(Some(parsed)),
        _ => Ok(None),
    }
}

fn yaml_scalar(input: &FilterInput<'_>) -> String {
    match input.value {
        Value::Null | Value::Bool(_) => flow(input.value),
        Value::Number(number) if number.is_finite() => flow(input.value),
        _ => flow(&input.text_value()),
    }
}

fn yaml(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let Some(parsed) = yaml_collection(input, context)? else {
        return text_result(yaml_scalar(input));
    };
    if clean_scalar_param(param).as_deref() == Some("flow") {
        let text = flow(&parsed);
        context.charge(text.len())?;
        return text_result(text);
    }
    let mut out = context.builder();
    block(&parsed, &mut out, context)?;
    text_result(context.finish(out)?)
}

fn yaml_property(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let Some(key) = property_key(param).filter(|key| !js_trim(key).is_empty()) else {
        return Ok(input.text_value());
    };
    let Some(parsed) = yaml_collection(input, context)? else {
        return text_result(format!("{}: {}", key_text(&key), yaml_scalar(input)));
    };
    let mut map = crate::knap::value::Map::new();
    map.insert(key, parsed);
    let mut out = context.builder();
    block(&Value::object(map), &mut out, context)?;
    text_result(context.finish(out)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_line_padding_splits_like_upstream() {
        assert_eq!(
            split_blank_line_padding("\n \n a\nb \n\n"),
            ("\n \n", " a\nb ", "\n\n")
        );
        assert_eq!(split_blank_line_padding("x"), ("", "x", ""));
        assert_eq!(trailing_line_breaks("a\n \n\t"), 2);
        assert_eq!(leading_line_breaks(" \r\nx"), 1);
    }

    #[test]
    fn destinations_stay_in_one_link() {
        assert_eq!(destination("a b(c)&amp;"), "a%20b%28c%29%26amp;");
        assert_eq!(destination(" JavaScript:alert(1)"), "");
        assert_eq!(escape_label("a*b\r\nc&"), "a\\*b c&amp;");
    }

    #[test]
    fn yaml_keys_are_plain_only_when_unambiguous() {
        assert_eq!(key_text("title"), "title");
        assert_eq!(key_text("Yes"), "\"Yes\"");
        assert_eq!(key_text("my key"), "\"my key\"");
        assert_eq!(flow(&Value::from("a\u{2028}")), "\"a\\u2028\"");
    }
}
