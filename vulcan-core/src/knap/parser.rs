//! Knap's parser, a port of upstream's `src/parser.ts` at
//! [`super::REVIEWED_COMMIT`]: the precedence of `docs/design/knap.md` §4.5,
//! filter argument forms of §4.8, the standalone-tag trimming of §4.11, and
//! error recovery that reports several parse errors at once (§4.12). Every
//! node and expression keeps its 1-based line and UTF-16 column.

use std::sync::Arc;

use super::limits::{Limits, LIMIT_EXCEEDED_MAX_DEPTH};
use super::tokenizer::{tokenize, Token, TokenKind};
use super::ErrorCode;

#[derive(Clone, Debug)]
pub(crate) enum Node {
    Text {
        value: String,
    },
    Variable {
        expression: Expr,
        line: u32,
        column: u32,
    },
    If {
        condition: Expr,
        consequent: Vec<Node>,
        elseifs: Vec<(Expr, Vec<Node>)>,
        alternate: Option<Vec<Node>>,
        trim_right: bool,
        line: u32,
        column: u32,
    },
    For {
        iterator: String,
        iterable: Expr,
        body: Vec<Node>,
        trim_right: bool,
        line: u32,
        column: u32,
    },
    Set {
        variable: String,
        value: Expr,
        trim_right: bool,
        line: u32,
        column: u32,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct Expr {
    pub kind: ExprKind,
    pub line: u32,
    pub column: u32,
}

/// Drops an expression tree without recursion, so even a tree far deeper
/// than any accepted template cannot overflow the stack when discarded.
impl Drop for Expr {
    fn drop(&mut self) {
        fn take_children(kind: &mut ExprKind, pending: &mut Vec<Expr>) {
            let placeholder = ExprKind::Literal {
                value: Literal::Null,
                unquoted: None,
            };
            match std::mem::replace(kind, placeholder) {
                ExprKind::Binary { left, right, .. } => {
                    pending.push(*left);
                    pending.push(*right);
                }
                ExprKind::Not(inner) | ExprKind::Group(inner) => pending.push(*inner),
                ExprKind::Filter { value, args, .. } => {
                    pending.push(*value);
                    pending.extend(args);
                }
                ExprKind::Member { object, property } => {
                    pending.push(*object);
                    pending.push(*property);
                }
                ExprKind::Literal { .. } | ExprKind::Identifier { .. } => {}
            }
        }
        if matches!(
            self.kind,
            ExprKind::Literal { .. } | ExprKind::Identifier { .. }
        ) {
            return;
        }
        let mut pending = Vec::new();
        take_children(&mut self.kind, &mut pending);
        while let Some(mut expression) = pending.pop() {
            take_children(&mut expression.kind, &mut pending);
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Literal {
    String(Arc<str>),
    Number(f64),
    Bool(bool),
    Null,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinaryOp {
    Nullish,
    Or,
    And,
    Eq,
    NotEq,
    Greater,
    Less,
    GreaterEq,
    LessEq,
    Contains,
}

impl BinaryOp {
    fn symbol(self) -> &'static str {
        match self {
            BinaryOp::Nullish => "??",
            BinaryOp::Or => "or",
            BinaryOp::And => "and",
            BinaryOp::Eq => "==",
            BinaryOp::NotEq => "!=",
            BinaryOp::Greater => ">",
            BinaryOp::Less => "<",
            BinaryOp::GreaterEq => ">=",
            BinaryOp::LessEq => "<=",
            BinaryOp::Contains => "contains",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum ExprKind {
    Literal {
        value: Literal,
        /// The decoded string of a quoted filter argument, before upstream
        /// adds quotes for its legacy parameter string.
        unquoted: Option<String>,
    },
    Identifier {
        name: String,
        /// Pre-split dotted segments, when the name has a dot.
        path: Option<Vec<String>>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Not(Box<Expr>),
    Filter {
        value: Box<Expr>,
        name: String,
        args: Vec<Expr>,
    },
    Group(Box<Expr>),
    Member {
        object: Box<Expr>,
        property: Box<Expr>,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct ParseError {
    pub code: ErrorCode,
    pub message: String,
    pub line: u32,
    pub column: u32,
}

pub(crate) struct Parsed {
    pub ast: Vec<Node>,
    pub errors: Vec<ParseError>,
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    errors: Vec<ParseError>,
    depth: u32,
    max_depth: u32,
    limit_exceeded: bool,
}

fn literal(value: Literal, line: u32, column: u32) -> Expr {
    Expr {
        kind: ExprKind::Literal {
            value,
            unquoted: None,
        },
        line,
        column,
    }
}

fn string_literal(value: String, line: u32, column: u32) -> Expr {
    literal(Literal::String(value.into()), line, column)
}

/// Parses a template under `limits` (template length and nesting depth). A
/// limit violation replaces every other parse error.
pub(crate) fn parse(input: &str, limits: &Limits) -> Parsed {
    let limit_failure = |message: String| Parsed {
        ast: Vec::new(),
        errors: vec![ParseError {
            code: ErrorCode::LimitExceeded,
            message,
            line: 1,
            column: 1,
        }],
    };
    if let Err(message) = limits.validate() {
        return limit_failure(message);
    }
    if super::value::utf16_len(input) > limits.max_template_length {
        return limit_failure("Template exceeded maxTemplateLength".to_owned());
    }
    let (tokens, tokenizer_errors) = tokenize(input);
    let mut parser = Parser {
        tokens: join_leading_identifiers(tokens),
        pos: 0,
        errors: tokenizer_errors
            .into_iter()
            .map(|error| ParseError {
                code: ErrorCode::ParseError,
                message: error.message,
                line: error.line,
                column: error.column,
            })
            .collect(),
        depth: 0,
        max_depth: limits.max_depth,
        limit_exceeded: false,
    };
    let mut ast = Vec::new();
    while !parser.at_end() && !parser.limit_exceeded {
        if let Some(node) = parser.node() {
            ast.push(node);
        }
    }
    if parser.limit_exceeded || ast_depth(&ast) > limits.max_depth as usize {
        return limit_failure(LIMIT_EXCEEDED_MAX_DEPTH.to_owned());
    }
    Parsed {
        ast,
        errors: parser.errors,
    }
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn peek_kind(&self) -> TokenKind {
        self.peek().kind
    }

    fn check(&self, kind: TokenKind) -> bool {
        self.peek_kind() == kind
    }

    fn at_end(&self) -> bool {
        self.check(TokenKind::Eof)
    }

    fn advance(&mut self) -> Token {
        let token = self.peek().clone();
        if !self.at_end() {
            self.pos += 1;
        }
        token
    }

    fn error(&mut self, message: impl Into<String>, line: u32, column: u32) {
        self.errors.push(ParseError {
            code: ErrorCode::ParseError,
            message: message.into(),
            line,
            column,
        });
    }

    fn error_here(&mut self, message: impl Into<String>) {
        let (line, column) = (self.peek().line, self.peek().column);
        self.error(message, line, column);
    }

    /// Runs `parse` one nesting level deeper, or records a depth violation
    /// and returns `None` without recursing.
    fn with_depth<T>(&mut self, parse: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        self.depth += 1;
        let result = if self.depth > self.max_depth {
            self.limit_exceeded = true;
            None
        } else {
            parse(self)
        };
        self.depth -= 1;
        result
    }

    /// Counts `added` more links of a left-deep chain (`??`, `|`, `or`,
    /// `and`, `.name`, `[expr]`), which nest without recursing. A chain longer
    /// than `max_depth` would fail the depth check anyway, so parsing stops
    /// there instead of building (and later dropping) an unbounded tree.
    fn chain_link(&mut self, links: &mut usize, added: usize) -> bool {
        *links += added;
        if *links > self.max_depth as usize {
            self.limit_exceeded = true;
            return false;
        }
        true
    }

    fn check_tag_keyword(&self, keywords: &[TokenKind]) -> bool {
        self.check(TokenKind::TagStart)
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|token| keywords.contains(&token.kind))
    }

    fn consume_tag_start(&mut self) {
        if self.check(TokenKind::TagStart) {
            self.advance();
        }
    }

    fn consume_tag_end(&mut self) {
        if self.check(TokenKind::TagEnd) {
            self.advance();
        } else {
            self.error_here("Missing closing %}");
        }
    }

    fn skip_to(&mut self, end: TokenKind) {
        while !self.at_end() && !self.check(end) {
            self.advance();
        }
        if self.check(end) {
            self.advance();
        }
    }

    fn node(&mut self) -> Option<Node> {
        match self.peek_kind() {
            TokenKind::Text => Some(self.text()),
            TokenKind::VariableStart => self.variable(),
            TokenKind::TagStart => self.tag(),
            TokenKind::Eof => {
                self.advance();
                None
            }
            _ => {
                let token = self.advance();
                self.error(
                    format!("Unexpected \"{}\" in template", token.value),
                    token.line,
                    token.column,
                );
                None
            }
        }
    }

    fn text(&mut self) -> Node {
        // Comments split text tokens without splitting the rendered text;
        // whitespace control sees the joined span.
        let mut value = self.advance().value;
        while self.check(TokenKind::Text) {
            value.push_str(&self.advance().value);
        }
        Node::Text { value }
    }

    fn variable(&mut self) -> Option<Node> {
        let start = self.advance();
        let Some(expression) = self.expression() else {
            self.error(
                "Empty variable - add a variable name between {{ and }}",
                start.line,
                start.column,
            );
            self.skip_to(TokenKind::VariableEnd);
            return None;
        };
        if self.check(TokenKind::VariableEnd) {
            self.advance();
        } else {
            self.error_here("Missing closing }}");
        }
        Some(Node::Variable {
            expression,
            line: start.line,
            column: start.column,
        })
    }

    fn tag(&mut self) -> Option<Node> {
        let start = self.advance();
        let keyword = self.peek().clone();
        match keyword.kind {
            TokenKind::If => self.if_statement(&start),
            TokenKind::For => self.for_statement(&start),
            TokenKind::Set => self.set_statement(&start),
            TokenKind::Else | TokenKind::ElseIf | TokenKind::EndIf | TokenKind::EndFor => {
                self.error(
                    format!(
                        "Unexpected {{% {} %}} - no matching opening tag",
                        keyword.value
                    ),
                    keyword.line,
                    keyword.column,
                );
                self.skip_to(TokenKind::TagEnd);
                None
            }
            _ => {
                self.error(
                    format!("Unknown tag: {{% {} %}}", keyword.value),
                    keyword.line,
                    keyword.column,
                );
                self.skip_to(TokenKind::TagEnd);
                None
            }
        }
    }

    /// Consumes the opening tag's `%}`, reporting `missing` when absent.
    /// Returns whether the tag trims the output after it.
    fn opening_tag_end(&mut self, missing: &str) -> bool {
        if self.check(TokenKind::TagEnd) {
            self.advance();
            true
        } else {
            self.error_here(missing);
            false
        }
    }

    fn if_statement(&mut self, start: &Token) -> Option<Node> {
        self.advance();
        let Some(condition) = self.expression() else {
            self.error("{% if %} requires a condition", start.line, start.column);
            self.skip_to(TokenKind::TagEnd);
            return None;
        };
        let trim_right = self.opening_tag_end("Missing %} to close {% if %}");
        let branch_ends = [TokenKind::ElseIf, TokenKind::Else, TokenKind::EndIf];
        let consequent = self.body(&branch_ends, true);
        let mut elseifs = Vec::new();
        while self.check_tag_keyword(&[TokenKind::ElseIf]) {
            self.consume_tag_start();
            self.advance();
            let Some(condition) = self.expression() else {
                self.error_here("{% elseif %} requires a condition");
                self.skip_to(TokenKind::TagEnd);
                continue;
            };
            self.consume_tag_end();
            let body = self.body(&branch_ends, true);
            elseifs.push((condition, body));
        }
        let mut alternate = None;
        if self.check_tag_keyword(&[TokenKind::Else]) {
            self.consume_tag_start();
            self.advance();
            self.consume_tag_end();
            alternate = Some(self.body(&[TokenKind::EndIf], true));
        }
        if self.check_tag_keyword(&[TokenKind::EndIf]) {
            self.consume_tag_start();
            self.advance();
            self.consume_tag_end();
        } else {
            self.error_here("Missing {% endif %} to close {% if %}");
        }
        Some(Node::If {
            condition,
            consequent,
            elseifs,
            alternate,
            trim_right,
            line: start.line,
            column: start.column,
        })
    }

    fn for_statement(&mut self, start: &Token) -> Option<Node> {
        self.advance();
        if !self.check(TokenKind::Identifier) {
            self.error_here("{% for %} requires a variable name, e.g. {% for item in items %}");
            self.skip_to(TokenKind::TagEnd);
            return None;
        }
        let iterator = self.advance().value;
        if !self.check(TokenKind::In) {
            self.error_here("{% for %} requires \"in\" keyword, e.g. {% for item in items %}");
            self.skip_to(TokenKind::TagEnd);
            return None;
        }
        self.advance();
        let Some(iterable) = self.expression() else {
            self.error_here("{% for %} requires something to loop over after \"in\"");
            self.skip_to(TokenKind::TagEnd);
            return None;
        };
        let trim_right = self.opening_tag_end("Missing %} to close {% for %}");
        let body = self.body(&[TokenKind::EndFor], false);
        if self.check_tag_keyword(&[TokenKind::EndFor]) {
            self.consume_tag_start();
            self.advance();
            self.consume_tag_end();
        } else {
            self.error_here("Missing {% endfor %} to close {% for %}");
        }
        Some(Node::For {
            iterator,
            iterable,
            body,
            trim_right,
            line: start.line,
            column: start.column,
        })
    }

    fn set_statement(&mut self, start: &Token) -> Option<Node> {
        self.advance();
        if !self.check(TokenKind::Identifier) {
            self.error_here("{% set %} requires a variable name, e.g. {% set name = value %}");
            self.skip_to(TokenKind::TagEnd);
            return None;
        }
        let variable = self.advance().value;
        if !self.check(TokenKind::Assign) {
            self.error_here("{% set %} requires \"=\" after variable name");
            self.skip_to(TokenKind::TagEnd);
            return None;
        }
        self.advance();
        let Some(value) = self.expression() else {
            self.error_here("{% set %} requires a value after \"=\"");
            self.skip_to(TokenKind::TagEnd);
            return None;
        };
        let trim_right = self.opening_tag_end("Missing %} to close {% set %}");
        Some(Node::Set {
            variable,
            value,
            trim_right,
            line: start.line,
            column: start.column,
        })
    }

    fn body(&mut self, stop: &[TokenKind], trim_closing_line: bool) -> Vec<Node> {
        self.with_depth(|parser| Some(parser.body_inner(stop, trim_closing_line)))
            .unwrap_or_default()
    }

    fn body_inner(&mut self, stop: &[TokenKind], trim_closing_line: bool) -> Vec<Node> {
        let mut nodes = Vec::new();
        while !self.at_end() && !self.limit_exceeded {
            if self.check_tag_keyword(stop) {
                if trim_closing_line {
                    // Remove only the source line break before a standalone
                    // branch or closing tag, so a tag-per-line `if` leaves no
                    // blank lines without eating generated ones.
                    let mut end = self.pos;
                    while end < self.tokens.len() && self.tokens[end].kind != TokenKind::TagEnd {
                        end += 1;
                    }
                    let standalone = self.tokens.get(end + 1).is_some_and(|after| {
                        after.kind == TokenKind::Eof
                            || (after.kind == TokenKind::Text && starts_with_line_end(&after.value))
                    });
                    if standalone {
                        if let Some(Node::Text { value }) = nodes.last_mut() {
                            trim_trailing_line_break(value);
                        }
                    }
                }
                break;
            }
            if let Some(node) = self.node() {
                nodes.push(node);
            }
        }
        nodes
    }

    fn expression(&mut self) -> Option<Expr> {
        let mut left = self.filter_expression()?;
        let mut links = 0;
        while self.check(TokenKind::Nullish) && self.chain_link(&mut links, 1) {
            let op = self.advance();
            let Some(right) = self.filter_expression() else {
                self.error("Missing fallback value after ??", op.line, op.column);
                break;
            };
            left = binary(BinaryOp::Nullish, left, right, &op);
        }
        Some(left)
    }

    fn filter_expression(&mut self) -> Option<Expr> {
        let mut left = self.or_expression()?;
        let mut links = 0;
        while self.check(TokenKind::Pipe) && self.chain_link(&mut links, 1) {
            self.advance();
            if !self.check(TokenKind::Identifier) {
                self.error_here("Missing filter name after |");
                break;
            }
            let name = self.advance();
            let mut args = Vec::new();
            if self.check(TokenKind::Colon) {
                self.advance();
                if self.check(TokenKind::LParen) {
                    self.advance();
                    while !self.check(TokenKind::RParen) && !self.at_end() {
                        let Some(arg) = self.or_expression() else {
                            break;
                        };
                        args.push(self.chain_string_pairs(arg));
                        if self.check(TokenKind::Comma) {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    if self.check(TokenKind::RParen) {
                        self.advance();
                    }
                } else {
                    if let Some(arg) = self.filter_argument() {
                        args.push(arg);
                    }
                    while self.check(TokenKind::Comma) {
                        self.advance();
                        if let Some(arg) = self.filter_argument() {
                            args.push(arg);
                        }
                    }
                }
            }
            left = Expr {
                kind: ExprKind::Filter {
                    value: Box::new(left),
                    name: name.value,
                    args,
                },
                line: name.line,
                column: name.column,
            };
        }
        Some(left)
    }

    /// Inside parentheses, `"a":"b"` is one argument.
    fn chain_string_pairs(&mut self, arg: Expr) -> Expr {
        let ExprKind::Literal {
            value: Literal::String(first),
            ..
        } = &arg.kind
        else {
            return arg;
        };
        if !self.check(TokenKind::Colon) {
            return arg;
        }
        let mut combined = format!("\"{first}\"");
        while self.check(TokenKind::Colon) {
            self.advance();
            match &self.or_expression() {
                Some(Expr {
                    kind:
                        ExprKind::Literal {
                            value: Literal::String(next),
                            ..
                        },
                    ..
                }) => {
                    combined.push_str(":\"");
                    combined.push_str(next);
                    combined.push('"');
                }
                _ => break,
            }
        }
        string_literal(combined, arg.line, arg.column)
    }

    /// A bracket class such as `[0-9]`, kept as literal text.
    fn bracket_class(&mut self, start: &Token) -> Expr {
        let mut value = String::new();
        let mut depth = 0_i32;
        while !self.at_end() {
            let token = self.peek().clone();
            match token.kind {
                TokenKind::LBracket => depth += 1,
                TokenKind::RBracket => {
                    depth -= 1;
                    if depth == 0 {
                        value.push_str(&token.value);
                        self.advance();
                        break;
                    }
                }
                _ => {}
            }
            if depth == 0
                && matches!(
                    token.kind,
                    TokenKind::Pipe | TokenKind::VariableEnd | TokenKind::Comma
                )
            {
                break;
            }
            value.push_str(&token.value);
            self.advance();
        }
        string_literal(value, start.line, start.column)
    }

    /// An arrow expression such as `item => item.name`, kept as literal text
    /// up to the next pipe or closing delimiter.
    fn arrow_argument(&mut self, start: &Token) -> Option<Expr> {
        let saved = self.pos;
        let identifier = self.advance();
        if self.check(TokenKind::Arrow) {
            let mut value = format!("{} {} ", identifier.value, self.advance().value);
            let (mut braces, mut parens) = (0_i32, 0_i32);
            while !self.at_end() {
                let token = self.peek().clone();
                if braces == 0
                    && parens == 0
                    && matches!(
                        token.kind,
                        TokenKind::Pipe | TokenKind::VariableEnd | TokenKind::TagEnd
                    )
                {
                    break;
                }
                match token.kind {
                    TokenKind::LBrace => braces += 1,
                    TokenKind::LParen => parens += 1,
                    TokenKind::RBrace | TokenKind::RParen => {
                        if token.kind == TokenKind::RBrace {
                            braces -= 1;
                        } else {
                            parens -= 1;
                        }
                        if braces < 0 || parens < 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                if token.kind == TokenKind::String {
                    value.push('"');
                    value.push_str(&token.value);
                    value.push('"');
                } else {
                    value.push_str(&token.value);
                }
                self.advance();
            }
            let value = value.trim().to_owned();
            return Some(string_literal(value, start.line, start.column));
        }
        self.pos = saved;
        None
    }

    /// `"old":"new"`: a quoted string followed by `:` and more quoted
    /// strings is one argument.
    fn chained_strings(&mut self, first: &Expr, text: &str) -> Expr {
        let mut combined = format!("\"{text}\"");
        let mut pair = false;
        while self.check(TokenKind::Colon) {
            let saved = self.pos;
            self.advance();
            if self.check(TokenKind::String) {
                if let Some(Expr {
                    kind:
                        ExprKind::Literal {
                            value: Literal::String(next),
                            ..
                        },
                    ..
                }) = &self.primary()
                {
                    combined.push_str(":\"");
                    combined.push_str(next);
                    combined.push('"');
                    pair = true;
                }
            } else {
                self.pos = saved;
                break;
            }
        }
        Expr {
            kind: ExprKind::Literal {
                value: Literal::String(combined.into()),
                unquoted: (!pair).then(|| text.to_owned()),
            },
            line: first.line,
            column: first.column,
        }
    }

    /// One unparenthesized filter argument, with upstream's literal forms:
    /// `/` and `*`, bracket classes, arrow expressions, chained quoted
    /// strings, `n+3`, `2n`, and colon ranges.
    fn filter_argument(&mut self) -> Option<Expr> {
        let start = self.peek().clone();
        if self.check(TokenKind::Slash) || self.check(TokenKind::Star) {
            let token = self.advance();
            return Some(string_literal(token.value, token.line, token.column));
        }
        if self.check(TokenKind::LBracket) {
            return Some(self.bracket_class(&start));
        }
        if self.check(TokenKind::Identifier) {
            if let Some(arrow) = self.arrow_argument(&start) {
                return Some(arrow);
            }
        }

        let first = self.primary()?;
        if start.kind == TokenKind::String {
            if let ExprKind::Literal {
                value: Literal::String(text),
                ..
            } = &first.kind
            {
                return Some(self.chained_strings(&first, text));
            }
        }
        if let ExprKind::Identifier { name, .. } = &first.kind {
            if self.check(TokenKind::Plus) {
                let saved = self.pos;
                self.advance();
                if self.check(TokenKind::Number) {
                    let number = self.advance();
                    let combined = format!("{name}+{}", number.value);
                    return Some(string_literal(combined, first.line, first.column));
                }
                self.pos = saved;
            }
        }
        if let ExprKind::Literal {
            value: Literal::Number(number),
            ..
        } = &first.kind
        {
            if start.kind == TokenKind::Number && self.check(TokenKind::Identifier) {
                let identifier = self.peek().value.clone();
                if identifier.len() == 1
                    && identifier.chars().all(|char| char.is_ascii_alphabetic())
                {
                    self.advance();
                    let combined = format!("{}{identifier}", super::value::format_number(*number));
                    return Some(string_literal(combined, first.line, first.column));
                }
            }
        }
        if !self.check(TokenKind::Colon) {
            return Some(first);
        }
        let mut value = match &first.kind {
            ExprKind::Literal { value, .. } => literal_text(value),
            ExprKind::Identifier { name, .. } => name.clone(),
            _ => return Some(first),
        };
        while self.check(TokenKind::Colon) && !self.at_end() {
            self.advance();
            value.push(':');
            let Some(next) = self.primary() else {
                break;
            };
            match &next.kind {
                ExprKind::Literal { value: literal, .. } => value.push_str(&literal_text(literal)),
                ExprKind::Identifier { name, .. } => value.push_str(name),
                _ => {}
            }
        }
        Some(string_literal(value, start.line, start.column))
    }

    fn or_expression(&mut self) -> Option<Expr> {
        self.with_depth(|parser| {
            let mut left = parser.and_expression()?;
            let mut links = 0;
            while parser.check(TokenKind::Or) && parser.chain_link(&mut links, 1) {
                let op = parser.advance();
                let Some(right) = parser.and_expression() else {
                    parser.error("Missing value after \"or\"", op.line, op.column);
                    break;
                };
                left = binary(BinaryOp::Or, left, right, &op);
            }
            Some(left)
        })
    }

    fn and_expression(&mut self) -> Option<Expr> {
        let mut left = self.not_expression()?;
        let mut links = 0;
        while self.check(TokenKind::And) && self.chain_link(&mut links, 1) {
            let op = self.advance();
            let Some(right) = self.not_expression() else {
                self.error("Missing value after \"and\"", op.line, op.column);
                break;
            };
            left = binary(BinaryOp::And, left, right, &op);
        }
        Some(left)
    }

    fn not_expression(&mut self) -> Option<Expr> {
        self.with_depth(|parser| {
            if !parser.check(TokenKind::Not) {
                return parser.comparison();
            }
            let op = parser.advance();
            let Some(argument) = parser.not_expression() else {
                parser.error("Missing value after \"not\"", op.line, op.column);
                return None;
            };
            Some(Expr {
                kind: ExprKind::Not(Box::new(argument)),
                line: op.line,
                column: op.column,
            })
        })
    }

    fn comparison(&mut self) -> Option<Expr> {
        let left = self.postfix()?;
        let op = match self.peek_kind() {
            TokenKind::Eq => BinaryOp::Eq,
            TokenKind::NotEq => BinaryOp::NotEq,
            TokenKind::Greater => BinaryOp::Greater,
            TokenKind::Less => BinaryOp::Less,
            TokenKind::GreaterEq => BinaryOp::GreaterEq,
            TokenKind::LessEq => BinaryOp::LessEq,
            TokenKind::Contains => BinaryOp::Contains,
            _ => return Some(left),
        };
        let token = self.advance();
        let Some(right) = self.postfix() else {
            self.error(
                format!("Missing value after \"{}\"", token.value),
                token.line,
                token.column,
            );
            return Some(left);
        };
        Some(binary(op, left, right, &token))
    }

    fn postfix(&mut self) -> Option<Expr> {
        let mut left = self.primary()?;
        let mut links = 0;
        while (self.check(TokenKind::LBracket) || self.check(TokenKind::Dot))
            && self.chain_link(&mut links, 1)
        {
            if self.check(TokenKind::Dot) {
                let dot = self.advance();
                let property = self.peek().clone();
                let parts: Vec<&str> = property.value.split('.').collect();
                if property.kind == TokenKind::String
                    || !parts.iter().all(|part| is_property_name(part))
                {
                    self.error("Expected a property name after .", dot.line, dot.column);
                    break;
                }
                // The first segment was counted with the loop.
                if !self.chain_link(&mut links, parts.len() - 1) {
                    break;
                }
                self.advance();
                let mut column = property.column;
                for part in parts {
                    left = Expr {
                        kind: ExprKind::Member {
                            object: Box::new(left),
                            property: Box::new(string_literal(
                                part.to_owned(),
                                property.line,
                                column,
                            )),
                        },
                        line: property.line,
                        column,
                    };
                    column += u32::try_from(part.len())
                        .unwrap_or(u32::MAX)
                        .saturating_add(1);
                }
                continue;
            }
            let bracket = self.advance();
            let Some(property) = self.or_expression() else {
                self.error(
                    "Empty brackets [] - add an index or key",
                    bracket.line,
                    bracket.column,
                );
                break;
            };
            if self.check(TokenKind::RBracket) {
                self.advance();
            } else {
                self.error_here("Missing closing ]");
            }
            left = Expr {
                kind: ExprKind::Member {
                    object: Box::new(left),
                    property: Box::new(property),
                },
                line: bracket.line,
                column: bracket.column,
            };
        }
        Some(left)
    }

    fn primary(&mut self) -> Option<Expr> {
        let token = self.peek().clone();
        match token.kind {
            TokenKind::LParen => {
                self.advance();
                let Some(expression) = self.or_expression() else {
                    self.error(
                        "Empty parentheses () - add an expression",
                        token.line,
                        token.column,
                    );
                    return None;
                };
                if self.check(TokenKind::RParen) {
                    self.advance();
                } else {
                    self.error_here("Missing closing )");
                }
                Some(Expr {
                    kind: ExprKind::Group(Box::new(expression)),
                    line: token.line,
                    column: token.column,
                })
            }
            TokenKind::String => {
                self.advance();
                Some(string_literal(token.value, token.line, token.column))
            }
            TokenKind::Number => {
                self.advance();
                Some(literal(
                    Literal::Number(parse_float(&token.value)),
                    token.line,
                    token.column,
                ))
            }
            TokenKind::Boolean => {
                self.advance();
                let value = token.value.eq_ignore_ascii_case("true");
                Some(literal(Literal::Bool(value), token.line, token.column))
            }
            TokenKind::Null => {
                self.advance();
                Some(literal(Literal::Null, token.line, token.column))
            }
            TokenKind::Identifier => {
                self.advance();
                let mut name = token.value;
                // Prefixed names (`schema:@Article.author[*].name`,
                // `meta:property:og:title`) absorb what follows the colon.
                if self.check(TokenKind::Colon) {
                    self.advance();
                    name.push(':');
                    while matches!(
                        self.peek_kind(),
                        TokenKind::Identifier
                            | TokenKind::Dot
                            | TokenKind::Colon
                            | TokenKind::LBracket
                            | TokenKind::RBracket
                            | TokenKind::Number
                            | TokenKind::String
                            | TokenKind::Star
                    ) {
                        name.push_str(&self.advance().value);
                    }
                }
                let path = name
                    .contains('.')
                    .then(|| name.split('.').map(str::to_owned).collect());
                Some(Expr {
                    kind: ExprKind::Identifier { name, path },
                    line: token.line,
                    column: token.column,
                })
            }
            _ => None,
        }
    }
}

/// `{{ First name | upper }}`: in a print tag, a run of leading identifiers
/// is one name joined by spaces. Upstream rewrites its token array in place
/// for each tag; one pass over the tokens here keeps parsing linear.
fn join_leading_identifiers(tokens: Vec<Token>) -> Vec<Token> {
    let mut joined: Vec<Token> = Vec::with_capacity(tokens.len());
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        let after_start = token.kind == TokenKind::VariableStart;
        joined.push(token);
        if !after_start {
            continue;
        }
        let Some(mut first) = tokens.next_if(|token| token.kind == TokenKind::Identifier) else {
            continue;
        };
        while let Some(next) = tokens.next_if(|token| token.kind == TokenKind::Identifier) {
            first.value.push(' ');
            first.value.push_str(&next.value);
        }
        joined.push(first);
    }
    joined
}

fn binary(op: BinaryOp, left: Expr, right: Expr, token: &Token) -> Expr {
    Expr {
        kind: ExprKind::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        },
        line: token.line,
        column: token.column,
    }
}

fn is_property_name(part: &str) -> bool {
    let mut chars = part.chars();
    chars
        .next()
        .is_some_and(|char| char.is_ascii_alphabetic() || char == '_' || char == '@')
        && chars.all(|char| char.is_ascii_alphanumeric() || matches!(char, '_' | '@' | '-'))
}

/// `parseFloat` of a number token (`-`, digits, optional fraction).
fn parse_float(text: &str) -> f64 {
    let trimmed = text.strip_suffix('.').unwrap_or(text);
    trimmed.parse().unwrap_or(f64::NAN)
}

/// `String(literal.value)`.
fn literal_text(value: &Literal) -> String {
    match value {
        Literal::String(text) => text.to_string(),
        Literal::Number(number) => super::value::format_number(*number),
        Literal::Bool(value) => value.to_string(),
        Literal::Null => "null".to_owned(),
    }
}

/// `/^[\t ]*(?:\r?\n|$)/`.
fn starts_with_line_end(text: &str) -> bool {
    let rest = text.trim_start_matches([' ', '\t']);
    rest.is_empty() || rest.starts_with('\n') || rest.starts_with("\r\n")
}

/// `value.replace(/\r?\n[\t ]*$/, '')`.
fn trim_trailing_line_break(value: &mut String) {
    let without_spaces = value.trim_end_matches([' ', '\t']).len();
    if value[..without_spaces].ends_with('\n') {
        let mut end = without_spaces - 1;
        if value[..end].ends_with('\r') {
            end -= 1;
        }
        value.truncate(end);
    }
}

/// `/^\/(.+)\/([gimsuy]*)$/`: a string that reads as a regular expression
/// literal, split into pattern and flags.
pub(crate) fn regex_literal(text: &str) -> Option<(&str, &str)> {
    let body = text.strip_prefix('/')?;
    // The greedy pattern ends at the slash before the longest run of flags.
    let split = body.trim_end_matches(['g', 'i', 'm', 's', 'u', 'y']).len();
    let pattern = body[..split].strip_suffix('/')?;
    let line_terminator = pattern
        .chars()
        .any(|char| matches!(char, '\n' | '\r' | '\u{2028}' | '\u{2029}'));
    (!pattern.is_empty() && !line_terminator).then(|| (pattern, &body[split..]))
}

/// Whether an argument is a literal (possibly parenthesized), so its filter
/// parameters can be validated before rendering.
pub(crate) fn is_literal_argument(expression: &Expr) -> bool {
    match &expression.kind {
        ExprKind::Literal { .. } => true,
        ExprKind::Group(inner) => is_literal_argument(inner),
        _ => false,
    }
}

/// Upstream's `expressionToString`, which validation uses to rebuild the
/// parameter string of literal arguments.
pub(crate) fn expression_to_string(expression: &Expr) -> String {
    match &expression.kind {
        ExprKind::Literal {
            value: Literal::String(text),
            ..
        } => super::filters::quote_parameter(text),
        ExprKind::Literal { value, .. } => literal_text(value),
        ExprKind::Identifier { name, .. } => name.clone(),
        ExprKind::Filter { value, name, args } => {
            let base = expression_to_string(value);
            let args: Vec<String> = args.iter().map(expression_to_string).collect();
            if args.is_empty() {
                format!("{base}|{name}")
            } else {
                format!("{base}|{name}:{}", args.join(":"))
            }
        }
        ExprKind::Binary { op, left, right } => format!(
            "{} {} {}",
            expression_to_string(left),
            op.symbol(),
            expression_to_string(right)
        ),
        ExprKind::Not(argument) => format!("not {}", expression_to_string(argument)),
        ExprKind::Group(inner) => format!("({})", expression_to_string(inner)),
        ExprKind::Member { object, property } => format!(
            "{}.{}",
            expression_to_string(object),
            expression_to_string(property)
        ),
    }
}

/// The nesting depth upstream's parser checks after parsing: every AST
/// object one level below its parent, arrays adding no level.
fn ast_depth(ast: &[Node]) -> usize {
    enum Item<'a> {
        Node(&'a Node),
        Expr(&'a Expr),
        Branch(&'a Expr, &'a [Node]),
    }
    let mut pending: Vec<(Item<'_>, usize)> =
        ast.iter().map(|node| (Item::Node(node), 0)).collect();
    let mut deepest = 0;
    while let Some((item, depth)) = pending.pop() {
        deepest = deepest.max(depth);
        let child = depth + 1;
        match item {
            Item::Node(node) => match node {
                Node::Text { .. } => {}
                Node::Variable { expression, .. } => pending.push((Item::Expr(expression), child)),
                Node::If {
                    condition,
                    consequent,
                    elseifs,
                    alternate,
                    ..
                } => {
                    pending.push((Item::Expr(condition), child));
                    pending.extend(consequent.iter().map(|node| (Item::Node(node), child)));
                    pending.extend(
                        elseifs
                            .iter()
                            .map(|(condition, body)| (Item::Branch(condition, body), child)),
                    );
                    if let Some(alternate) = alternate {
                        pending.extend(alternate.iter().map(|node| (Item::Node(node), child)));
                    }
                }
                Node::For { iterable, body, .. } => {
                    pending.push((Item::Expr(iterable), child));
                    pending.extend(body.iter().map(|node| (Item::Node(node), child)));
                }
                Node::Set { value, .. } => pending.push((Item::Expr(value), child)),
            },
            Item::Branch(condition, body) => {
                pending.push((Item::Expr(condition), child));
                pending.extend(body.iter().map(|node| (Item::Node(node), child)));
            }
            Item::Expr(expression) => match &expression.kind {
                ExprKind::Literal { .. } | ExprKind::Identifier { .. } => {}
                ExprKind::Binary { left, right, .. } => {
                    pending.push((Item::Expr(left), child));
                    pending.push((Item::Expr(right), child));
                }
                ExprKind::Not(inner) | ExprKind::Group(inner) => {
                    pending.push((Item::Expr(inner), child));
                }
                ExprKind::Filter { value, args, .. } => {
                    pending.push((Item::Expr(value), child));
                    pending.extend(args.iter().map(|arg| (Item::Expr(arg), child)));
                }
                ExprKind::Member { object, property } => {
                    pending.push((Item::Expr(object), child));
                    pending.push((Item::Expr(property), child));
                }
            },
        }
    }
    deepest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn errors(template: &str) -> Vec<String> {
        parse(template, &Limits::default())
            .errors
            .into_iter()
            .map(|error| error.message)
            .collect()
    }

    #[test]
    fn regex_literals_need_a_pattern_and_known_flags() {
        assert_eq!(regex_literal("/a+/gi"), Some(("a+", "gi")));
        assert_eq!(regex_literal("/a/b/"), Some(("a/b", "")));
        assert_eq!(regex_literal("//"), None);
        assert_eq!(regex_literal("/a/x"), None);
        assert_eq!(regex_literal("/a\n/"), None);
        assert_eq!(regex_literal("/g/g"), Some(("g", "g")));
    }

    #[test]
    fn comparisons_do_not_chain_and_groups_hold_no_filters() {
        assert!(!errors("{{ a == b == c }}").is_empty());
        assert!(!errors("{{ (a | upper) }}").is_empty());
        assert!(!errors("{{ 1 + 2 }}").is_empty());
        assert!(errors("{{ not a == b }}").is_empty());
    }

    #[test]
    fn recovers_to_report_several_errors() {
        let found = errors("{% endif %}{% if x %}");
        assert_eq!(
            found,
            [
                "Unexpected {% endif %} - no matching opening tag",
                "Missing {% endif %} to close {% if %}"
            ]
        );
    }

    #[test]
    fn filter_arguments_take_upstreams_literal_forms() {
        let parsed = parse(
            r#"{{ x | replace:"a":"b" | slice:7:10 | nth:2n | nth:n+3 | split:[0-9] | map:item => item.name | f:(1, "a":"b") }}"#,
            &Limits::default(),
        );
        assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
        let Node::Variable { expression, .. } = &parsed.ast[0] else {
            panic!("variable");
        };
        let mut chain = Vec::new();
        let mut current = expression;
        while let ExprKind::Filter { value, name, args } = &current.kind {
            chain.push((
                name.clone(),
                args.iter().map(expression_to_string).collect::<Vec<_>>(),
            ));
            current = value;
        }
        chain.reverse();
        assert_eq!(
            chain,
            [
                ("replace".to_owned(), vec![r#""a":"b""#.to_owned()]),
                ("slice".to_owned(), vec!["7:10".to_owned()]),
                ("nth".to_owned(), vec!["2n".to_owned()]),
                ("nth".to_owned(), vec!["n+3".to_owned()]),
                ("split".to_owned(), vec![r#""[0-9]""#.to_owned()]),
                ("map".to_owned(), vec!["item => item.name".to_owned()]),
                (
                    "f".to_owned(),
                    vec!["1".to_owned(), r#""a":"b""#.to_owned()]
                ),
            ]
        );
    }

    #[test]
    fn depth_limits_replace_other_errors() {
        let limits = Limits {
            max_depth: 3,
            ..Limits::default()
        };
        let parsed = parse(
            "{% if a %}{% if b %}{% if c %}x{% endif %}{% endif %}{% endif %}",
            &limits,
        );
        assert_eq!(parsed.errors.len(), 1);
        assert_eq!(parsed.errors[0].code, ErrorCode::LimitExceeded);
        let chained = format!("{{{{ x{} }}}}", " | f".repeat(5));
        assert_eq!(
            parse(&chained, &limits).errors[0].code,
            ErrorCode::LimitExceeded
        );
        assert!(parse("{{ x | f }}", &limits).errors.is_empty());
    }

    #[test]
    fn template_length_is_limited() {
        let limits = Limits {
            max_template_length: 4,
            ..Limits::default()
        };
        assert_eq!(parse("abcd", &limits).errors.len(), 0);
        assert_eq!(
            parse("abcde", &limits).errors[0].code,
            ErrorCode::LimitExceeded
        );
    }
}
