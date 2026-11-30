//! Lossless content lines for iCalendar (RFC 5545) and vCard (RFC 6350, RFC 2426).
//!
//! Both formats are sequences of folded "content lines" of the form
//! `[group "."] name *(";" param) ":" value`. This module parses them while
//! remembering the exact byte span of every physical line, so an edit rewrites
//! only the lines it touches and every other byte of the item survives,
//! including unknown properties, vendor parameters, unusual folding and line
//! endings. Lines that cannot be parsed are kept in the text and reported as
//! diagnostics instead of being dropped.

use std::ops::Range;

use serde::Serialize;

/// Content lines are folded so that no physical line exceeds this many octets,
/// excluding the line break (RFC 5545 §3.1, RFC 6350 §3.2).
pub const FOLD_OCTETS: usize = 75;

/// One parsed parameter, such as `TZID=Europe/Berlin` or `TYPE=home,pref`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Param {
    /// Upper-cased parameter name.
    pub name: String,
    /// Values with surrounding quotes removed and RFC 6868 caret escapes decoded.
    pub values: Vec<String>,
}

impl Param {
    #[must_use]
    pub fn new(name: &str, values: Vec<String>) -> Self {
        Self {
            name: name.to_ascii_uppercase(),
            values,
        }
    }

    /// The first value, which is the whole value for single-valued parameters.
    #[must_use]
    pub fn value(&self) -> Option<&str> {
        self.values.first().map(String::as_str)
    }
}

/// One logical (unfolded) content line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContentLine {
    /// Byte range of the physical lines in the source, including the final line break.
    #[serde(skip)]
    pub span: Range<usize>,
    /// 1-based number of the first physical line.
    pub line: usize,
    /// vCard group prefix, such as `item1` in `item1.EMAIL`.
    pub group: Option<String>,
    /// Upper-cased property name.
    pub name: String,
    pub params: Vec<Param>,
    /// The raw value after unfolding; text escapes are left in place.
    pub value: String,
}

impl ContentLine {
    /// A new line that is not yet part of any document.
    #[must_use]
    pub fn new(name: &str, value: impl Into<String>) -> Self {
        Self {
            span: 0..0,
            line: 0,
            group: None,
            name: name.to_ascii_uppercase(),
            params: Vec::new(),
            value: value.into(),
        }
    }

    #[must_use]
    pub fn param(&self, name: &str) -> Option<&Param> {
        self.params
            .iter()
            .find(|param| param.name.eq_ignore_ascii_case(name))
    }

    #[must_use]
    pub fn param_value(&self, name: &str) -> Option<&str> {
        self.param(name).and_then(Param::value)
    }

    /// Whether any value of the named parameter matches `value`, ignoring ASCII case.
    #[must_use]
    pub fn has_param_value(&self, name: &str, value: &str) -> bool {
        self.params
            .iter()
            .filter(|param| param.name.eq_ignore_ascii_case(name))
            .flat_map(|param| param.values.iter())
            .flat_map(|values| values.split(','))
            .any(|candidate| candidate.trim().eq_ignore_ascii_case(value))
    }

    /// Set or replace a parameter.
    pub fn set_param(&mut self, name: &str, values: Vec<String>) {
        if let Some(existing) = self
            .params
            .iter_mut()
            .find(|param| param.name.eq_ignore_ascii_case(name))
        {
            existing.values = values;
        } else {
            self.params.push(Param::new(name, values));
        }
    }

    pub fn remove_param(&mut self, name: &str) {
        self.params
            .retain(|param| !param.name.eq_ignore_ascii_case(name));
    }

    /// Serialize this line, folded, with the given line break.
    #[must_use]
    pub fn render(&self, line_break: &str) -> String {
        let mut logical = String::new();
        if let Some(group) = &self.group {
            logical.push_str(group);
            logical.push('.');
        }
        logical.push_str(&self.name);
        for param in &self.params {
            logical.push(';');
            logical.push_str(&param.name);
            logical.push('=');
            for (index, value) in param.values.iter().enumerate() {
                if index > 0 {
                    logical.push(',');
                }
                push_param_value(&mut logical, value);
            }
        }
        logical.push(':');
        logical.push_str(&self.value);
        fold(&logical, line_break)
    }
}

/// A problem with one physical line that was kept as-is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub line: usize,
    pub message: String,
}

/// A parsed item: the original text plus its content lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    text: String,
    lines: Vec<ContentLine>,
    diagnostics: Vec<Diagnostic>,
    line_break: &'static str,
}

impl Document {
    /// Parse `text`. Never fails: malformed lines become diagnostics.
    #[must_use]
    pub fn parse(text: impl Into<String>) -> Self {
        let text = text.into();
        let line_break = detect_line_break(&text);
        let (lines, diagnostics) = parse_lines(&text);
        Self {
            text,
            lines,
            diagnostics,
            line_break,
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn lines(&self) -> &[ContentLine] {
        &self.lines
    }

    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// The line break used by the source (`"\r\n"` unless the source used bare `"\n"`).
    #[must_use]
    pub fn line_break(&self) -> &'static str {
        self.line_break
    }

    /// Apply edits and return the new text. Untouched bytes are copied verbatim.
    ///
    /// Edits refer to lines by index into [`Document::lines`]. Several edits may
    /// name the same line; they apply in the given order, and a removal wins.
    #[must_use]
    pub fn apply(&self, edits: &[Edit]) -> String {
        let mut replaced: Vec<Option<Option<String>>> = vec![None; self.lines.len()];
        let mut inserted_after: Vec<Vec<String>> = vec![Vec::new(); self.lines.len()];
        let mut inserted_before: Vec<Vec<String>> = vec![Vec::new(); self.lines.len()];
        for edit in edits {
            match edit {
                Edit::Replace(index, line) => {
                    if let Some(slot) = replaced.get_mut(*index) {
                        if !matches!(slot, Some(None)) {
                            *slot = Some(Some(line.render(self.line_break)));
                        }
                    }
                }
                Edit::Remove(index) => {
                    if let Some(slot) = replaced.get_mut(*index) {
                        *slot = Some(None);
                    }
                }
                Edit::InsertAfter(index, line) => {
                    if let Some(slot) = inserted_after.get_mut(*index) {
                        slot.push(line.render(self.line_break));
                    }
                }
                Edit::InsertBefore(index, line) => {
                    if let Some(slot) = inserted_before.get_mut(*index) {
                        slot.push(line.render(self.line_break));
                    }
                }
            }
        }
        let mut output = String::with_capacity(self.text.len() + 256);
        let mut cursor = 0;
        for (index, line) in self.lines.iter().enumerate() {
            output.push_str(&self.text[cursor..line.span.start]);
            for text in &inserted_before[index] {
                output.push_str(text);
            }
            match &replaced[index] {
                None => {
                    let original = &self.text[line.span.clone()];
                    output.push_str(original);
                    if !inserted_after[index].is_empty() && !ends_with_line_break(original) {
                        output.push_str(self.line_break);
                    }
                }
                Some(Some(text)) => output.push_str(text),
                Some(None) => {}
            }
            for text in &inserted_after[index] {
                output.push_str(text);
            }
            cursor = line.span.end;
        }
        output.push_str(&self.text[cursor..]);
        output
    }
}

/// One change to a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    Replace(usize, ContentLine),
    Remove(usize),
    InsertAfter(usize, ContentLine),
    InsertBefore(usize, ContentLine),
}

fn detect_line_break(text: &str) -> &'static str {
    match text.find('\n') {
        Some(index) if index > 0 && text.as_bytes()[index - 1] == b'\r' => "\r\n",
        Some(_) => "\n",
        None => "\r\n",
    }
}

fn ends_with_line_break(text: &str) -> bool {
    text.ends_with('\n') || text.ends_with('\r')
}

/// A physical line: its byte range including the break, and its content without it.
struct Physical<'a> {
    range: Range<usize>,
    content: &'a str,
}

fn physical_lines(text: &str) -> Vec<Physical<'_>> {
    let mut lines = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    // A UTF-8 byte order mark is not part of the first line's content.
    if text.starts_with('\u{feff}') {
        start = '\u{feff}'.len_utf8();
    }
    let mut index = start;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                let content_end = if index > start && bytes[index - 1] == b'\r' {
                    index - 1
                } else {
                    index
                };
                lines.push(Physical {
                    range: start..index + 1,
                    content: &text[start..content_end],
                });
                start = index + 1;
            }
            b'\r' if bytes.get(index + 1) != Some(&b'\n') => {
                // A lone carriage return (classic Mac) also ends a line.
                lines.push(Physical {
                    range: start..index + 1,
                    content: &text[start..index],
                });
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    if start < bytes.len() {
        lines.push(Physical {
            range: start..bytes.len(),
            content: &text[start..],
        });
    }
    lines
}

fn parse_lines(text: &str) -> (Vec<ContentLine>, Vec<Diagnostic>) {
    let physical = physical_lines(text);
    let mut lines = Vec::new();
    let mut diagnostics = Vec::new();
    let mut index = 0;
    while index < physical.len() {
        let first = &physical[index];
        let line_number = index + 1;
        if first.content.trim().is_empty() {
            index += 1;
            continue;
        }
        if first.content.starts_with([' ', '\t']) {
            diagnostics.push(Diagnostic {
                line: line_number,
                message: "continuation line without a preceding content line".to_string(),
            });
            index += 1;
            continue;
        }
        let mut logical = first.content.to_string();
        let mut end = first.range.end;
        index += 1;
        while let Some(next) = physical.get(index) {
            let Some(rest) = next
                .content
                .strip_prefix(' ')
                .or_else(|| next.content.strip_prefix('\t'))
            else {
                break;
            };
            logical.push_str(rest);
            end = next.range.end;
            index += 1;
        }
        match parse_logical(&logical) {
            Ok((group, name, params, value)) => lines.push(ContentLine {
                span: first.range.start..end,
                line: line_number,
                group,
                name,
                params,
                value,
            }),
            Err(message) => diagnostics.push(Diagnostic {
                line: line_number,
                message,
            }),
        }
    }
    (lines, diagnostics)
}

type Parsed = (Option<String>, String, Vec<Param>, String);

fn is_name_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '-' || character == '_'
}

fn parse_logical(logical: &str) -> Result<Parsed, String> {
    let name_end = logical
        .find(|character: char| !is_name_char(character) && character != '.')
        .unwrap_or(logical.len());
    let full_name = &logical[..name_end];
    if full_name.is_empty() {
        return Err("content line has no property name".to_string());
    }
    let (group, name) = match full_name.rsplit_once('.') {
        Some((group, name)) if !group.is_empty() && !name.is_empty() => {
            (Some(group.to_string()), name)
        }
        Some(_) => return Err(format!("malformed property name `{full_name}`")),
        None => (None, full_name),
    };
    let mut params = Vec::new();
    let mut rest = &logical[name_end..];
    loop {
        if let Some(value) = rest.strip_prefix(':') {
            return Ok((group, name.to_ascii_uppercase(), params, value.to_string()));
        }
        let Some(after) = rest.strip_prefix(';') else {
            return Err(format!("property `{name}` has no `:` before its value"));
        };
        let (param, remaining) = parse_param(after, name)?;
        params.push(param);
        rest = remaining;
    }
}

fn parse_param<'a>(input: &'a str, property: &str) -> Result<(Param, &'a str), String> {
    let name_end = input
        .find(|character: char| !is_name_char(character))
        .unwrap_or(input.len());
    let name = &input[..name_end];
    if name.is_empty() {
        return Err(format!("property `{property}` has an empty parameter name"));
    }
    let mut rest = &input[name_end..];
    let Some(after_equals) = rest.strip_prefix('=') else {
        // vCard 2.1 allows bare parameter values such as `TEL;HOME:`.
        return Ok((
            Param {
                name: "TYPE".to_string(),
                values: vec![name.to_string()],
            },
            rest,
        ));
    };
    rest = after_equals;
    let mut values = Vec::new();
    loop {
        if let Some(quoted) = rest.strip_prefix('"') {
            let Some(close) = quoted.find('"') else {
                return Err(format!(
                    "parameter `{name}` of `{property}` has an unterminated quoted value"
                ));
            };
            values.push(decode_caret(&quoted[..close]));
            rest = &quoted[close + 1..];
        } else {
            let end = rest.find([',', ';', ':']).unwrap_or(rest.len());
            values.push(decode_caret(&rest[..end]));
            rest = &rest[end..];
        }
        match rest.strip_prefix(',') {
            Some(after) => rest = after,
            None => break,
        }
    }
    Ok((
        Param {
            name: name.to_ascii_uppercase(),
            values,
        },
        rest,
    ))
}

/// Decode RFC 6868 caret escapes in a parameter value.
fn decode_caret(value: &str) -> String {
    if !value.contains('^') {
        return value.to_string();
    }
    let mut output = String::with_capacity(value.len());
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '^' {
            match characters.peek() {
                Some('n') => {
                    output.push('\n');
                    characters.next();
                }
                Some('\'') => {
                    output.push('"');
                    characters.next();
                }
                Some('^') => {
                    output.push('^');
                    characters.next();
                }
                _ => output.push('^'),
            }
        } else {
            output.push(character);
        }
    }
    output
}

fn push_param_value(output: &mut String, value: &str) {
    let needs_quotes = value.contains([',', ';', ':']);
    if needs_quotes {
        output.push('"');
    }
    for character in value.chars() {
        match character {
            '^' => output.push_str("^^"),
            '\n' => output.push_str("^n"),
            '"' => output.push_str("^'"),
            '\r' => {}
            other => output.push(other),
        }
    }
    if needs_quotes {
        output.push('"');
    }
}

/// Fold a logical line so that no physical line exceeds [`FOLD_OCTETS`] octets,
/// never splitting a UTF-8 character, and terminate it with `line_break`.
#[must_use]
pub fn fold(logical: &str, line_break: &str) -> String {
    let mut output = String::with_capacity(logical.len() + logical.len() / FOLD_OCTETS * 3 + 2);
    let mut width = 0;
    for character in logical.chars() {
        let size = character.len_utf8();
        if width + size > FOLD_OCTETS {
            output.push_str(line_break);
            output.push(' ');
            width = 1;
        }
        output.push(character);
        width += size;
    }
    output.push_str(line_break);
    output
}

/// Decode a TEXT value: `\n`/`\N` become a newline and `\\`, `\;`, `\,` and
/// `\:` lose their backslash.
#[must_use]
pub fn unescape_text(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character == '\\' {
            match characters.next() {
                Some('n' | 'N') => output.push('\n'),
                Some(other) => output.push(other),
                None => output.push('\\'),
            }
        } else {
            output.push(character);
        }
    }
    output
}

/// Encode a TEXT value (the inverse of [`unescape_text`]).
#[must_use]
pub fn escape_text(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => output.push_str("\\\\"),
            ';' => output.push_str("\\;"),
            ',' => output.push_str("\\,"),
            '\n' => output.push_str("\\n"),
            '\r' => {}
            other => output.push(other),
        }
    }
    output
}

/// Split a raw value on an unescaped separator, keeping escapes in the parts.
#[must_use]
pub fn split_unescaped(value: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (index, character) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == separator {
            parts.push(&value[start..index]);
            start = index + character.len_utf8();
        }
    }
    parts.push(&value[start..]);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENT: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:abc@example.com\r\nDTSTART;TZID=Europe/Berlin:20261201T090000\r\nSUMMARY:Team meeting\\, weekly\r\nDESCRIPTION:A long description that is folded because it is longer than sev\r\n enty-five octets.\r\nX-VENDOR;X-PARAM=\"a,b\":kept\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn parses_names_params_and_folded_values() {
        let document = Document::parse(EVENT);
        assert!(document.diagnostics().is_empty());
        let names: Vec<_> = document
            .lines()
            .iter()
            .map(|line| line.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "BEGIN",
                "VERSION",
                "BEGIN",
                "UID",
                "DTSTART",
                "SUMMARY",
                "DESCRIPTION",
                "X-VENDOR",
                "END",
                "END"
            ]
        );
        let start = &document.lines()[4];
        assert_eq!(start.param_value("tzid"), Some("Europe/Berlin"));
        assert_eq!(start.value, "20261201T090000");
        let description = &document.lines()[6];
        assert_eq!(
            description.value,
            "A long description that is folded because it is longer than seventy-five octets."
        );
        assert_eq!(description.line, 7);
        let vendor = &document.lines()[7];
        assert_eq!(vendor.param("X-PARAM").unwrap().values, ["a,b"]);
    }

    #[test]
    fn untouched_documents_round_trip_byte_for_byte() {
        for text in [
            EVENT,
            "BEGIN:VCARD\nVERSION:3.0\nitem1.EMAIL;type=INTERNET:a@b.c\nitem1.X-ABLabel:_$!<Other>!$_\nEND:VCARD\n",
            "\u{feff}BEGIN:VCARD\r\nVERSION:4.0\r\n\r\ngarbage without colon\r\nEND:VCARD",
        ] {
            let document = Document::parse(text);
            assert_eq!(document.apply(&[]), text);
        }
    }

    #[test]
    fn edits_touch_only_their_lines() {
        let document = Document::parse(EVENT);
        let mut summary = document.lines()[5].clone();
        summary.value = escape_text("Team sync");
        let mut location = ContentLine::new("location", escape_text("Room 1; east"));
        location.set_param("ALTREP", vec!["cid:x".to_string()]);
        let output = document.apply(&[
            Edit::Replace(5, summary),
            Edit::InsertAfter(5, location),
            Edit::Remove(7),
        ]);
        let expected = EVENT
            .replace(
                "SUMMARY:Team meeting\\, weekly\r\n",
                "SUMMARY:Team sync\r\nLOCATION;ALTREP=\"cid:x\":Room 1\\; east\r\n",
            )
            .replace("X-VENDOR;X-PARAM=\"a,b\":kept\r\n", "");
        assert_eq!(output, expected);
    }

    #[test]
    fn new_lines_use_the_source_line_break() {
        let text = "BEGIN:VCARD\nFN:A\nEND:VCARD\n";
        let document = Document::parse(text);
        let output = document.apply(&[Edit::InsertAfter(1, ContentLine::new("NOTE", "x"))]);
        assert_eq!(output, "BEGIN:VCARD\nFN:A\nNOTE:x\nEND:VCARD\n");
        let unterminated = Document::parse("FN:A");
        assert_eq!(
            unterminated.apply(&[Edit::InsertAfter(0, ContentLine::new("NOTE", "x"))]),
            "FN:A\r\nNOTE:x\r\n"
        );
    }

    #[test]
    fn malformed_lines_become_diagnostics() {
        let document = Document::parse(
            " continuation\r\nBEGIN:VEVENT\r\nno colon here\r\nX;P=\"open:value\r\n;EMPTY=x:y\r\nEND:VEVENT\r\n",
        );
        let lines: Vec<_> = document.diagnostics().iter().map(|d| d.line).collect();
        assert_eq!(lines, [1, 3, 4, 5]);
        assert_eq!(document.lines().len(), 2);
    }

    #[test]
    fn folding_respects_octets_and_characters() {
        let logical = format!("SUMMARY:{}", "ä".repeat(60));
        let folded = fold(&logical, "\r\n");
        for physical in folded.split("\r\n").filter(|line| !line.is_empty()) {
            assert!(physical.len() <= FOLD_OCTETS, "{} octets", physical.len());
        }
        let reparsed = Document::parse(folded);
        assert_eq!(reparsed.lines()[0].value, "ä".repeat(60));
    }

    #[test]
    fn caret_and_quoting_round_trip_in_parameters() {
        let mut line = ContentLine::new("ATTENDEE", "mailto:a@b.c");
        line.set_param("CN", vec!["Jane \"JJ\" Doe, Jr.\nline".to_string()]);
        let rendered = line.render("\r\n");
        assert!(rendered.starts_with("ATTENDEE;CN=\"Jane ^'JJ^' Doe, Jr.^nline\":"));
        let parsed = Document::parse(rendered);
        assert_eq!(
            parsed.lines()[0].param_value("CN"),
            Some("Jane \"JJ\" Doe, Jr.\nline")
        );
    }

    #[test]
    fn groups_and_vcard21_bare_params() {
        let document = Document::parse("item2.TEL;HOME;VOICE:123\r\n");
        let line = &document.lines()[0];
        assert_eq!(line.group.as_deref(), Some("item2"));
        assert!(line.has_param_value("TYPE", "home"));
        assert!(line.has_param_value("type", "VOICE"));
    }

    #[test]
    fn text_escapes_and_splitting() {
        assert_eq!(unescape_text("a\\nb\\,c\\;d\\\\e\\N"), "a\nb,c;d\\e\n");
        assert_eq!(escape_text("a\nb,c;d\\e"), "a\\nb\\,c\\;d\\\\e");
        assert_eq!(
            split_unescaped("Doe;John\\;Jr;;;", ';'),
            ["Doe", "John\\;Jr", "", "", ""]
        );
    }
}
