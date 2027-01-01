//! Upstream's parameter-string helpers (`src/parser-utils.ts` at
//! [`super::super::REVIEWED_COMMIT`]). Filters receive the arguments
//! re-serialized into one string (§4.8) and take them apart with these, so
//! quoting and splitting match upstream's exactly.

use super::super::value::is_js_whitespace;

pub(crate) fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

/// `unwrapParamList`: strips one pair of parentheses around the whole list.
pub(crate) fn unwrap_param_list(value: &str) -> &str {
    let trimmed = js_trim(value);
    if !trimmed.starts_with('(') || !trimmed.ends_with(')') {
        return trimmed;
    }
    let mut quote = None;
    let mut escaped = false;
    let mut depth = 0i64;
    let last = trimmed.len() - 1;
    for (index, char) in trimmed.char_indices() {
        if escaped {
            escaped = false;
        } else if char == '\\' {
            escaped = true;
        } else if let Some(open) = quote {
            if char == open {
                quote = None;
            }
        } else if char == '"' || char == '\'' {
            quote = Some(char);
        } else if char == '(' {
            depth += 1;
        } else if char == ')' {
            depth -= 1;
            if depth == 0 && index != last {
                return trimmed;
            }
        }
    }
    if depth == 0 {
        js_trim(&trimmed[1..last])
    } else {
        trimmed
    }
}

/// `unquoteParamToken`: trims, then drops one pair of matching quotes.
pub(crate) fn unquote_param_token(value: &str) -> &str {
    let trimmed = js_trim(value);
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'"' | b'\'') && bytes[bytes.len() - 1] == bytes[0] {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

/// `decodeParamEscapes`: `\\`, `\,`, `\:`, `\|`, `\"`, `\'` lose the
/// backslash.
pub(crate) fn decode_param_escapes(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(char) = chars.next() {
        if char == '\\' {
            if let Some(&next) = chars.peek() {
                if matches!(next, '\\' | ',' | ':' | '|' | '"' | '\'') {
                    out.push(next);
                    chars.next();
                    continue;
                }
            }
        }
        out.push(char);
    }
    out
}

/// `cleanParamToken`.
pub(crate) fn clean_param_token(value: &str) -> String {
    decode_param_escapes(unquote_param_token(value))
}

/// `unquoteScalarParam`: whitespace-only parameters stay as they are.
pub(crate) fn unquote_scalar_param(value: Option<&str>) -> Option<&str> {
    let value = value?;
    if !value.is_empty() && js_trim(value).is_empty() {
        return Some(value);
    }
    Some(unquote_param_token(unwrap_param_list(value)))
}

/// `cleanScalarParam`.
pub(crate) fn clean_scalar_param(value: Option<&str>) -> Option<String> {
    unquote_scalar_param(value).map(decode_param_escapes)
}

/// `splitParamList`: a comma-separated list, also when the whole list is
/// quoted as one string.
pub(crate) fn split_param_list(value: &str) -> Vec<String> {
    let tokens = split_params(unwrap_param_list(value));
    if tokens.len() == 1 {
        let unquoted = unquote_param_token(&tokens[0]);
        if unquoted != js_trim(&tokens[0]) && unquoted.contains(',') {
            return split_params(unquoted);
        }
    }
    tokens
}

/// `splitParamPair`: splits once on a colon outside quotes and brackets.
pub(crate) fn split_param_pair(value: &str) -> (&str, Option<&str>) {
    let mut quote = None;
    let mut escaped = false;
    let (mut paren, mut curly, mut bracket) = (0i64, 0i64, 0i64);
    for (index, char) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if char == '\\' {
            escaped = true;
        } else if let Some(open) = quote {
            if char == open {
                quote = None;
            }
        } else {
            match char {
                '"' | '\'' => quote = Some(char),
                '(' => paren += 1,
                ')' => paren -= 1,
                '{' => curly += 1,
                '}' => curly -= 1,
                '[' => bracket += 1,
                ']' => bracket -= 1,
                ':' if paren == 0 && curly == 0 && bracket == 0 => {
                    return (js_trim(&value[..index]), Some(js_trim(&value[index + 1..])));
                }
                _ => {}
            }
        }
    }
    (js_trim(value), None)
}

/// `splitParams`: splits on commas outside quotes and brackets, trimming
/// each part. Always returns at least one part.
pub(crate) fn split_params(value: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    let (mut paren, mut curly, mut bracket) = (0i64, 0i64, 0i64);
    for char in value.chars() {
        if escaped {
            escaped = false;
        } else if char == '\\' {
            escaped = true;
        } else if let Some(open) = quote {
            if char == open {
                quote = None;
            }
        } else {
            match char {
                '"' | '\'' => quote = Some(char),
                '(' => paren += 1,
                ')' => paren -= 1,
                '{' => curly += 1,
                '}' => curly -= 1,
                '[' => bracket += 1,
                ']' => bracket -= 1,
                ',' if paren == 0 && curly == 0 && bracket == 0 => {
                    parts.push(js_trim(&current).to_owned());
                    current.clear();
                    continue;
                }
                _ => {}
            }
        }
        current.push(char);
    }
    parts.push(js_trim(&current).to_owned());
    parts
}

/// `splitParams(unwrapParamList(param)).map(unquoteParamToken)`, the most
/// common way filters read their arguments.
pub(crate) fn unquoted_params(param: &str) -> Vec<String> {
    split_params(unwrap_param_list(param))
        .iter()
        .map(|part| unquote_param_token(part).to_owned())
        .collect()
}

/// JavaScript's `parseInt(text, 10)`.
pub(crate) fn parse_int(text: &str) -> Option<i64> {
    let text = text.trim_start_matches(is_js_whitespace);
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let digits = unsigned.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let magnitude = unsigned[..digits].parse::<i64>().unwrap_or(i64::MAX);
    Some(if negative { -magnitude } else { magnitude })
}

/// JavaScript's `parseFloat`.
pub(crate) fn parse_float(text: &str) -> f64 {
    let text = text.trim_start_matches(is_js_whitespace);
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let sign = if text.starts_with('-') { -1.0 } else { 1.0 };
    if unsigned.starts_with("Infinity") {
        return sign * f64::INFINITY;
    }
    let bytes = unsigned.as_bytes();
    let mut end = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    let whole = end;
    let mut fraction = 0;
    if bytes.get(end) == Some(&b'.') {
        fraction = bytes[end + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if whole + fraction > 0 {
            end += 1 + fraction;
        }
    }
    if whole + fraction == 0 {
        return f64::NAN;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let mut exponent = end + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        let digits = bytes[exponent.min(bytes.len())..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits > 0 {
            end = exponent + digits;
        }
    }
    sign * unsigned[..end].parse::<f64>().unwrap_or(f64::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_unwrap_split_and_unquote_like_upstream() {
        assert_eq!(unwrap_param_list(" (a, b) "), "a, b");
        assert_eq!(unwrap_param_list("(a),(b)"), "(a),(b)");
        assert_eq!(unwrap_param_list("(\")\")"), "\")\"");
        assert_eq!(split_params("\"a,b\",c, [1,2]"), ["\"a,b\"", "c", "[1,2]"]);
        assert_eq!(split_params(""), [""]);
        assert_eq!(unquote_param_token(" 'x' "), "x");
        assert_eq!(unquote_param_token("\"x'"), "\"x'");
        assert_eq!(unquote_param_token("\""), "\"");
        assert_eq!(clean_param_token("\"a\\,b\\n\""), "a,b\\n");
        assert_eq!(unquote_scalar_param(Some("  ")), Some("  "));
        assert_eq!(clean_scalar_param(Some("(\"x\")")).as_deref(), Some("x"));
        assert_eq!(split_param_list("\"a, b\""), ["a", "b"]);
        assert_eq!(split_param_pair("a: {b:c}"), ("a", Some("{b:c}")));
        assert_eq!(split_param_pair("\"a:b\""), ("\"a:b\"", None));
    }

    #[test]
    fn numbers_parse_like_javascript() {
        assert_eq!(parse_int(" 12px"), Some(12));
        assert_eq!(parse_int("-3"), Some(-3));
        assert_eq!(parse_int("x"), None);
        assert_eq!(parse_float("3.5abc"), 3.5);
        assert_eq!(parse_float(".5"), 0.5);
        assert_eq!(parse_float("1e3x"), 1000.0);
        assert_eq!(parse_float("1e"), 1.0);
        assert!(parse_float("abc").is_nan());
        assert_eq!(parse_float("-Infinity"), f64::NEG_INFINITY);
    }
}
