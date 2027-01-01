//! Knap's tokenizer, a port of upstream's `src/tokenizer.ts` at
//! [`super::REVIEWED_COMMIT`] (`docs/design/knap.md` §4.1). Lines and columns
//! are 1-based; columns count UTF-16 code units, as upstream's do.

use super::parser::regex_literal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenKind {
    Text,
    VariableStart,
    VariableEnd,
    TagStart,
    TagEnd,
    If,
    ElseIf,
    Else,
    EndIf,
    For,
    In,
    EndFor,
    Set,
    Eq,
    NotEq,
    GreaterEq,
    LessEq,
    Greater,
    Less,
    And,
    Or,
    Not,
    Contains,
    Nullish,
    Assign,
    Identifier,
    String,
    Number,
    Boolean,
    Null,
    Pipe,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Colon,
    Comma,
    Dot,
    Star,
    Slash,
    Plus,
    Arrow,
    Dollar,
    Eof,
}

#[derive(Clone, Debug)]
pub(crate) struct Token {
    pub kind: TokenKind,
    pub value: String,
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct TokenizerError {
    pub message: String,
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Text,
    Variable,
    Tag,
}

struct Tokenizer {
    input: Vec<char>,
    pos: usize,
    line: u32,
    column: u32,
    mode: Mode,
    tokens: Vec<Token>,
    errors: Vec<TokenizerError>,
}

fn keyword(value: &str) -> Option<TokenKind> {
    Some(match value.to_lowercase().as_str() {
        "if" => TokenKind::If,
        "elseif" => TokenKind::ElseIf,
        "else" => TokenKind::Else,
        "endif" => TokenKind::EndIf,
        "for" => TokenKind::For,
        "in" => TokenKind::In,
        "endfor" => TokenKind::EndFor,
        "set" => TokenKind::Set,
        "and" => TokenKind::And,
        "or" => TokenKind::Or,
        "not" => TokenKind::Not,
        "contains" => TokenKind::Contains,
        "true" | "false" => TokenKind::Boolean,
        "null" => TokenKind::Null,
        _ => return None,
    })
}

pub(crate) fn tokenize(input: &str) -> (Vec<Token>, Vec<TokenizerError>) {
    let mut state = Tokenizer {
        input: input.chars().collect(),
        pos: 0,
        line: 1,
        column: 1,
        mode: Mode::Text,
        tokens: Vec::new(),
        errors: Vec::new(),
    };
    while state.pos < state.input.len() {
        match state.mode {
            Mode::Text => state.text(),
            Mode::Variable => state.variable(),
            Mode::Tag => state.tag(),
        }
    }
    let (line, column) = (state.line, state.column);
    state.push(TokenKind::Eof, String::new(), line, column);
    (state.tokens, state.errors)
}

impl Tokenizer {
    fn char_at(&self, pos: usize) -> Option<char> {
        self.input.get(pos).copied()
    }

    fn current(&self) -> Option<char> {
        self.char_at(self.pos)
    }

    fn next_char(&self) -> Option<char> {
        self.char_at(self.pos + 1)
    }

    fn looking_at(&self, text: &str) -> bool {
        text.chars()
            .enumerate()
            .all(|(offset, char)| self.char_at(self.pos + offset) == Some(char))
    }

    fn advance_char(&mut self) {
        if let Some(char) = self.current() {
            if char == '\n' {
                self.line += 1;
                self.column = 1;
            } else {
                self.column += if char.len_utf16() == 2 { 2 } else { 1 };
            }
            self.pos += 1;
        }
    }

    fn advance(&mut self, count: usize) {
        for _ in 0..count {
            self.advance_char();
        }
    }

    fn advance_to(&mut self, target: usize) {
        while self.pos < target {
            self.advance_char();
        }
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.input[start..end].iter().collect()
    }

    fn push(&mut self, kind: TokenKind, value: String, line: u32, column: u32) {
        self.tokens.push(Token {
            kind,
            value,
            line,
            column,
        });
    }

    fn error(&mut self, message: impl Into<String>, line: u32, column: u32) {
        self.errors.push(TokenizerError {
            message: message.into(),
            line,
            column,
        });
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.current(), Some(' ' | '\t' | '\n' | '\r')) {
            self.advance_char();
        }
    }

    fn text(&mut self) {
        let (start, line, column) = (self.pos, self.line, self.column);
        let mut search = self.pos;
        while let Some(offset) = self.input[search..].iter().position(|char| *char == '{') {
            let brace = search + offset;
            let next = self.char_at(brace + 1);
            if !matches!(next, Some('{' | '%' | '#')) {
                search = brace + 1;
                continue;
            }
            self.advance_to(brace);
            if self.pos > start {
                let text = self.slice(start, self.pos);
                self.push(TokenKind::Text, text, line, column);
            }
            if next == Some('#') {
                let end = (self.pos + 2..self.input.len().saturating_sub(1))
                    .find(|index| self.input[*index] == '#' && self.input[index + 1] == '}');
                if end.is_none() {
                    let (line, column) = (self.line, self.column);
                    self.error("Unclosed comment - missing '#}'", line, column);
                }
                self.advance_to(end.map_or(self.input.len(), |end| end + 2));
                return;
            }
            self.advance(2);
            let variable = next == Some('{');
            let (line, column) = (self.line, self.column - 2);
            if variable {
                self.push(TokenKind::VariableStart, "{{".to_owned(), line, column);
                self.mode = Mode::Variable;
            } else {
                self.push(TokenKind::TagStart, "{%".to_owned(), line, column);
                self.mode = Mode::Tag;
            }
            return;
        }
        self.advance_to(self.input.len());
        if self.pos > start {
            let text = self.slice(start, self.pos);
            self.push(TokenKind::Text, text, line, column);
        }
    }

    /// Drops the unclosed start token of kind `start` and everything after
    /// it, reporting `message` at the start token's position.
    fn abandon_unclosed(&mut self, start: TokenKind, message: &str) {
        let index = self.tokens.iter().rposition(|token| token.kind == start);
        let (line, column) = index.map_or((self.line, self.column), |index| {
            (self.tokens[index].line, self.tokens[index].column)
        });
        self.error(message, line, column);
        if let Some(index) = index {
            self.tokens.truncate(index);
        }
        self.mode = Mode::Text;
    }

    fn variable(&mut self) {
        self.skip_whitespace();
        if self.looking_at("}}") {
            let (line, column) = (self.line, self.column);
            self.push(TokenKind::VariableEnd, "}}".to_owned(), line, column);
            self.advance(2);
            self.mode = Mode::Text;
            return;
        }
        if self.current() == Some('}')
            && !matches!(
                self.next_char(),
                Some('}' | '|' | ',' | ')' | ']' | ' ' | '\t' | '\n' | '\r')
            )
        {
            let (line, column) = (self.line, self.column);
            self.error(
                "Malformed variable: expected '}}' but found '}'. Did you forget a '}'?",
                line,
                column,
            );
            self.push(TokenKind::VariableEnd, "}".to_owned(), line, column);
            self.advance_char();
            self.mode = Mode::Text;
            return;
        }
        if self.looking_at("{%") || self.looking_at("{{") {
            self.abandon_unclosed(
                TokenKind::VariableStart,
                "Missing closing '}}' for variable",
            );
            return;
        }
        self.expression(Mode::Variable);
    }

    fn tag(&mut self) {
        self.skip_whitespace();
        for end in ["%}", "-%}"] {
            if self.looking_at(end) {
                let (line, column) = (self.line, self.column);
                self.push(TokenKind::TagEnd, end.to_owned(), line, column);
                self.advance(end.chars().count());
                self.mode = Mode::Text;
                return;
            }
        }
        if self.current() == Some('}') && self.pos > 0 && self.input[self.pos - 1] != '%' {
            let (line, column) = (self.line, self.column);
            self.error(
                "Malformed tag: expected '%}' but found '}'. Did you forget the '%'?",
                line,
                column,
            );
            self.push(TokenKind::TagEnd, "}".to_owned(), line, column);
            self.advance_char();
            self.mode = Mode::Text;
            return;
        }
        if self.looking_at("{%") || self.looking_at("{{") {
            self.abandon_unclosed(TokenKind::TagStart, "Missing closing '%}' for tag");
            return;
        }
        self.expression(Mode::Tag);
    }

    fn expression(&mut self, mode: Mode) {
        self.skip_whitespace();
        let (line, column) = (self.line, self.column);
        let Some(char) = self.current() else {
            let message = if mode == Mode::Variable {
                "Unclosed variable - missing '}}'"
            } else {
                "Unclosed tag - missing '%}'"
            };
            self.error(message, line, column);
            return;
        };
        if char == '"' || char == '\'' {
            self.string();
            return;
        }
        if char.is_ascii_digit()
            || (char == '-' && self.next_char().is_some_and(|next| next.is_ascii_digit()))
        {
            self.number();
            return;
        }
        let operators = [
            ("==", TokenKind::Eq),
            ("!=", TokenKind::NotEq),
            (">=", TokenKind::GreaterEq),
            ("<=", TokenKind::LessEq),
            ("&&", TokenKind::And),
            ("||", TokenKind::Or),
            ("??", TokenKind::Nullish),
            ("=>", TokenKind::Arrow),
        ];
        for (text, kind) in operators {
            if self.looking_at(text) {
                self.push(kind, text.to_owned(), line, column);
                self.advance(2);
                return;
            }
        }
        let single = match char {
            '>' => Some(TokenKind::Greater),
            '<' => Some(TokenKind::Less),
            '!' => Some(TokenKind::Not),
            '=' => Some(TokenKind::Assign),
            '|' => Some(TokenKind::Pipe),
            '(' => Some(TokenKind::LParen),
            ')' => Some(TokenKind::RParen),
            '[' => Some(TokenKind::LBracket),
            ']' => Some(TokenKind::RBracket),
            ':' => Some(TokenKind::Colon),
            ',' => Some(TokenKind::Comma),
            '.' => Some(TokenKind::Dot),
            '*' => Some(TokenKind::Star),
            '/' => Some(TokenKind::Slash),
            '+' => Some(TokenKind::Plus),
            '{' => Some(TokenKind::LBrace),
            '}' => Some(TokenKind::RBrace),
            '$' => Some(TokenKind::Dollar),
            _ => None,
        };
        if let Some(kind) = single {
            self.push(kind, char.to_string(), line, column);
            self.advance_char();
            return;
        }
        if is_identifier_start(char) {
            self.identifier();
            return;
        }
        if char == '\\' {
            self.escaped_argument();
            return;
        }
        self.error(
            format!("Unexpected character '{char}' in template"),
            line,
            column,
        );
        self.advance_char();
    }

    fn string(&mut self) {
        let quote = self.current().unwrap_or('"');
        let (line, column) = (self.line, self.column);
        let mut value = String::new();
        let mut raw = String::new();
        self.advance_char();
        while let Some(char) = self.current() {
            let next = self.next_char();
            if char == quote {
                self.advance_char();
                // Regex arguments keep their own escapes (`\d`, `\s`) while
                // escaped quotes and doubled backslashes still decode.
                if regex_literal(&raw).is_some() {
                    value = unescape_regex_quotes(&raw);
                }
                self.push(TokenKind::String, value, line, column);
                return;
            }
            if (char == '}' || char == '%') && next == Some('}') {
                self.error(
                    format!("Unclosed string - missing {quote} before {char}}}"),
                    line,
                    column,
                );
                self.push(TokenKind::String, value, line, column);
                return;
            }
            if char == '\\' && self.pos + 1 < self.input.len() {
                self.advance_char();
                let escaped = self.current().unwrap_or('\\');
                raw.push('\\');
                raw.push(escaped);
                value.push_str(&decode_string_escape(escaped));
                self.advance_char();
                continue;
            }
            value.push(char);
            raw.push(char);
            self.advance_char();
        }
        self.error(
            format!("Unclosed string - missing closing {quote}"),
            line,
            column,
        );
        self.push(TokenKind::String, value, line, column);
    }

    fn escaped_argument(&mut self) {
        let (line, column) = (self.line, self.column);
        let mut value = String::new();
        while let Some(char) = self.current() {
            let next = self.next_char();
            if matches!(char, '|' | '%' | '}' | ')') {
                break;
            }
            if char == '+' && matches!(next, Some('%' | '}')) {
                break;
            }
            if char == '\\' {
                if let Some(escaped) = next {
                    value.push_str(&decode_string_escape(escaped));
                    self.advance(2);
                    continue;
                }
            }
            value.push(char);
            self.advance_char();
        }
        self.push(TokenKind::String, value, line, column);
    }

    fn number(&mut self) {
        let (line, column) = (self.line, self.column);
        let mut value = String::new();
        if self.current() == Some('-') {
            value.push('-');
            self.advance_char();
        }
        while let Some(char) = self.current().filter(char::is_ascii_digit) {
            value.push(char);
            self.advance_char();
        }
        if self.current() == Some('.') {
            value.push('.');
            self.advance_char();
            while let Some(char) = self.current().filter(char::is_ascii_digit) {
                value.push(char);
                self.advance_char();
            }
        }
        self.push(TokenKind::Number, value, line, column);
    }

    fn identifier(&mut self) {
        let (line, column) = (self.line, self.column);
        let mut value = String::new();
        while let Some(char) = self.current().filter(|char| is_identifier_char(*char)) {
            value.push(char);
            self.advance_char();
        }
        if (value == "selector" || value == "selectorHtml") && self.current() == Some(':') {
            value.push(':');
            self.advance_char();
            self.css_selector(&mut value);
        }
        let kind = keyword(&value).unwrap_or(TokenKind::Identifier);
        self.push(kind, value, line, column);
    }

    /// Reads a CSS selector after `selector:` or `selectorHtml:` up to a
    /// template delimiter outside brackets, parentheses, and strings.
    fn css_selector(&mut self, value: &mut String) {
        let mut brackets = 0_i32;
        let mut parens = 0_i32;
        let mut in_string: Option<char> = None;
        while let Some(char) = self.current() {
            let next = self.next_char();
            if in_string.is_none() && brackets == 0 && parens == 0 {
                let delimiter = char == '|'
                    || (char == '%' && next == Some('}'))
                    || (char == '-' && matches!(next, Some('%' | '}')))
                    || char == '}';
                if delimiter {
                    break;
                }
            }
            if (char == '}' || char == '%') && next == Some('}') {
                let (line, column) = (self.line, self.column);
                if let Some(quote) = in_string {
                    self.error(
                        format!("Unclosed string in selector - missing closing {quote}"),
                        line,
                        column,
                    );
                    break;
                }
                if brackets > 0 {
                    self.error("Unclosed '[' in selector - missing ']'", line, column);
                    break;
                }
                if parens > 0 {
                    self.error("Unclosed '(' in selector - missing ')'", line, column);
                    break;
                }
            }
            if in_string.is_none() && char == '\\' && matches!(next, Some('"' | '\'')) {
                value.push(char);
                self.advance_char();
                value.extend(self.current());
                self.advance_char();
                continue;
            }
            if in_string.is_none() && (char == '"' || char == '\'') {
                in_string = Some(char);
                value.push(char);
                self.advance_char();
                continue;
            }
            if in_string == Some(char) {
                in_string = None;
                value.push(char);
                self.advance_char();
                continue;
            }
            if in_string.is_some() && char == '\\' && next.is_some() {
                value.push(char);
                self.advance_char();
                value.extend(self.current());
                self.advance_char();
                continue;
            }
            if in_string.is_none() {
                let (line, column) = (self.line, self.column);
                match char {
                    '[' => brackets += 1,
                    ']' => {
                        brackets -= 1;
                        if brackets < 0 {
                            self.error("Extra ']' in selector - no matching '['", line, column);
                            brackets = 0;
                        }
                    }
                    '(' => parens += 1,
                    ')' => {
                        parens -= 1;
                        if parens < 0 {
                            self.error("Extra ')' in selector - no matching '('", line, column);
                            parens = 0;
                        }
                    }
                    _ => {}
                }
            }
            value.push(char);
            self.advance_char();
        }
        let trimmed = value.trim_end_matches(super::value::is_js_whitespace).len();
        value.truncate(trimmed);
    }
}

fn is_identifier_start(char: char) -> bool {
    char.is_ascii_alphabetic() || char == '_' || char == '@'
}

fn is_identifier_char(char: char) -> bool {
    is_identifier_start(char) || char.is_ascii_digit() || char == '-' || char == '.'
}

/// The character a backslash escape in a string literal stands for.
pub(crate) fn decode_string_escape(char: char) -> String {
    match char {
        'n' => "\n".to_owned(),
        't' => "\t".to_owned(),
        'r' => "\r".to_owned(),
        other => other.to_string(),
    }
}

/// `raw.replace(/\\([\\"'])/g, '$1')`.
fn unescape_regex_quotes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(char) = chars.next() {
        if char == '\\' {
            if let Some(next @ ('\\' | '"' | '\'')) = chars.peek().copied() {
                out.push(next);
                chars.next();
                continue;
            }
        }
        out.push(char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(input: &str) -> Vec<TokenKind> {
        tokenize(input).0.iter().map(|token| token.kind).collect()
    }

    #[test]
    fn splits_text_tags_and_comments() {
        use TokenKind::*;
        assert_eq!(
            kinds("a {{ x }} {# note #}b{% if y %}"),
            [
                Text,
                VariableStart,
                Identifier,
                VariableEnd,
                Text,
                Text,
                TagStart,
                If,
                Identifier,
                TagEnd,
                Eof
            ]
        );
    }

    #[test]
    fn identifiers_absorb_dots_and_dashes_and_keywords_ignore_case() {
        let (tokens, errors) = tokenize("{{ author.first-name AND True }}");
        assert!(errors.is_empty());
        assert_eq!(tokens[1].value, "author.first-name");
        assert_eq!(tokens[2].kind, TokenKind::And);
        assert_eq!(tokens[3].kind, TokenKind::Boolean);
    }

    #[test]
    fn strings_decode_escapes_but_regexes_keep_them() {
        let (tokens, _) = tokenize(r#"{{ "a\tb\q" '/\d+\'/g' }}"#);
        assert_eq!(tokens[1].value, "a\tbq");
        assert_eq!(tokens[2].value, r"/\d+'/g");
    }

    #[test]
    fn columns_count_utf16_code_units() {
        let (tokens, _) = tokenize("😀é{{ x }}\n {{ y }}");
        assert_eq!((tokens[1].line, tokens[1].column), (1, 4));
        assert_eq!((tokens[2].line, tokens[2].column), (1, 7));
        let y = tokens.iter().find(|token| token.value == "y").expect("y");
        assert_eq!((y.line, y.column), (2, 5));
    }

    #[test]
    fn reports_unclosed_constructs() {
        assert_eq!(tokenize("{# open").1.len(), 1);
        assert_eq!(
            tokenize("{{ héllo }}").1[0].message,
            "Unexpected character 'é' in template"
        );
        assert_eq!(
            tokenize("{{ a\n{% set b = 1 %}").1[0].message,
            "Missing closing '}}' for variable"
        );
        assert_eq!(
            tokenize("{{- a }}").1[0].message,
            "Unexpected character '-' in template"
        );
    }

    #[test]
    fn selectors_read_up_to_the_delimiter() {
        let (tokens, errors) = tokenize(r#"{{ selector:div[data-x="a|b"] > p | f }}"#);
        assert!(errors.is_empty());
        assert_eq!(tokens[1].value, r#"selector:div[data-x="a|b"] > p"#);
        assert_eq!(tokens[2].kind, TokenKind::Pipe);
    }
}
