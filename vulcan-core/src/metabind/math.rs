//! Meta Bind math views without mathjs, for plain arithmetic.
//!
//! Loading mathjs takes most of a second, and most math views are plain
//! arithmetic over numbers (`VIEW[{price} * {qty}]`). [`evaluate`] answers
//! those exactly as mathjs would: the same IEEE double arithmetic, and the
//! text `math.format(result, { precision: 14 })` gives. Anything else (units,
//! functions, `^`, `%`, implicit multiplication, strings, a result that is
//! not finite) returns `None`, and the view goes to mathjs.

use serde_json::{Map, Value};

/// The result of `expression` with `scope`'s variables, as text and value,
/// when the expression is plain arithmetic over numbers.
#[must_use]
pub fn evaluate(expression: &str, scope: &Map<String, Value>) -> Option<(String, Value)> {
    let tokens = tokenize(expression, scope)?;
    let mut parser = Parser {
        tokens,
        position: 0,
    };
    let value = parser.sum()?;
    if parser.position != parser.tokens.len() || !value.is_finite() {
        return None;
    }
    Some((format_mathjs(value), json_number(value)?))
}

/// `value` as mathjs's result reaches Rust, through `JSON.stringify` and
/// back: the shortest digits that round-trip, so an integer below 1e21
/// parses as an integer with those digits.
fn json_number(value: f64) -> Option<Value> {
    serde_json::from_str(&format!("{value}")).ok()
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Token {
    Number(f64),
    Plus,
    Minus,
    Times,
    Divide,
    Open,
    Close,
}

fn tokenize(expression: &str, scope: &Map<String, Value>) -> Option<Vec<Token>> {
    let bytes = expression.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let token = match byte {
            b' ' | b'\t' => {
                index += 1;
                continue;
            }
            b'+' => Token::Plus,
            b'-' => Token::Minus,
            b'*' => Token::Times,
            b'/' => Token::Divide,
            b'(' => Token::Open,
            b')' => Token::Close,
            b'0'..=b'9' | b'.' => {
                let start = index;
                while index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b'.')
                {
                    index += 1;
                }
                if index < bytes.len() && matches!(bytes[index], b'e' | b'E') {
                    let mut end = index + 1;
                    if end < bytes.len() && matches!(bytes[end], b'+' | b'-') {
                        end += 1;
                    }
                    if end < bytes.len() && bytes[end].is_ascii_digit() {
                        while end < bytes.len() && bytes[end].is_ascii_digit() {
                            end += 1;
                        }
                        index = end;
                    }
                }
                let literal = &expression[start..index];
                if literal == "." || literal.matches('.').count() > 1 {
                    return None;
                }
                // A number followed by a letter is a unit or implicit
                // multiplication (`5 cm`, `2x`), which mathjs handles.
                if index < bytes.len()
                    && (bytes[index].is_ascii_alphabetic() || bytes[index] == b'_')
                {
                    return None;
                }
                tokens.push(Token::Number(literal.parse().ok()?));
                continue;
            }
            byte if byte.is_ascii_alphabetic() || byte == b'_' => {
                let start = index;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                {
                    index += 1;
                }
                // Only variables bound to numbers: mathjs converts other
                // values (booleans, strings, null) its own way.
                let value = scope.get(&expression[start..index])?.as_f64()?;
                tokens.push(Token::Number(value));
                continue;
            }
            _ => return None,
        };
        tokens.push(token);
        index += 1;
    }
    Some(tokens)
}

/// mathjs precedence: `+ -` below `* /` below unary `+ -`.
struct Parser {
    tokens: Vec<Token>,
    position: usize,
}

impl Parser {
    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.position).copied()
    }

    fn sum(&mut self) -> Option<f64> {
        let mut value = self.product()?;
        while let Some(operator @ (Token::Plus | Token::Minus)) = self.peek() {
            self.position += 1;
            let right = self.product()?;
            value = if operator == Token::Plus {
                value + right
            } else {
                value - right
            };
        }
        Some(value)
    }

    fn product(&mut self) -> Option<f64> {
        let mut value = self.unary()?;
        while let Some(operator @ (Token::Times | Token::Divide)) = self.peek() {
            self.position += 1;
            let right = self.unary()?;
            value = if operator == Token::Times {
                value * right
            } else {
                value / right
            };
        }
        Some(value)
    }

    fn unary(&mut self) -> Option<f64> {
        match self.peek()? {
            Token::Minus => {
                self.position += 1;
                self.unary().map(|value| -value)
            }
            Token::Plus => {
                self.position += 1;
                self.unary()
            }
            _ => self.operand(),
        }
    }

    fn operand(&mut self) -> Option<f64> {
        let value = match self.peek()? {
            Token::Number(value) => {
                self.position += 1;
                value
            }
            Token::Open => {
                self.position += 1;
                let value = self.sum()?;
                if self.peek()? != Token::Close {
                    return None;
                }
                self.position += 1;
                value
            }
            _ => return None,
        };
        // An operand right after another is implicit multiplication.
        match self.peek() {
            Some(Token::Number(_) | Token::Open) => None,
            _ => Some(value),
        }
    }
}

/// `math.format(value, { precision: 14 })` for a finite number: mathjs's
/// `auto` notation (fixed for exponents from -3 to 4, else exponential),
/// rounded half up to 14 significant digits of the shortest decimal form,
/// with trailing zeros dropped. A port of `toPrecision`, `toExponential`,
/// `splitNumber`, and `roundDigits` in mathjs's `utils/number.js`
/// (Apache-2.0).
fn format_mathjs(value: f64) -> String {
    const PRECISION: usize = 14;
    const LOWER_EXP: i32 = -3;
    const UPPER_EXP: i32 = 5;
    // The shortest round-trip digits, as JavaScript's `String(value)` has.
    let shortest = format!("{:e}", value.abs());
    let (mantissa, exponent) = shortest.split_once('e').expect("exponential form");
    let mut exponent: i32 = exponent.parse().expect("exponent");
    let mut digits = mantissa
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|digit| digit - b'0')
        .collect::<Vec<_>>();
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
    }
    if digits == [0] {
        exponent = 0;
    }
    let sign = if value < 0.0 && digits != [0] {
        "-"
    } else {
        ""
    };
    if digits.len() > PRECISION {
        let round_up = digits[PRECISION] >= 5;
        digits.truncate(PRECISION);
        if round_up {
            let mut index = PRECISION - 1;
            loop {
                digits[index] += 1;
                if digits[index] < 10 {
                    break;
                }
                digits.pop();
                if index == 0 {
                    digits.insert(0, 1);
                    exponent += 1;
                    break;
                }
                index -= 1;
            }
        }
    }
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
    }
    let text: String = digits
        .iter()
        .map(|digit| char::from(b'0' + digit))
        .collect();
    let formatted = if !(LOWER_EXP..UPPER_EXP).contains(&exponent) {
        let (first, rest) = text.split_at(1);
        let exponent_sign = if exponent >= 0 { "+" } else { "" };
        if rest.is_empty() {
            format!("{first}e{exponent_sign}{exponent}")
        } else {
            format!("{first}.{rest}e{exponent_sign}{exponent}")
        }
    } else if exponent < 0 {
        let zeros = "0".repeat(usize::try_from(-exponent - 1).unwrap_or(0));
        format!("0.{zeros}{text}")
    } else {
        let whole = usize::try_from(exponent).unwrap_or(0) + 1;
        if text.len() > whole {
            format!("{}.{}", &text[..whole], &text[whole..])
        } else {
            format!("{text}{}", "0".repeat(whole - text.len()))
        }
    };
    format!("{sign}{formatted}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Map<String, Value> {
        serde_json::from_str(r#"{"a": 3, "b": 0.1, "c": -2.5, "s": "x", "t": true}"#).unwrap()
    }

    #[test]
    fn arithmetic_follows_mathjs_precedence() {
        let scope = scope();
        let text = |expression: &str| evaluate(expression, &scope).map(|(text, _)| text);
        assert_eq!(text("1 + 2 * 3").as_deref(), Some("7"));
        assert_eq!(text("(1 + 2) * 3").as_deref(), Some("9"));
        assert_eq!(text("-a * -2").as_deref(), Some("6"));
        assert_eq!(text("a / 4 - c").as_deref(), Some("3.25"));
        assert_eq!(text("b + 0.2").as_deref(), Some("0.3"));
        assert_eq!(text("1e3 + .5").as_deref(), Some("1000.5"));
        assert_eq!(
            evaluate("a * 2", &scope).map(|(_, value)| value),
            Some(Value::from(6))
        );
    }

    #[test]
    fn anything_else_goes_to_mathjs() {
        let scope = scope();
        for expression in [
            "2 ^ 3", "7 % 2", "sqrt(4)", "5 cm", "2a", "2 (3)", "s + 1", "t * 2", "missing",
            "1 / 0", "1 +", "(1", "1)", "a; 2", "1.2.3", "",
        ] {
            assert_eq!(evaluate(expression, &scope), None, "{expression}");
        }
    }

    #[test]
    fn formats_numbers_as_mathjs_does() {
        for (value, text) in [
            (0.0, "0"),
            (-0.0, "0"),
            (6.0, "6"),
            (-6.0, "-6"),
            (0.1 + 0.2, "0.3"),
            (1.0 / 3.0, "0.33333333333333"),
            (2.0 / 3.0, "0.66666666666667"),
            (99_999.0, "99999"),
            (100_000.0, "1e+5"),
            (123_456.0, "1.23456e+5"),
            (0.001, "0.001"),
            (0.000_123, "1.23e-4"),
            (0.999_999_999_999_999, "1"),
            (99_999.999_999_999_99, "1e+5"),
            (1e21, "1e+21"),
            (-1.5e-7, "-1.5e-7"),
            (12.5, "12.5"),
        ] {
            assert_eq!(format_mathjs(value), text, "{value}");
        }
    }

    /// The native answers match mathjs's own, digit for digit.
    #[test]
    fn matches_mathjs_on_many_values() {
        let mut engine =
            crate::numerals::MathEvaluator::start(&crate::config::VaultConfig::default());
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let expressions = [
            "a * b",
            "a / b",
            "a + b - c",
            "-(a - b) / (c + 1)",
            "a * 1e-5 + b",
        ];
        for round in 0..400 {
            let mut scope = Map::new();
            for name in ["a", "b", "c"] {
                let bits = next();
                // Mixed magnitudes: small integers, prices, and wide floats.
                #[allow(clippy::cast_precision_loss)]
                let value = match round % 3 {
                    0 => (bits % 2000) as f64 - 1000.0,
                    1 => ((bits % 100_000) as f64) / 100.0,
                    _ => {
                        f64::from_bits(0x3ff0_0000_0000_0000 | (bits >> 12))
                            * 10f64.powi(i32::try_from(bits % 24).unwrap() - 12)
                    }
                };
                scope.insert(name.to_string(), Value::from(value));
            }
            for expression in expressions {
                let Some(native) = evaluate(expression, &scope) else {
                    continue;
                };
                let mathjs = engine
                    .evaluate(expression, &Value::Object(scope.clone()))
                    .unwrap();
                assert_eq!(native, mathjs, "{expression} with {scope:?}");
            }
        }
    }
}
