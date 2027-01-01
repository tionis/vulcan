//! JavaScript regular expressions for `replace` and `split` (§4.8), on
//! `fancy-regex`, which has the look-around and backreferences JavaScript
//! patterns use.
//!
//! The pattern is translated where the two dialects differ: `\d`, `\w`,
//! and `\b` are ASCII in JavaScript, `.` excludes every line terminator,
//! and `\/` and `\0` are JavaScript escapes. What cannot be translated
//! (the sticky flag, `\c` control escapes) is reported as unsupported, never
//! matched literally. Matching runs with a backtracking limit, so a
//! catastrophic pattern fails the filter instead of hanging the render.

use fancy_regex::{Captures, Regex, RegexBuilder};

use super::{Builder, FilterContext, FilterFailure};

/// Backtracking steps one search may take.
const BACKTRACK_LIMIT: usize = 100_000;

pub(crate) struct JsRegex {
    regex: Regex,
    pub global: bool,
}

pub(crate) enum RegexError {
    /// Not a valid pattern (upstream reports these as invalid input).
    Invalid(String),
    /// Valid JavaScript that Vulcan's engine cannot run.
    Unsupported(String),
}

impl JsRegex {
    pub(crate) fn new(pattern: &str, flags: &str) -> Result<Self, RegexError> {
        let mut global = false;
        let mut builder_flags = (false, false, false);
        for flag in flags.chars() {
            match flag {
                'g' => global = true,
                'i' => builder_flags.0 = true,
                'm' => builder_flags.1 = true,
                's' => builder_flags.2 = true,
                'u' => {}
                'y' => {
                    return Err(RegexError::Unsupported(
                        "the sticky flag \"y\" is not supported".to_owned(),
                    ))
                }
                other => return Err(RegexError::Invalid(format!("Invalid flags '{other}'"))),
            }
        }
        let translated = translate(pattern, builder_flags.2)?;
        let regex = RegexBuilder::new(&translated)
            .case_insensitive(builder_flags.0)
            .multi_line(builder_flags.1)
            .backtrack_limit(BACKTRACK_LIMIT)
            .build()
            .map_err(|error| {
                RegexError::Invalid(format!("Invalid regular expression: /{pattern}/: {error}"))
            })?;
        Ok(Self { regex, global })
    }

    /// The first match at or after `position`, with its captures.
    pub(crate) fn captures_from<'t>(
        &self,
        text: &'t str,
        position: usize,
    ) -> Result<Option<Captures<'t>>, String> {
        self.regex
            .captures_from_pos(text, position)
            .map_err(|error| format!("regular expression failed: {error}"))
    }

    pub(crate) fn capture_names(&self) -> Vec<Option<String>> {
        self.regex
            .capture_names()
            .map(|name| name.map(str::to_owned))
            .collect()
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
        let Some(captures) = regex
            .captures_from(text, position)
            .map_err(FilterFailure::failed)?
        else {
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
fn translate(pattern: &str, dot_all: bool) -> Result<String, RegexError> {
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
                    ('b', false) => out.push_str(
                        "(?:(?<=[0-9A-Za-z_])(?![0-9A-Za-z_])|(?<![0-9A-Za-z_])(?=[0-9A-Za-z_]))",
                    ),
                    ('B', false) => out.push_str(
                        "(?:(?<=[0-9A-Za-z_])(?=[0-9A-Za-z_])|(?<![0-9A-Za-z_])(?![0-9A-Za-z_]))",
                    ),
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
