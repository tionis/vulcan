//! Full-text search over the index: the query grammar in [`parse`], note
//! filters evaluated to note sets in `filters`, and results grouped by note
//! in [`grouped`].

mod filters;
pub mod grouped;
pub mod parse;

use crate::permissions::PermissionFilter;
#[cfg(feature = "vectors")]
use crate::vector::query_hybrid_candidates;
use crate::{
    load_vault_config, parse_document, CacheDatabase, CacheError, NoteLineSpan, PropertyError,
    VaultPaths,
};
pub use parse::{
    parse_search_query, ParsedSearch, SearchAst, SearchOperator, SearchParseError, SEARCH_OPERATORS,
};
use parse::{NoteFilter, SearchExpr, SearchScope, SearchTerm, TermField};
use rusqlite::{params_from_iter, types::Value as SqlValue, Connection};
use serde::{Deserialize, Serialize};
#[cfg(feature = "vectors")]
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::fmt::{Display, Formatter, Write};
use std::fs;

#[derive(Debug)]
pub enum SearchError {
    CacheMissing,
    Cache(CacheError),
    InvalidQuery(String),
    /// The query does not parse; the error carries suggestions.
    Parse(SearchParseError),
    Json(serde_json::Error),
    Property(PropertyError),
    Sqlite(rusqlite::Error),
    #[cfg(feature = "vectors")]
    Vector(crate::VectorError),
}

impl Display for SearchError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CacheMissing => {
                formatter.write_str("cache is missing; run `vulcan scan` before searching")
            }
            Self::Cache(error) => write!(formatter, "{error}"),
            Self::InvalidQuery(error) => write!(formatter, "{error}"),
            Self::Parse(error) if error.suggestions.is_empty() => {
                write!(formatter, "{}", error.message)
            }
            Self::Parse(error) => write!(
                formatter,
                "{} (try: {})",
                error.message,
                error.suggestions.join("; ")
            ),
            Self::Json(error) => write!(formatter, "{error}"),
            Self::Property(error) => write!(formatter, "{error}"),
            Self::Sqlite(error) => write!(formatter, "{error}"),
            #[cfg(feature = "vectors")]
            Self::Vector(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for SearchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Cache(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Property(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            #[cfg(feature = "vectors")]
            Self::Vector(error) => Some(error),
            Self::Parse(error) => Some(error),
            Self::CacheMissing | Self::InvalidQuery(_) => None,
        }
    }
}

impl From<CacheError> for SearchError {
    fn from(error: CacheError) -> Self {
        Self::Cache(error)
    }
}

impl From<PropertyError> for SearchError {
    fn from(error: PropertyError) -> Self {
        Self::Property(error)
    }
}

impl From<serde_json::Error> for SearchError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<rusqlite::Error> for SearchError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

#[cfg(feature = "vectors")]
impl From<crate::VectorError> for SearchError {
    fn from(error: crate::VectorError) -> Self {
        Self::Vector(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    Keyword,
    Hybrid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SearchSort {
    #[default]
    Relevance,
    PathAsc,
    PathDesc,
    ModifiedNewest,
    ModifiedOldest,
    CreatedNewest,
    CreatedOldest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub text: String,
    pub tag: Option<String>,
    pub path_prefix: Option<String>,
    pub has_property: Option<String>,
    #[serde(default)]
    pub filters: Vec<String>,
    pub provider: Option<String>,
    pub mode: SearchMode,
    #[serde(default)]
    pub sort: Option<SearchSort>,
    #[serde(default)]
    pub match_case: Option<bool>,
    pub limit: Option<usize>,
    pub context_size: usize,
    #[serde(default)]
    pub raw_query: bool,
    #[serde(default)]
    pub fuzzy: bool,
    #[serde(default)]
    pub explain: bool,
}

impl Default for SearchQuery {
    fn default() -> Self {
        Self {
            text: String::new(),
            tag: None,
            path_prefix: None,
            has_property: None,
            filters: Vec::new(),
            provider: None,
            mode: SearchMode::Keyword,
            sort: None,
            match_case: None,
            limit: None,
            context_size: 18,
            raw_query: false,
            fuzzy: false,
            explain: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPlan {
    pub effective_query: String,
    pub semantic_text: String,
    pub tag: Option<String>,
    pub path_prefix: Option<String>,
    pub has_property: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub property_filters: Vec<String>,
    pub raw_query: bool,
    pub fuzzy_requested: bool,
    pub fuzzy_fallback_used: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parsed_query_explanation: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fuzzy_expansions: Vec<SearchFuzzyExpansion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFuzzyExpansion {
    pub term: String,
    pub candidates: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHitExplain {
    pub strategy: String,
    pub effective_query: String,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bm25: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyword_rank: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyword_contribution: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector_rank: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector_contribution: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchReport {
    pub query: String,
    pub mode: SearchMode,
    pub tag: Option<String>,
    pub path_prefix: Option<String>,
    pub has_property: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<SearchPlan>,
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaticSearchIndexReport {
    pub version: u32,
    pub documents: usize,
    pub chunks: usize,
    pub entries: Vec<StaticSearchIndexEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaticSearchIndexEntry {
    pub document_path: String,
    pub chunk_id: String,
    pub sequence_index: usize,
    pub heading_path: Vec<String>,
    pub content: String,
    pub document_title: String,
    pub aliases_text: String,
}

/// What kind of document a [`SearchHit`] is in, decided by its name as the
/// `type:` operator decides it: `.canvas` files are canvases, `.excalidraw`
/// files and `.excalidraw.md` notes drawings, and everything else notes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchDocumentType {
    #[default]
    Note,
    Canvas,
    Excalidraw,
}

impl SearchDocumentType {
    /// The type of the document at `path`.
    #[must_use]
    pub fn of_path(path: &str) -> Self {
        let path = path.to_ascii_lowercase();
        if path.ends_with(".canvas") {
            Self::Canvas
        } else if path.ends_with(".excalidraw") || path.ends_with(".excalidraw.md") {
            Self::Excalidraw
        } else {
            Self::Note
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub document_path: String,
    /// `note`, `canvas`, or `excalidraw`.
    #[serde(default)]
    pub document_type: SearchDocumentType,
    pub chunk_id: String,
    pub heading_path: Vec<String>,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub line_spans: Vec<NoteLineSpan>,
    pub rank: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explain: Option<SearchHitExplain>,
}

#[derive(Debug, Clone)]
// Independent switches of one query; an enum per pair would not read better.
#[allow(clippy::struct_excessive_bools)]
struct PreparedSearchQuery {
    effective_query: String,
    semantic_text: String,
    /// The `tag`, `path_prefix` and `has_property` options (not the
    /// query's own operators, which are expression nodes).
    tag: Option<String>,
    path_prefix: Option<String>,
    has_property: Option<String>,
    /// What reports show for those: the options, else the query's first
    /// top-level filter of each kind.
    report_tag: Option<String>,
    report_path_prefix: Option<String>,
    report_has_property: Option<String>,
    /// `--where` filters and the query's top-level bracket filters, as
    /// written, for reports.
    filters: Vec<String>,
    /// `--where` filters, as note filter strings.
    note_filters: Vec<String>,
    /// Readable notes the note filters, the query's top-level filters and
    /// the caller's scope admit; `None` when nothing narrows.
    filter_paths: Option<HashSet<String>>,
    sort: SearchSort,
    match_case: Option<bool>,
    raw_query: bool,
    fuzzy_requested: bool,
    fuzzy_fallback_used: bool,
    fuzzy_expansions: Vec<SearchFuzzyExpansion>,
    /// The text the index ranks; `None` for a raw or filter-only query.
    text: Option<SearchExpr>,
    /// The query's top-level conjuncts that are note filters alone.
    filter_conjuncts: Vec<SearchExpr>,
    /// The note sets of filters inside `text` (in `OR` or `-( )`), by
    /// their summary.
    filter_sets: HashMap<String, HashSet<String>>,
    /// Text that parsed but looks like a mistake.
    warnings: Vec<String>,
    /// Rank only: no snippets, no content unless a check needs it, no note
    /// structure (grouped search loads those for one page afterwards).
    lean: bool,
}

impl PreparedSearchQuery {
    /// The query's options, before its text is parsed.
    fn blank(query: &SearchQuery) -> Self {
        Self {
            effective_query: String::new(),
            semantic_text: String::new(),
            tag: query.tag.clone(),
            path_prefix: query.path_prefix.clone(),
            has_property: query.has_property.clone(),
            report_tag: query.tag.clone(),
            report_path_prefix: query.path_prefix.clone(),
            report_has_property: query.has_property.clone(),
            filters: query.filters.clone(),
            note_filters: query.filters.clone(),
            filter_paths: None,
            sort: query.sort.unwrap_or_default(),
            match_case: query.match_case,
            raw_query: query.raw_query,
            fuzzy_requested: query.fuzzy,
            fuzzy_fallback_used: false,
            fuzzy_expansions: Vec::new(),
            text: None,
            filter_conjuncts: Vec::new(),
            filter_sets: HashMap::new(),
            warnings: Vec::new(),
            lean: false,
        }
    }

    /// Whether the query is note filters alone: one hit per note.
    fn filter_only(&self) -> bool {
        !self.raw_query && self.text.is_none()
    }

    /// Whether candidates the index finds must be checked again: anything
    /// FTS5 cannot express exactly.
    fn needs_post_filter(&self) -> bool {
        self.match_case == Some(true)
            || self
                .text
                .as_ref()
                .is_some_and(|text| !expression_is_exact(text))
    }
}

#[derive(Debug, Clone)]
struct SearchCandidate {
    hit: SearchHit,
    content: String,
    document_title: String,
    aliases: String,
    headings: String,
}

pub fn search_vault(paths: &VaultPaths, query: &SearchQuery) -> Result<SearchReport, SearchError> {
    search_vault_with_filter(paths, query, None)
}

pub fn search_vault_with_filter(
    paths: &VaultPaths,
    query: &SearchQuery,
    filter: Option<&PermissionFilter>,
) -> Result<SearchReport, SearchError> {
    search_vault_scoped(paths, query, filter, None)
}

/// [`search_vault_with_filter`] over the notes in `scope` only (a site's
/// pages): a note-set filter applied after the query is parsed, before
/// ranking and limits, never through the query's own `path:` operators.
/// `scope` should lie within what `filter` admits.
pub fn search_vault_scoped(
    paths: &VaultPaths,
    query: &SearchQuery,
    filter: Option<&PermissionFilter>,
    scope: Option<&std::collections::BTreeSet<String>>,
) -> Result<SearchReport, SearchError> {
    let database = open_existing_cache(paths)?;
    let connection = database.connection();
    let (hits, prepared) = scoped_hits(paths, connection, query, filter, scope, false)?;
    let suggestions = if query.explain && hits.is_empty() {
        no_result_suggestions(&prepared)
    } else {
        Vec::new()
    };

    Ok(SearchReport {
        query: query.text.clone(),
        mode: query.mode,
        tag: prepared.report_tag.clone(),
        path_prefix: prepared.report_path_prefix.clone(),
        has_property: prepared.report_has_property.clone(),
        filters: prepared.filters.clone(),
        plan: query.explain.then(|| prepared.plan(&suggestions)),
        hits,
    })
}

/// The hits of `query` within `scope`, and the prepared query. `lean`
/// ranks only: hits carry no snippet and no note structure.
fn scoped_hits(
    paths: &VaultPaths,
    connection: &Connection,
    query: &SearchQuery,
    filter: Option<&PermissionFilter>,
    scope: Option<&std::collections::BTreeSet<String>>,
    lean: bool,
) -> Result<(Vec<SearchHit>, PreparedSearchQuery), SearchError> {
    let mut prepared = prepare_search_query(query)?;
    prepared.lean = lean;
    filters::resolve(paths, connection, query, &mut prepared, filter)?;
    if let Some(scope) = scope {
        prepared.filter_paths = Some(match prepared.filter_paths.take() {
            Some(matching) => matching
                .into_iter()
                .filter(|path| scope.contains(path))
                .collect(),
            None => scope.iter().cloned().collect(),
        });
    }
    let mut hits = execute_search(paths, connection, query, &prepared, filter)?;

    if hits.is_empty() && query.fuzzy && !query.raw_query {
        let expansions = fuzzy_expansions(connection, &prepared)?;
        if !expansions.is_empty() {
            prepared.apply_fuzzy_expansions(expansions);
            hits = execute_search(paths, connection, query, &prepared, filter)?;
        }
    }
    if !lean {
        annotate_hit_note_structure(paths, connection, &mut hits)?;
    }
    Ok((hits, prepared))
}

pub fn export_static_search_index(
    paths: &VaultPaths,
) -> Result<StaticSearchIndexReport, SearchError> {
    export_static_search_index_with_filter(paths, None)
}

pub fn export_static_search_index_with_filter(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<StaticSearchIndexReport, SearchError> {
    let database = open_existing_cache(paths)?;
    let connection = database.connection();
    let entries = load_static_search_index_entries(connection, filter)?;
    let documents = entries
        .iter()
        .map(|entry| entry.document_path.as_str())
        .collect::<HashSet<_>>()
        .len();

    Ok(StaticSearchIndexReport {
        version: 1,
        documents,
        chunks: entries.len(),
        entries,
    })
}

fn open_existing_cache(paths: &VaultPaths) -> Result<CacheDatabase, SearchError> {
    if !paths.cache_db().exists() {
        return Err(SearchError::CacheMissing);
    }

    CacheDatabase::open(paths).map_err(SearchError::from)
}

fn load_static_search_index_entries(
    connection: &Connection,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<StaticSearchIndexEntry>, SearchError> {
    let permission_sql =
        filter.map_or_default(|filter| filter.document_scope_sql("_static_search_permission"));
    let mut sql = permission_sql.cte;
    sql.push_str(
        "
        SELECT
            documents.path,
            chunks.id,
            chunks.sequence_index,
            chunks.heading_path,
            search_chunk_content.content,
            search_chunk_content.document_title,
            search_chunk_content.aliases
        FROM search_chunk_content
        JOIN chunks ON chunks.id = search_chunk_content.chunk_id
        JOIN documents ON documents.id = search_chunk_content.document_id
        WHERE 1 = 1
        ",
    );
    sql.push_str(&permission_sql.clause);
    sql.push_str(" ORDER BY documents.path, chunks.sequence_index");
    let params = permission_sql
        .params
        .into_iter()
        .map(SqlValue::Text)
        .collect::<Vec<_>>();
    let mut statement = connection.prepare(&sql)?;

    let rows = statement.query_map(params_from_iter(params.iter()), |row| {
        let heading_path =
            serde_json::from_str::<Vec<String>>(&row.get::<_, String>(3)?).unwrap_or_default();
        Ok(StaticSearchIndexEntry {
            document_path: row.get(0)?,
            chunk_id: row.get(1)?,
            sequence_index: row.get(2)?,
            heading_path,
            content: row.get(4)?,
            document_title: row.get(5)?,
            aliases_text: row.get(6)?,
        })
    })?;

    rows.collect::<Result<Vec<_>, _>>()
        .map_err(SearchError::from)
}

fn execute_search(
    paths: &VaultPaths,
    connection: &Connection,
    query: &SearchQuery,
    prepared: &PreparedSearchQuery,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<SearchHit>, SearchError> {
    match query.mode {
        SearchMode::Keyword => {
            keyword_search_hits(connection, query, prepared, query.limit, filter)
        }
        SearchMode::Hybrid => hybrid_search_hits(paths, connection, query, prepared, filter),
    }
}

#[allow(clippy::too_many_lines)]
fn keyword_search_hits(
    connection: &Connection,
    query: &SearchQuery,
    prepared: &PreparedSearchQuery,
    limit_override: Option<usize>,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<SearchHit>, SearchError> {
    let sort = prepared.sort;
    let post_filter = prepared.needs_post_filter();
    let candidate_query = prepared.effective_query.clone();
    let limit = limit_override
        .or(query.limit)
        .map_or(i64::MAX, |value| i64::try_from(value).unwrap_or(i64::MAX));
    // Candidates a later check may reject cannot be cut at the limit.
    let candidate_limit = if post_filter { i64::MAX } else { limit };
    let permission_sql =
        filter.map_or_default(|filter| filter.document_scope_sql("_permission_documents"));
    let use_fts = !candidate_query.trim().is_empty();
    // A lean pass skips the snippet, and the content when nothing checks it.
    let snippet_column = if prepared.lean {
        "''".to_string()
    } else {
        format!(
            "snippet(search_chunks_fts, 0, '[', ']', '…', {})",
            query.context_size
        )
    };
    let content_columns = if prepared.lean && !post_filter {
        "'', '', '', ''"
    } else {
        "search_chunk_content.content,
                search_chunk_content.document_title,
                search_chunk_content.aliases,
                search_chunk_content.headings"
    };
    let mut sql = permission_sql.cte.clone();
    if use_fts {
        let _ = write!(
            sql,
            "SELECT
                documents.path,
                chunks.id,
                chunks.heading_path,
                {snippet_column},
                bm25(search_chunks_fts, 10.0, 5.0, 3.0, 2.0),
                {content_columns}
            FROM search_chunks_fts
            JOIN search_chunk_content ON search_chunks_fts.rowid = search_chunk_content.id
            JOIN chunks ON chunks.id = search_chunk_content.chunk_id
            JOIN documents ON documents.id = search_chunk_content.document_id
            WHERE search_chunks_fts MATCH ?"
        );
    } else if prepared.filter_only() {
        // Filters alone select notes: one hit each, at its first section,
        // and notes without indexed text (empty, or frontmatter only) too.
        sql.push_str(
            "SELECT
                documents.path,
                COALESCE(chunks.id, ''),
                COALESCE(chunks.heading_path, '[]'),
                COALESCE(search_chunk_content.content, ''),
                0.0,
                COALESCE(search_chunk_content.content, ''),
                COALESCE(search_chunk_content.document_title, ''),
                COALESCE(search_chunk_content.aliases, ''),
                COALESCE(search_chunk_content.headings, '')
            FROM documents
            LEFT JOIN search_chunk_content ON search_chunk_content.id = (
                SELECT MIN(first.id) FROM search_chunk_content AS first
                WHERE first.document_id = documents.id
            )
            LEFT JOIN chunks ON chunks.id = search_chunk_content.chunk_id
            WHERE documents.extension = 'md'",
        );
    } else {
        let snippet_column = if prepared.lean {
            "''"
        } else {
            "search_chunk_content.content"
        };
        let _ = write!(
            sql,
            "SELECT
                documents.path,
                chunks.id,
                chunks.heading_path,
                {snippet_column},
                0.0,
                {content_columns}
            FROM search_chunk_content
            JOIN chunks ON chunks.id = search_chunk_content.chunk_id
            JOIN documents ON documents.id = search_chunk_content.document_id
            WHERE 1 = 1"
        );
    }

    // A broad term can match most notes. With nothing but the match to
    // filter on, rank by score alone first and run the full query over just
    // the winners (see `top_ranked_rowids`).
    let top_ranked = top_ranked_enabled()
        && use_fts
        && sort == SearchSort::Relevance
        && candidate_limit == limit
        && limit <= TOP_RANKED_MAX_LIMIT
        && permission_sql.clause.is_empty()
        && prepared.path_prefix.is_none()
        && prepared.tag.is_none()
        && prepared.has_property.is_none()
        && prepared.filter_paths.is_none();
    let fts_query = candidate_query.clone();
    let mut params = permission_sql
        .params
        .into_iter()
        .map(SqlValue::Text)
        .collect::<Vec<_>>();
    if use_fts {
        params.push(SqlValue::Text(candidate_query));
    }
    if let Some(path_prefix) = prepared.path_prefix.as_deref() {
        sql.push_str(" AND documents.path LIKE ?");
        params.push(SqlValue::Text(format!("{path_prefix}%")));
    }
    if let Some(tag) = prepared.tag.as_deref() {
        sql.push_str(
            " AND EXISTS (
                SELECT 1
                FROM tags
                WHERE tags.document_id = documents.id
                  AND tags.tag_text = ?
            )",
        );
        params.push(SqlValue::Text(tag.to_string()));
    }
    if let Some(has_property) = prepared.has_property.as_deref() {
        sql.push_str(
            " AND EXISTS (
                SELECT 1
                FROM property_values
                WHERE property_values.document_id = documents.id
                  AND property_values.key = ?
            )",
        );
        params.push(SqlValue::Text(has_property.to_string()));
    }
    // Note filters select documents before ranking and limits apply.
    if let Some(filter_paths) = prepared.filter_paths.as_ref() {
        sql.push_str(" AND documents.path IN (SELECT value FROM json_each(?))");
        params.push(SqlValue::Text(
            serde_json::to_string(filter_paths).expect("paths serialize"),
        ));
    }
    let order_clause = keyword_order_clause(sort, use_fts);
    let limit_rows = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut section_contexts = SectionContextCache::new(SECTION_CONTEXT_CACHE_BYTES);
    let ranked = if top_ranked {
        top_ranked_candidates(connection, &fts_query, limit_rows, query.context_size)?
    } else {
        None
    };
    let mut filter_batch = |candidates: &mut Vec<SearchCandidate>| {
        filter_search_candidates(
            connection,
            candidates,
            prepared,
            post_filter,
            use_fts,
            &mut section_contexts,
        )
    };
    let mut hits = if let Some(rows) = ranked {
        collect_filtered_batches(rows.into_iter(), limit_rows, &mut filter_batch)?
    } else {
        sql.push_str(&permission_sql.clause);
        sql.push_str(order_clause);
        sql.push_str(" LIMIT ?");
        params.push(SqlValue::Integer(candidate_limit));
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(params.iter()), search_candidate_row)?;
        collect_filtered_batches(rows, limit_rows, &mut filter_batch)?
    };

    if query.explain {
        for (index, hit) in hits.iter_mut().enumerate() {
            hit.explain = Some(SearchHitExplain {
                strategy: "keyword".to_string(),
                effective_query: prepared.effective_query.clone(),
                score: hit.rank,
                bm25: use_fts.then_some(hit.rank),
                keyword_rank: Some(index + 1),
                keyword_contribution: None,
                vector_rank: None,
                vector_contribution: None,
            });
        }
    }
    Ok(hits)
}

fn search_candidate_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SearchCandidate> {
    let heading_path = row.get::<_, String>(2)?;
    let document_path: String = row.get(0)?;
    Ok(SearchCandidate {
        hit: SearchHit {
            document_type: SearchDocumentType::of_path(&document_path),
            document_path,
            chunk_id: row.get(1)?,
            heading_path: serde_json::from_str(&heading_path).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?,
            snippet: row.get(3)?,
            matched_line: None,
            section_id: None,
            line_spans: Vec::new(),
            rank: row.get(4)?,
            explain: None,
        },
        content: row.get(5)?,
        document_title: row.get(6)?,
        aliases: row.get(7)?,
        headings: row.get(8)?,
    })
}

/// Largest `--limit` the score-first ranking serves; beyond it the full
/// query's own sort is no slower.
const TOP_RANKED_MAX_LIMIT: i64 = 1_000;
/// A boundary tie group up to this size is ordered by joining it whole;
/// a larger one is drawn from a walk of notes in path order.
const TOP_RANKED_TIE_JOIN_MAX: usize = 4_096;

/// Tests compare the score-first ranking with the full query's, and force
/// each of its tie-breaking strategies.
#[cfg(test)]
struct TopRankedTest {
    disabled: std::cell::Cell<bool>,
    tie_join_max: std::cell::Cell<Option<usize>>,
    used: std::cell::Cell<usize>,
}

#[cfg(test)]
thread_local! {
    static TOP_RANKED_TEST: TopRankedTest = const {
        TopRankedTest {
            disabled: std::cell::Cell::new(false),
            tie_join_max: std::cell::Cell::new(None),
            used: std::cell::Cell::new(0),
        }
    };
}

// The early return exists only in test builds, so the `if` cannot be folded.
#[allow(clippy::needless_bool)]
fn top_ranked_enabled() -> bool {
    #[cfg(test)]
    if TOP_RANKED_TEST.with(|test| test.disabled.get()) {
        return false;
    }
    true
}

fn top_ranked_tie_join_max() -> usize {
    #[cfg(test)]
    if let Some(max) = TOP_RANKED_TEST.with(|test| test.tie_join_max.get()) {
        return max;
    }
    TOP_RANKED_TIE_JOIN_MAX
}

/// The `limit` best keyword candidates for `fts_query` in the keyword order
/// (score, then note path, then chunk position), as the full query would
/// return them, or `None` when the index is inconsistent and the full query
/// should rank instead.
///
/// `bm25()` scans every match once per statement before it scores a row, so
/// one statement scores every match; joining every match to its note only
/// to break ties is what this avoids. Rows that beat the `limit`-th score
/// are taken as they are, and only the group tied with it is ordered by
/// path: whole when small, otherwise by walking notes in path order until
/// enough of it is found (most notes sharing a term ties them all). A second
/// statement then reads just the winners, with their snippets but without
/// `bm25()`, and they are ordered with the scores already computed.
fn top_ranked_candidates(
    connection: &Connection,
    fts_query: &str,
    limit: usize,
    context_size: usize,
) -> Result<Option<Vec<rusqlite::Result<SearchCandidate>>>, SearchError> {
    let mut statement = connection.prepare(
        "SELECT rowid, bm25(search_chunks_fts, 10.0, 5.0, 3.0, 2.0)
         FROM search_chunks_fts WHERE search_chunks_fts MATCH ?",
    )?;
    let mut scored = statement
        .query_map([fts_query], |row| {
            Ok((row.get::<_, f64>(1)?, row.get::<_, i64>(0)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let selected = select_top_rowids(connection, &mut scored, limit)?;
    let score_by_rowid = scored
        .iter()
        .map(|&(score, rowid)| (rowid, score))
        .collect::<HashMap<_, _>>();
    // The winners' columns, as the full query selects them, with the score
    // filled in from above and the tie-break keys appended.
    let mut statement = connection.prepare(&format!(
        "SELECT
            documents.path,
            chunks.id,
            chunks.heading_path,
            snippet(search_chunks_fts, 0, '[', ']', '…', {context_size}),
            0.0,
            search_chunk_content.content,
            search_chunk_content.document_title,
            search_chunk_content.aliases,
            search_chunk_content.headings,
            search_chunks_fts.rowid,
            chunks.sequence_index
        FROM search_chunks_fts
        JOIN search_chunk_content ON search_chunks_fts.rowid = search_chunk_content.id
        JOIN chunks ON chunks.id = search_chunk_content.chunk_id
        JOIN documents ON documents.id = search_chunk_content.document_id
        WHERE search_chunks_fts MATCH ?
          AND search_chunks_fts.rowid IN (SELECT value FROM json_each(?))"
    ))?;
    let ids = serde_json::to_string(&selected).expect("ids serialize");
    let mut rows = statement
        .query_map(rusqlite::params![fts_query, ids], |row| {
            let mut candidate = search_candidate_row(row)?;
            let rowid = row.get::<_, i64>(9)?;
            candidate.hit.rank = score_by_rowid.get(&rowid).copied().unwrap_or_default();
            Ok((candidate, row.get::<_, i64>(10)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    // Every selected row joins to its chunk and note unless the index is
    // inconsistent; then let the full query rank rather than return less.
    if rows.len() != selected.len() {
        return Ok(None);
    }
    #[cfg(test)]
    TOP_RANKED_TEST.with(|test| test.used.set(test.used.get() + 1));
    rows.sort_by(|(left, left_sequence), (right, right_sequence)| {
        left.hit
            .rank
            .partial_cmp(&right.hit.rank)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.hit.document_path.cmp(&right.hit.document_path))
            .then_with(|| left_sequence.cmp(right_sequence))
    });
    Ok(Some(
        rows.into_iter()
            .map(|(candidate, _)| Ok(candidate))
            .collect(),
    ))
}

/// The row ids of the `limit` best of `scored` (score, row id) in keyword
/// order: every row that beats the `limit`-th score, then as many of the
/// rows tied with it as fit, in note path and chunk position order.
fn select_top_rowids(
    connection: &Connection,
    scored: &mut [(f64, i64)],
    limit: usize,
) -> Result<Vec<i64>, SearchError> {
    let mut selected = Vec::with_capacity(limit.min(scored.len()));
    if scored.len() <= limit {
        selected.extend(scored.iter().map(|&(_, rowid)| rowid));
    } else if limit > 0 {
        scored.select_nth_unstable_by(limit - 1, |left, right| {
            left.0
                .partial_cmp(&right.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let boundary = scored[limit - 1].0;
        let mut tied = HashSet::new();
        for &(score, rowid) in scored.iter() {
            match score.partial_cmp(&boundary) {
                Some(std::cmp::Ordering::Less) => selected.push(rowid),
                Some(std::cmp::Ordering::Equal) => {
                    tied.insert(rowid);
                }
                _ => {}
            }
        }
        let need = limit - selected.len();
        if tied.len() == need {
            selected.extend(tied);
        } else if tied.len() <= top_ranked_tie_join_max() {
            let ids =
                serde_json::to_string(&tied.iter().collect::<Vec<_>>()).expect("ids serialize");
            let mut statement = connection.prepare(
                "SELECT search_chunk_content.id
                 FROM search_chunk_content
                 JOIN chunks ON chunks.id = search_chunk_content.chunk_id
                 JOIN documents ON documents.id = search_chunk_content.document_id
                 WHERE search_chunk_content.id IN (SELECT value FROM json_each(?))
                 ORDER BY documents.path ASC, chunks.sequence_index ASC
                 LIMIT ?",
            )?;
            let rows = statement
                .query_map(
                    rusqlite::params![ids, i64::try_from(need).unwrap_or(i64::MAX)],
                    |row| row.get::<_, i64>(0),
                )?
                .collect::<Result<Vec<_>, _>>()?;
            selected.extend(rows);
        } else {
            // Notes in path order, each note's chunks in position order;
            // stop as soon as enough of the tie group has been seen.
            let mut statement = connection.prepare(
                "SELECT search_chunk_content.id
                 FROM documents INDEXED BY idx_documents_path
                 CROSS JOIN chunks ON chunks.document_id = documents.id
                 CROSS JOIN search_chunk_content
                    ON search_chunk_content.chunk_id = chunks.id
                 ORDER BY documents.path ASC, chunks.sequence_index ASC",
            )?;
            let mut rows = statement.query([])?;
            let mut found = 0;
            while found < need {
                let Some(row) = rows.next()? else { break };
                let rowid = row.get::<_, i64>(0)?;
                if tied.contains(&rowid) {
                    selected.push(rowid);
                    found += 1;
                }
            }
        }
    }
    Ok(selected)
}

const SEARCH_CANDIDATE_BATCH_SIZE: usize = 128;

/// SQL already supplies the requested ranking. Filter bounded batches in that
/// order and stop after enough survivors; a rejected batch is not exhaustion.
fn collect_filtered_batches<I, F>(
    mut rows: I,
    limit: usize,
    mut filter: F,
) -> Result<Vec<SearchHit>, SearchError>
where
    I: Iterator<Item = Result<SearchCandidate, rusqlite::Error>>,
    F: FnMut(&mut Vec<SearchCandidate>) -> Result<(), SearchError>,
{
    let mut hits = Vec::new();
    while hits.len() < limit {
        let mut candidates = rows
            .by_ref()
            .take(SEARCH_CANDIDATE_BATCH_SIZE)
            .collect::<Result<Vec<_>, _>>()?;
        if candidates.is_empty() {
            break;
        }
        filter(&mut candidates)?;
        hits.extend(
            candidates
                .into_iter()
                .take(limit - hits.len())
                .map(|candidate| candidate.hit),
        );
    }
    Ok(hits)
}

fn filter_search_candidates(
    connection: &Connection,
    candidates: &mut Vec<SearchCandidate>,
    prepared: &PreparedSearchQuery,
    post_filter: bool,
    used_index: bool,
    section_contexts: &mut SectionContextCache,
) -> Result<(), SearchError> {
    let default_case_sensitive = prepared.match_case.unwrap_or(false);
    if let (true, Some(text)) = (post_filter, prepared.text.as_ref()) {
        let check = CandidateCheck {
            prepared,
            default_case_sensitive,
            used_index,
        };
        // Section text is loaded once per note in the batch, oversized
        // (uncached) notes included.
        let mut batch_sections = HashMap::<&str, std::rc::Rc<Vec<String>>>::new();
        if expression_contains_section_scope(text) {
            for candidate in candidates.iter() {
                let path = candidate.hit.document_path.as_str();
                if !batch_sections.contains_key(path) {
                    batch_sections.insert(path, section_contexts.get(connection, path)?);
                }
            }
        }
        let mut keep = Vec::with_capacity(candidates.len());
        for candidate in candidates.iter() {
            let sections = batch_sections.get(candidate.hit.document_path.as_str());
            let haystack = CandidateText::new(candidate);
            keep.push(check.matches(
                text,
                candidate,
                &haystack,
                sections.as_ref().map(|sections| sections.as_slice()),
                true,
            ));
        }
        let mut index = 0;
        candidates.retain(|_| {
            let retain = keep[index];
            index += 1;
            retain
        });
    }
    for candidate in candidates.iter_mut() {
        candidate.hit.matched_line = prepared.text.as_ref().and_then(|text| {
            matched_line_for_expression(text, &candidate.content, default_case_sensitive)
        });
    }
    Ok(())
}

/// A candidate's text, lowercased once for case-insensitive checks.
struct CandidateText {
    /// Body, title, aliases and headings.
    all: String,
    all_lower: String,
    content_lower: String,
}

impl CandidateText {
    fn new(candidate: &SearchCandidate) -> Self {
        let all = format!(
            "{}\n{}\n{}\n{}",
            candidate.content, candidate.document_title, candidate.aliases, candidate.headings
        );
        Self {
            all_lower: all.to_lowercase(),
            content_lower: candidate.content.to_lowercase(),
            all,
        }
    }
}

/// Evaluates a query's text over one candidate section.
struct CandidateCheck<'a> {
    prepared: &'a PreparedSearchQuery,
    default_case_sensitive: bool,
    /// Whether the index chose the candidates (so a term every match must
    /// contain is already known to be there).
    used_index: bool,
}

impl CandidateCheck<'_> {
    /// `required` holds while every ancestor is an `AND`: such a plain
    /// term was part of the index query.
    fn matches(
        &self,
        expression: &SearchExpr,
        candidate: &SearchCandidate,
        text: &CandidateText,
        sections: Option<&[String]>,
        required: bool,
    ) -> bool {
        match expression {
            SearchExpr::Term(term) => self.term_matches(term, candidate, text, required),
            SearchExpr::Regex(regex) => regex.regex.is_match(&candidate.content),
            SearchExpr::Filter(filter) => self
                .prepared
                .filter_sets
                .get(&parse::filter_key(filter))
                .is_some_and(|notes| notes.contains(&candidate.hit.document_path)),
            SearchExpr::Scoped {
                scope: SearchScope::Section,
                expression,
            } => sections.is_some_and(|sections| {
                sections.iter().any(|section| {
                    text_expression_matches(expression, section, self.default_case_sensitive)
                })
            }),
            SearchExpr::Scoped { scope, expression } => scoped_expression_matches(
                *scope,
                expression,
                &candidate.content,
                self.default_case_sensitive,
            ),
            SearchExpr::And(children) => children
                .iter()
                .all(|child| self.matches(child, candidate, text, sections, required)),
            SearchExpr::Or(children) => children
                .iter()
                .any(|child| self.matches(child, candidate, text, sections, false)),
            SearchExpr::Not(child) => !self.matches(child, candidate, text, sections, false),
        }
    }

    fn term_matches(
        &self,
        term: &SearchTerm,
        candidate: &SearchCandidate,
        text: &CandidateText,
        required: bool,
    ) -> bool {
        let case_sensitive = term_case_sensitive(term, self.default_case_sensitive);
        match (term.field, case_sensitive) {
            (TermField::Content, true) => candidate.content.contains(&term.text),
            (TermField::Content, false) => text.content_lower.contains(&term.text.to_lowercase()),
            (TermField::Any, true) => text.all.contains(&term.text),
            (TermField::Any, false) if required && self.used_index => true,
            (TermField::Any, false) => text.all_lower.contains(&term.text.to_lowercase()),
        }
    }
}

/// Whether FTS5 finds exactly what `expression` means: plain terms and
/// phrases under `AND`, `OR` and `NOT`, case-insensitive.
fn expression_is_exact(expression: &SearchExpr) -> bool {
    match expression {
        SearchExpr::Term(term) => term.field == TermField::Any && term.case_override.is_none(),
        SearchExpr::Regex(_) | SearchExpr::Filter(_) | SearchExpr::Scoped { .. } => false,
        SearchExpr::Not(child) => expression_is_exact(child),
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            children.iter().all(expression_is_exact)
        }
    }
}

fn expression_contains_section_scope(expression: &SearchExpr) -> bool {
    match expression {
        SearchExpr::Scoped {
            scope: SearchScope::Section,
            ..
        } => true,
        SearchExpr::Scoped { expression, .. } | SearchExpr::Not(expression) => {
            expression_contains_section_scope(expression)
        }
        SearchExpr::Filter(_) | SearchExpr::Regex(_) | SearchExpr::Term(_) => false,
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            children.iter().any(expression_contains_section_scope)
        }
    }
}

fn term_case_sensitive(term: &SearchTerm, default_case_sensitive: bool) -> bool {
    term.case_override.unwrap_or(default_case_sensitive)
}

fn text_contains_term(text: &str, term: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        text.contains(term)
    } else {
        text.to_lowercase().contains(&term.to_lowercase())
    }
}

fn scoped_expression_matches(
    scope: SearchScope,
    expression: &SearchExpr,
    content: &str,
    default_case_sensitive: bool,
) -> bool {
    scope_segments(scope, content)
        .into_iter()
        .filter(|segment| !segment.trim().is_empty())
        .any(|segment| text_expression_matches(expression, segment, default_case_sensitive))
}

/// The pieces of a section's text a scope matches within: lines, blank-line
/// separated blocks, or the text of task lines in the state asked for.
fn scope_segments(scope: SearchScope, content: &str) -> Vec<&str> {
    match scope {
        SearchScope::Line => content.lines().collect(),
        SearchScope::Block => content.split("\n\n").collect(),
        SearchScope::Section => vec![content],
        SearchScope::Task | SearchScope::TaskTodo | SearchScope::TaskDone => content
            .lines()
            .filter_map(parse_task_line)
            .filter(|task| task_in_scope(scope, task))
            .map(|task| task.text)
            .collect(),
    }
}

fn task_in_scope(scope: SearchScope, task: &TaskLine<'_>) -> bool {
    match scope {
        SearchScope::TaskTodo => !task.done,
        SearchScope::TaskDone => task.done,
        _ => true,
    }
}

const SECTION_CONTEXT_CACHE_BYTES: usize = 8 * 1024 * 1024;

struct SectionContextCache {
    entries: HashMap<String, (std::rc::Rc<Vec<String>>, usize)>,
    order: std::collections::VecDeque<String>,
    bytes: usize,
    budget: usize,
    #[cfg(test)]
    loads: usize,
    #[cfg(test)]
    peak_bytes: usize,
}

impl SectionContextCache {
    fn new(budget: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: std::collections::VecDeque::default(),
            bytes: 0,
            budget,
            #[cfg(test)]
            loads: 0,
            #[cfg(test)]
            peak_bytes: 0,
        }
    }

    fn get(
        &mut self,
        connection: &Connection,
        path: &str,
    ) -> Result<std::rc::Rc<Vec<String>>, SearchError> {
        if let Some((sections, _)) = self.entries.get(path) {
            return Ok(sections.clone());
        }
        #[cfg(test)]
        {
            self.loads += 1;
        }
        let sections = std::rc::Rc::new(load_document_section_context(connection, path)?);
        // Charge allocated string/vector capacities and conservative per-entry
        // bookkeeping, including both owned path copies. Allocator overhead and
        // the current document under construction are outside this reuse budget.
        let bytes = sections.iter().map(String::capacity).sum::<usize>()
            + sections.capacity() * std::mem::size_of::<String>()
            + path.len() * 2
            + 256;
        if bytes <= self.budget {
            while self.bytes + bytes > self.budget {
                let oldest = self.order.pop_front().expect("nonempty context cache");
                self.bytes -= self.entries.remove(&oldest).expect("cached context").1;
            }
            self.order.push_back(path.to_owned());
            self.entries
                .insert(path.to_owned(), (sections.clone(), bytes));
            self.bytes += bytes;
            #[cfg(test)]
            {
                self.peak_bytes = self.peak_bytes.max(self.bytes);
            }
        }
        Ok(sections)
    }
}

fn load_document_section_context(
    connection: &Connection,
    path: &str,
) -> Result<Vec<String>, SearchError> {
    let mut statement = connection.prepare_cached(
        "
        SELECT
            chunks.heading_path,
            search_chunk_content.content
        FROM search_chunk_content
        JOIN chunks ON chunks.id = search_chunk_content.chunk_id
        JOIN documents ON documents.id = search_chunk_content.document_id
        WHERE documents.path = ?1
        ORDER BY chunks.sequence_index ASC
        ",
    )?;
    let rows = statement.query_map([path], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut slots = HashMap::<String, usize>::new();
    let mut sections = Vec::<String>::new();
    for row in rows {
        let (heading_path, content) = row?;
        if let Some(&slot) = slots.get(&heading_path) {
            let existing = &mut sections[slot];
            if !existing.is_empty() {
                existing.push_str("\n\n");
            }
            existing.push_str(&content);
        } else {
            slots.insert(heading_path, sections.len());
            sections.push(content);
        }
    }
    Ok(sections)
}

fn text_expression_matches(
    expression: &SearchExpr,
    text: &str,
    default_case_sensitive: bool,
) -> bool {
    match expression {
        SearchExpr::Term(term) => text_contains_term(
            text,
            &term.text,
            term_case_sensitive(term, default_case_sensitive),
        ),
        SearchExpr::Filter(_) => true,
        SearchExpr::Regex(regex) => regex.regex.is_match(text),
        SearchExpr::Scoped { scope, expression } => {
            scoped_expression_matches(*scope, expression, text, default_case_sensitive)
        }
        SearchExpr::And(children) => children
            .iter()
            .all(|child| text_expression_matches(child, text, default_case_sensitive)),
        SearchExpr::Or(children) => children
            .iter()
            .any(|child| text_expression_matches(child, text, default_case_sensitive)),
        SearchExpr::Not(child) => !text_expression_matches(child, text, default_case_sensitive),
    }
}

#[derive(Debug, Clone, Copy)]
struct TaskLine<'a> {
    done: bool,
    text: &'a str,
}

fn parse_task_line(line: &str) -> Option<TaskLine<'_>> {
    let trimmed = line.trim_start();
    let task_prefix = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
        .unwrap_or(trimmed);
    if let Some(rest) = task_prefix.strip_prefix("[ ]") {
        return Some(TaskLine {
            done: false,
            text: rest.trim_start(),
        });
    }
    if let Some(rest) = task_prefix
        .strip_prefix("[x]")
        .or_else(|| task_prefix.strip_prefix("[X]"))
    {
        return Some(TaskLine {
            done: true,
            text: rest.trim_start(),
        });
    }
    None
}

fn matched_line_for_expression(
    expression: &SearchExpr,
    content: &str,
    default_case_sensitive: bool,
) -> Option<usize> {
    match expression {
        SearchExpr::Scoped {
            scope: SearchScope::Line,
            expression,
        } => content.lines().enumerate().find_map(|(index, line)| {
            text_expression_matches(expression, line, default_case_sensitive).then_some(index + 1)
        }),
        SearchExpr::Scoped {
            scope: scope @ (SearchScope::Task | SearchScope::TaskTodo | SearchScope::TaskDone),
            expression,
        } => content.lines().enumerate().find_map(|(index, line)| {
            let task = parse_task_line(line)?;
            (task_in_scope(*scope, &task)
                && text_expression_matches(expression, task.text, default_case_sensitive))
            .then_some(index + 1)
        }),
        SearchExpr::Scoped {
            scope: SearchScope::Block,
            expression,
        } => {
            let mut line_offset = 1_usize;
            for block in content.split("\n\n") {
                let block_line_count = block.lines().count().max(1);
                if text_expression_matches(expression, block, default_case_sensitive) {
                    return first_matching_line_in_text(expression, block, default_case_sensitive)
                        .map(|line| line_offset + line - 1)
                        .or(Some(line_offset));
                }
                line_offset += block_line_count + 1;
            }
            None
        }
        SearchExpr::Scoped { expression, .. } => {
            matched_line_for_expression(expression, content, default_case_sensitive)
        }
        _ => first_matching_line_in_text(expression, content, default_case_sensitive),
    }
}

fn first_matching_line_in_text(
    expression: &SearchExpr,
    content: &str,
    default_case_sensitive: bool,
) -> Option<usize> {
    content.lines().enumerate().find_map(|(index, line)| {
        line_matches_positive_expression_part(expression, line, default_case_sensitive)
            .then_some(index + 1)
    })
}

fn line_matches_positive_expression_part(
    expression: &SearchExpr,
    line: &str,
    default_case_sensitive: bool,
) -> bool {
    match expression {
        SearchExpr::Term(term) => text_contains_term(
            line,
            &term.text,
            term_case_sensitive(term, default_case_sensitive),
        ),
        SearchExpr::Filter(_) | SearchExpr::Not(_) => false,
        SearchExpr::Regex(regex) => regex.regex.is_match(line),
        SearchExpr::Scoped { expression, .. } => {
            line_matches_positive_expression_part(expression, line, default_case_sensitive)
        }
        SearchExpr::And(children) | SearchExpr::Or(children) => children.iter().any(|child| {
            line_matches_positive_expression_part(child, line, default_case_sensitive)
        }),
    }
}
#[cfg(feature = "vectors")]
fn hybrid_search_hits(
    paths: &VaultPaths,
    connection: &Connection,
    query: &SearchQuery,
    prepared: &PreparedSearchQuery,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<SearchHit>, SearchError> {
    let requested_limit = query.limit.unwrap_or(10).max(1);
    let candidate_limit = requested_limit.saturating_mul(4).max(10);
    let keyword_hits =
        keyword_search_hits(connection, query, prepared, Some(candidate_limit), filter)?;
    let vector_hits = query_hybrid_candidates(
        paths,
        query.provider.as_deref(),
        &prepared.semantic_text,
        candidate_limit,
    )?;
    let filtered_paths = matching_note_paths(connection, prepared, filter)?;
    let filtered_vector_hits =
        batch_filter_vector_hits(connection, vector_hits, prepared, filtered_paths.as_ref())?;

    let mut combined = HashMap::<String, SearchHit>::new();
    let mut scores = HashMap::<String, f64>::new();
    let mut keyword_positions = HashMap::<String, usize>::new();
    let mut keyword_contributions = HashMap::<String, f64>::new();
    let mut vector_positions = HashMap::<String, usize>::new();
    let mut vector_contributions = HashMap::<String, f64>::new();

    for (index, hit) in keyword_hits.iter().enumerate() {
        let score = reciprocal_rank(index);
        scores
            .entry(hit.chunk_id.clone())
            .and_modify(|current| *current += score)
            .or_insert(score);
        combined
            .entry(hit.chunk_id.clone())
            .or_insert_with(|| hit.clone());
        keyword_positions.insert(hit.chunk_id.clone(), index + 1);
        keyword_contributions.insert(hit.chunk_id.clone(), score);
    }

    for (index, hit) in filtered_vector_hits.iter().enumerate() {
        let score = reciprocal_rank(index);
        scores
            .entry(hit.chunk_id.clone())
            .and_modify(|current| *current += score)
            .or_insert(score);
        combined
            .entry(hit.chunk_id.clone())
            .or_insert_with(|| SearchHit {
                document_path: hit.document_path.clone(),
                document_type: SearchDocumentType::of_path(&hit.document_path),
                chunk_id: hit.chunk_id.clone(),
                heading_path: hit.heading_path.clone(),
                snippet: hit.snippet.clone(),
                matched_line: None,
                section_id: None,
                line_spans: Vec::new(),
                rank: 0.0,
                explain: None,
            });
        vector_positions.insert(hit.chunk_id.clone(), index + 1);
        vector_contributions.insert(hit.chunk_id.clone(), score);
    }

    let mut hits = combined
        .into_iter()
        .map(|(chunk_id, mut hit)| {
            hit.rank = scores.get(&chunk_id).copied().unwrap_or_default();
            if query.explain {
                hit.explain = Some(SearchHitExplain {
                    strategy: "hybrid".to_string(),
                    effective_query: prepared.effective_query.clone(),
                    score: hit.rank,
                    bm25: None,
                    keyword_rank: keyword_positions.get(&chunk_id).copied(),
                    keyword_contribution: keyword_contributions.get(&chunk_id).copied(),
                    vector_rank: vector_positions.get(&chunk_id).copied(),
                    vector_contribution: vector_contributions.get(&chunk_id).copied(),
                });
            }
            hit
        })
        .collect::<Vec<_>>();
    sort_hits(connection, &mut hits, prepared.sort)?;
    hits.truncate(requested_limit);
    Ok(hits)
}

#[cfg(not(feature = "vectors"))]
fn hybrid_search_hits(
    _paths: &VaultPaths,
    connection: &Connection,
    query: &SearchQuery,
    prepared: &PreparedSearchQuery,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<SearchHit>, SearchError> {
    keyword_search_hits(connection, query, prepared, query.limit, filter)
}

#[cfg(feature = "vectors")]
fn reciprocal_rank(index: usize) -> f64 {
    1.0 / (60.0 + f64::from(u32::try_from(index).unwrap_or(u32::MAX)) + 1.0)
}

#[derive(Debug, Clone, Copy)]
struct SearchHitChunkRange {
    byte_start: usize,
    byte_end: usize,
}

fn annotate_hit_note_structure(
    paths: &VaultPaths,
    connection: &Connection,
    hits: &mut [SearchHit],
) -> Result<(), SearchError> {
    let chunk_ranges = load_hit_chunk_ranges(connection, hits)?;
    if chunk_ranges.is_empty() {
        return Ok(());
    }

    let config = load_vault_config(paths).config;
    let mut parsed_notes = HashMap::<String, (String, crate::ParsedDocument)>::new();

    for hit in hits {
        let Some(range) = chunk_ranges.get(hit.chunk_id.as_str()) else {
            continue;
        };
        if !parsed_notes.contains_key(hit.document_path.as_str()) {
            let Ok(source) = fs::read_to_string(paths.vault_root().join(&hit.document_path)) else {
                continue;
            };
            let parsed = parse_document(&source, &config);
            parsed_notes.insert(hit.document_path.clone(), (source, parsed));
        }
        let (source, parsed) = parsed_notes
            .get(hit.document_path.as_str())
            .expect("parsed note should be cached");
        if let Some(located) =
            crate::locate_note_range(source, parsed, range.byte_start, range.byte_end)
        {
            hit.section_id = located.section_id;
            hit.line_spans = vec![located.line_span];
        }
    }

    Ok(())
}

fn load_hit_chunk_ranges(
    connection: &Connection,
    hits: &[SearchHit],
) -> Result<HashMap<String, SearchHitChunkRange>, SearchError> {
    let chunk_ids = hits
        .iter()
        .map(|hit| hit.chunk_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if chunk_ids.is_empty() {
        return Ok(HashMap::new());
    }

    // One JSON array parameter, however many hits.
    let id_list = serde_json::to_string(&chunk_ids).unwrap_or_default();
    let sql = "
        SELECT id, byte_offset_start, byte_offset_end
        FROM chunks
        WHERE id IN (SELECT value FROM json_each(?1))
        ";
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map([&id_list], |row| {
        let byte_start = usize::try_from(row.get::<_, i64>(1)?).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                1,
                rusqlite::types::Type::Integer,
                Box::new(error),
            )
        })?;
        let byte_end = usize::try_from(row.get::<_, i64>(2)?).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                2,
                rusqlite::types::Type::Integer,
                Box::new(error),
            )
        })?;
        Ok((
            row.get::<_, String>(0)?,
            SearchHitChunkRange {
                byte_start,
                byte_end,
            },
        ))
    })?;

    rows.collect::<Result<HashMap<_, _>, _>>()
        .map_err(SearchError::from)
}

fn keyword_order_clause(sort: SearchSort, use_fts: bool) -> &'static str {
    match sort {
        SearchSort::Relevance if use_fts => {
            " ORDER BY 5 ASC, documents.path ASC, chunks.sequence_index ASC"
        }
        SearchSort::Relevance | SearchSort::PathAsc => {
            " ORDER BY documents.path ASC, chunks.sequence_index ASC"
        }
        SearchSort::PathDesc => " ORDER BY documents.path DESC, chunks.sequence_index DESC",
        SearchSort::ModifiedNewest | SearchSort::CreatedNewest => {
            " ORDER BY documents.file_mtime DESC, documents.path ASC, chunks.sequence_index ASC"
        }
        SearchSort::ModifiedOldest | SearchSort::CreatedOldest => {
            " ORDER BY documents.file_mtime ASC, documents.path ASC, chunks.sequence_index ASC"
        }
    }
}

#[cfg(feature = "vectors")]
fn sort_hits(
    connection: &Connection,
    hits: &mut [SearchHit],
    sort: SearchSort,
) -> Result<(), SearchError> {
    match sort {
        SearchSort::Relevance => {
            hits.sort_by(|left, right| {
                right
                    .rank
                    .partial_cmp(&left.rank)
                    .unwrap_or(Ordering::Equal)
                    .then_with(|| left.document_path.cmp(&right.document_path))
                    .then_with(|| left.chunk_id.cmp(&right.chunk_id))
            });
            Ok(())
        }
        SearchSort::PathAsc => {
            hits.sort_by(|left, right| {
                left.document_path
                    .cmp(&right.document_path)
                    .then_with(|| left.chunk_id.cmp(&right.chunk_id))
            });
            Ok(())
        }
        SearchSort::PathDesc => {
            hits.sort_by(|left, right| {
                right
                    .document_path
                    .cmp(&left.document_path)
                    .then_with(|| right.chunk_id.cmp(&left.chunk_id))
            });
            Ok(())
        }
        SearchSort::ModifiedNewest
        | SearchSort::ModifiedOldest
        | SearchSort::CreatedNewest
        | SearchSort::CreatedOldest => {
            let file_mtimes = load_hit_file_mtimes(connection, hits)?;
            let newest_first =
                matches!(sort, SearchSort::ModifiedNewest | SearchSort::CreatedNewest);
            hits.sort_by(|left, right| {
                let left_mtime = file_mtimes
                    .get(left.document_path.as_str())
                    .copied()
                    .unwrap_or(0);
                let right_mtime = file_mtimes
                    .get(right.document_path.as_str())
                    .copied()
                    .unwrap_or(0);
                let ordering = if newest_first {
                    right_mtime.cmp(&left_mtime)
                } else {
                    left_mtime.cmp(&right_mtime)
                };
                ordering
                    .then_with(|| left.document_path.cmp(&right.document_path))
                    .then_with(|| left.chunk_id.cmp(&right.chunk_id))
            });
            Ok(())
        }
    }
}

#[cfg(feature = "vectors")]
fn load_hit_file_mtimes(
    connection: &Connection,
    hits: &[SearchHit],
) -> Result<HashMap<String, i64>, SearchError> {
    let document_paths = hits
        .iter()
        .map(|hit| hit.document_path.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if document_paths.is_empty() {
        return Ok(HashMap::new());
    }

    let path_list = serde_json::to_string(&document_paths).unwrap_or_default();
    let sql =
        "SELECT path, file_mtime FROM documents WHERE path IN (SELECT value FROM json_each(?1))";
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map([&path_list], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;

    rows.collect::<Result<HashMap<_, _>, _>>()
        .map_err(SearchError::from)
}

#[cfg(feature = "vectors")]
fn batch_filter_vector_hits(
    connection: &Connection,
    vector_hits: Vec<crate::vector::VectorNeighborHit>,
    prepared: &PreparedSearchQuery,
    filtered_paths: Option<&HashSet<String>>,
) -> Result<Vec<crate::vector::VectorNeighborHit>, SearchError> {
    // Apply path_prefix and filtered_paths inline — no DB needed
    let mut candidates: Vec<crate::vector::VectorNeighborHit> = vector_hits
        .into_iter()
        .filter(|hit| {
            if let Some(prefix) = prepared.path_prefix.as_deref() {
                if !hit.document_path.starts_with(prefix) {
                    return false;
                }
            }
            if let Some(paths) = filtered_paths {
                if !paths.contains(&hit.document_path) {
                    return false;
                }
            }
            true
        })
        .collect();

    if candidates.is_empty() {
        return Ok(candidates);
    }

    // If neither tag nor property filter is active, no DB queries needed
    if prepared.tag.is_none() && prepared.has_property.is_none() {
        return Ok(candidates);
    }

    // Batch query: get document IDs for all candidate paths in one query
    let placeholders = candidates
        .iter()
        .enumerate()
        .map(|(i, _)| format!("?{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT path, id FROM documents WHERE path IN ({placeholders})");
    let path_params: Vec<&dyn rusqlite::types::ToSql> = candidates
        .iter()
        .map(|hit| &hit.document_path as &dyn rusqlite::types::ToSql)
        .collect();
    let mut stmt = connection.prepare(&sql)?;
    let path_to_id: HashMap<String, String> = stmt
        .query_map(path_params.as_slice(), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<_, _>>()?;

    // Collect the document IDs that passed the path lookup
    let doc_ids: Vec<&String> = candidates
        .iter()
        .filter_map(|hit| path_to_id.get(&hit.document_path))
        .collect();

    if doc_ids.is_empty() {
        return Ok(Vec::new());
    }

    // Build set of passing document IDs (starts with all that have a known path)
    let mut passing_ids: HashSet<&str> = doc_ids.iter().map(|id| id.as_str()).collect();

    // Batch tag filter
    if let Some(tag) = prepared.tag.as_deref() {
        let id_placeholders = (1..=doc_ids.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let tag_sql = format!(
            "SELECT DISTINCT document_id FROM tags WHERE document_id IN ({id_placeholders}) AND tag_text = ?{}",
            doc_ids.len() + 1
        );
        let mut tag_params: Vec<&dyn rusqlite::types::ToSql> = doc_ids
            .iter()
            .map(|id| *id as &dyn rusqlite::types::ToSql)
            .collect();
        tag_params.push(&tag);
        let mut tag_stmt = connection.prepare(&tag_sql)?;
        let tagged_ids: HashSet<String> = tag_stmt
            .query_map(tag_params.as_slice(), |row| row.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
        passing_ids.retain(|id| tagged_ids.contains(*id));
    }

    // Batch property filter
    if let Some(property_key) = prepared.has_property.as_deref() {
        let remaining_ids: Vec<&&str> = passing_ids.iter().collect();
        if remaining_ids.is_empty() {
            return Ok(Vec::new());
        }
        let id_placeholders = (1..=remaining_ids.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let prop_sql = format!(
            "SELECT DISTINCT document_id FROM property_values WHERE document_id IN ({id_placeholders}) AND key = ?{}",
            remaining_ids.len() + 1
        );
        let mut prop_params: Vec<&dyn rusqlite::types::ToSql> = remaining_ids
            .iter()
            .map(|id| &**id as &dyn rusqlite::types::ToSql)
            .collect();
        prop_params.push(&property_key);
        let mut prop_stmt = connection.prepare(&prop_sql)?;
        let property_ids: HashSet<String> = prop_stmt
            .query_map(prop_params.as_slice(), |row| row.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
        passing_ids.retain(|id| property_ids.contains(*id));
    }

    // Filter candidates to those whose document_id passed all filters
    candidates.retain(|hit| {
        path_to_id
            .get(&hit.document_path)
            .is_some_and(|id| passing_ids.contains(id.as_str()))
    });

    Ok(candidates)
}

#[cfg(feature = "vectors")]
fn matching_note_paths(
    connection: &Connection,
    prepared: &PreparedSearchQuery,
    filter: Option<&PermissionFilter>,
) -> Result<Option<HashSet<String>>, SearchError> {
    if let Some(filter_paths) = prepared.filter_paths.as_ref() {
        // Already limited to the read scope.
        return Ok(Some(filter_paths.clone()));
    }
    let Some(filter) = filter else {
        return Ok(None);
    };
    let permission_sql = filter.document_scope_sql("_permission_documents");
    let mut sql = permission_sql.cte;
    sql.push_str(
        "SELECT documents.path
        FROM documents
        WHERE documents.extension = 'md'",
    );
    sql.push_str(&permission_sql.clause);
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map(params_from_iter(permission_sql.params.iter()), |row| {
        row.get::<_, String>(0)
    })?;
    Ok(Some(rows.collect::<Result<HashSet<_>, _>>()?))
}

fn prepare_search_query(query: &SearchQuery) -> Result<PreparedSearchQuery, SearchError> {
    let trimmed = query.text.trim();
    parse::check_query_length(trimmed).map_err(SearchError::Parse)?;
    let mut prepared = PreparedSearchQuery::blank(query);
    if query.raw_query {
        if trimmed.is_empty() {
            return Err(SearchError::InvalidQuery(
                "search query must not be empty".to_string(),
            ));
        }
        if query.match_case == Some(true) {
            return Err(SearchError::InvalidQuery(
                "global match-case is not supported with --raw-query".to_string(),
            ));
        }
        prepared.effective_query = trimmed.to_string();
        prepared.semantic_text = trimmed.to_string();
        return Ok(prepared);
    }

    let parsed = parse::parse_query(trimmed).map_err(SearchError::Parse)?;
    let split = parse::split_query(parsed.expression);
    prepared.warnings = parsed.warnings;
    for conjunct in &split.filters {
        let SearchExpr::Filter(filter) = conjunct else {
            continue;
        };
        match filter {
            NoteFilter::Tag(tag) => {
                prepared.report_tag.get_or_insert_with(|| tag.clone());
            }
            NoteFilter::Path(path) => {
                prepared
                    .report_path_prefix
                    .get_or_insert_with(|| path.clone());
            }
            NoteFilter::Has(key) => {
                prepared
                    .report_has_property
                    .get_or_insert_with(|| key.clone());
            }
            NoteFilter::Property { raw, .. } => prepared.filters.push(format!("[{raw}]")),
            _ => {}
        }
    }
    prepared.filter_conjuncts = split.filters;
    prepared.text = split.text;
    prepared.effective_query = prepared
        .text
        .as_ref()
        .and_then(|text| render_candidate_query(text, &HashMap::new()))
        .unwrap_or_default();
    prepared.semantic_text = prepared
        .text
        .as_ref()
        .map_or_else(Vec::new, collect_semantic_terms_vec)
        .join(" ");
    Ok(prepared)
}

fn quote_fts_term(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

/// The FTS5 query that finds the candidates of `expression`, or `None`
/// when the index cannot narrow them. Exact for plain terms; filters,
/// regexes and scopes read as "anything" and are checked per candidate,
/// so the query may find more than matches, never less.
fn render_candidate_query(
    expression: &SearchExpr,
    fuzzy_map: &HashMap<String, Vec<String>>,
) -> Option<String> {
    render_candidate_node(expression, fuzzy_map, 0)
}

fn render_candidate_node(
    expression: &SearchExpr,
    fuzzy_map: &HashMap<String, Vec<String>>,
    parent_precedence: u8,
) -> Option<String> {
    let (rendered, precedence) = match expression {
        SearchExpr::Term(term) => (render_fts_term(term, fuzzy_map), 4),
        // FTS5 has no unary NOT: exclusions join an AND below.
        SearchExpr::Regex(_) | SearchExpr::Filter(_) | SearchExpr::Not(_) => return None,
        SearchExpr::Scoped {
            scope: SearchScope::Section,
            expression,
        } => (render_section_scope_terms(expression, fuzzy_map)?, 4),
        // An exclusion within a scope (`line:(mix -flour)`) excludes lines,
        // not chunks: the chunk may hold it elsewhere. Only the positive
        // terms find candidates; the scope check does the rest.
        SearchExpr::Scoped { expression, .. } => {
            return render_candidate_node(
                &without_exclusions(expression),
                fuzzy_map,
                parent_precedence,
            );
        }
        SearchExpr::And(children) => {
            let positive = children
                .iter()
                .filter(|child| !matches!(child, SearchExpr::Not(_)))
                .filter_map(|child| render_candidate_node(child, fuzzy_map, 2))
                .collect::<Vec<_>>();
            if positive.is_empty() {
                return None;
            }
            let mut rendered = positive.join(" AND ");
            // Only an exclusion FTS5 states exactly may narrow: excluding
            // a wider set would lose matches.
            for child in children {
                if let SearchExpr::Not(inner) = child {
                    if expression_is_exact(inner) {
                        if let Some(inner) = render_candidate_node(inner, fuzzy_map, 3) {
                            rendered.push_str(" NOT ");
                            rendered.push_str(&inner);
                        }
                    }
                }
            }
            (rendered, 2)
        }
        SearchExpr::Or(children) => (
            children
                .iter()
                .map(|child| render_candidate_node(child, fuzzy_map, 1))
                .collect::<Option<Vec<_>>>()?
                .join(" OR "),
            1,
        ),
    };
    Some(if precedence < parent_precedence {
        format!("({rendered})")
    } else {
        rendered
    })
}

/// `expression` without the exclusions in its conjunctions.
fn without_exclusions(expression: &SearchExpr) -> SearchExpr {
    match expression {
        SearchExpr::And(children) => SearchExpr::And(
            children
                .iter()
                .filter(|child| !matches!(child, SearchExpr::Not(_)))
                .map(without_exclusions)
                .collect(),
        ),
        SearchExpr::Or(children) => {
            SearchExpr::Or(children.iter().map(without_exclusions).collect())
        }
        other => other.clone(),
    }
}

/// A section scope's terms may lie in different chunks of the section:
/// any of them finds a candidate.
fn render_section_scope_terms(
    expression: &SearchExpr,
    fuzzy_map: &HashMap<String, Vec<String>>,
) -> Option<String> {
    let mut terms = Vec::new();
    collect_positive_search_terms(expression, false, &mut terms);
    match terms.len() {
        0 => None,
        1 => Some(render_fts_term(&terms[0], fuzzy_map)),
        _ => Some(format!(
            "({})",
            terms
                .iter()
                .map(|term| render_fts_term(term, fuzzy_map))
                .collect::<Vec<_>>()
                .join(" OR ")
        )),
    }
}

fn render_fts_term(term: &SearchTerm, fuzzy_map: &HashMap<String, Vec<String>>) -> String {
    let base = quote_fts_term(&term.text);
    let base = if term.prefix {
        format!("{base}*")
    } else {
        base
    };
    if term.field == TermField::Content {
        return format!("{{content}} : {base}");
    }
    if term.quoted || term.prefix {
        return base;
    }
    let Some(normalized) = normalize_term(&term.text) else {
        return base;
    };
    let Some(expansions) = fuzzy_map
        .get(&normalized)
        .filter(|values| !values.is_empty())
    else {
        return base;
    };

    let mut variants = Vec::with_capacity(expansions.len() + 1);
    variants.push(base);
    variants.extend(expansions.iter().map(|value| quote_fts_term(value)));
    format!("({})", variants.join(" OR "))
}

fn collect_semantic_terms_vec(expression: &SearchExpr) -> Vec<String> {
    let mut terms = Vec::new();
    collect_positive_search_terms(expression, false, &mut terms);
    terms.into_iter().map(|term| term.text).collect()
}

fn collect_positive_search_terms(
    expression: &SearchExpr,
    negated: bool,
    terms: &mut Vec<SearchTerm>,
) {
    match expression {
        SearchExpr::Term(term) if !negated => terms.push(term.clone()),
        SearchExpr::Term(_) | SearchExpr::Filter(_) | SearchExpr::Regex(_) => {}
        SearchExpr::Scoped { expression, .. } => {
            collect_positive_search_terms(expression, negated, terms);
        }
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            for child in children {
                collect_positive_search_terms(child, negated, terms);
            }
        }
        SearchExpr::Not(child) => collect_positive_search_terms(child, !negated, terms),
    }
}

fn explain_search_expression(expression: &SearchExpr) -> Vec<String> {
    let mut lines = Vec::new();
    append_expression_lines(expression, 0, &mut lines);
    lines
}

fn append_expression_lines(expression: &SearchExpr, indent: usize, lines: &mut Vec<String>) {
    let prefix = "  ".repeat(indent);
    match expression {
        SearchExpr::Term(term) => {
            lines.push(format!("{prefix}TERM {}", display_search_term(term)));
        }
        SearchExpr::Filter(filter) => {
            lines.push(format!("{prefix}{}", explain_filter(filter)));
        }
        SearchExpr::Regex(regex) => {
            lines.push(format!("{prefix}REGEX /{}/", regex.pattern));
        }
        SearchExpr::Scoped { scope, expression } => {
            lines.push(format!("{prefix}{}", display_search_scope(*scope)));
            append_expression_lines(expression, indent + 1, lines);
        }
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            let name = if matches!(expression, SearchExpr::And(_)) {
                "AND"
            } else {
                "OR"
            };
            lines.push(format!("{prefix}{name}"));
            for child in children {
                append_expression_lines(child, indent + 1, lines);
            }
        }
        SearchExpr::Not(child) => {
            lines.push(format!("{prefix}NOT"));
            append_expression_lines(child, indent + 1, lines);
        }
    }
}

fn explain_filter(filter: &NoteFilter) -> String {
    match filter {
        NoteFilter::Property { raw, .. } => format!("WHERE [{raw}]"),
        other => format!("FILTER {}", parse::display_filter(other)),
    }
}

/// The one-line plan entries earlier versions printed for operators
/// (`FILTER content:x`, `FILTER task:write`), kept for readers of plans.
fn operator_plan_lines(expression: &SearchExpr, lines: &mut Vec<String>) {
    match expression {
        SearchExpr::Term(term) => {
            if term.field == TermField::Content {
                lines.push(format!("FILTER content:{}", display_search_term(term)));
            }
            match term.case_override {
                Some(true) => lines.push(format!("FILTER match-case:{}", term.text)),
                Some(false) => lines.push(format!("FILTER ignore-case:{}", term.text)),
                None => {}
            }
        }
        SearchExpr::Scoped { scope, expression } => {
            if let (
                SearchScope::Task | SearchScope::TaskTodo | SearchScope::TaskDone,
                SearchExpr::Term(term),
            ) = (scope, expression.as_ref())
            {
                lines.push(format!(
                    "FILTER {}:{}",
                    display_search_scope(*scope).to_lowercase(),
                    term.text
                ));
            }
            operator_plan_lines(expression, lines);
        }
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            for child in children {
                operator_plan_lines(child, lines);
            }
        }
        SearchExpr::Not(child) => operator_plan_lines(child, lines),
        SearchExpr::Filter(_) | SearchExpr::Regex(_) => {}
    }
}

fn display_search_term(term: &SearchTerm) -> String {
    if term.quoted {
        format!("\"{}\"", term.text)
    } else if term.prefix {
        format!("{}*", term.text)
    } else {
        term.text.clone()
    }
}

fn display_search_scope(scope: SearchScope) -> &'static str {
    match scope {
        SearchScope::Line => "LINE",
        SearchScope::Block => "BLOCK",
        SearchScope::Section => "SECTION",
        SearchScope::Task => "TASK",
        SearchScope::TaskTodo => "TASK-TODO",
        SearchScope::TaskDone => "TASK-DONE",
    }
}

fn display_search_sort(sort: SearchSort) -> &'static str {
    match sort {
        SearchSort::Relevance => "relevance",
        SearchSort::PathAsc => "path-asc",
        SearchSort::PathDesc => "path-desc",
        SearchSort::ModifiedNewest => "modified-newest",
        SearchSort::ModifiedOldest => "modified-oldest",
        SearchSort::CreatedNewest => "created-newest",
        SearchSort::CreatedOldest => "created-oldest",
    }
}

fn no_result_suggestions(prepared: &PreparedSearchQuery) -> Vec<String> {
    let mut suggestions = prepared
        .warnings
        .iter()
        .map(|warning| format!("SUGGESTION {warning}"))
        .collect::<Vec<_>>();
    let mut scopes = Vec::new();
    if let Some(text) = prepared.text.as_ref() {
        collect_task_scopes(text, &mut scopes);
    }
    for scope in [
        SearchScope::Task,
        SearchScope::TaskTodo,
        SearchScope::TaskDone,
    ] {
        if scopes.contains(&scope) {
            suggestions.push(format!(
                "SUGGESTION no tasks found in matched files for `{}:`",
                display_search_scope(scope).to_lowercase()
            ));
        }
    }
    if prepared.match_case == Some(true) {
        suggestions.push(
            "SUGGESTION try `ignore-case:` on one term or rerun without global match-case"
                .to_string(),
        );
    }
    suggestions
}

fn collect_task_scopes(expression: &SearchExpr, scopes: &mut Vec<SearchScope>) {
    match expression {
        SearchExpr::Scoped { scope, expression } => {
            if matches!(
                scope,
                SearchScope::Task | SearchScope::TaskTodo | SearchScope::TaskDone
            ) {
                scopes.push(*scope);
            }
            collect_task_scopes(expression, scopes);
        }
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            for child in children {
                collect_task_scopes(child, scopes);
            }
        }
        SearchExpr::Not(child) => collect_task_scopes(child, scopes),
        SearchExpr::Term(_) | SearchExpr::Regex(_) | SearchExpr::Filter(_) => {}
    }
}

fn fuzzy_expansion_map(expansions: &[SearchFuzzyExpansion]) -> HashMap<String, Vec<String>> {
    expansions
        .iter()
        .map(|expansion| {
            (
                normalize_term(&expansion.term).unwrap_or_else(|| expansion.term.to_lowercase()),
                expansion.candidates.clone(),
            )
        })
        .collect::<HashMap<_, _>>()
}

fn fuzzy_expansions(
    connection: &Connection,
    prepared: &PreparedSearchQuery,
) -> Result<Vec<SearchFuzzyExpansion>, SearchError> {
    let vocabulary = load_search_vocabulary(connection)?;
    let mut expansions = Vec::new();
    let mut seen = HashSet::new();
    if let Some(expression) = prepared.text.as_ref() {
        collect_fuzzy_expansions(expression, &mut seen, &mut expansions, &vocabulary, false);
    }

    Ok(expansions)
}

fn collect_fuzzy_expansions(
    expression: &SearchExpr,
    seen: &mut HashSet<String>,
    expansions: &mut Vec<SearchFuzzyExpansion>,
    vocabulary: &BTreeSet<String>,
    negated: bool,
) {
    match expression {
        SearchExpr::Term(term) if !negated && !term.quoted => {
            let Some(normalized) = normalize_term(&term.text) else {
                return;
            };
            if !seen.insert(normalized.clone()) {
                return;
            }
            let candidates = fuzzy_candidates(vocabulary, &normalized);
            if !candidates.is_empty() {
                expansions.push(SearchFuzzyExpansion {
                    term: term.text.clone(),
                    candidates,
                });
            }
        }
        SearchExpr::Term(_) | SearchExpr::Filter(_) | SearchExpr::Regex(_) => {}
        SearchExpr::Scoped { expression, .. } => {
            collect_fuzzy_expansions(expression, seen, expansions, vocabulary, negated);
        }
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            for child in children {
                collect_fuzzy_expansions(child, seen, expansions, vocabulary, negated);
            }
        }
        SearchExpr::Not(child) => {
            collect_fuzzy_expansions(child, seen, expansions, vocabulary, !negated);
        }
    }
}

fn load_search_vocabulary(connection: &Connection) -> Result<BTreeSet<String>, SearchError> {
    let mut statement = connection.prepare(
        "
        SELECT content, document_title, aliases, headings
        FROM search_chunk_content
        ",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;

    let mut vocabulary = BTreeSet::new();
    for row in rows {
        let (content, title, aliases, headings) = row?;
        for field in [content, title, aliases, headings] {
            for token in tokenize_search_text(&field) {
                vocabulary.insert(token);
            }
        }
    }
    Ok(vocabulary)
}

fn tokenize_search_text(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();

    for character in text.chars() {
        if character.is_alphanumeric() {
            current.extend(character.to_lowercase());
        } else if !current.is_empty() {
            if current.chars().count() >= 3 {
                tokens.push(current.clone());
            }
            current.clear();
        }
    }
    if !current.is_empty() && current.chars().count() >= 3 {
        tokens.push(current);
    }

    tokens
}

fn normalize_term(term: &str) -> Option<String> {
    let normalized = term
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect::<String>();
    (normalized.chars().count() >= 4).then_some(normalized)
}

fn fuzzy_candidates(vocabulary: &BTreeSet<String>, term: &str) -> Vec<String> {
    let max_distance = match term.chars().count() {
        0..=4 => 1,
        5..=8 => 2,
        _ => 3,
    };
    let mut matches = vocabulary
        .iter()
        .filter(|candidate| candidate.as_str() != term)
        .filter(|candidate| candidate.chars().next() == term.chars().next())
        .filter_map(|candidate| {
            let length_gap = candidate.chars().count().abs_diff(term.chars().count());
            if length_gap > max_distance {
                return None;
            }
            let distance = levenshtein(term, candidate);
            (distance <= max_distance).then_some((distance, candidate.clone()))
        })
        .collect::<Vec<_>>();
    matches.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then(left.1.len().cmp(&right.1.len()))
            .then(left.1.cmp(&right.1))
    });
    matches.truncate(4);
    matches.into_iter().map(|(_, value)| value).collect()
}

fn levenshtein(left: &str, right: &str) -> usize {
    let left_chars = left.chars().collect::<Vec<_>>();
    let right_chars = right.chars().collect::<Vec<_>>();
    let mut previous = (0..=right_chars.len()).collect::<Vec<_>>();
    let mut current = vec![0_usize; right_chars.len() + 1];

    for (left_index, left_char) in left_chars.iter().enumerate() {
        current[0] = left_index + 1;
        for (right_index, right_char) in right_chars.iter().enumerate() {
            let substitution_cost = usize::from(left_char != right_char);
            current[right_index + 1] = (current[right_index] + 1)
                .min(previous[right_index + 1] + 1)
                .min(previous[right_index] + substitution_cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }

    previous[right_chars.len()]
}

impl PreparedSearchQuery {
    fn apply_fuzzy_expansions(&mut self, expansions: Vec<SearchFuzzyExpansion>) {
        let fuzzy_map = fuzzy_expansion_map(&expansions);
        self.effective_query = self
            .text
            .as_ref()
            .and_then(|text| render_candidate_query(text, &fuzzy_map))
            .unwrap_or_default();
        self.fuzzy_fallback_used = true;
        self.fuzzy_expansions = expansions;
    }

    fn plan(&self, suggestions: &[String]) -> SearchPlan {
        let mut parsed_query_explanation = if self.raw_query {
            vec![format!("RAW FTS5: {}", self.effective_query)]
        } else {
            self.text
                .as_ref()
                .map_or_else(Vec::new, explain_search_expression)
        };
        for conjunct in &self.filter_conjuncts {
            parsed_query_explanation.push(match conjunct {
                SearchExpr::Filter(filter) => explain_filter(filter),
                SearchExpr::Not(child) if parse::has_lifted_text(child) => format!(
                    "EXCLUDE NOTES MATCHING {}",
                    parse::summary(&parse::unlift_text(child))
                ),
                other => format!("FILTER {}", parse::summary(other)),
            });
        }
        if let Some(tag) = self.tag.as_deref() {
            parsed_query_explanation.push(format!("FILTER tag:{tag}"));
        }
        if let Some(path_prefix) = self.path_prefix.as_deref() {
            parsed_query_explanation.push(format!("FILTER path:{path_prefix}"));
        }
        if let Some(has_property) = self.has_property.as_deref() {
            parsed_query_explanation.push(format!("FILTER has:{has_property}"));
        }
        if let Some(text) = self.text.as_ref() {
            operator_plan_lines(text, &mut parsed_query_explanation);
        }
        if self.match_case == Some(true) {
            parsed_query_explanation.push("FILTER match-case:*".to_string());
        } else if self.match_case == Some(false) {
            parsed_query_explanation.push("FILTER ignore-case:*".to_string());
        }
        parsed_query_explanation.extend(
            self.note_filters
                .iter()
                .map(|filter| format!("WHERE {filter}")),
        );
        parsed_query_explanation.push(format!("SORT {}", display_search_sort(self.sort)));
        parsed_query_explanation.extend_from_slice(suggestions);

        SearchPlan {
            effective_query: self.effective_query.clone(),
            semantic_text: self.semantic_text.clone(),
            tag: self.report_tag.clone(),
            path_prefix: self.report_path_prefix.clone(),
            has_property: self.report_has_property.clone(),
            property_filters: self.filters.clone(),
            raw_query: self.raw_query,
            fuzzy_requested: self.fuzzy_requested,
            fuzzy_fallback_used: self.fuzzy_fallback_used,
            parsed_query_explanation,
            fuzzy_expansions: self.fuzzy_expansions.clone(),
        }
    }
}

#[cfg(test)]
mod conformance_tests;
#[cfg(test)]
mod tests;
