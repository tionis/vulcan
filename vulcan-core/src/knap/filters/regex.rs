//! JavaScript regular expressions for `replace` and `split` (§4.8).
//!
//! The pattern is translated where the two dialects differ: `\d`, `\w`,
//! and `\b` are ASCII in JavaScript, `.` excludes every line terminator,
//! and `\/` and `\0` are JavaScript escapes. What cannot be translated
//! (the sticky flag, `\c` control escapes, look-behind of variable length)
//! is reported as unsupported, never matched literally.
//!
//! A pattern without look-around or backreferences runs on the `regex`
//! crate, in time linear in the text. Only the others run on
//! `fancy-regex`'s backtracking engine, and only on at most
//! [`BACKTRACKING_TEXT_LIMIT`] bytes of text: fancy-regex does work at every
//! start position that its backtracking limit does not count (a look-around
//! body or a `.*` handed to the `regex` crate), so any unanchored search on
//! it can be quadratic in the text. Its step limit still stops a
//! catastrophic pattern within that size, look-behind must have a fixed
//! length, and each search is charged for the quadratic work it may have
//! done ([`JsRegex::charge_search`]), so a loop cannot repeat it for longer
//! than the operation budget allows.

use std::ops::Range;
use std::sync::Arc;

use super::{Builder, FilterContext, FilterFailure};

/// Backtracking steps one search may take on the backtracking engine.
const BACKTRACK_LIMIT: usize = 1_000_000;

/// The most text a pattern that needs the backtracking engine searches.
pub(crate) const BACKTRACKING_TEXT_LIMIT: usize = 32 * 1024;

/// Why a pattern that needs the backtracking engine refuses a larger text.
pub(crate) const BACKTRACKING_TEXT_MESSAGE: &str =
    "a pattern with look-around or backreferences runs on at most 32 KiB of text";

/// `\b` and `\B` as look-around, for the backtracking engine, which has no
/// ASCII word boundary.
const ASCII_BOUNDARY: &str =
    "(?:(?<=[0-9A-Za-z_])(?![0-9A-Za-z_])|(?<![0-9A-Za-z_])(?=[0-9A-Za-z_]))";
const ASCII_NOT_BOUNDARY: &str =
    "(?:(?<=[0-9A-Za-z_])(?=[0-9A-Za-z_])|(?<![0-9A-Za-z_])(?![0-9A-Za-z_]))";

enum Engine {
    Linear(regex::Regex),
    Backtracking(fancy_regex::Regex),
}

pub(crate) struct JsRegex {
    engine: Engine,
    names: Arc<[Option<String>]>,
    pub global: bool,
}

pub(crate) enum RegexError {
    /// Not a valid pattern (upstream reports these as invalid input).
    Invalid(String),
    /// Valid JavaScript that Vulcan's engine cannot run.
    Unsupported(String),
}

/// A match's groups, whichever engine found them.
pub(crate) struct Captures<'t> {
    text: &'t str,
    groups: Vec<Option<Range<usize>>>,
    names: Arc<[Option<String>]>,
}

/// One group of a match.
#[derive(Clone, Copy)]
pub(crate) struct Match<'t> {
    text: &'t str,
    start: usize,
    end: usize,
}

impl<'t> Match<'t> {
    pub(crate) fn start(&self) -> usize {
        self.start
    }

    pub(crate) fn end(&self) -> usize {
        self.end
    }

    pub(crate) fn range(&self) -> Range<usize> {
        self.start..self.end
    }

    pub(crate) fn as_str(&self) -> &'t str {
        &self.text[self.start..self.end]
    }
}

impl<'t> Captures<'t> {
    pub(crate) fn get(&self, index: usize) -> Option<Match<'t>> {
        let range = self.groups.get(index)?.clone()?;
        Some(Match {
            text: self.text,
            start: range.start,
            end: range.end,
        })
    }

    pub(crate) fn name(&self, name: &str) -> Option<Match<'t>> {
        let index = self
            .names
            .iter()
            .position(|found| found.as_deref() == Some(name))?;
        self.get(index)
    }

    pub(crate) fn len(&self) -> usize {
        self.groups.len()
    }
}

impl JsRegex {
    pub(crate) fn new(pattern: &str, flags: &str) -> Result<Self, RegexError> {
        let mut global = false;
        let (mut case_insensitive, mut multi_line, mut dot_all) = (false, false, false);
        for flag in flags.chars() {
            match flag {
                'g' => global = true,
                'i' => case_insensitive = true,
                'm' => multi_line = true,
                's' => dot_all = true,
                'u' => {}
                'y' => {
                    return Err(RegexError::Unsupported(
                        "the sticky flag \"y\" is not supported".to_owned(),
                    ))
                }
                other => return Err(RegexError::Invalid(format!("Invalid flags '{other}'"))),
            }
        }
        let linear = translate(pattern, dot_all, "(?-u:\\b)", "(?-u:\\B)")?;
        if let Ok(regex) = regex::RegexBuilder::new(&linear)
            .case_insensitive(case_insensitive)
            .multi_line(multi_line)
            .build()
        {
            let names = regex
                .capture_names()
                .map(|name| name.map(str::to_owned))
                .collect();
            return Ok(Self {
                engine: Engine::Linear(regex),
                names,
                global,
            });
        }
        if !lookbehinds_are_fixed(pattern) {
            return Err(RegexError::Unsupported(
                "look-behind of variable length is not supported".to_owned(),
            ));
        }
        let translated = translate(pattern, dot_all, ASCII_BOUNDARY, ASCII_NOT_BOUNDARY)?;
        let regex = fancy_regex::RegexBuilder::new(&translated)
            .case_insensitive(case_insensitive)
            .multi_line(multi_line)
            .backtrack_limit(BACKTRACK_LIMIT)
            .build()
            .map_err(|error| {
                RegexError::Invalid(format!("Invalid regular expression: /{pattern}/: {error}"))
            })?;
        let names = regex
            .capture_names()
            .map(|name| name.map(str::to_owned))
            .collect();
        Ok(Self {
            engine: Engine::Backtracking(regex),
            names,
            global,
        })
    }

    /// The first match at or after `position`, with its captures.
    pub(crate) fn captures_from<'t>(
        &self,
        text: &'t str,
        position: usize,
    ) -> Result<Option<Captures<'t>>, String> {
        let groups: Vec<Option<Range<usize>>> = match &self.engine {
            Engine::Linear(regex) => {
                if position > text.len() {
                    return Ok(None);
                }
                let mut locations = regex.capture_locations();
                if regex
                    .captures_read_at(&mut locations, text, position)
                    .is_none()
                {
                    return Ok(None);
                }
                (0..locations.len())
                    .map(|index| locations.get(index).map(|(start, end)| start..end))
                    .collect()
            }
            Engine::Backtracking(regex) => {
                if text.len() > BACKTRACKING_TEXT_LIMIT {
                    return Err(BACKTRACKING_TEXT_MESSAGE.to_owned());
                }
                let Some(found) = regex
                    .captures_from_pos(text, position)
                    .map_err(|error| format!("regular expression failed: {error}"))?
                else {
                    return Ok(None);
                };
                (0..found.len())
                    .map(|index| found.get(index).map(|group| group.range()))
                    .collect()
            }
        };
        Ok(Some(Captures {
            text,
            groups,
            names: Arc::clone(&self.names),
        }))
    }

    /// Charges a search on the backtracking engine that started at
    /// `position` and stopped at `stop` (the match's start, or the end of the
    /// text). Each start position it tried may have scanned the rest of the
    /// text, so it is charged the positions tried times the bytes remaining,
    /// at 1/64 of the rate of linear work: over a whole `replace` at most
    /// n²/16384 operations, about 58,000 for 30 KB. A search on the linear
    /// engine costs nothing here. When the charge exhausts the budget, the
    /// `LIMIT_EXCEEDED` error says it was this search and what to change.
    pub(crate) fn charge_search(
        &self,
        text: &str,
        position: usize,
        stop: usize,
        context: &mut FilterContext<'_>,
    ) -> Result<(), FilterFailure> {
        if matches!(self.engine, Engine::Linear(_)) {
            return Ok(());
        }
        let remaining = text.len().saturating_sub(position);
        let tried = stop.saturating_sub(position) + 1;
        context
            .charge(tried.saturating_mul(remaining) / 64)
            .map_err(|failure| {
                if failure.code != crate::knap::ErrorCode::LimitExceeded {
                    return failure;
                }
                FilterFailure::new(
                    crate::knap::ErrorCode::LimitExceeded,
                    format!(
                        "a pattern with look-around or backreferences on {} KiB of text used \
                         the operation budget; raise [data_templates] max_operations or \
                         shorten the text",
                        text.len().div_ceil(1024)
                    ),
                )
            })
    }

    pub(crate) fn capture_names(&self) -> Vec<Option<String>> {
        self.names.to_vec()
    }

    #[cfg(test)]
    fn is_linear(&self) -> bool {
        matches!(self.engine, Engine::Linear(_))
    }
}

/// Whether every look-behind in a JavaScript pattern matches a fixed
/// number of characters.
fn lookbehinds_are_fixed(pattern: &str) -> bool {
    let chars: Vec<char> = pattern.chars().collect();
    let mut fixed = true;
    let mut index = 0;
    sequence_length(&chars, &mut index, &mut fixed);
    fixed
}

/// The length of the alternatives up to a closing parenthesis, `None` when
/// it varies. Clears `fixed` on a variable look-behind.
#[allow(clippy::too_many_lines)]
fn sequence_length(chars: &[char], index: &mut usize, fixed: &mut bool) -> Option<usize> {
    let mut alternatives: Vec<Option<usize>> = Vec::new();
    let mut current = Some(0usize);
    while *index < chars.len() {
        let char = chars[*index];
        let atom: Option<usize> = match char {
            ')' => break,
            '|' => {
                alternatives.push(current);
                current = Some(0);
                *index += 1;
                continue;
            }
            '\\' => {
                *index += 1;
                let escaped = chars.get(*index).copied().unwrap_or('\\');
                *index += 1;
                match escaped {
                    'b' | 'B' => Some(0),
                    '1'..='9' | 'k' => None,
                    'u' | 'x' => {
                        if chars.get(*index) == Some(&'{') {
                            while *index < chars.len() && chars[*index] != '}' {
                                *index += 1;
                            }
                            *index += 1;
                        } else {
                            let digits = if escaped == 'u' { 4 } else { 2 };
                            *index += chars[*index..]
                                .iter()
                                .take(digits)
                                .take_while(|char| char.is_ascii_hexdigit())
                                .count();
                        }
                        Some(1)
                    }
                    'p' | 'P' => {
                        if chars.get(*index) == Some(&'{') {
                            while *index < chars.len() && chars[*index] != '}' {
                                *index += 1;
                            }
                            *index += 1;
                        }
                        Some(1)
                    }
                    _ => Some(1),
                }
            }
            '[' => {
                *index += 1;
                if chars.get(*index) == Some(&'^') {
                    *index += 1;
                }
                if chars.get(*index) == Some(&']') {
                    *index += 1;
                } else {
                    while *index < chars.len() && chars[*index] != ']' {
                        if chars[*index] == '\\' {
                            *index += 1;
                        }
                        *index += 1;
                    }
                    *index += 1;
                }
                Some(1)
            }
            '(' => {
                *index += 1;
                let rest: String = chars[*index..chars.len().min(*index + 3)].iter().collect();
                let (lookaround, behind) = if rest.starts_with("?<=") || rest.starts_with("?<!") {
                    *index += 3;
                    (true, true)
                } else if rest.starts_with("?=") || rest.starts_with("?!") {
                    *index += 2;
                    (true, false)
                } else if rest.starts_with("?:") {
                    *index += 2;
                    (false, false)
                } else if rest.starts_with("?<") {
                    while *index < chars.len() && chars[*index] != '>' {
                        *index += 1;
                    }
                    *index += 1;
                    (false, false)
                } else {
                    (false, false)
                };
                let inner = sequence_length(chars, index, fixed);
                *index += 1;
                if behind && inner.is_none() {
                    *fixed = false;
                }
                if lookaround {
                    Some(0)
                } else {
                    inner
                }
            }
            '^' | '$' => {
                *index += 1;
                Some(0)
            }
            _ => {
                *index += 1;
                Some(1)
            }
        };
        let atom = match chars.get(*index) {
            Some('*' | '+' | '?') => {
                *index += 1;
                None
            }
            Some('{') => {
                let close = chars[*index..].iter().position(|char| *char == '}');
                match close {
                    Some(close) => {
                        let body: String = chars[*index + 1..*index + close].iter().collect();
                        *index += close + 1;
                        let (low, high) = body.split_once(',').unwrap_or((&body, &body));
                        match (low.parse::<usize>(), high.parse::<usize>()) {
                            (Ok(low), Ok(high)) if low == high => atom.map(|atom| atom * low),
                            _ => None,
                        }
                    }
                    None => atom,
                }
            }
            _ => atom,
        };
        if chars.get(*index) == Some(&'?') && atom.is_none() {
            // A lazy quantifier.
            *index += 1;
        }
        current = match (current, atom) {
            (Some(current), Some(atom)) => Some(current + atom),
            _ => None,
        };
    }
    alternatives.push(current);
    let first = alternatives[0];
    if alternatives.iter().all(|alternative| *alternative == first) {
        first
    } else {
        None
    }
}

/// What replaces each match: a JavaScript replacement pattern (`$1`, `$&`,
/// `$<name>`, …) or a function of the match.
pub(crate) enum Replacement<'a> {
    Pattern(&'a str),
    With(&'a mut dyn FnMut(&Captures<'_>) -> String),
}

/// `String.prototype.replace` with a regular expression: every match when
/// the expression is global, else the first. Each match costs a step and
/// the result is checked against `max_value_length` as it grows.
pub(crate) fn replace(
    regex: &JsRegex,
    text: &str,
    mut replacement: Replacement<'_>,
    context: &mut FilterContext<'_>,
) -> Result<String, FilterFailure> {
    context.charge(text.len())?;
    let names = match replacement {
        Replacement::Pattern(pattern) if pattern.contains("$<") => regex.capture_names(),
        _ => Vec::new(),
    };
    let mut out = context.builder();
    let mut position = 0;
    let mut copied = 0;
    while position <= text.len() {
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
        out.push(&text[copied..whole.start()])?;
        match &mut replacement {
            Replacement::Pattern(pattern) => {
                expand(pattern, &captures, &names, text, &mut out)?;
            }
            Replacement::With(function) => out.push(&function(&captures))?,
        }
        copied = whole.end();
        if !regex.global {
            break;
        }
        position = if whole.end() == whole.start() {
            next_boundary(text, whole.end())
        } else {
            whole.end()
        };
    }
    out.push(&text[copied.min(text.len())..])?;
    context.finish(out)
}

/// The byte index after the character at `index`, or past the end.
pub(crate) fn next_boundary(text: &str, index: usize) -> usize {
    text[index..]
        .chars()
        .next()
        .map_or(text.len() + 1, |char| index + char.len_utf8())
}

/// `GetSubstitution`, as upstream's `boundedReplace` spells it out.
fn expand(
    pattern: &str,
    captures: &Captures<'_>,
    names: &[Option<String>],
    text: &str,
    out: &mut Builder,
) -> Result<(), FilterFailure> {
    let whole = captures.get(0).map_or(0..0, |whole| whole.range());
    let groups = captures.len() - 1;
    let group = |index: usize| captures.get(index).map_or("", |found| found.as_str());
    let bytes = pattern.as_bytes();
    let mut index = 0;
    let mut literal = 0;
    while index < bytes.len() {
        if bytes[index] != b'$' || index + 1 >= bytes.len() {
            index += 1;
            continue;
        }
        let next = bytes[index + 1];
        let (substitute, consumed): (Option<&str>, usize) = match next {
            b'$' => (Some("$"), 2),
            b'&' => (Some(&text[whole.clone()]), 2),
            b'`' => (Some(&text[..whole.start]), 2),
            b'\'' => (Some(&text[whole.end..]), 2),
            b'<' => match pattern[index + 2..].find('>') {
                Some(close) if names.iter().any(Option::is_some) => {
                    let name = &pattern[index + 2..index + 2 + close];
                    (
                        Some(captures.name(name).map_or("", |found| found.as_str())),
                        close + 3,
                    )
                }
                Some(close) => (None, close + 3),
                None => (None, 1),
            },
            b'0'..=b'9' => {
                let two = bytes
                    .get(index + 2)
                    .filter(|byte| byte.is_ascii_digit())
                    .map(|byte| usize::from(next - b'0') * 10 + usize::from(byte - b'0'));
                let one = usize::from(next - b'0');
                let both = two.filter(|number| *number > 0 && *number <= groups);
                match (both, one > 0 && one <= groups) {
                    (Some(number), _) => (Some(group(number)), 3),
                    (None, true) => (Some(group(one)), 2),
                    (None, false) => (None, if two.is_some() { 3 } else { 2 }),
                }
            }
            _ => (None, 1),
        };
        match substitute {
            Some(substitute) => {
                out.push(&pattern[literal..index])?;
                out.push(substitute)?;
                index += consumed;
                literal = index;
            }
            None => index += consumed,
        }
    }
    out.push(&pattern[literal..])
}

/// Rewrites a JavaScript pattern into `fancy-regex` syntax.
fn translate(
    pattern: &str,
    dot_all: bool,
    boundary: &str,
    not_boundary: &str,
) -> Result<String, RegexError> {
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;
    while let Some(char) = chars.next() {
        match char {
            '\\' => {
                let Some(escaped) = chars.next() else {
                    return Err(RegexError::Invalid(
                        "Invalid regular expression: \\ at end of pattern".to_owned(),
                    ));
                };
                match (escaped, in_class) {
                    ('d', false) => out.push_str("[0-9]"),
                    ('D', false) => out.push_str("[^0-9]"),
                    ('w', false) => out.push_str("[0-9A-Za-z_]"),
                    ('W', false) => out.push_str("[^0-9A-Za-z_]"),
                    ('d', true) => out.push_str("0-9"),
                    ('w', true) => out.push_str("0-9A-Za-z_"),
                    ('D', true) => out.push_str("[:^digit:]"),
                    ('W', true) => out.push_str("[:^word:]"),
                    ('b', false) => out.push_str(boundary),
                    ('B', false) => out.push_str(not_boundary),
                    ('b', true) => out.push_str("\\x08"),
                    ('0', _) if !chars.peek().is_some_and(char::is_ascii_digit) => {
                        out.push_str("\\x00");
                    }
                    ('c', _) => {
                        return Err(RegexError::Unsupported(
                            "control escapes (\\c) are not supported".to_owned(),
                        ))
                    }
                    ('/', _) => out.push('/'),
                    ('-', _) => out.push_str("\\-"),
                    (other, _) => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
                if chars.peek() == Some(&'^') {
                    out.push('^');
                    chars.next();
                }
                // `[]` matches nothing and `[^]` anything in JavaScript; a
                // leading `]` closes the class there, unlike in Rust.
                if chars.peek() == Some(&']') {
                    chars.next();
                    in_class = false;
                    if out.ends_with("[^") {
                        out.truncate(out.len() - 2);
                        out.push_str("(?s:.)");
                    } else {
                        out.truncate(out.len() - 1);
                        out.push_str("[^\\s\\S]");
                    }
                }
            }
            // Rust reads these as nested classes or set operations.
            '[' => out.push_str("\\["),
            '&' | '~' if in_class => {
                out.push('\\');
                out.push(char);
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            '.' if !in_class => {
                out.push_str(if dot_all {
                    "(?s:.)"
                } else {
                    "[^\\n\\r\\u{2028}\\u{2029}]"
                });
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, flags: &str, text: &str) -> Vec<String> {
        let Ok(regex) = JsRegex::new(pattern, flags) else {
            panic!("{pattern} compiles");
        };
        let mut found = Vec::new();
        let mut position = 0;
        while let Some(captures) = regex.captures_from(text, position).expect("runs") {
            let whole = captures.get(0).expect("match");
            found.push(whole.as_str().to_owned());
            position = if whole.end() == whole.start() {
                whole.end() + 1
            } else {
                whole.end()
            };
            if position > text.len() {
                break;
            }
        }
        found
    }

    #[test]
    fn classes_are_ascii_like_javascripts() {
        assert_eq!(matches("\\d+", "g", "a12٣4"), ["12", "4"]);
        assert_eq!(matches("\\w+", "g", "héllo"), ["h", "llo"]);
        assert_eq!(matches("[\\d.]+", "g", "v1.2"), ["1.2"]);
        assert_eq!(matches("\\bé", "g", "aé"), ["é"]);
        assert_eq!(matches("a.b", "", "a\rb a-b"), ["a-b"]);
        assert_eq!(matches("a.b", "s", "a\rb"), ["a\rb"]);
        assert_eq!(matches("a\\/b", "", "a/b"), ["a/b"]);
        assert_eq!(matches("[^]", "g", "ab"), ["a", "b"]);
        assert!(matches("[]", "g", "ab").is_empty());
        assert_eq!(matches("[a&&b]", "g", "&b"), ["&", "b"]);
    }

    #[test]
    fn look_around_and_backreferences_work() {
        assert_eq!(matches("(?<=\\$)\\d+", "g", "$12 34"), ["12"]);
        assert_eq!(matches("(\\w)\\1", "g", "aabcc"), ["aa", "cc"]);
        assert_eq!(matches("(?<x>o)\\k<x>", "", "foo"), ["oo"]);
    }

    #[test]
    fn patterns_without_look_around_run_on_the_linear_engine() {
        for pattern in ["\\bzebra\\b", "\\d+\\B", "[^]x", "a.b", "(?<name>x)"] {
            let regex = JsRegex::new(pattern, "gi").ok().expect("compiles");
            assert!(regex.is_linear(), "{pattern}");
        }
        for pattern in ["(?<=\\$)\\d+", "(\\w)\\1", "x(?=y)\\b"] {
            let regex = JsRegex::new(pattern, "").ok().expect("compiles");
            assert!(!regex.is_linear(), "{pattern}");
        }
    }

    #[test]
    fn look_behind_must_have_a_fixed_length() {
        for pattern in [
            "(?<=ab|cd)x",
            "(?<=a{2}[bc]\\.)x",
            "(?<!\\d)x",
            "(?<=(?:ab){3})x",
            "a+(?<=a)",
        ] {
            assert!(lookbehinds_are_fixed(pattern), "{pattern}");
        }
        for pattern in [
            "(?<=a+)b",
            "(?<=a{1,2})b",
            "(?<=ab|c)x",
            "(?<=a*?)b",
            "(?<=(a)\\1)b",
        ] {
            assert!(!lookbehinds_are_fixed(pattern), "{pattern}");
            assert!(
                matches!(JsRegex::new(pattern, ""), Err(RegexError::Unsupported(_))),
                "{pattern}"
            );
        }
    }

    #[test]
    fn backtracking_patterns_refuse_large_texts() {
        let regex = JsRegex::new("(?=x).*zebra", "g").ok().expect("compiles");
        // A search at the limit runs (quadratic, so a short one here; the
        // full size is a release-only hostile test).
        assert!(regex.captures_from(&"x".repeat(1024), 0).is_ok());
        let large = "x".repeat(BACKTRACKING_TEXT_LIMIT + 1);
        assert_eq!(
            regex.captures_from(&large, 0).err().as_deref(),
            Some(BACKTRACKING_TEXT_MESSAGE)
        );
        // The linear engine has no such limit.
        let linear = JsRegex::new("\\bzebra\\b", "g").ok().expect("compiles");
        assert!(linear.captures_from(&large, 0).is_ok());
    }

    #[test]
    fn unsupported_and_invalid_patterns_are_told_apart() {
        assert!(matches!(
            JsRegex::new("a", "y"),
            Err(RegexError::Unsupported(_))
        ));
        assert!(matches!(
            JsRegex::new("\\cJ", ""),
            Err(RegexError::Unsupported(_))
        ));
        assert!(matches!(JsRegex::new("[", ""), Err(RegexError::Invalid(_))));
        assert!(matches!(JsRegex::new("(", ""), Err(RegexError::Invalid(_))));
    }

    #[test]
    fn catastrophic_backtracking_fails_instead_of_hanging() {
        let regex = JsRegex::new("(a+)+\\1b", "").ok().expect("compiles");
        let text = "a".repeat(40);
        assert!(regex.captures_from(&text, 0).is_err());
    }
}
