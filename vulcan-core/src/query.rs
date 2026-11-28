/// Canonical query AST shared by `notes`, `search`, saved reports, serve handlers, and the
/// human DSL / JSON query payloads.
///
/// Design constraints:
/// - Do not expose raw `SQLite` schema or SQL as the long-term public contract.
/// - Machine-readable JSON must round-trip cleanly with the AST.
/// - The AST must be a superset of the existing `NoteQuery` filter string format.
use std::fmt::{self, Display, Formatter};

use serde::{Deserialize, Serialize};

use crate::permissions::PermissionFilter;
use crate::properties::{NoteQuery, NotesReport, PropertyError};
use crate::{CacheError, VaultPaths};

// ── Error ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryError {
    InvalidDsl(String),
    InvalidJson(String),
    Property(String),
    CacheMissing,
}

impl Display for QueryError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDsl(msg) => write!(f, "query DSL error: {msg}"),
            Self::InvalidJson(msg) => write!(f, "query JSON error: {msg}"),
            Self::Property(msg) => write!(f, "query error: {msg}"),
            Self::CacheMissing => {
                f.write_str("cache is missing; run `vulcan scan` before querying notes")
            }
        }
    }
}

impl std::error::Error for QueryError {}

impl From<PropertyError> for QueryError {
    fn from(e: PropertyError) -> Self {
        match e {
            PropertyError::CacheMissing => Self::CacheMissing,
            other => Self::Property(other.to_string()),
        }
    }
}

impl From<CacheError> for QueryError {
    fn from(e: CacheError) -> Self {
        Self::Property(e.to_string())
    }
}

// ── AST types ─────────────────────────────────────────────────────────────────

/// The data source for a query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuerySource {
    Notes,
}

impl Display for QuerySource {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Notes => f.write_str("notes"),
        }
    }
}

/// A filter operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryOperator {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
    StartsWith,
    Contains,
    HasTag,
    Matches,
    MatchesI,
}

impl Display for QueryOperator {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Eq => "=",
            Self::Ne => "!=",
            Self::Gt => ">",
            Self::Gte => ">=",
            Self::Lt => "<",
            Self::Lte => "<=",
            Self::StartsWith => "starts_with",
            Self::Contains => "contains",
            Self::HasTag => "has_tag",
            Self::Matches => "matches",
            Self::MatchesI => "matches_i",
        })
    }
}

/// A typed filter value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum QueryValue {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
}

impl Display for QueryValue {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("null"),
            Self::Bool(b) => write!(f, "{b}"),
            Self::Number(n) => write!(f, "{n}"),
            Self::Text(s) => write!(f, "{s:?}"),
        }
    }
}

/// A single typed predicate (WHERE condition).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryPredicate {
    pub field: String,
    pub operator: QueryOperator,
    pub value: QueryValue,
}

impl QueryPredicate {
    /// Render as a note filter string (query-architecture §4.7).
    #[must_use]
    pub fn to_filter_string(&self) -> String {
        let value_str = match &self.value {
            QueryValue::Null => "null".to_string(),
            QueryValue::Bool(b) => b.to_string(),
            QueryValue::Number(n) => n.to_string(),
            QueryValue::Text(s) => {
                if s.contains('"') {
                    format!("'{s}'")
                } else {
                    format!("\"{s}\"")
                }
            }
        };
        format!("{} {} {}", self.field, self.operator, value_str)
    }
}

/// One filter of a [`QueryAst`]: a structured `field op value` predicate or a
/// Vulcan expression. Both mean the expression they compile to
/// (query-architecture §4.7), and filters combine as an ordered conjunction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum QueryFilter {
    Predicate(QueryPredicate),
    Expression { expression: String },
}

impl QueryFilter {
    /// Parse a note filter string, preferring the structured form.
    #[must_use]
    pub fn from_filter_string(filter: &str) -> Self {
        crate::properties::parse_note_filter_expression(filter).map_or_else(
            |_| Self::Expression {
                expression: filter.to_string(),
            },
            |parsed| Self::Predicate(QueryPredicate::from_parsed(&parsed)),
        )
    }

    /// Render as a note filter string. An expression that would read as a
    /// structured predicate is parenthesized.
    #[must_use]
    pub fn to_filter_string(&self) -> String {
        match self {
            Self::Predicate(predicate) => predicate.to_filter_string(),
            Self::Expression { expression }
                if crate::properties::parse_note_filter_expression(expression).is_ok() =>
            {
                format!("({expression})")
            }
            Self::Expression { expression } => expression.clone(),
        }
    }

    #[must_use]
    pub fn as_predicate(&self) -> Option<&QueryPredicate> {
        match self {
            Self::Predicate(predicate) => Some(predicate),
            Self::Expression { .. } => None,
        }
    }
}

impl From<QueryPredicate> for QueryFilter {
    fn from(predicate: QueryPredicate) -> Self {
        Self::Predicate(predicate)
    }
}

impl QueryPredicate {
    /// The structured note filter this predicate is, built directly rather
    /// than rendered and parsed back, so a value is used exactly as given
    /// (quotes, backslashes, and operator words in text included). `None`
    /// for an empty field and for `file.*` fields without a structured
    /// form, which keep meaning the expression their text reads as.
    fn to_parsed(&self) -> Option<crate::properties::ParsedFilter> {
        use crate::properties::{FilterField, FilterOperator, FilterValue, ParsedFilter};
        let field = match self.field.as_str() {
            "" => return None,
            "file.path" => FilterField::FilePath,
            "file.name" => FilterField::FileName,
            "file.ext" | "file.extension" => FilterField::FileExt,
            "file.mtime" => FilterField::FileMtime,
            "file.ctime" => FilterField::FileCtime,
            "file.tags" => FilterField::FileTags,
            other if other.starts_with("file.") => return None,
            other => FilterField::Property(
                other
                    .strip_prefix("properties.")
                    .unwrap_or(other)
                    .to_string(),
            ),
        };
        let operator = match self.operator {
            QueryOperator::Eq => FilterOperator::Eq,
            QueryOperator::Ne => FilterOperator::Ne,
            QueryOperator::Gt => FilterOperator::Gt,
            QueryOperator::Gte => FilterOperator::Gte,
            QueryOperator::Lt => FilterOperator::Lt,
            QueryOperator::Lte => FilterOperator::Lte,
            QueryOperator::StartsWith => FilterOperator::StartsWith,
            QueryOperator::Contains => FilterOperator::Contains,
            QueryOperator::HasTag => FilterOperator::HasTag,
            QueryOperator::Matches => FilterOperator::Matches,
            QueryOperator::MatchesI => FilterOperator::MatchesI,
        };
        let value = match &self.value {
            QueryValue::Null => FilterValue::Null,
            QueryValue::Bool(value) => FilterValue::Bool(*value),
            QueryValue::Number(value) => FilterValue::Number(*value),
            QueryValue::Text(value) => FilterValue::Text(value.clone()),
        };
        Some(ParsedFilter {
            field,
            operator,
            value,
        })
    }

    fn from_parsed(parsed: &crate::properties::ParsedFilter) -> Self {
        use crate::properties::{FilterField, FilterOperator, FilterValue};
        let field = match &parsed.field {
            FilterField::Property(key) => key.clone(),
            FilterField::FilePath => "file.path".to_string(),
            FilterField::FileName => "file.name".to_string(),
            FilterField::FileExt => "file.ext".to_string(),
            FilterField::FileMtime => "file.mtime".to_string(),
            FilterField::FileCtime => "file.ctime".to_string(),
            FilterField::FileTags => "file.tags".to_string(),
        };
        let operator = match parsed.operator {
            FilterOperator::Eq => QueryOperator::Eq,
            FilterOperator::Ne => QueryOperator::Ne,
            FilterOperator::Gt => QueryOperator::Gt,
            FilterOperator::Gte => QueryOperator::Gte,
            FilterOperator::Lt => QueryOperator::Lt,
            FilterOperator::Lte => QueryOperator::Lte,
            FilterOperator::StartsWith => QueryOperator::StartsWith,
            FilterOperator::Contains => QueryOperator::Contains,
            FilterOperator::HasTag => QueryOperator::HasTag,
            FilterOperator::Matches => QueryOperator::Matches,
            FilterOperator::MatchesI => QueryOperator::MatchesI,
        };
        let value = match &parsed.value {
            FilterValue::Null => QueryValue::Null,
            FilterValue::Bool(value) => QueryValue::Bool(*value),
            FilterValue::Number(value) => QueryValue::Number(*value),
            FilterValue::Date(value) | FilterValue::Text(value) => QueryValue::Text(value.clone()),
        };
        Self {
            field,
            operator,
            value,
        }
    }
}

/// Sort specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuerySort {
    pub field: String,
    #[serde(default)]
    pub descending: bool,
}

/// Field projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "type", content = "fields", rename_all = "snake_case")]
pub enum QueryProjection {
    #[default]
    All,
    Fields(Vec<String>),
}

/// Expression dialect carried by an advanced query plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryExpressionLanguage {
    Cel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryExpressionSpec {
    pub language: QueryExpressionLanguage,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryNamedExpression {
    pub name: String,
    pub expression: QueryExpressionSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum QuerySelection {
    Field {
        field: String,
        output_name: String,
    },
    Expression {
        name: String,
        expression: QueryExpressionSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryDirection {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryOrderKey {
    pub field: String,
    #[serde(default)]
    pub direction: QueryDirection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuerySummarySpec {
    pub field: String,
    pub function: String,
    pub output_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryFrontmatterMode {
    #[default]
    Effective,
    Persisted,
    Both,
}

/// Rich internal plan shared by frontends whose semantics exceed the compact
/// `QueryAst`. Frontends retain ownership of their syntax and compile into this
/// representation rather than making their dialect Vulcan's canonical syntax.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredQueryPlan {
    pub source: QuerySource,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_context: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub named_projections: Vec<QueryNamedExpression>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<QueryExpressionSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<Vec<QuerySelection>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order_by: Vec<QueryOrderKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_by: Vec<QueryOrderKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summary_functions: Vec<QueryNamedExpression>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summaries: Vec<QuerySummarySpec>,
    #[serde(default)]
    pub frontmatter_mode: QueryFrontmatterMode,
    #[serde(default)]
    pub include_body: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StructuredQueryGroupMeta {
    pub values: serde_json::Map<String, serde_json::Value>,
    pub count: usize,
    pub summaries: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StructuredQueryPageMeta {
    pub total_count: usize,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<StructuredQueryGroupMeta>>,
}

/// The canonical query AST.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryAst {
    pub source: QuerySource,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub predicates: Vec<QueryFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<QuerySort>,
    #[serde(default)]
    pub projection: QueryProjection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: usize,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl QueryAst {
    /// Build from the existing `NoteQuery` filter string format.
    #[must_use]
    pub fn from_note_query(query: &NoteQuery) -> Self {
        let predicates = query
            .filters
            .iter()
            .map(|filter| QueryFilter::from_filter_string(filter))
            .collect();

        Self {
            source: QuerySource::Notes,
            predicates,
            sort: query.sort_by.as_deref().map(|field| QuerySort {
                field: field.to_string(),
                descending: query.sort_descending,
            }),
            projection: QueryProjection::All,
            limit: None,
            offset: 0,
        }
    }

    /// The filters to execute: typed predicates lowered directly to
    /// structured filters, the rest as the text [`Self::to_note_query`]
    /// renders.
    fn note_filter_inputs(&self) -> Vec<crate::properties::NoteFilterInput> {
        self.predicates
            .iter()
            .map(|filter| {
                let text = filter.to_filter_string();
                match filter.as_predicate().and_then(QueryPredicate::to_parsed) {
                    Some(parsed) => crate::properties::NoteFilterInput {
                        text,
                        parsed: Some(parsed),
                    },
                    None => crate::properties::NoteFilterInput::from_text(&text),
                }
            })
            .collect()
    }

    /// Convert this AST back to a `NoteQuery` compatible form.
    ///
    pub fn to_note_query(&self) -> NoteQuery {
        NoteQuery {
            filters: self
                .predicates
                .iter()
                .map(QueryFilter::to_filter_string)
                .collect(),
            sort_by: self.sort.as_ref().map(|s| s.field.clone()),
            sort_descending: self.sort.as_ref().is_some_and(|s| s.descending),
        }
    }

    /// Parse from the human DSL:
    ///
    /// ```text
    /// from notes
    ///   [where <field> <op> <value> [and <field> <op> <value>...]]
    ///   [select <field>[,<field>...]]
    ///   [order by <field> [desc|asc]]
    ///   [limit <n>]
    ///   [offset <n>]
    /// ```
    pub fn from_dsl(input: &str) -> Result<Self, QueryError> {
        DslParser::new(input).parse()
    }

    /// Deserialize from a JSON payload.
    ///
    /// Expected shape:
    /// ```json
    /// {
    ///   "source": "notes",
    ///   "predicates": [{"field":"status","operator":"eq","value":"done"}],
    ///   "sort": {"field":"file.mtime","descending":true},
    ///   "limit": 10
    /// }
    /// ```
    pub fn from_json(input: &str) -> Result<Self, QueryError> {
        serde_json::from_str(input).map_err(|e| QueryError::InvalidJson(e.to_string()))
    }
}

// ── Execution ─────────────────────────────────────────────────────────────────

/// Execute a `QueryAst` against the vault and return a `NotesReport`.
pub fn execute_query(paths: &VaultPaths, ast: &QueryAst) -> Result<NotesReport, QueryError> {
    execute_query_with_filter(paths, ast, None)
}

/// Execute a `QueryAst` with an optional permission filter applied to note reads.
pub fn execute_query_with_filter(
    paths: &VaultPaths,
    ast: &QueryAst,
    filter: Option<&PermissionFilter>,
) -> Result<NotesReport, QueryError> {
    if !paths.cache_db().exists() {
        return Err(QueryError::CacheMissing);
    }
    crate::properties::query_notes_typed_page_in(
        &crate::note_store::DirectNoteStore::new(paths),
        paths,
        &ast.to_note_query(),
        Some(&ast.note_filter_inputs()),
        filter,
        None,
    )
    .map_err(QueryError::from)
}

/// Execute a `QueryAst` from a DSL string.
pub fn execute_query_dsl(paths: &VaultPaths, dsl: &str) -> Result<NotesReport, QueryError> {
    let ast = QueryAst::from_dsl(dsl)?;
    execute_query(paths, &ast)
}

/// Execute a `QueryAst` from a JSON payload string.
pub fn execute_query_json(paths: &VaultPaths, json: &str) -> Result<NotesReport, QueryError> {
    let ast = QueryAst::from_json(json)?;
    execute_query(paths, &ast)
}

// ── Predicate values ──────────────────────────────────────────────────────────

fn parse_query_value(value: &str) -> QueryValue {
    // strip quotes
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        return QueryValue::Text(value[1..value.len() - 1].to_string());
    }

    match value.trim().to_ascii_lowercase().as_str() {
        "null" => QueryValue::Null,
        "true" => QueryValue::Bool(true),
        "false" => QueryValue::Bool(false),
        _ => {
            if let Ok(n) = value.trim().parse::<f64>() {
                return QueryValue::Number(n);
            }
            QueryValue::Text(value.trim().to_string())
        }
    }
}

// ── DSL parser ────────────────────────────────────────────────────────────────

struct DslParser<'a> {
    tokens: Vec<&'a str>,
    pos: usize,
}

impl<'a> DslParser<'a> {
    fn new(input: &'a str) -> Self {
        // Tokenize: split on whitespace but keep quoted strings together
        let mut tokens = Vec::new();
        let mut chars = input.char_indices().peekable();
        while let Some((start, ch)) = chars.next() {
            if ch.is_whitespace() {
                continue;
            }
            if ch == '"' || ch == '\'' {
                let quote = ch;
                let mut end = start + 1;
                for (i, c) in chars.by_ref() {
                    end = i + c.len_utf8();
                    if c == quote {
                        break;
                    }
                }
                tokens.push(&input[start..end]);
            } else if ch == ',' {
                tokens.push(",");
            } else {
                let mut end = start + ch.len_utf8();
                while let Some(&(i, c)) = chars.peek() {
                    if c.is_whitespace() || c == ',' {
                        break;
                    }
                    end = i + c.len_utf8();
                    chars.next();
                }
                tokens.push(&input[start..end]);
            }
        }
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.pos).copied()
    }

    fn peek_lower(&self) -> Option<String> {
        self.peek().map(str::to_ascii_lowercase)
    }

    fn consume(&mut self) -> Option<&str> {
        let tok = self.tokens.get(self.pos).copied();
        self.pos += 1;
        tok
    }

    fn expect(&mut self, expected: &str) -> Result<(), QueryError> {
        match self.consume() {
            Some(tok) if tok.eq_ignore_ascii_case(expected) => Ok(()),
            Some(tok) => Err(QueryError::InvalidDsl(format!(
                "expected {expected:?}, got {tok:?}"
            ))),
            None => Err(QueryError::InvalidDsl(format!(
                "expected {expected:?} but reached end of input"
            ))),
        }
    }

    fn parse(mut self) -> Result<QueryAst, QueryError> {
        self.expect("from")?;
        let source_token = self
            .consume()
            .ok_or_else(|| QueryError::InvalidDsl("expected source after 'from'".to_string()))?;
        let source = match source_token.to_ascii_lowercase().as_str() {
            "notes" => QuerySource::Notes,
            other => {
                return Err(QueryError::InvalidDsl(format!(
                    "unknown source {other:?}; expected 'notes'"
                )));
            }
        };

        let mut predicates = Vec::new();
        let mut sort: Option<QuerySort> = None;
        let mut projection = QueryProjection::All;
        let mut limit: Option<usize> = None;
        let mut offset: usize = 0;

        while let Some(keyword) = self.peek_lower() {
            match keyword.as_str() {
                "where" => {
                    self.consume();
                    predicates = self.parse_predicate_list()?;
                }
                "select" => {
                    self.consume();
                    projection = self.parse_select()?;
                }
                "order" => {
                    self.consume();
                    self.expect("by")?;
                    sort = Some(self.parse_sort()?);
                }
                "limit" => {
                    self.consume();
                    limit = Some(self.parse_usize("limit")?);
                }
                "offset" => {
                    self.consume();
                    offset = self.parse_usize("offset")?;
                }
                "or" => {
                    return Err(QueryError::InvalidDsl(
                        "the query DSL has no 'or': predicates combine with 'and' only. Match alternatives with one regular expression (`file.path matches \"^(A|B)/\"`), or union several queries with an additive selection plan".to_string(),
                    ));
                }
                other => {
                    return Err(QueryError::InvalidDsl(format!(
                        "unexpected token {other:?}; expected 'where', 'select', 'order', 'limit', or 'offset'"
                    )));
                }
            }
        }

        Ok(QueryAst {
            source,
            predicates,
            sort,
            projection,
            limit,
            offset,
        })
    }

    fn parse_predicate_list(&mut self) -> Result<Vec<QueryFilter>, QueryError> {
        let mut predicates = Vec::new();
        predicates.push(self.parse_predicate()?.into());
        while let Some("and") = self.peek_lower().as_deref() {
            self.consume();
            predicates.push(self.parse_predicate()?.into());
        }
        Ok(predicates)
    }

    fn parse_predicate(&mut self) -> Result<QueryPredicate, QueryError> {
        let field = self
            .consume()
            .ok_or_else(|| QueryError::InvalidDsl("expected field name".to_string()))?
            .to_string();

        let op_str = self
            .consume()
            .ok_or_else(|| QueryError::InvalidDsl("expected operator".to_string()))?;
        let operator = match op_str.to_ascii_lowercase().as_str() {
            "=" => QueryOperator::Eq,
            "!=" => QueryOperator::Ne,
            ">" => QueryOperator::Gt,
            ">=" => QueryOperator::Gte,
            "<" => QueryOperator::Lt,
            "<=" => QueryOperator::Lte,
            "starts_with" => QueryOperator::StartsWith,
            "contains" => QueryOperator::Contains,
            "has_tag" => QueryOperator::HasTag,
            "matches" => QueryOperator::Matches,
            "matches_i" => QueryOperator::MatchesI,
            other => {
                return Err(QueryError::InvalidDsl(format!(
                    "unknown operator {other:?}; expected =, !=, >, >=, <, <=, starts_with, contains, has_tag, matches, or matches_i"
                )));
            }
        };

        let value_tok = self
            .consume()
            .ok_or_else(|| QueryError::InvalidDsl("expected value after operator".to_string()))?;
        let value = parse_query_value(value_tok);

        Ok(QueryPredicate {
            field,
            operator,
            value,
        })
    }

    fn parse_select(&mut self) -> Result<QueryProjection, QueryError> {
        let mut fields = Vec::new();
        loop {
            match self.peek() {
                Some(tok)
                    if !tok.eq_ignore_ascii_case("where")
                        && !tok.eq_ignore_ascii_case("order")
                        && !tok.eq_ignore_ascii_case("limit")
                        && !tok.eq_ignore_ascii_case("offset")
                        && tok != "," =>
                {
                    fields.push(self.consume().unwrap().to_string());
                }
                Some(",") => {
                    self.consume();
                }
                _ => break,
            }
        }
        if fields.is_empty() {
            return Err(QueryError::InvalidDsl(
                "expected at least one field after 'select'".to_string(),
            ));
        }
        Ok(QueryProjection::Fields(fields))
    }

    fn parse_sort(&mut self) -> Result<QuerySort, QueryError> {
        let field = self
            .consume()
            .ok_or_else(|| QueryError::InvalidDsl("expected field after 'order by'".to_string()))?
            .to_string();
        let descending = matches!(self.peek_lower().as_deref(), Some("desc" | "descending"));
        if descending || matches!(self.peek_lower().as_deref(), Some("asc" | "ascending")) {
            self.consume();
        }
        Ok(QuerySort { field, descending })
    }

    fn parse_usize(&mut self, label: &str) -> Result<usize, QueryError> {
        let tok = self
            .consume()
            .ok_or_else(|| QueryError::InvalidDsl(format!("expected number after '{label}'")))?;
        tok.parse::<usize>().map_err(|_| {
            QueryError::InvalidDsl(format!(
                "expected positive integer for '{label}', got {tok:?}"
            ))
        })
    }
}

// ── QueryReport ───────────────────────────────────────────────────────────────

/// Result of executing a `QueryAst`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueryReport {
    /// The serialized AST that was executed.
    pub query: QueryAst,
    /// Matched notes.
    pub notes: Vec<crate::properties::NoteRecord>,
    /// Additive selection plan used to produce the notes, when this report came from a
    /// publication selection rather than one canonical query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::selection::SelectionPlan>,
    /// Per-clause/seed reasons that selected each note.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selection_provenance: Vec<crate::selection::SelectionProvenance>,
    /// The note plan behind `notes` (QRY.5); callers keep it only for
    /// `--explain` output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<crate::plan::QueryPlanExplain>,
}

/// Execute a `QueryAst` and return a `QueryReport` (AST + results).
pub fn execute_query_report(paths: &VaultPaths, ast: QueryAst) -> Result<QueryReport, QueryError> {
    execute_query_report_with_filter(paths, ast, None)
}

pub fn execute_query_report_with_filter(
    paths: &VaultPaths,
    ast: QueryAst,
    filter: Option<&PermissionFilter>,
) -> Result<QueryReport, QueryError> {
    let mut report = execute_query_report_explained(paths, ast, filter)?;
    report.plan = None;
    Ok(report)
}

/// [`execute_query_report_with_filter`], keeping the note plan for
/// `--explain` output (QRY.5).
pub fn execute_query_report_explained(
    paths: &VaultPaths,
    ast: QueryAst,
    filter: Option<&PermissionFilter>,
) -> Result<QueryReport, QueryError> {
    execute_query_report_in(
        &crate::note_store::DirectNoteStore::new(paths),
        paths,
        ast,
        filter,
    )
}

/// [`execute_query_report_explained`] reading notes from `store` (QRY.6).
pub fn execute_query_report_in(
    store: &dyn crate::note_store::NoteStore,
    paths: &VaultPaths,
    ast: QueryAst,
    filter: Option<&PermissionFilter>,
) -> Result<QueryReport, QueryError> {
    execute_query_report_page_in(store, paths, ast, filter, None)
}

/// [`execute_query_report_in`] returning only `page` of the notes; see
/// [`crate::properties::query_notes_page_in`].
pub fn execute_query_report_page_in(
    store: &dyn crate::note_store::NoteStore,
    paths: &VaultPaths,
    ast: QueryAst,
    filter: Option<&PermissionFilter>,
    page: Option<crate::properties::NotePage>,
) -> Result<QueryReport, QueryError> {
    if !paths.cache_db().exists() {
        return Err(QueryError::CacheMissing);
    }
    let report = crate::properties::query_notes_typed_page_in(
        store,
        paths,
        &ast.to_note_query(),
        Some(&ast.note_filter_inputs()),
        filter,
        page,
    )?;
    Ok(QueryReport {
        query: ast,
        notes: report.notes,
        selection: None,
        selection_provenance: Vec::new(),
        plan: report.plan,
    })
}

// ── Tests ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn predicate(ast: &QueryAst, index: usize) -> &QueryPredicate {
        ast.predicates[index]
            .as_predicate()
            .expect("filter should be a structured predicate")
    }

    fn field_strategy() -> impl Strategy<Value = String> {
        prop_oneof![
            Just("status".to_string()),
            Just("priority".to_string()),
            Just("file.path".to_string()),
            Just("file.name".to_string()),
            // `file.*` and `properties.*` spellings are canonicalized.
            proptest::string::string_regex("[A-Za-z][A-Za-z0-9_.]{0,10}")
                .expect("field regex should be valid")
                .prop_filter("reserved prefix", |field| {
                    !field.starts_with("file.") && !field.starts_with("properties.")
                }),
        ]
    }

    fn query_value_strategy() -> impl Strategy<Value = QueryValue> {
        prop_oneof![
            Just(QueryValue::Null),
            any::<bool>().prop_map(QueryValue::Bool),
            (-1_000_i32..1_000_i32).prop_map(|value| QueryValue::Number(f64::from(value))),
            proptest::string::string_regex("[A-Za-z0-9 _/.-]{0,12}")
                .expect("text value regex should be valid")
                .prop_map(QueryValue::Text),
        ]
    }

    fn predicate_strategy() -> impl Strategy<Value = QueryPredicate> {
        (
            field_strategy(),
            prop_oneof![
                Just(QueryOperator::Eq),
                Just(QueryOperator::Ne),
                Just(QueryOperator::Gt),
                Just(QueryOperator::Gte),
                Just(QueryOperator::Lt),
                Just(QueryOperator::Lte),
                Just(QueryOperator::StartsWith),
                Just(QueryOperator::Contains),
                Just(QueryOperator::HasTag),
                Just(QueryOperator::Matches),
                Just(QueryOperator::MatchesI),
            ],
            query_value_strategy(),
        )
            .prop_map(|(field, operator, value)| QueryPredicate {
                field,
                operator,
                value,
            })
    }

    fn filter_strategy() -> impl Strategy<Value = QueryFilter> {
        prop_oneof![
            4 => predicate_strategy().prop_map(QueryFilter::from),
            1 => prop_oneof![
                Just("length(status) > 2"),
                Just("status == other && x"),
                Just("file.size > 3"),
            ]
            .prop_map(|expression| QueryFilter::Expression {
                expression: expression.to_string(),
            }),
        ]
    }

    fn sort_strategy() -> impl Strategy<Value = QuerySort> {
        (field_strategy(), any::<bool>())
            .prop_map(|(field, descending)| QuerySort { field, descending })
    }

    fn projection_strategy() -> impl Strategy<Value = QueryProjection> {
        prop_oneof![
            Just(QueryProjection::All),
            prop::collection::vec(field_strategy(), 1..4).prop_map(QueryProjection::Fields),
        ]
    }

    // ── DSL parsing tests ──────────────────────────────────────────────────────

    /// Typed predicates run as given, without a trip through filter text:
    /// text with both quote kinds, backslashes, or operator words, typed
    /// null, booleans, and numbers, regex operators, a property key with a
    /// space, and a permission filter hiding a matching private note.
    #[test]
    fn or_points_at_the_alternatives() {
        let error = QueryAst::from_dsl(
            r#"from notes where file.path starts_with "A/" or file.path starts_with "B/""#,
        )
        .expect_err("no or");
        assert!(error.to_string().contains("matches"), "{error}");
    }

    #[test]
    fn typed_predicates_execute_exactly_as_given() {
        use crate::permissions::{PathPermission, PermissionFilter, ResourceSpecifier};
        let temp = tempfile::TempDir::new().expect("temp dir");
        let root = temp.path();
        std::fs::create_dir_all(root.join(".vulcan")).expect("vulcan dir");
        for (path, frontmatter) in [
            ("Public/Quotes.md", "title: 'it''s \"quoted\"'\n"),
            ("Private/Quotes.md", "title: 'it''s \"quoted\"'\n"),
            ("Public/Backslash.md", "title: 'C:\\dir\\x'\n"),
            ("Public/Words.md", "title: \"a contains b = c\"\n"),
            (
                "Public/Typed.md",
                "done: true\ncount: 3\nempty: null\nmy field: hit\n",
            ),
            (
                "Public/Other.md",
                "done: false\ncount: 4.5\nempty: value\ncode: AB-12\n",
            ),
        ] {
            std::fs::create_dir_all(root.join(path).parent().expect("parent")).expect("dir");
            std::fs::write(root.join(path), format!("---\n{frontmatter}---\n")).expect("note");
        }
        let paths = VaultPaths::new(root);
        crate::scan_vault(&paths, crate::ScanMode::Full).expect("scan");
        let public = PermissionFilter::new(PathPermission {
            allow: vec![ResourceSpecifier::Folder("Public/**".to_string())],
            deny: Vec::new(),
        });
        let matching = |predicate: serde_json::Value, filter: Option<&PermissionFilter>| {
            let ast = QueryAst::from_json(
                &serde_json::json!({ "source": "notes", "predicates": [predicate] }).to_string(),
            )
            .expect("query json");
            let mut found = execute_query_with_filter(&paths, &ast, filter)
                .expect("query runs")
                .notes
                .into_iter()
                .map(|note| note.document_path)
                .collect::<Vec<_>>();
            found.sort();
            found
        };
        let text = |field: &str, operator: &str, value: &str| serde_json::json!({ "field": field, "operator": operator, "value": value });

        assert_eq!(
            matching(text("title", "eq", "it's \"quoted\""), None),
            ["Private/Quotes.md", "Public/Quotes.md"]
        );
        assert_eq!(
            matching(text("title", "eq", "it's \"quoted\""), Some(&public)),
            ["Public/Quotes.md"]
        );
        assert_eq!(
            matching(text("title", "eq", "C:\\dir\\x"), None),
            ["Public/Backslash.md"]
        );
        assert_eq!(
            matching(text("title", "eq", "a contains b = c"), None),
            ["Public/Words.md"]
        );
        assert_eq!(
            matching(text("title", "contains", "\"quoted"), None),
            ["Private/Quotes.md", "Public/Quotes.md"]
        );
        assert_eq!(
            matching(text("my field", "eq", "hit"), None),
            ["Public/Typed.md"]
        );
        assert_eq!(
            matching(
                serde_json::json!({ "field": "done", "operator": "eq", "value": true }),
                None
            ),
            ["Public/Typed.md"]
        );
        assert_eq!(
            matching(
                serde_json::json!({ "field": "count", "operator": "gt", "value": 3 }),
                None
            ),
            ["Public/Other.md"]
        );
        assert_eq!(
            matching(
                serde_json::json!({ "field": "empty", "operator": "eq", "value": null }),
                None
            ),
            // A missing property equals null too.
            [
                "Private/Quotes.md",
                "Public/Backslash.md",
                "Public/Quotes.md",
                "Public/Typed.md",
                "Public/Words.md"
            ]
        );
        assert_eq!(
            matching(text("code", "matches", "^AB-\\d+$"), None),
            ["Public/Other.md"]
        );
        assert_eq!(
            matching(text("code", "matches_i", "^ab-"), None),
            ["Public/Other.md"]
        );
        // A text value that reads like a number or keyword stays text.
        assert!(matching(text("count", "eq", "3"), None).is_empty());
        assert!(matching(text("done", "eq", "true"), None).is_empty());
        // Errors stay errors: an invalid regex, and `has_tag` on a property.
        for bad in [text("code", "matches", "("), text("code", "has_tag", "x")] {
            let ast = QueryAst::from_json(
                &serde_json::json!({ "source": "notes", "predicates": [bad] }).to_string(),
            )
            .expect("query json");
            assert!(execute_query(&paths, &ast).is_err(), "{ast:?}");
        }
    }

    #[test]
    fn dsl_from_notes() {
        let ast = QueryAst::from_dsl("from notes").unwrap();
        assert_eq!(ast.source, QuerySource::Notes);
        assert!(ast.predicates.is_empty());
        assert!(ast.sort.is_none());
        assert_eq!(ast.limit, None);
        assert_eq!(ast.offset, 0);
    }

    #[test]
    fn dsl_where_eq() {
        let ast = QueryAst::from_dsl("from notes where status = done").unwrap();
        assert_eq!(ast.predicates.len(), 1);
        assert_eq!(predicate(&ast, 0).field, "status");
        assert_eq!(predicate(&ast, 0).operator, QueryOperator::Eq);
        assert_eq!(
            predicate(&ast, 0).value,
            QueryValue::Text("done".to_string())
        );
    }

    #[test]
    fn dsl_where_quoted_value() {
        let ast = QueryAst::from_dsl("from notes where status = \"In Progress\"").unwrap();
        assert_eq!(
            predicate(&ast, 0).value,
            QueryValue::Text("In Progress".to_string())
        );
    }

    #[test]
    fn dsl_where_multiple_and() {
        let ast = QueryAst::from_dsl("from notes where status = done and priority > 2").unwrap();
        assert_eq!(ast.predicates.len(), 2);
        assert_eq!(predicate(&ast, 1).field, "priority");
        assert_eq!(predicate(&ast, 1).operator, QueryOperator::Gt);
        assert_eq!(predicate(&ast, 1).value, QueryValue::Number(2.0));
    }

    #[test]
    fn dsl_where_matches_operator() {
        let ast = QueryAst::from_dsl("from notes where file.name matches \"^2026-\"").unwrap();
        assert_eq!(ast.predicates.len(), 1);
        assert_eq!(predicate(&ast, 0).operator, QueryOperator::Matches);
        assert_eq!(
            predicate(&ast, 0).value,
            QueryValue::Text("^2026-".to_string())
        );
    }

    #[test]
    fn dsl_where_matches_i_operator() {
        let ast = QueryAst::from_dsl("from notes where owner matches_i \"alice\"").unwrap();
        assert_eq!(ast.predicates.len(), 1);
        assert_eq!(predicate(&ast, 0).operator, QueryOperator::MatchesI);
        assert_eq!(
            predicate(&ast, 0).value,
            QueryValue::Text("alice".to_string())
        );
    }

    #[test]
    fn dsl_order_by_desc() {
        let ast =
            QueryAst::from_dsl("from notes where status = done order by file.mtime desc").unwrap();
        let sort = ast.sort.unwrap();
        assert_eq!(sort.field, "file.mtime");
        assert!(sort.descending);
    }

    #[test]
    fn dsl_order_by_asc() {
        let ast = QueryAst::from_dsl("from notes order by title asc").unwrap();
        let sort = ast.sort.unwrap();
        assert_eq!(sort.field, "title");
        assert!(!sort.descending);
    }

    #[test]
    fn dsl_select_fields() {
        let ast = QueryAst::from_dsl("from notes select file.path, status").unwrap();
        assert_eq!(
            ast.projection,
            QueryProjection::Fields(vec!["file.path".to_string(), "status".to_string()])
        );
    }

    #[test]
    fn dsl_limit_and_offset() {
        let ast = QueryAst::from_dsl("from notes limit 10 offset 5").unwrap();
        assert_eq!(ast.limit, Some(10));
        assert_eq!(ast.offset, 5);
    }

    #[test]
    fn dsl_boolean_value() {
        let ast = QueryAst::from_dsl("from notes where reviewed = true").unwrap();
        assert_eq!(predicate(&ast, 0).value, QueryValue::Bool(true));
    }

    #[test]
    fn dsl_null_value() {
        let ast = QueryAst::from_dsl("from notes where due = null").unwrap();
        assert_eq!(predicate(&ast, 0).value, QueryValue::Null);
    }

    #[test]
    fn dsl_contains_operator() {
        let ast = QueryAst::from_dsl("from notes where tags contains sprint").unwrap();
        assert_eq!(predicate(&ast, 0).operator, QueryOperator::Contains);
        assert_eq!(
            predicate(&ast, 0).value,
            QueryValue::Text("sprint".to_string())
        );
    }

    #[test]
    fn dsl_starts_with_operator() {
        let ast =
            QueryAst::from_dsl("from notes where file.path starts_with \"Projects/\"").unwrap();
        assert_eq!(predicate(&ast, 0).operator, QueryOperator::StartsWith);
        assert_eq!(
            predicate(&ast, 0).value,
            QueryValue::Text("Projects/".to_string())
        );
    }

    #[test]
    fn dsl_unknown_source_errors() {
        let err = QueryAst::from_dsl("from tags").unwrap_err();
        assert!(matches!(err, QueryError::InvalidDsl(_)));
    }

    #[test]
    fn dsl_unknown_operator_errors() {
        let err = QueryAst::from_dsl("from notes where status like done").unwrap_err();
        assert!(matches!(err, QueryError::InvalidDsl(_)));
    }

    // ── JSON round-trip tests ──────────────────────────────────────────────────

    #[test]
    fn json_round_trip_simple() {
        let ast = QueryAst {
            source: QuerySource::Notes,
            predicates: vec![
                QueryPredicate {
                    field: "status".to_string(),
                    operator: QueryOperator::Eq,
                    value: QueryValue::Text("done".to_string()),
                }
                .into(),
                QueryFilter::Expression {
                    expression: "length(status) > 2".to_string(),
                },
            ],
            sort: Some(QuerySort {
                field: "file.mtime".to_string(),
                descending: true,
            }),
            projection: QueryProjection::All,
            limit: Some(10),
            offset: 0,
        };
        let json = serde_json::to_string(&ast).unwrap();
        let roundtripped: QueryAst = serde_json::from_str(&json).unwrap();
        assert_eq!(ast, roundtripped);
    }

    #[test]
    fn json_from_str_minimal() {
        let ast = QueryAst::from_json(r#"{"source":"notes"}"#).unwrap();
        assert_eq!(ast.source, QuerySource::Notes);
        assert!(ast.predicates.is_empty());
    }

    #[test]
    fn json_from_str_with_predicates() {
        let ast = QueryAst::from_json(
            r#"{"source":"notes","predicates":[{"field":"status","operator":"eq","value":"done"}]}"#,
        )
        .unwrap();
        assert_eq!(ast.predicates.len(), 1);
        assert_eq!(predicate(&ast, 0).field, "status");
        assert_eq!(predicate(&ast, 0).operator, QueryOperator::Eq);
        assert_eq!(
            predicate(&ast, 0).value,
            QueryValue::Text("done".to_string())
        );
    }

    #[test]
    fn json_round_trip_projection_fields() {
        let ast = QueryAst {
            source: QuerySource::Notes,
            predicates: Vec::new(),
            sort: None,
            projection: QueryProjection::Fields(vec![
                "file.path".to_string(),
                "status".to_string(),
            ]),
            limit: None,
            offset: 0,
        };

        let json = serde_json::to_string(&ast).expect("projection should serialize");
        let roundtripped = QueryAst::from_json(&json).expect("projection should deserialize");
        assert_eq!(roundtripped, ast);
    }

    // ── NoteQuery conversion tests ─────────────────────────────────────────────

    #[test]
    fn from_note_query_roundtrip() {
        let nq = NoteQuery {
            filters: vec!["status = done".to_string(), "priority >= 2".to_string()],
            sort_by: Some("file.mtime".to_string()),
            sort_descending: true,
        };
        let ast = QueryAst::from_note_query(&nq);
        assert_eq!(ast.predicates.len(), 2);
        assert_eq!(ast.sort.as_ref().unwrap().field, "file.mtime");
        assert!(ast.sort.as_ref().unwrap().descending);

        let back = ast.to_note_query();
        // Filter strings may not be byte-for-byte identical (values get re-quoted)
        // but they must parse to the same predicates
        let ast2 = QueryAst::from_note_query(&back);
        assert_eq!(ast.predicates, ast2.predicates);
        assert_eq!(ast.sort, ast2.sort);
    }

    #[test]
    fn filter_strings_roundtrip_through_the_canonical_parser() {
        for case in [
            "status = done",
            "status != done",
            "priority >= 2",
            "reviewed = true",
            "due = null",
            "tags contains sprint",
            "file.tags has_tag project",
            "file.path starts_with \"Projects/\"",
            "file.extension = md",
        ] {
            let filter = QueryFilter::from_filter_string(case);
            assert!(filter.as_predicate().is_some(), "{case}");
            assert_eq!(
                QueryFilter::from_filter_string(&filter.to_filter_string()),
                filter,
                "{case}"
            );
        }
        for case in [
            "length(status) > 2",
            "status = other_field && x",
            "file.size > 3",
        ] {
            let filter = QueryFilter::from_filter_string(case);
            assert_eq!(
                filter,
                QueryFilter::Expression {
                    expression: case.to_string()
                }
            );
            assert_eq!(filter.to_filter_string(), case);
        }
        // A JSON expression that looks like a predicate stays an expression.
        let ast = QueryAst::from_json(
            r#"{"source":"notes","predicates":[{"expression":"status = done"}]}"#,
        )
        .unwrap();
        assert_eq!(ast.to_note_query().filters, vec!["(status = done)"]);
    }

    proptest! {
        #[test]
        fn query_ast_json_roundtrips_for_generated_inputs(
            predicates in prop::collection::vec(filter_strategy(), 0..5),
            sort in prop::option::of(sort_strategy()),
            projection in projection_strategy(),
            limit in prop::option::of(0_usize..32),
            offset in 0_usize..32,
        ) {
            let ast = QueryAst {
                source: QuerySource::Notes,
                predicates,
                sort,
                projection,
                limit,
                offset,
            };

            let json = serde_json::to_string(&ast).expect("generated query AST should serialize");
            prop_assert_eq!(
                QueryAst::from_json(&json).expect("serialized query AST should deserialize"),
                ast
            );
        }

        #[test]
        fn note_query_conversion_roundtrips_generated_predicates_and_sorts(
            predicates in prop::collection::vec(filter_strategy(), 0..5),
            sort in prop::option::of(sort_strategy()),
        ) {
            let ast = QueryAst {
                source: QuerySource::Notes,
                predicates,
                sort,
                projection: QueryProjection::All,
                limit: None,
                offset: 0,
            };

            let reparsed = QueryAst::from_note_query(&ast.to_note_query());

            prop_assert_eq!(reparsed.predicates, ast.predicates);
            prop_assert_eq!(reparsed.sort, ast.sort);
        }
    }
}
