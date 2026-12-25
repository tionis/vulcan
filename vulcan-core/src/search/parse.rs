//! The search query grammar (`docs/specs/wiki-shell.md` §6), modelled on
//! Obsidian's search syntax.
//!
//! A query is a boolean expression over text (terms, phrases, regexes and
//! the text operators `content:`, `match-case:`, `ignore-case:`), scopes
//! (`line:`, `block:`, `section:`, `task:`, `task-todo:`, `task-done:`)
//! and note filters (`path:`, `file:`, `tag:`, `[prop]`, `[prop:value]`).
//! Filters are expression nodes like any other: `-path:x`, two `tag:`
//! filters, `(tag:a OR tag:b)` and a query of filters alone all mean what
//! they say. A site's scope is never part of the expression: it narrows
//! the notes after parsing.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

use crate::properties::{property_equals_source, property_expression_source};

/// Which text a term is matched against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TermField {
    /// Body, title, aliases and headings.
    Any,
    /// The body only (`content:`).
    Content,
}

#[derive(Debug, Clone)]
pub(crate) struct SearchTerm {
    pub text: String,
    pub quoted: bool,
    /// `match-case:` (`Some(true)`) or `ignore-case:` (`Some(false)`).
    pub case_override: Option<bool>,
    pub field: TermField,
    /// `word*`: words starting with the text.
    pub prefix: bool,
}

impl SearchTerm {
    pub(crate) fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            quoted: false,
            case_override: None,
            field: TermField::Any,
            prefix: false,
        }
    }
}

/// The unit of text a scope operator matches within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchScope {
    Line,
    Block,
    Section,
    Task,
    TaskTodo,
    TaskDone,
}

impl SearchScope {
    fn operator(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Block => "block",
            Self::Section => "section",
            Self::Task => "task",
            Self::TaskTodo => "task-todo",
            Self::TaskDone => "task-done",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SearchRegexTerm {
    pub pattern: String,
    pub regex: Regex,
}

/// A condition on a whole note, evaluated to a set of notes.
#[derive(Debug, Clone)]
pub(crate) enum NoteFilter {
    /// A case-insensitive substring of the vault path.
    Path(String),
    PathRegex(SearchRegexTerm),
    /// A case-insensitive substring of the file name.
    File(String),
    /// The document type: `note`, `canvas`, or `excalidraw`.
    Type(String),
    /// The tag or one nested under it, without `#`, case-insensitive.
    Tag(String),
    /// A property key the note has (`has:`, `property:`).
    Has(String),
    /// A bracket filter: `raw` as written, `expression` as a note filter.
    Property {
        raw: String,
        expression: String,
    },
    /// Notes with a section matching a text expression: an exclusion
    /// with nothing positive to rank is lifted to the note level.
    Text(Box<SearchExpr>),
}

#[derive(Debug, Clone)]
pub(crate) enum SearchExpr {
    Term(SearchTerm),
    Regex(SearchRegexTerm),
    Filter(NoteFilter),
    Scoped {
        scope: SearchScope,
        expression: Box<SearchExpr>,
    },
    And(Vec<SearchExpr>),
    Or(Vec<SearchExpr>),
    Not(Box<SearchExpr>),
}

/// A query that does not parse: what is wrong, where (character offsets
/// into the query, when known) and what to try instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchParseError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<usize>,
}

impl SearchParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            suggestions: Vec::new(),
            start: None,
            end: None,
        }
    }

    fn at(mut self, start: usize, end: usize) -> Self {
        self.start = Some(start);
        self.end = Some(end);
        self
    }

    fn suggest(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestions.push(suggestion.into());
        self
    }
}

impl std::fmt::Display for SearchParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SearchParseError {}

/// One operator of the grammar, as hints and completion show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SearchOperator {
    /// Stable name: the operator's prefix without `:`, or a syntax name.
    pub name: &'static str,
    /// What to insert to start using it.
    pub insert: &'static str,
    pub example: &'static str,
    pub description: &'static str,
    /// `text`, `filter`, `scope`, `case` or `syntax`.
    pub kind: &'static str,
    /// What the value completes from: `tag`, `folder`, `property`,
    /// `property_value` or `file`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completes: Option<&'static str>,
}

/// The operators the live backend supports fully, in hint order. `block:`
/// and the `has:`/`property:` aliases parse but are left out (see the
/// spec's gaps): hints and completion offer only what this lists.
pub const SEARCH_OPERATORS: &[SearchOperator] = &[
    op(
        "path",
        "path:",
        "path:wiki/Architecture",
        "Vault path contains the text",
        "filter",
        Some("folder"),
    ),
    op(
        "file",
        "file:",
        "file:roadmap",
        "File name contains the text",
        "filter",
        Some("file"),
    ),
    op(
        "type",
        "type:",
        "type:canvas",
        "Document type: `note`, `canvas`, or `excalidraw`",
        "filter",
        None,
    ),
    op(
        "tag",
        "tag:",
        "tag:#project",
        "Has the tag, or one nested under it",
        "filter",
        Some("tag"),
    ),
    op(
        "property",
        "[",
        "[status]",
        "Has the property",
        "filter",
        Some("property"),
    ),
    op(
        "property-value",
        "[",
        "[status:done]",
        "Property has the value (`OR` between values)",
        "filter",
        Some("property_value"),
    ),
    op(
        "content",
        "content:",
        "content:\"release notes\"",
        "Matches the body only, not titles or aliases",
        "text",
        None,
    ),
    op(
        "line",
        "line:",
        "line:(mix flour)",
        "All of it on one line",
        "scope",
        None,
    ),
    op(
        "section",
        "section:",
        "section:(dog cat)",
        "All of it under one heading",
        "scope",
        None,
    ),
    op(
        "task",
        "task:",
        "task:write",
        "A task line matches",
        "scope",
        None,
    ),
    op(
        "task-todo",
        "task-todo:",
        "task-todo:write",
        "An open task matches",
        "scope",
        None,
    ),
    op(
        "task-done",
        "task-done:",
        "task-done:ship",
        "A completed task matches",
        "scope",
        None,
    ),
    op(
        "match-case",
        "match-case:",
        "match-case:API",
        "Case-sensitive match",
        "case",
        None,
    ),
    op(
        "ignore-case",
        "ignore-case:",
        "ignore-case:api",
        "Case-insensitive match",
        "case",
        None,
    ),
    op(
        "phrase",
        "\"",
        "\"release notes\"",
        "The exact phrase",
        "syntax",
        None,
    ),
    op(
        "prefix",
        "*",
        "engi*",
        "Words starting with the text",
        "syntax",
        None,
    ),
    op(
        "exclude",
        "-",
        "-draft",
        "Leave out what matches",
        "syntax",
        None,
    ),
    op(
        "or",
        "OR ",
        "alpha OR beta",
        "Either side matches",
        "syntax",
        None,
    ),
    op(
        "group",
        "(",
        "(alpha OR beta) release",
        "Group terms and filters",
        "syntax",
        None,
    ),
    op(
        "regex",
        "/",
        "/\\d{4}-\\d{2}/",
        "Regular expression over the body",
        "syntax",
        None,
    ),
];

const fn op(
    name: &'static str,
    insert: &'static str,
    example: &'static str,
    description: &'static str,
    kind: &'static str,
    completes: Option<&'static str>,
) -> SearchOperator {
    SearchOperator {
        name,
        insert,
        example,
        description,
        kind,
        completes,
    }
}

/// A parsed query as callers outside the engine see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParsedSearch {
    pub ast: SearchAst,
    /// A compact S-expression of `ast`, as the conformance corpus pins it.
    pub summary: String,
    /// The operators the query uses, sorted (names as in
    /// [`SEARCH_OPERATORS`], plus `term`).
    pub operators: Vec<String>,
    /// Hints about text that parsed but looks like a mistake, such as an
    /// unknown operator.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// The expression tree, serialisable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SearchAst {
    Term {
        text: String,
        quoted: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        case_sensitive: Option<bool>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        content_only: bool,
    },
    Regex {
        pattern: String,
    },
    Filter {
        operator: String,
        value: String,
    },
    Scoped {
        operator: String,
        child: Box<SearchAst>,
    },
    And {
        children: Vec<SearchAst>,
    },
    Or {
        children: Vec<SearchAst>,
    },
    Not {
        child: Box<SearchAst>,
    },
}

/// Parses `text` for callers outside the engine (the web API and the
/// conformance corpus).
///
/// # Errors
///
/// When the query does not parse, with suggestions.
pub fn parse_search_query(text: &str) -> Result<ParsedSearch, SearchParseError> {
    let parsed = parse_query(text)?;
    let mut operators = std::collections::BTreeSet::new();
    collect_operators(&parsed.expression, &mut operators);
    Ok(ParsedSearch {
        ast: to_ast(&parsed.expression),
        summary: summary(&parsed.expression),
        operators: operators.into_iter().map(str::to_string).collect(),
        warnings: parsed.warnings,
    })
}

pub(crate) struct ParsedQuery {
    pub expression: SearchExpr,
    pub warnings: Vec<String>,
}

/// The longest query accepted, in bytes: queries come from URLs and tool
/// calls, and every part of one costs a pass over the index.
pub const MAX_SEARCH_QUERY_BYTES: usize = 4096;
/// How deep parentheses may nest; the parser and every walk over the
/// expression recurse once per level.
pub const MAX_SEARCH_GROUP_DEPTH: usize = 64;
/// How many terms, phrases, regexes and filters one query may hold.
pub const MAX_SEARCH_PARTS: usize = 64;

/// Refuses a query longer than [`MAX_SEARCH_QUERY_BYTES`].
pub(crate) fn check_query_length(text: &str) -> Result<(), SearchParseError> {
    if text.len() > MAX_SEARCH_QUERY_BYTES {
        return Err(SearchParseError::new(format!(
            "search query is longer than {MAX_SEARCH_QUERY_BYTES} bytes"
        ))
        .suggest("search for fewer or shorter terms"));
    }
    Ok(())
}

pub(crate) fn parse_query(text: &str) -> Result<ParsedQuery, SearchParseError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(SearchParseError::new("search query must not be empty")
            .suggest("type a word, a \"phrase\", or a filter such as `tag:` or `path:`"));
    }
    check_query_length(trimmed)?;
    let lexed = lex(trimmed);
    let parts = lexed
        .tokens
        .iter()
        .filter(|token| match &token.kind {
            TokenKind::Word { text, quoted } => *quoted || text != "OR",
            TokenKind::Bracket(_) | TokenKind::Regex(_) => true,
            _ => false,
        })
        .count();
    if parts > MAX_SEARCH_PARTS {
        return Err(SearchParseError::new(format!(
            "search query has {parts} terms and filters, more than {MAX_SEARCH_PARTS}"
        ))
        .suggest("split it into several searches, or narrow it with fewer terms"));
    }
    let mut parser = Parser {
        tokens: &lexed.tokens,
        index: 0,
        length: trimmed.chars().count(),
        depth: 0,
        warnings: Vec::new(),
    };
    let expression = parser.parse_or()?;
    if let Some(token) = parser.tokens.get(parser.index) {
        // Only a `)` stops the top level early.
        return Err(SearchParseError::new("unexpected `)` in search query")
            .at(token.start, token.end)
            .suggest("remove the `)`")
            .suggest("add a matching `(` before it"));
    }
    let mut warnings = lexed.warnings;
    warnings.extend(lowercase_or_warning(&lexed.tokens));
    warnings.append(&mut parser.warnings);
    warnings.extend(unknown_operator_warnings(trimmed));
    Ok(ParsedQuery {
        expression,
        warnings,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operator {
    Path,
    File,
    Type,
    Tag,
    Has,
    Content,
    MatchCase,
    IgnoreCase,
    Scope(SearchScope),
}

impl Operator {
    fn from_prefix(prefix: &str) -> Option<Self> {
        Some(match prefix.to_ascii_lowercase().as_str() {
            "path" => Self::Path,
            "file" => Self::File,
            "type" => Self::Type,
            "tag" => Self::Tag,
            "has" | "property" => Self::Has,
            "content" => Self::Content,
            "match-case" => Self::MatchCase,
            "ignore-case" => Self::IgnoreCase,
            "line" => Self::Scope(SearchScope::Line),
            "block" => Self::Scope(SearchScope::Block),
            "section" => Self::Scope(SearchScope::Section),
            "task" => Self::Scope(SearchScope::Task),
            "task-todo" => Self::Scope(SearchScope::TaskTodo),
            "task-done" => Self::Scope(SearchScope::TaskDone),
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::File => "file",
            Self::Type => "type",
            Self::Tag => "tag",
            Self::Has => "has",
            Self::Content => "content",
            Self::MatchCase => "match-case",
            Self::IgnoreCase => "ignore-case",
            Self::Scope(scope) => scope.operator(),
        }
    }

    fn example(self) -> &'static str {
        match self {
            Self::Path => "path:wiki/Architecture",
            Self::File => "file:roadmap",
            Self::Type => "type:canvas",
            Self::Tag => "tag:#project",
            Self::Has => "has:status",
            Self::Content => "content:release",
            Self::MatchCase => "match-case:API",
            Self::IgnoreCase => "ignore-case:api",
            Self::Scope(SearchScope::Line) => "line:(mix flour)",
            Self::Scope(SearchScope::Block) => "block:(mix flour)",
            Self::Scope(SearchScope::Section) => "section:(dog cat)",
            Self::Scope(SearchScope::Task) => "task:write",
            Self::Scope(SearchScope::TaskTodo) => "task-todo:write",
            Self::Scope(SearchScope::TaskDone) => "task-done:ship",
        }
    }
}

/// What `type:` selects: Markdown notes, JSON Canvas files, or Excalidraw
/// drawings.
const DOCUMENT_TYPES: &[&str] = &["note", "canvas", "excalidraw"];

/// Every prefix the grammar knows, for unknown-operator suggestions.
const KNOWN_PREFIXES: &[&str] = &[
    "tag",
    "path",
    "has",
    "property",
    "file",
    "type",
    "content",
    "match-case",
    "ignore-case",
    "task",
    "task-todo",
    "task-done",
    "line",
    "block",
    "section",
];

#[derive(Debug, Clone)]
enum TokenKind {
    Word { text: String, quoted: bool },
    Operator(Operator),
    Bracket(String),
    Regex(String),
    Negation,
    Open,
    Close,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    /// Character offsets into the query.
    start: usize,
    end: usize,
}

struct Lexed {
    tokens: Vec<Token>,
    warnings: Vec<String>,
}

/// Splits a query into tokens. Lenient like Obsidian: an unclosed quote,
/// bracket or regex runs to the end of the query, with a warning.
fn lex(text: &str) -> Lexed {
    let characters = text.chars().collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut warnings = Vec::new();
    let mut index = 0;
    // Right after `op:`, a value follows: no negation, operator or bracket.
    let mut value_next = false;
    while index < characters.len() {
        if characters[index].is_whitespace() {
            index += 1;
            continue;
        }
        let start = index;
        let character = characters[index];
        let push = |tokens: &mut Vec<Token>, kind, end| {
            tokens.push(Token { kind, start, end });
        };
        let after_operator = std::mem::replace(&mut value_next, false);
        match character {
            '(' => {
                index += 1;
                push(&mut tokens, TokenKind::Open, index);
            }
            ')' => {
                index += 1;
                push(&mut tokens, TokenKind::Close, index);
            }
            '-' if !after_operator
                && characters
                    .get(index + 1)
                    .is_none_or(|next| !next.is_whitespace()) =>
            {
                index += 1;
                push(&mut tokens, TokenKind::Negation, index);
            }
            '"' => {
                let (value, end, closed) = read_until(&characters, index + 1, '"');
                if !closed {
                    warnings.push("a quote is not closed; the phrase runs to the end".to_string());
                }
                index = end;
                push(
                    &mut tokens,
                    TokenKind::Word {
                        text: value,
                        quoted: true,
                    },
                    index,
                );
            }
            '[' if !after_operator => {
                let (value, end, closed) = read_until(&characters, index + 1, ']');
                if !closed {
                    warnings.push(
                        "a `[` is not closed; the property filter runs to the end".to_string(),
                    );
                }
                index = end;
                push(&mut tokens, TokenKind::Bracket(value), index);
            }
            // A regex ends at a `/` before a space, `)` or the end; without
            // one (`/usr/bin`) the word is text.
            '/' if read_regex(&characters, index + 1).is_some() => {
                let (pattern, end) =
                    read_regex(&characters, index + 1).expect("the guard found its end");
                index = end;
                push(&mut tokens, TokenKind::Regex(pattern), index);
            }
            _ => {
                let mut end = index;
                while end < characters.len()
                    && !characters[end].is_whitespace()
                    && !matches!(characters[end], '(' | ')')
                {
                    end += 1;
                }
                let word = characters[index..end].iter().collect::<String>();
                let operator = (!after_operator)
                    .then(|| word.split_once(':'))
                    .flatten()
                    .and_then(|(prefix, _)| {
                        Operator::from_prefix(prefix).map(|op| (op, prefix.chars().count()))
                    });
                if let Some((operator, prefix_length)) = operator {
                    index += prefix_length + 1;
                    push(&mut tokens, TokenKind::Operator(operator), index);
                    value_next = true;
                } else {
                    index = end;
                    push(
                        &mut tokens,
                        TokenKind::Word {
                            text: word,
                            quoted: false,
                        },
                        index,
                    );
                }
            }
        }
    }
    Lexed { tokens, warnings }
}

/// The text up to `close` from `start`, the index after it, and whether
/// it was found.
fn read_until(characters: &[char], start: usize, close: char) -> (String, usize, bool) {
    match characters[start.min(characters.len())..]
        .iter()
        .position(|character| *character == close)
    {
        Some(offset) => (
            characters[start..start + offset].iter().collect(),
            start + offset + 1,
            true,
        ),
        None => (
            characters[start.min(characters.len())..].iter().collect(),
            characters.len(),
            false,
        ),
    }
}

/// A regex pattern up to an unescaped `/` followed by whitespace, `)` or
/// the end, and the index after it; `None` when there is no such `/`.
fn read_regex(characters: &[char], start: usize) -> Option<(String, usize)> {
    let mut pattern = String::new();
    let mut escaped = false;
    for (index, &character) in characters.iter().enumerate().skip(start) {
        let closes = characters
            .get(index + 1)
            .is_none_or(|next| next.is_whitespace() || *next == ')');
        if character == '/' && !escaped && closes {
            return Some((pattern, index + 1));
        }
        escaped = character == '\\' && !escaped;
        pattern.push(character);
    }
    None
}

struct Parser<'a> {
    tokens: &'a [Token],
    index: usize,
    /// The query's length in characters, for errors at its end.
    length: usize,
    /// How many groups enclose the token being parsed.
    depth: usize,
    warnings: Vec<String>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.index)
    }

    fn at_or(&self) -> bool {
        matches!(
            self.peek().map(|token| &token.kind),
            Some(TokenKind::Word { text, quoted: false }) if text == "OR"
        )
    }

    fn end_position(&self) -> (usize, usize) {
        self.peek()
            .map_or((self.length, self.length), |token| (token.start, token.end))
    }

    fn parse_or(&mut self) -> Result<SearchExpr, SearchParseError> {
        let mut branches = vec![self.parse_and()?];
        while self.at_or() {
            self.index += 1;
            branches.push(self.parse_and()?);
        }
        Ok(collapse(branches, SearchExpr::Or))
    }

    fn parse_and(&mut self) -> Result<SearchExpr, SearchParseError> {
        let mut factors = Vec::new();
        while let Some(token) = self.peek() {
            if matches!(token.kind, TokenKind::Close) || self.at_or() {
                break;
            }
            factors.push(self.parse_unary()?);
        }
        if factors.is_empty() {
            let (start, end) = self.end_position();
            let error = SearchParseError::new("expected a search term or group").at(start, end);
            let after_or = self.index > 0 && {
                let previous = &self.tokens[self.index - 1];
                matches!(&previous.kind, TokenKind::Word { text, quoted: false } if text == "OR")
            };
            return Err(if self.at_or() || after_or {
                error.suggest("`OR` needs a term or group on each side")
            } else {
                error.suggest("put a term between the parentheses")
            });
        }
        Ok(collapse(factors, SearchExpr::And))
    }

    fn parse_unary(&mut self) -> Result<SearchExpr, SearchParseError> {
        let mut negated = false;
        while let Some(Token {
            kind: TokenKind::Negation,
            ..
        }) = self.peek()
        {
            negated = !negated;
            self.index += 1;
        }
        if negated && self.peek().is_none() {
            return Err(
                SearchParseError::new("dangling `-` at the end of the query")
                    .at(self.length.saturating_sub(1), self.length)
                    .suggest("put a term or filter right after `-`, as in `-tag:draft`"),
            );
        }
        let expression = self.parse_primary()?;
        Ok(if negated {
            SearchExpr::Not(Box::new(expression))
        } else {
            expression
        })
    }

    fn parse_primary(&mut self) -> Result<SearchExpr, SearchParseError> {
        let Some(token) = self.peek().cloned() else {
            let (start, end) = self.end_position();
            return Err(SearchParseError::new("expected a search term or group").at(start, end));
        };
        self.index += 1;
        match token.kind {
            TokenKind::Word { text, quoted } => {
                // `rel*` is a prefix of two or more characters: one letter
                // would expand to most of the index, so `a*` is the word
                // `a`. A lone `*` is text.
                let stem = text.trim_end_matches('*');
                let starred = !quoted && !stem.is_empty() && stem.len() < text.len();
                let prefix = starred && stem.chars().count() >= 2;
                if starred && !prefix {
                    self.warnings.push(format!(
                        "`{text}` is searched as the word `{stem}`; a prefix needs two characters before `*`"
                    ));
                }
                let text = if starred { stem.to_string() } else { text };
                Ok(SearchExpr::Term(SearchTerm {
                    quoted,
                    prefix,
                    ..SearchTerm::plain(text)
                }))
            }
            TokenKind::Bracket(raw) => bracket_filter(&raw)
                .map(SearchExpr::Filter)
                .map_err(|error| error.at(token.start, token.end)),
            TokenKind::Regex(pattern) => compile_regex(&pattern)
                .map(SearchExpr::Regex)
                .map_err(|error| error.at(token.start, token.end)),
            TokenKind::Open => {
                if self.depth >= MAX_SEARCH_GROUP_DEPTH {
                    return Err(SearchParseError::new(format!(
                        "search query nests groups more than {MAX_SEARCH_GROUP_DEPTH} deep"
                    ))
                    .at(token.start, token.end)
                    .suggest("remove parentheses that group a single term or group"));
                }
                self.depth += 1;
                let expression = self.parse_or();
                self.depth -= 1;
                let expression = expression?;
                match self.peek() {
                    Some(Token {
                        kind: TokenKind::Close,
                        ..
                    }) => {
                        self.index += 1;
                        Ok(expression)
                    }
                    _ => Err(SearchParseError::new("missing closing `)` in search query")
                        .at(token.start, self.length)
                        .suggest("add a closing `)`")),
                }
            }
            TokenKind::Close => Err(SearchParseError::new("unexpected `)` in search query")
                .at(token.start, token.end)
                .suggest("remove the `)`")
                .suggest("add a matching `(` before it")),
            TokenKind::Negation => unreachable!("negations are consumed by parse_unary"),
            TokenKind::Operator(operator) => self.parse_operator(operator, &token),
        }
    }

    fn parse_operator(
        &mut self,
        operator: Operator,
        token: &Token,
    ) -> Result<SearchExpr, SearchParseError> {
        let needs_value = || {
            SearchParseError::new(format!("`{}:` needs a value", operator.name()))
                .at(token.start, token.end)
                .suggest(format!("for example `{}`", operator.example()))
        };
        match self.peek() {
            None
            | Some(Token {
                kind: TokenKind::Close,
                ..
            }) => return Err(needs_value()),
            Some(_) if self.at_or() => return Err(needs_value()),
            _ => {}
        }
        let value = self.parse_primary()?;
        let end = self
            .tokens
            .get(self.index.saturating_sub(1))
            .map_or(self.length, |last| last.end);
        let located = |error: SearchParseError| error.at(token.start, end);
        match operator {
            Operator::Scope(scope) => {
                if let Some(filter) = first_filter(&value) {
                    return Err(located(
                        SearchParseError::new(format!(
                            "`{}:` takes text, not the filter `{filter}`",
                            scope.operator()
                        ))
                        .suggest(format!(
                            "move `{filter}` outside the `{}:` group",
                            scope.operator()
                        )),
                    ));
                }
                Ok(SearchExpr::Scoped {
                    scope,
                    expression: Box::new(value),
                })
            }
            Operator::Content | Operator::MatchCase | Operator::IgnoreCase => {
                if let Some(filter) = first_filter(&value) {
                    return Err(located(
                        SearchParseError::new(format!(
                            "`{}:` takes text, not the filter `{filter}`",
                            operator.name()
                        ))
                        .suggest(format!("move `{filter}` outside the group")),
                    ));
                }
                Ok(map_terms(value, &|term| match operator {
                    Operator::Content => term.field = TermField::Content,
                    Operator::MatchCase => term.case_override = Some(true),
                    _ => term.case_override = Some(false),
                }))
            }
            Operator::Path | Operator::File | Operator::Type | Operator::Tag | Operator::Has => {
                filter_operator(operator, value).map_err(located)
            }
        }
    }
}

fn collapse(
    mut items: Vec<SearchExpr>,
    group: impl FnOnce(Vec<SearchExpr>) -> SearchExpr,
) -> SearchExpr {
    if items.len() == 1 {
        items.remove(0)
    } else {
        group(items)
    }
}

/// `op:value` for a note filter; a group value applies the operator to
/// each of its terms (`path:(a OR b)` is `path:a OR path:b`).
fn filter_operator(operator: Operator, value: SearchExpr) -> Result<SearchExpr, SearchParseError> {
    match value {
        SearchExpr::Term(term) => {
            let text = term.text.trim();
            let text = if operator == Operator::Tag {
                text.trim_start_matches('#')
            } else {
                text
            };
            if text.is_empty() {
                return Err(
                    SearchParseError::new(format!("`{}:` needs a value", operator.name()))
                        .suggest(format!("for example `{}`", operator.example())),
                );
            }
            let text = text.to_string();
            if operator == Operator::Type && !DOCUMENT_TYPES.contains(&text.to_lowercase().as_str())
            {
                return Err(SearchParseError::new(format!(
                    "`type:` is `note`, `canvas`, or `excalidraw`, not `{text}`"
                ))
                .suggest(format!("for example `{}`", operator.example())));
            }
            Ok(SearchExpr::Filter(match operator {
                Operator::Path => NoteFilter::Path(text),
                Operator::File => NoteFilter::File(text),
                Operator::Type => NoteFilter::Type(text.to_lowercase()),
                Operator::Tag => NoteFilter::Tag(text),
                _ => NoteFilter::Has(text),
            }))
        }
        SearchExpr::Regex(regex) if operator == Operator::Path => {
            Ok(SearchExpr::Filter(NoteFilter::PathRegex(regex)))
        }
        SearchExpr::And(children) => children
            .into_iter()
            .map(|child| filter_operator(operator, child))
            .collect::<Result<Vec<_>, _>>()
            .map(SearchExpr::And),
        SearchExpr::Or(children) => children
            .into_iter()
            .map(|child| filter_operator(operator, child))
            .collect::<Result<Vec<_>, _>>()
            .map(SearchExpr::Or),
        SearchExpr::Not(child) => {
            filter_operator(operator, *child).map(|child| SearchExpr::Not(Box::new(child)))
        }
        _ => Err(SearchParseError::new(format!(
            "`{}:` takes a word or a quoted value",
            operator.name()
        ))
        .suggest(format!("for example `{}`", operator.example()))),
    }
}

fn map_terms(expression: SearchExpr, apply: &dyn Fn(&mut SearchTerm)) -> SearchExpr {
    match expression {
        SearchExpr::Term(mut term) => {
            apply(&mut term);
            SearchExpr::Term(term)
        }
        SearchExpr::Scoped { scope, expression } => SearchExpr::Scoped {
            scope,
            expression: Box::new(map_terms(*expression, apply)),
        },
        SearchExpr::And(children) => SearchExpr::And(
            children
                .into_iter()
                .map(|child| map_terms(child, apply))
                .collect(),
        ),
        SearchExpr::Or(children) => SearchExpr::Or(
            children
                .into_iter()
                .map(|child| map_terms(child, apply))
                .collect(),
        ),
        SearchExpr::Not(child) => SearchExpr::Not(Box::new(map_terms(*child, apply))),
        other @ (SearchExpr::Regex(_) | SearchExpr::Filter(_)) => other,
    }
}

/// The first filter inside `expression`, as written.
fn first_filter(expression: &SearchExpr) -> Option<String> {
    match expression {
        SearchExpr::Filter(filter) => Some(display_filter(filter)),
        SearchExpr::Term(_) | SearchExpr::Regex(_) => None,
        SearchExpr::Scoped { expression, .. } | SearchExpr::Not(expression) => {
            first_filter(expression)
        }
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            children.iter().find_map(first_filter)
        }
    }
}

/// A bracket property filter: `[key]` is `key != null` and `[key:a OR b]`
/// is `key == a || key == b`.
fn bracket_filter(raw: &str) -> Result<NoteFilter, SearchParseError> {
    let trimmed = raw.trim();
    let invalid = || {
        SearchParseError::new(format!("invalid property filter `[{raw}]`"))
            .suggest("name a property, as in `[status]` or `[status:done]`")
    };
    if trimmed.is_empty() {
        return Err(SearchParseError::new("empty property filter `[]`")
            .suggest("name a property, as in `[status]` or `[status:done]`"));
    }
    let expression = match trimmed.split_once(':') {
        None => format!("{} != null", property_expression_source(trimmed)),
        Some((key, raw_value)) => {
            let key = key.trim();
            let values = split_bracket_values(raw_value.trim());
            if key.is_empty() || values.is_empty() {
                return Err(invalid());
            }
            values
                .iter()
                .map(|value| format!("({})", property_equals_source(key, value)))
                .collect::<Vec<_>>()
                .join(" || ")
        }
    };
    Ok(NoteFilter::Property {
        raw: raw.to_string(),
        expression,
    })
}

/// Values of `[key:a OR b]`, keeping quoted values whole.
fn split_bracket_values(text: &str) -> Vec<String> {
    let characters = text.chars().collect::<Vec<_>>();
    let mut values = Vec::new();
    let mut current = String::new();
    let mut quote = None::<char>;
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if matches!(character, '"' | '\'') {
            if quote == Some(character) {
                quote = None;
            } else if quote.is_none() {
                quote = Some(character);
            }
        } else if quote.is_none()
            && index + 3 < characters.len()
            && characters[index..index + 4]
                .iter()
                .collect::<String>()
                .eq_ignore_ascii_case(" OR ")
        {
            if !current.trim().is_empty() {
                values.push(current.trim().to_string());
            }
            current.clear();
            index += 4;
            continue;
        }
        current.push(character);
        index += 1;
    }
    if !current.trim().is_empty() {
        values.push(current.trim().to_string());
    }
    values
}

fn compile_regex(pattern: &str) -> Result<SearchRegexTerm, SearchParseError> {
    Regex::new(pattern)
        .map(|regex| SearchRegexTerm {
            pattern: pattern.to_string(),
            regex,
        })
        .map_err(|error| {
            let detail = error.to_string();
            let detail = detail.lines().last().unwrap_or_default().trim().to_string();
            SearchParseError::new(format!("invalid regex /{pattern}/: {detail}"))
                .suggest("escape special characters such as `(`, `[` or `/` with `\\`")
                .suggest("or search for a \"quoted phrase\" instead")
        })
}

/// A warning when lowercase `or` sits between two terms: only `OR` is the
/// operator, so `cats or dogs` asks for all three words.
fn lowercase_or_warning(tokens: &[Token]) -> Option<String> {
    let ends_term = |token: &Token| {
        matches!(
            token.kind,
            TokenKind::Word { .. } | TokenKind::Bracket(_) | TokenKind::Regex(_) | TokenKind::Close
        )
    };
    let starts_term = |token: &Token| !matches!(token.kind, TokenKind::Close);
    tokens
        .windows(3)
        .any(|window| {
            matches!(&window[1].kind, TokenKind::Word { text, quoted: false }
                if text.eq_ignore_ascii_case("or") && text != "OR")
                && ends_term(&window[0])
                && starts_term(&window[2])
        })
        .then(|| "`or` is searched as a word; use `OR`".to_string())
}

/// Suggestions for `prefix:` words whose prefix is close to an operator.
pub(crate) fn unknown_operator_warnings(raw_query: &str) -> Vec<String> {
    let mut suggestions = Vec::new();
    for token in raw_query
        .split(|character: char| character.is_whitespace() || matches!(character, '(' | ')'))
        .filter(|token| !token.is_empty() && !token.starts_with('"'))
    {
        let normalized = token.trim_start_matches('-');
        let Some((prefix, _)) = normalized.split_once(':') else {
            continue;
        };
        if prefix.is_empty()
            || KNOWN_PREFIXES
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(prefix))
        {
            continue;
        }
        let lower = prefix.to_lowercase();
        let nearest = KNOWN_PREFIXES
            .iter()
            .filter_map(|candidate| {
                let distance = super::levenshtein(&lower, candidate);
                (distance <= 2).then_some((distance, *candidate))
            })
            .min_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(right.1)));
        if let Some((_, candidate)) = nearest {
            let message = format!("did you mean `{candidate}:` instead of `{prefix}:`?");
            if !suggestions.contains(&message) {
                suggestions.push(message);
            }
        }
    }
    suggestions
}

pub(crate) fn display_filter(filter: &NoteFilter) -> String {
    match filter {
        NoteFilter::Path(value) => format!("path:{}", quote_value(value)),
        NoteFilter::PathRegex(regex) => format!("path:/{}/", regex.pattern),
        NoteFilter::File(value) => format!("file:{}", quote_value(value)),
        NoteFilter::Type(value) => format!("type:{value}"),
        NoteFilter::Tag(value) => format!("tag:{}", quote_value(value)),
        NoteFilter::Has(value) => format!("has:{}", quote_value(value)),
        NoteFilter::Property { raw, .. } => format!("[{raw}]"),
        NoteFilter::Text(expression) => format!("text:{}", summary(expression)),
    }
}

fn quote_value(value: &str) -> String {
    if value
        .chars()
        .any(|character| character.is_whitespace() || matches!(character, '(' | ')'))
    {
        format!("\"{value}\"")
    } else {
        value.to_string()
    }
}

fn filter_parts(filter: &NoteFilter) -> (&'static str, String) {
    match filter {
        NoteFilter::Path(value) => ("path", value.clone()),
        NoteFilter::PathRegex(regex) => ("path-regex", regex.pattern.clone()),
        NoteFilter::File(value) => ("file", value.clone()),
        NoteFilter::Type(value) => ("type", value.clone()),
        NoteFilter::Tag(value) => ("tag", value.clone()),
        NoteFilter::Has(value) => ("has", value.clone()),
        NoteFilter::Property { raw, .. } => ("property", raw.trim().to_string()),
        NoteFilter::Text(expression) => ("text", summary(expression)),
    }
}

/// A compact S-expression of `expression`.
pub(crate) fn summary(expression: &SearchExpr) -> String {
    let mut out = String::new();
    write_summary(expression, &mut out);
    out
}

fn write_summary(expression: &SearchExpr, out: &mut String) {
    let group = |name: &str, children: &[SearchExpr], out: &mut String| {
        out.push('(');
        out.push_str(name);
        for child in children {
            out.push(' ');
            write_summary(child, out);
        }
        out.push(')');
    };
    match expression {
        SearchExpr::Term(term) => {
            let mut inner = if term.quoted {
                format!("(phrase {:?})", term.text)
            } else if term.prefix {
                format!("(prefix {:?})", term.text)
            } else {
                format!("(term {:?})", term.text)
            };
            if term.field == TermField::Content {
                inner = format!("(content {inner})");
            }
            match term.case_override {
                Some(true) => inner = format!("(match-case {inner})"),
                Some(false) => inner = format!("(ignore-case {inner})"),
                None => {}
            }
            out.push_str(&inner);
        }
        SearchExpr::Regex(regex) => {
            let _ = write!(out, "(regex {:?})", regex.pattern);
        }
        SearchExpr::Filter(filter) => {
            let (name, value) = filter_parts(filter);
            let _ = write!(out, "({name} {value:?})");
        }
        SearchExpr::Scoped { scope, expression } => {
            let _ = write!(out, "({} ", scope.operator());
            write_summary(expression, out);
            out.push(')');
        }
        SearchExpr::And(children) => group("and", children, out),
        SearchExpr::Or(children) => group("or", children, out),
        SearchExpr::Not(child) => {
            out.push_str("(not ");
            write_summary(child, out);
            out.push(')');
        }
    }
}

fn to_ast(expression: &SearchExpr) -> SearchAst {
    match expression {
        SearchExpr::Term(term) => SearchAst::Term {
            text: term.text.clone(),
            quoted: term.quoted,
            case_sensitive: term.case_override,
            content_only: term.field == TermField::Content,
        },
        SearchExpr::Regex(regex) => SearchAst::Regex {
            pattern: regex.pattern.clone(),
        },
        SearchExpr::Filter(filter) => {
            let (operator, value) = filter_parts(filter);
            SearchAst::Filter {
                operator: operator.to_string(),
                value,
            }
        }
        SearchExpr::Scoped { scope, expression } => SearchAst::Scoped {
            operator: scope.operator().to_string(),
            child: Box::new(to_ast(expression)),
        },
        SearchExpr::And(children) => SearchAst::And {
            children: children.iter().map(to_ast).collect(),
        },
        SearchExpr::Or(children) => SearchAst::Or {
            children: children.iter().map(to_ast).collect(),
        },
        SearchExpr::Not(child) => SearchAst::Not {
            child: Box::new(to_ast(child)),
        },
    }
}

fn collect_operators(expression: &SearchExpr, out: &mut std::collections::BTreeSet<&'static str>) {
    match expression {
        SearchExpr::Term(term) => {
            out.insert(if term.quoted { "phrase" } else { "term" });
            if term.field == TermField::Content {
                out.insert("content");
            }
            match term.case_override {
                Some(true) => {
                    out.insert("match-case");
                }
                Some(false) => {
                    out.insert("ignore-case");
                }
                None => {}
            }
        }
        SearchExpr::Regex(_) => {
            out.insert("regex");
        }
        SearchExpr::Filter(filter) => {
            out.insert(match filter {
                NoteFilter::Path(_) | NoteFilter::PathRegex(_) => "path",
                NoteFilter::File(_) => "file",
                NoteFilter::Type(_) => "type",
                NoteFilter::Tag(_) => "tag",
                NoteFilter::Has(_) => "has",
                NoteFilter::Property { raw, .. } if raw.contains(':') => "property-value",
                NoteFilter::Property { .. } => "property",
                NoteFilter::Text(_) => "text",
            });
        }
        SearchExpr::Scoped { scope, expression } => {
            out.insert(scope.operator());
            collect_operators(expression, out);
        }
        SearchExpr::And(children) => children
            .iter()
            .for_each(|child| collect_operators(child, out)),
        SearchExpr::Or(children) => {
            out.insert("or");
            for child in children {
                collect_operators(child, out);
            }
        }
        SearchExpr::Not(child) => {
            out.insert("exclude");
            collect_operators(child, out);
        }
    }
}

/// Whether `expression` contains a note filter.
pub(crate) fn has_filter(expression: &SearchExpr) -> bool {
    match expression {
        SearchExpr::Filter(_) => true,
        SearchExpr::Term(_) | SearchExpr::Regex(_) => false,
        SearchExpr::Scoped { expression, .. } | SearchExpr::Not(expression) => {
            has_filter(expression)
        }
        SearchExpr::And(children) | SearchExpr::Or(children) => children.iter().any(has_filter),
    }
}

/// Whether `expression` contains text (terms, regexes, scopes).
pub(crate) fn has_text(expression: &SearchExpr) -> bool {
    match expression {
        SearchExpr::Filter(_) => false,
        SearchExpr::Term(_) | SearchExpr::Regex(_) | SearchExpr::Scoped { .. } => true,
        SearchExpr::Not(expression) => has_text(expression),
        SearchExpr::And(children) | SearchExpr::Or(children) => children.iter().any(has_text),
    }
}

/// Whether `expression` has text that must be present (not negated).
fn has_positive_text(expression: &SearchExpr, negated: bool) -> bool {
    match expression {
        SearchExpr::Filter(_) => false,
        SearchExpr::Term(_) | SearchExpr::Regex(_) | SearchExpr::Scoped { .. } => !negated,
        SearchExpr::Not(expression) => has_positive_text(expression, !negated),
        SearchExpr::And(children) | SearchExpr::Or(children) => children
            .iter()
            .any(|child| has_positive_text(child, negated)),
    }
}

/// Every term, regex and scope of `expression` as a note-level filter:
/// `-(a b)` becomes "not (has a and has b)", judged per note.
fn lift_text(expression: SearchExpr) -> SearchExpr {
    match expression {
        SearchExpr::Filter(_) => expression,
        SearchExpr::And(children) => SearchExpr::And(children.into_iter().map(lift_text).collect()),
        SearchExpr::Or(children) => SearchExpr::Or(children.into_iter().map(lift_text).collect()),
        SearchExpr::Not(child) => SearchExpr::Not(Box::new(lift_text(*child))),
        text => SearchExpr::Filter(NoteFilter::Text(Box::new(text))),
    }
}

/// The key a filter's note set is kept under: distinct for every distinct
/// filter, unlike its display (`path:"/x/"` and `path:/x/` look alike).
pub(crate) fn filter_key(filter: &NoteFilter) -> String {
    format!("{filter:?}")
}

/// Whether `expression` holds text lifted to a note filter.
pub(crate) fn has_lifted_text(expression: &SearchExpr) -> bool {
    match expression {
        SearchExpr::Filter(NoteFilter::Text(_)) => true,
        SearchExpr::Not(child) => has_lifted_text(child),
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            children.iter().any(has_lifted_text)
        }
        _ => false,
    }
}

/// `expression` with lifted text back in place, for plans.
pub(crate) fn unlift_text(expression: &SearchExpr) -> SearchExpr {
    match expression {
        SearchExpr::Filter(NoteFilter::Text(text)) => (**text).clone(),
        SearchExpr::Not(child) => SearchExpr::Not(Box::new(unlift_text(child))),
        SearchExpr::And(children) => SearchExpr::And(children.iter().map(unlift_text).collect()),
        SearchExpr::Or(children) => SearchExpr::Or(children.iter().map(unlift_text).collect()),
        other => other.clone(),
    }
}

/// A query split for evaluation: top-level conjuncts that are pure note
/// filters (evaluated to one note set before ranking), and the text the
/// index ranks, which may still hold filters inside `OR` or `-( )`.
pub(crate) struct SplitQuery {
    pub filters: Vec<SearchExpr>,
    pub text: Option<SearchExpr>,
}

/// Text exclusions as note filters: `-word` leaves out notes containing the
/// word anywhere, as in Obsidian, not sections. Inside a scope (`line:(a -b)`)
/// an exclusion stays within the scope.
fn note_level_exclusions(expression: SearchExpr) -> SearchExpr {
    match expression {
        SearchExpr::Not(child) if has_text(&child) => SearchExpr::Not(Box::new(lift_text(*child))),
        SearchExpr::And(children) => {
            SearchExpr::And(children.into_iter().map(note_level_exclusions).collect())
        }
        SearchExpr::Or(children) => {
            SearchExpr::Or(children.into_iter().map(note_level_exclusions).collect())
        }
        other => other,
    }
}

pub(crate) fn split_query(expression: SearchExpr) -> SplitQuery {
    let conjuncts = match note_level_exclusions(expression) {
        SearchExpr::And(children) => children,
        other => vec![other],
    };
    let (mut filters, mut text): (Vec<_>, Vec<_>) = conjuncts
        .into_iter()
        .partition(|conjunct| !has_text(conjunct));
    // Nothing positive to rank: exclusions are note-level, as in Obsidian.
    if !text.is_empty()
        && !text
            .iter()
            .any(|conjunct| has_positive_text(conjunct, false))
    {
        filters.extend(text.drain(..).map(lift_text));
    }
    SplitQuery {
        filters,
        text: (!text.is_empty()).then(|| collapse(text, SearchExpr::And)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> String {
        parse_search_query(text)
            .unwrap_or_else(|error| panic!("{text}: {error:?}"))
            .summary
    }

    fn error(text: &str) -> SearchParseError {
        parse_search_query(text).expect_err(text)
    }

    #[test]
    fn filters_are_negatable_combinable_nodes() {
        assert_eq!(parsed("path:wiki/Arch"), "(path \"wiki/Arch\")");
        assert_eq!(parsed("-path:wiki"), "(not (path \"wiki\"))");
        assert_eq!(parsed("tag:a tag:#b"), "(and (tag \"a\") (tag \"b\"))");
        assert_eq!(
            parsed("(tag:a OR path:x) foo"),
            "(and (or (tag \"a\") (path \"x\")) (term \"foo\"))"
        );
        assert_eq!(parsed("-[status]"), "(not (property \"status\"))");
        assert_eq!(
            parsed("path:\"My Notes/Sub dir\""),
            "(path \"My Notes/Sub dir\")"
        );
        assert_eq!(parsed("path:(a OR b)"), "(or (path \"a\") (path \"b\"))");
        assert_eq!(parsed("path:/\\d+/"), "(path-regex \"\\\\d+\")");
    }

    #[test]
    fn text_operators_apply_to_terms() {
        assert_eq!(
            parsed("content:(a OR \"b c\")"),
            "(or (content (term \"a\")) (content (phrase \"b c\")))"
        );
        assert_eq!(parsed("match-case:API"), "(match-case (term \"API\"))");
        assert_eq!(
            parsed("line:(mix flour)"),
            "(line (and (term \"mix\") (term \"flour\")))"
        );
        assert_eq!(parsed("task-todo:write"), "(task-todo (term \"write\"))");
        assert_eq!(parsed("foo/bar"), "(term \"foo/bar\")");
        assert_eq!(parsed("http://x.org"), "(term \"http://x.org\")");
    }

    /// Runs `check` on a thread with a daemon worker's 2 MB stack, so deep
    /// recursion shows as a failed test rather than passing on a big stack.
    fn on_small_stack(check: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(check)
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn deep_nesting_is_refused_without_overflowing_the_stack() {
        on_small_stack(|| {
            // 20 kB: refused for its length before it is parsed.
            let deep = format!("{}a{}", "(".repeat(10_000), ")".repeat(10_000));
            assert!(error(&deep).message.contains("longer than 4096 bytes"));
            // Within the length cap, the depth limit refuses it.
            let nested = format!("{}a{}", "(".repeat(2_000), ")".repeat(2_000));
            let refused = error(&nested);
            assert!(refused.message.contains("more than 64 deep"), "{refused:?}");
            assert_eq!(refused.start, Some(64));
            let negated = format!("{}a{}", "-(".repeat(1_300), ")".repeat(1_300));
            assert!(error(&negated).message.contains("more than 64 deep"));
            let filtered = format!("{}a{}", "path:(".repeat(500), ")".repeat(500));
            let refused = error(&filtered);
            assert!(refused.message.contains("more than 64 deep"), "{refused:?}");
            // At the limit it parses.
            let fine = format!("{}a{}", "(".repeat(64), ")".repeat(64));
            assert!(parse_search_query(&fine).is_ok());
        });
    }

    #[test]
    fn queries_are_bounded_in_parts() {
        let many = (0..65)
            .map(|index| format!("-tag:t{index}"))
            .collect::<Vec<_>>();
        let refused = error(&many.join(" "));
        assert!(refused.message.contains("more than 64"), "{refused:?}");
        let words = (0..64).map(|index| format!("w{index}")).collect::<Vec<_>>();
        // `OR` between them does not count.
        assert!(parse_search_query(&words.join(" OR ")).is_ok());
    }

    #[test]
    fn errors_carry_positions_and_suggestions() {
        let missing = error("(alpha beta");
        assert_eq!(missing.message, "missing closing `)` in search query");
        assert_eq!(missing.suggestions, ["add a closing `)`"]);
        assert_eq!(missing.start, Some(0));
        let stray = error("alpha)");
        assert_eq!(stray.start, Some(5));
        assert!(error("tag:").message.contains("needs a value"));
        assert!(error("tag:").suggestions[0].contains("tag:#project"));
        assert!(error("line:(foo tag:x)").suggestions[0].contains("outside"));
        assert!(error("/(/").message.starts_with("invalid regex"));
        assert!(error("foo -").message.contains("dangling"));
        assert!(error("[]").message.contains("empty property filter"));
        assert!(error("OR foo").suggestions[0].contains("OR"));
        assert!(error("tag:/x/").message.contains("takes a word"));
    }

    #[test]
    fn unknown_operators_warn() {
        let parsed = parse_search_query("paht:wiki").unwrap();
        assert_eq!(parsed.summary, "(term \"paht:wiki\")");
        assert_eq!(
            parsed.warnings,
            ["did you mean `path:` instead of `paht:`?"]
        );
    }

    #[test]
    fn lowercase_or_between_terms_warns() {
        let warning = "`or` is searched as a word; use `OR`";
        let parsed = parse_search_query("cats or dogs").unwrap();
        assert_eq!(
            parsed.summary,
            "(and (term \"cats\") (term \"or\") (term \"dogs\"))"
        );
        assert_eq!(parsed.warnings, [warning]);
        assert_eq!(
            parse_search_query("(cats) Or tag:x").unwrap().warnings,
            [warning]
        );
        for quiet in [
            "cats OR dogs",
            "or",
            "cats or",
            "or dogs",
            "cats \"or\" dogs",
            "(cats or)",
        ] {
            assert!(
                parse_search_query(quiet).unwrap().warnings.is_empty(),
                "{quiet}"
            );
        }
    }

    #[test]
    fn prefixes_need_two_characters() {
        let parsed = parse_search_query("a*").unwrap();
        assert_eq!(parsed.summary, "(term \"a\")");
        assert_eq!(
            parsed.warnings,
            ["`a*` is searched as the word `a`; a prefix needs two characters before `*`"]
        );
        let parsed = parse_search_query("ab*").unwrap();
        assert_eq!(parsed.summary, "(prefix \"ab\")");
        assert!(parsed.warnings.is_empty());
        assert_eq!(parse_search_query("-é*").unwrap().warnings.len(), 1);
        assert_eq!(parse_search_query("*").unwrap().summary, "(term \"*\")");
        assert!(parse_search_query("\"a*\"").unwrap().warnings.is_empty());
    }

    #[test]
    fn exclusions_alone_become_note_filters() {
        let split = split_query(parse_query("-foo tag:x").unwrap().expression);
        assert!(split.text.is_none());
        assert_eq!(split.filters.len(), 2);
        // Beside positive text, an exclusion is still a note filter: `-bar`
        // leaves out notes containing `bar` anywhere.
        let split = split_query(parse_query("foo -bar tag:x").unwrap().expression);
        assert_eq!(split.filters.len(), 2);
        assert_eq!(summary(split.text.as_ref().unwrap()), "(term \"foo\")");
        // Within a scope it stays within the scope.
        let split = split_query(parse_query("line:(foo -bar)").unwrap().expression);
        assert!(split.filters.is_empty());
        assert_eq!(
            summary(split.text.as_ref().unwrap()),
            "(line (and (term \"foo\") (not (term \"bar\"))))"
        );
    }
}
