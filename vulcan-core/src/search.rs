use crate::permissions::PermissionFilter;
use crate::properties::{
    note_paths_matching_filters, property_equals_source, property_expression_source,
};
#[cfg(feature = "vectors")]
use crate::vector::query_hybrid_candidates;
use crate::{
    load_vault_config, parse_document, CacheDatabase, CacheError, NoteLineSpan, PropertyError,
    VaultPaths,
};
use regex::Regex;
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub document_path: String,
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
struct PreparedSearchQuery {
    effective_query: String,
    semantic_text: String,
    tag: Option<String>,
    path_prefix: Option<String>,
    has_property: Option<String>,
    filters: Vec<String>,
    /// `--where` and bracket filters, as note filter strings.
    note_filters: Vec<String>,
    /// Readable notes matching `note_filters` (and the read scope); `None`
    /// when there are no note filters.
    filter_paths: Option<HashSet<String>>,
    sort: SearchSort,
    match_case: Option<bool>,
    file_terms: Vec<String>,
    content_terms: Vec<SearchTerm>,
    match_case_terms: Vec<String>,
    ignore_case_terms: Vec<String>,
    task_terms: Vec<String>,
    task_todo_terms: Vec<String>,
    task_done_terms: Vec<String>,
    raw_query: bool,
    fuzzy_requested: bool,
    fuzzy_fallback_used: bool,
    fuzzy_expansions: Vec<SearchFuzzyExpansion>,
    expression: Option<SearchExpr>,
}

#[derive(Debug, Clone)]
enum SearchExpr {
    Term(SearchTerm),
    BracketFilter(String),
    Regex(SearchRegexTerm),
    Scoped {
        scope: SearchScope,
        expression: Box<SearchExpr>,
    },
    And(Vec<SearchExpr>),
    Or(Vec<SearchExpr>),
    Not(Box<SearchExpr>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchScope {
    Line,
    Block,
    Section,
}

#[derive(Debug, Clone)]
struct SearchTerm {
    text: String,
    quoted: bool,
    case_override: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchRegexTarget {
    Content,
    Path,
}

#[derive(Debug, Clone)]
struct SearchRegexTerm {
    pattern: String,
    target: SearchRegexTarget,
    regex: Regex,
}

#[derive(Debug, Clone)]
enum LexedToken {
    Term(SearchTerm),
    BracketFilter(String),
    Regex {
        pattern: String,
        target: SearchRegexTarget,
    },
    Negation,
    OpenParen,
    CloseParen,
}

#[derive(Debug, Default)]
struct InlineFilterState {
    tag: Option<String>,
    path_prefix: Option<String>,
    has_property: Option<String>,
    filters: Vec<String>,
    filter_expressions: Vec<String>,
    invalid_filter: Option<String>,
    file_terms: Vec<String>,
    content_terms: Vec<SearchTerm>,
    match_case_terms: Vec<String>,
    ignore_case_terms: Vec<String>,
    task_terms: Vec<String>,
    task_todo_terms: Vec<String>,
    task_done_terms: Vec<String>,
    positive_terms: usize,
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
    let mut prepared = prepare_search_query(query)?;
    if !prepared.note_filters.is_empty() {
        prepared.filter_paths = Some(note_paths_matching_filters(
            paths,
            &prepared.note_filters,
            filter,
        )?);
    }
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
    annotate_hit_note_structure(paths, connection, &mut hits)?;
    let suggestions = if query.explain && hits.is_empty() {
        no_result_suggestions(&query.text, &prepared)
    } else {
        Vec::new()
    };

    Ok(SearchReport {
        query: query.text.clone(),
        mode: query.mode,
        tag: prepared.tag.clone(),
        path_prefix: prepared.path_prefix.clone(),
        has_property: prepared.has_property.clone(),
        filters: prepared.filters.clone(),
        plan: query.explain.then(|| prepared.plan(&suggestions)),
        hits,
    })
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
    let has_section_scope = prepared
        .expression
        .as_ref()
        .is_some_and(expression_contains_section_scope);
    let has_regex = prepared
        .expression
        .as_ref()
        .is_some_and(expression_contains_regex);
    let full_scan_for_regex = prepared.expression.as_ref().is_some_and(|expression| {
        expression_contains_regex(expression) && expression_contains_or(expression)
    });
    let candidate_query = section_candidate_query(prepared)
        .filter(|_| has_section_scope)
        .unwrap_or_else(|| prepared.effective_query.clone());
    let limit = limit_override
        .or(query.limit)
        .map_or(i64::MAX, |value| i64::try_from(value).unwrap_or(i64::MAX));
    let candidate_limit = if has_section_scope || has_regex || full_scan_for_regex {
        i64::MAX
    } else {
        limit
    };
    let permission_sql =
        filter.map_or_default(|filter| filter.document_scope_sql("_permission_documents"));
    let use_fts = !full_scan_for_regex && !candidate_query.trim().is_empty();
    let mut sql = permission_sql.cte.clone();
    if use_fts {
        let _ = write!(
            sql,
            "SELECT
                documents.path,
                chunks.id,
                chunks.heading_path,
                snippet(search_chunks_fts, 0, '[', ']', '…', {context_size}),
                bm25(search_chunks_fts, 10.0, 5.0, 3.0, 2.0),
                search_chunk_content.content,
                search_chunk_content.document_title,
                search_chunk_content.aliases,
                search_chunk_content.headings
            FROM search_chunks_fts
            JOIN search_chunk_content ON search_chunks_fts.rowid = search_chunk_content.id
            JOIN chunks ON chunks.id = search_chunk_content.chunk_id
            JOIN documents ON documents.id = search_chunk_content.document_id
            WHERE search_chunks_fts MATCH ?",
            context_size = query.context_size
        );
    } else {
        sql.push_str(
            "SELECT
                documents.path,
                chunks.id,
                chunks.heading_path,
                search_chunk_content.content,
                0.0,
                search_chunk_content.content,
                search_chunk_content.document_title,
                search_chunk_content.aliases,
                search_chunk_content.headings
            FROM search_chunk_content
            JOIN chunks ON chunks.id = search_chunk_content.chunk_id
            JOIN documents ON documents.id = search_chunk_content.document_id
            WHERE 1 = 1",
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
        && prepared.file_terms.is_empty()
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
    for term in &prepared.file_terms {
        sql.push_str(" AND documents.filename LIKE ?");
        params.push(SqlValue::Text(format!("%{term}%")));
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
    let mut hits = if let Some(rows) = ranked {
        collect_filtered_batches(rows.into_iter(), limit_rows, |candidates| {
            filter_search_candidates(connection, candidates, prepared, &mut section_contexts)
        })?
    } else {
        sql.push_str(&permission_sql.clause);
        sql.push_str(order_clause);
        sql.push_str(" LIMIT ?");
        params.push(SqlValue::Integer(candidate_limit));
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(params.iter()), search_candidate_row)?;
        collect_filtered_batches(rows, limit_rows, |candidates| {
            filter_search_candidates(connection, candidates, prepared, &mut section_contexts)
        })?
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
    Ok(SearchCandidate {
        hit: SearchHit {
            document_path: row.get(0)?,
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
    section_contexts: &mut SectionContextCache,
) -> Result<(), SearchError> {
    let default_case_sensitive = prepared.match_case.unwrap_or(false);
    apply_content_filters(candidates, &prepared.content_terms, default_case_sensitive);
    apply_scope_filters(
        connection,
        candidates,
        prepared.expression.as_ref(),
        default_case_sensitive,
        section_contexts,
    )?;
    apply_task_filters(
        candidates,
        &prepared.task_terms,
        &prepared.task_todo_terms,
        &prepared.task_done_terms,
        default_case_sensitive,
    );
    apply_case_filters(
        candidates,
        prepared.expression.as_ref(),
        default_case_sensitive,
    );
    annotate_matched_lines(candidates, prepared, default_case_sensitive);
    Ok(())
}

fn apply_content_filters(
    candidates: &mut Vec<SearchCandidate>,
    terms: &[SearchTerm],
    default_case_sensitive: bool,
) {
    if terms.is_empty() {
        return;
    }

    candidates.retain(|candidate| {
        terms.iter().all(|term| {
            text_contains_term(
                &candidate.content,
                &term.text,
                term_case_sensitive(term, default_case_sensitive),
            )
        })
    });
}

fn apply_scope_filters(
    connection: &Connection,
    candidates: &mut Vec<SearchCandidate>,
    expression: Option<&SearchExpr>,
    default_case_sensitive: bool,
    section_contexts: &mut SectionContextCache,
) -> Result<(), SearchError> {
    let Some(expression) =
        expression.filter(|expression| expression_requires_post_filter(expression))
    else {
        return Ok(());
    };

    if expression_contains_section_scope(expression) {
        // Evaluate one document at a time, including oversized (uncached)
        // contexts. Only candidate indexes, not document bodies, span the batch.
        let mut documents = HashMap::<&str, Vec<usize>>::new();
        for (index, candidate) in candidates.iter().enumerate() {
            documents
                .entry(&candidate.hit.document_path)
                .or_default()
                .push(index);
        }
        let mut keep = vec![false; candidates.len()];
        for (path, indexes) in documents {
            let sections = section_contexts.get(connection, path)?;
            for index in indexes {
                keep[index] = candidate_matches_scope_filters(
                    expression,
                    &candidates[index],
                    Some(&sections),
                    default_case_sensitive,
                );
            }
        }
        let mut index = 0;
        candidates.retain(|_| {
            let retain = keep[index];
            index += 1;
            retain
        });
    } else {
        candidates.retain(|candidate| {
            candidate_matches_scope_filters(expression, candidate, None, default_case_sensitive)
        });
    }
    Ok(())
}

fn expression_contains_scope(expression: &SearchExpr) -> bool {
    match expression {
        SearchExpr::Scoped { .. } => true,
        SearchExpr::BracketFilter(_) | SearchExpr::Regex(_) | SearchExpr::Term(_) => false,
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            children.iter().any(expression_contains_scope)
        }
        SearchExpr::Not(child) => expression_contains_scope(child),
    }
}

fn expression_contains_regex(expression: &SearchExpr) -> bool {
    match expression {
        SearchExpr::Regex(_) => true,
        SearchExpr::Term(_) | SearchExpr::BracketFilter(_) => false,
        SearchExpr::Scoped { expression, .. } => expression_contains_regex(expression),
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            children.iter().any(expression_contains_regex)
        }
        SearchExpr::Not(child) => expression_contains_regex(child),
    }
}

fn expression_contains_or(expression: &SearchExpr) -> bool {
    match expression {
        SearchExpr::Or(_) => true,
        SearchExpr::Term(_) | SearchExpr::BracketFilter(_) | SearchExpr::Regex(_) => false,
        SearchExpr::Scoped { expression, .. } => expression_contains_or(expression),
        SearchExpr::And(children) => children.iter().any(expression_contains_or),
        SearchExpr::Not(child) => expression_contains_or(child),
    }
}

fn expression_contains_case_override(expression: &SearchExpr) -> bool {
    match expression {
        SearchExpr::Term(term) => term.case_override.is_some(),
        SearchExpr::BracketFilter(_) | SearchExpr::Regex(_) => false,
        SearchExpr::Scoped { expression, .. } => expression_contains_case_override(expression),
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            children.iter().any(expression_contains_case_override)
        }
        SearchExpr::Not(child) => expression_contains_case_override(child),
    }
}

fn expression_requires_post_filter(expression: &SearchExpr) -> bool {
    expression_contains_scope(expression) || expression_contains_regex(expression)
}

fn expression_contains_section_scope(expression: &SearchExpr) -> bool {
    match expression {
        SearchExpr::Scoped {
            scope: SearchScope::Section,
            ..
        } => true,
        SearchExpr::Scoped { expression, .. } => expression_contains_section_scope(expression),
        SearchExpr::BracketFilter(_) | SearchExpr::Regex(_) | SearchExpr::Term(_) => false,
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            children.iter().any(expression_contains_section_scope)
        }
        SearchExpr::Not(child) => expression_contains_section_scope(child),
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

fn candidate_matches_scope_filters(
    expression: &SearchExpr,
    candidate: &SearchCandidate,
    sections: Option<&[String]>,
    default_case_sensitive: bool,
) -> bool {
    match expression {
        SearchExpr::Term(_) | SearchExpr::BracketFilter(_) => true,
        SearchExpr::Regex(regex) => regex_matches_candidate(regex, candidate),
        SearchExpr::Scoped { scope, expression } => {
            if *scope == SearchScope::Section {
                sections.is_some_and(|sections| {
                    sections.iter().any(|section| {
                        text_expression_matches(expression, section, default_case_sensitive)
                    })
                })
            } else {
                scoped_expression_matches(
                    *scope,
                    expression,
                    &candidate.content,
                    default_case_sensitive,
                )
            }
        }
        SearchExpr::And(children) => children.iter().all(|child| {
            candidate_matches_scope_filters(child, candidate, sections, default_case_sensitive)
        }),
        SearchExpr::Or(children) => children.iter().any(|child| {
            candidate_matches_scope_filters(child, candidate, sections, default_case_sensitive)
        }),
        SearchExpr::Not(child) => {
            !candidate_matches_scope_filters(child, candidate, sections, default_case_sensitive)
        }
    }
}

fn regex_matches_candidate(regex: &SearchRegexTerm, candidate: &SearchCandidate) -> bool {
    match regex.target {
        SearchRegexTarget::Content => regex.regex.is_match(&candidate.content),
        SearchRegexTarget::Path => regex.regex.is_match(&candidate.hit.document_path),
    }
}

fn scoped_expression_matches(
    scope: SearchScope,
    expression: &SearchExpr,
    content: &str,
    default_case_sensitive: bool,
) -> bool {
    split_scope_segments(scope, content)
        .into_iter()
        .filter(|segment| !segment.trim().is_empty())
        .any(|segment| text_expression_matches(expression, segment, default_case_sensitive))
}

fn split_scope_segments(scope: SearchScope, content: &str) -> Vec<&str> {
    match scope {
        SearchScope::Line => content.lines().collect(),
        SearchScope::Block => content.split("\n\n").collect(),
        SearchScope::Section => vec![content],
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
        SearchExpr::BracketFilter(_) => true,
        SearchExpr::Regex(regex) => match regex.target {
            SearchRegexTarget::Content => regex.regex.is_match(text),
            SearchRegexTarget::Path => false,
        },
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

fn apply_case_filters(
    candidates: &mut Vec<SearchCandidate>,
    expression: Option<&SearchExpr>,
    default_case_sensitive: bool,
) {
    let Some(expression) = expression else {
        return;
    };
    if !default_case_sensitive && !expression_contains_case_override(expression) {
        return;
    }

    candidates.retain(|candidate| {
        let haystack = format!(
            "{}\n{}\n{}\n{}",
            candidate.content, candidate.document_title, candidate.aliases, candidate.headings
        );
        text_expression_matches(expression, &haystack, default_case_sensitive)
    });
}

fn apply_task_filters(
    candidates: &mut Vec<SearchCandidate>,
    task_terms: &[String],
    task_todo_terms: &[String],
    task_done_terms: &[String],
    default_case_sensitive: bool,
) {
    if task_terms.is_empty() && task_todo_terms.is_empty() && task_done_terms.is_empty() {
        return;
    }

    candidates.retain(|candidate| {
        let task_lines = candidate
            .content
            .lines()
            .filter_map(parse_task_line)
            .collect::<Vec<_>>();

        matches_task_terms(
            &task_lines,
            task_terms,
            TaskMatch::Any,
            default_case_sensitive,
        ) && matches_task_terms(
            &task_lines,
            task_todo_terms,
            TaskMatch::Todo,
            default_case_sensitive,
        ) && matches_task_terms(
            &task_lines,
            task_done_terms,
            TaskMatch::Done,
            default_case_sensitive,
        )
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskMatch {
    Any,
    Todo,
    Done,
}

fn matches_task_terms(
    task_lines: &[TaskLine<'_>],
    terms: &[String],
    mode: TaskMatch,
    case_sensitive: bool,
) -> bool {
    if terms.is_empty() {
        return true;
    }

    terms.iter().all(|term| {
        task_lines
            .iter()
            .filter(|line| match mode {
                TaskMatch::Any => true,
                TaskMatch::Todo => !line.done,
                TaskMatch::Done => line.done,
            })
            .any(|line| text_contains_term(line.text, term, case_sensitive))
    })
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

fn annotate_matched_lines(
    candidates: &mut [SearchCandidate],
    prepared: &PreparedSearchQuery,
    default_case_sensitive: bool,
) {
    for candidate in candidates {
        candidate.hit.matched_line =
            matched_line_for_candidate(candidate, prepared, default_case_sensitive);
    }
}

fn matched_line_for_candidate(
    candidate: &SearchCandidate,
    prepared: &PreparedSearchQuery,
    default_case_sensitive: bool,
) -> Option<usize> {
    if let Some(expression) = prepared.expression.as_ref() {
        if let Some(line) =
            matched_line_for_expression(expression, &candidate.content, default_case_sensitive)
        {
            return Some(line);
        }
    }

    if let Some(line) = first_matching_line_for_terms(
        &candidate.content,
        &prepared.content_terms,
        default_case_sensitive,
    ) {
        return Some(line);
    }

    first_matching_task_line(
        &candidate.content,
        &prepared.task_terms,
        &prepared.task_todo_terms,
        &prepared.task_done_terms,
        default_case_sensitive,
    )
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
        SearchExpr::BracketFilter(_)
        | SearchExpr::Regex(SearchRegexTerm {
            target: SearchRegexTarget::Path,
            ..
        })
        | SearchExpr::Not(_) => false,
        SearchExpr::Regex(regex) => regex.regex.is_match(line),
        SearchExpr::Scoped { expression, .. } => {
            line_matches_positive_expression_part(expression, line, default_case_sensitive)
        }
        SearchExpr::And(children) | SearchExpr::Or(children) => children.iter().any(|child| {
            line_matches_positive_expression_part(child, line, default_case_sensitive)
        }),
    }
}

fn first_matching_line_for_terms(
    content: &str,
    terms: &[SearchTerm],
    default_case_sensitive: bool,
) -> Option<usize> {
    content.lines().enumerate().find_map(|(index, line)| {
        terms
            .iter()
            .any(|term| {
                text_contains_term(
                    line,
                    &term.text,
                    term_case_sensitive(term, default_case_sensitive),
                )
            })
            .then_some(index + 1)
    })
}

fn first_matching_task_line(
    content: &str,
    task_terms: &[String],
    task_todo_terms: &[String],
    task_done_terms: &[String],
    default_case_sensitive: bool,
) -> Option<usize> {
    if task_terms.is_empty() && task_todo_terms.is_empty() && task_done_terms.is_empty() {
        return None;
    }

    content.lines().enumerate().find_map(|(index, line)| {
        let task_line = parse_task_line(line)?;
        let matches_any = task_terms
            .iter()
            .any(|term| text_contains_term(task_line.text, term, default_case_sensitive));
        let matches_todo = !task_line.done
            && task_todo_terms
                .iter()
                .any(|term| text_contains_term(task_line.text, term, default_case_sensitive));
        let matches_done = task_line.done
            && task_done_terms
                .iter()
                .any(|term| text_contains_term(task_line.text, term, default_case_sensitive));
        (matches_any || matches_todo || matches_done).then_some(index + 1)
    })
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
    if trimmed.is_empty() {
        return Err(SearchError::InvalidQuery(
            "search query must not be empty".to_string(),
        ));
    }
    if query.raw_query {
        if query.match_case == Some(true) {
            return Err(SearchError::InvalidQuery(
                "global match-case is not supported with --raw-query".to_string(),
            ));
        }
        return Ok(PreparedSearchQuery {
            effective_query: trimmed.to_string(),
            semantic_text: trimmed.to_string(),
            tag: query.tag.clone(),
            path_prefix: query.path_prefix.clone(),
            has_property: query.has_property.clone(),
            filters: query.filters.clone(),
            note_filters: query.filters.clone(),
            filter_paths: None,
            sort: query.sort.unwrap_or_default(),
            match_case: query.match_case,
            file_terms: Vec::new(),
            content_terms: Vec::new(),
            match_case_terms: Vec::new(),
            ignore_case_terms: Vec::new(),
            task_terms: Vec::new(),
            task_todo_terms: Vec::new(),
            task_done_terms: Vec::new(),
            raw_query: true,
            fuzzy_requested: query.fuzzy,
            fuzzy_fallback_used: false,
            fuzzy_expansions: Vec::new(),
            expression: None,
        });
    }

    let tokens = lex_search_query(trimmed);
    let expression = parse_search_expression(&tokens)?;
    let mut note_filters = query.filters.clone();
    let mut filter_state = InlineFilterState::default();
    let filtered_expression = extract_inline_filters(expression, &mut filter_state, false);
    if let Some(error) = filter_state.invalid_filter.take() {
        return Err(SearchError::InvalidQuery(error));
    }

    if filter_state.positive_terms == 0 {
        return Err(SearchError::InvalidQuery(
            "search query must contain at least one term or quoted phrase".to_string(),
        ));
    }

    let expression = filtered_expression;
    let base_query = expression
        .as_ref()
        .and_then(|expr| compose_optional_fts_query(expr, &HashMap::new()));
    let content_query = render_content_filters(&filter_state.content_terms);
    let effective_query = combine_fts_clauses(base_query.as_deref(), content_query.as_deref());
    let mut semantic_parts = expression
        .as_ref()
        .map_or_else(Vec::new, collect_semantic_terms_vec);
    semantic_parts.extend(
        filter_state
            .content_terms
            .iter()
            .map(|term| term.text.clone()),
    );
    let semantic_text = semantic_parts.join(" ");
    let mut filters = query.filters.clone();
    filters.extend(filter_state.filters);
    note_filters.extend(filter_state.filter_expressions);

    Ok(PreparedSearchQuery {
        effective_query,
        semantic_text,
        tag: query.tag.clone().or(filter_state.tag),
        path_prefix: query.path_prefix.clone().or(filter_state.path_prefix),
        has_property: query.has_property.clone().or(filter_state.has_property),
        filters,
        note_filters,
        filter_paths: None,
        sort: query.sort.unwrap_or_default(),
        match_case: query.match_case,
        file_terms: filter_state.file_terms,
        content_terms: filter_state.content_terms,
        match_case_terms: filter_state.match_case_terms,
        ignore_case_terms: filter_state.ignore_case_terms,
        task_terms: filter_state.task_terms,
        task_todo_terms: filter_state.task_todo_terms,
        task_done_terms: filter_state.task_done_terms,
        raw_query: false,
        fuzzy_requested: query.fuzzy,
        fuzzy_fallback_used: false,
        fuzzy_expansions: Vec::new(),
        expression,
    })
}

fn lex_search_query(text: &str) -> Vec<LexedToken> {
    let characters = text.chars().collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut index = 0_usize;

    while index < characters.len() {
        while index < characters.len() && characters[index].is_whitespace() {
            index += 1;
        }
        if index >= characters.len() {
            break;
        }

        match characters[index] {
            '(' => {
                tokens.push(LexedToken::OpenParen);
                index += 1;
                continue;
            }
            ')' => {
                tokens.push(LexedToken::CloseParen);
                index += 1;
                continue;
            }
            '-' if index + 1 < characters.len() && !characters[index + 1].is_whitespace() => {
                tokens.push(LexedToken::Negation);
                index += 1;
                continue;
            }
            _ => {}
        }

        if characters[index] == '"' {
            index += 1;
            let start = index;
            while index < characters.len() && characters[index] != '"' {
                index += 1;
            }
            let text = characters[start..index].iter().collect::<String>();
            if index < characters.len() && characters[index] == '"' {
                index += 1;
            }
            tokens.push(LexedToken::Term(SearchTerm {
                text,
                quoted: true,
                case_override: None,
            }));
            continue;
        }

        if let Some((token, next_index)) = lex_prefixed_regex_token(&characters, index) {
            tokens.push(token);
            index = next_index;
            continue;
        }

        if characters[index] == '[' {
            index += 1;
            let start = index;
            while index < characters.len() && characters[index] != ']' {
                index += 1;
            }
            let filter = characters[start..index].iter().collect::<String>();
            if index < characters.len() && characters[index] == ']' {
                index += 1;
            }
            tokens.push(LexedToken::BracketFilter(filter));
            continue;
        }

        if characters[index] == '/' {
            let (pattern, next_index) = read_regex_pattern(&characters, index + 1);
            tokens.push(LexedToken::Regex {
                pattern,
                target: SearchRegexTarget::Content,
            });
            index = next_index;
            continue;
        }

        let start = index;
        while index < characters.len()
            && !characters[index].is_whitespace()
            && !matches!(characters[index], '(' | ')' | '[' | ']' | '/')
        {
            index += 1;
        }
        let text = characters[start..index].iter().collect::<String>();
        tokens.push(LexedToken::Term(SearchTerm {
            text,
            quoted: false,
            case_override: None,
        }));
    }

    tokens
}

fn lex_prefixed_regex_token(characters: &[char], index: usize) -> Option<(LexedToken, usize)> {
    for (prefix, target) in [
        ("path:/", SearchRegexTarget::Path),
        ("content:/", SearchRegexTarget::Content),
    ] {
        let prefix_chars = prefix.chars().collect::<Vec<_>>();
        if characters
            .get(index..index + prefix_chars.len())
            .is_some_and(|slice| slice == prefix_chars.as_slice())
        {
            let (pattern, next_index) = read_regex_pattern(characters, index + prefix_chars.len());
            return Some((LexedToken::Regex { pattern, target }, next_index));
        }
    }

    None
}

fn read_regex_pattern(characters: &[char], start: usize) -> (String, usize) {
    let mut pattern = String::new();
    let mut escaped = false;
    let mut index = start;

    while index < characters.len() {
        let character = characters[index];
        if character == '/' && !escaped {
            return (pattern, index + 1);
        }
        escaped = character == '\\' && !escaped;
        pattern.push(character);
        index += 1;
    }

    (pattern, index)
}

fn inline_filter_value<'a>(token: &'a str, key: &str) -> Option<&'a str> {
    let (prefix, value) = token.split_once(':')?;
    if prefix.eq_ignore_ascii_case(key) && !value.trim().is_empty() {
        Some(value.trim())
    } else {
        None
    }
}

/// A bracket property filter as a note filter expression: `[key]` is
/// `key != null` and `[key:a|b]` is `key == a || key == b`.
fn bracket_filter_expression(raw: &str) -> Result<String, SearchError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SearchError::InvalidQuery(
            "empty bracket property filter".to_string(),
        ));
    }

    let Some((key, raw_value)) = trimmed.split_once(':') else {
        return Ok(format!("{} != null", property_expression_source(trimmed)));
    };
    let key = key.trim();
    if key.is_empty() {
        return Err(SearchError::InvalidQuery(format!(
            "invalid bracket property filter: [{raw}]"
        )));
    }

    let values = split_bracket_filter_values(raw_value.trim());
    if values.is_empty() {
        return Err(SearchError::InvalidQuery(format!(
            "invalid bracket property filter: [{raw}]"
        )));
    }
    Ok(values
        .iter()
        .map(|value| format!("({})", property_equals_source(key, value)))
        .collect::<Vec<_>>()
        .join(" || "))
}

fn split_bracket_filter_values(text: &str) -> Vec<String> {
    let characters = text.chars().collect::<Vec<_>>();
    let mut values = Vec::new();
    let mut current = String::new();
    let mut quote = None::<char>;
    let mut index = 0_usize;

    while index < characters.len() {
        let character = characters[index];
        if matches!(character, '"' | '\'') {
            if quote == Some(character) {
                quote = None;
            } else if quote.is_none() {
                quote = Some(character);
            }
            current.push(character);
            index += 1;
            continue;
        }

        if quote.is_none()
            && index + 3 < characters.len()
            && characters[index..index + 4]
                .iter()
                .collect::<String>()
                .eq_ignore_ascii_case(" OR ")
        {
            let value = current.trim();
            if !value.is_empty() {
                values.push(value.to_string());
            }
            current.clear();
            index += 4;
            continue;
        }

        current.push(character);
        index += 1;
    }

    let value = current.trim();
    if !value.is_empty() {
        values.push(value.to_string());
    }
    values
}

fn quote_fts_term(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn parse_search_expression(tokens: &[LexedToken]) -> Result<SearchExpr, SearchError> {
    let mut index = 0_usize;
    let expression = parse_or_expression(tokens, &mut index)?;
    if index != tokens.len() {
        return Err(SearchError::InvalidQuery(
            "unexpected token after end of search expression".to_string(),
        ));
    }
    Ok(expression)
}

fn parse_or_expression(
    tokens: &[LexedToken],
    index: &mut usize,
) -> Result<SearchExpr, SearchError> {
    let mut branches = vec![parse_and_expression(tokens, index)?];

    while *index < tokens.len() && is_or_token(&tokens[*index]) {
        *index += 1;
        branches.push(parse_and_expression(tokens, index)?);
    }

    Ok(collapse_expression(branches, SearchExpr::Or))
}

fn parse_and_expression(
    tokens: &[LexedToken],
    index: &mut usize,
) -> Result<SearchExpr, SearchError> {
    let mut factors = Vec::new();

    while *index < tokens.len() {
        if matches!(tokens[*index], LexedToken::CloseParen) || is_or_token(&tokens[*index]) {
            break;
        }
        factors.push(parse_unary_expression(tokens, index)?);
    }

    if factors.is_empty() {
        return Err(SearchError::InvalidQuery(
            "expected a search term or group".to_string(),
        ));
    }

    Ok(collapse_expression(factors, SearchExpr::And))
}

fn parse_unary_expression(
    tokens: &[LexedToken],
    index: &mut usize,
) -> Result<SearchExpr, SearchError> {
    let mut negated = false;
    while *index < tokens.len() && matches!(tokens[*index], LexedToken::Negation) {
        negated = !negated;
        *index += 1;
    }

    let expression = parse_primary_expression(tokens, index)?;
    if negated {
        Ok(SearchExpr::Not(Box::new(expression)))
    } else {
        Ok(expression)
    }
}

fn parse_primary_expression(
    tokens: &[LexedToken],
    index: &mut usize,
) -> Result<SearchExpr, SearchError> {
    let token = tokens
        .get(*index)
        .ok_or_else(|| SearchError::InvalidQuery("expected a search term or group".to_string()))?;

    match token {
        LexedToken::Term(term) => {
            if let Some((scope, inline_term)) = scoped_operator_from_term(term) {
                *index += 1;
                let expression = inline_term.map_or_else(
                    || parse_primary_expression(tokens, index),
                    |term| Ok(SearchExpr::Term(term)),
                )?;
                return Ok(SearchExpr::Scoped {
                    scope,
                    expression: Box::new(expression),
                });
            }
            *index += 1;
            Ok(SearchExpr::Term(term.clone()))
        }
        LexedToken::BracketFilter(filter) => {
            *index += 1;
            Ok(SearchExpr::BracketFilter(filter.clone()))
        }
        LexedToken::Regex { pattern, target } => {
            *index += 1;
            Ok(SearchExpr::Regex(compile_search_regex(pattern, *target)?))
        }
        LexedToken::OpenParen => {
            *index += 1;
            let expression = parse_or_expression(tokens, index)?;
            if !matches!(tokens.get(*index), Some(LexedToken::CloseParen)) {
                return Err(SearchError::InvalidQuery(
                    "missing closing ')' in search query".to_string(),
                ));
            }
            *index += 1;
            Ok(expression)
        }
        LexedToken::CloseParen => Err(SearchError::InvalidQuery(
            "unexpected ')' in search query".to_string(),
        )),
        LexedToken::Negation => Err(SearchError::InvalidQuery(
            "dangling negation in search query".to_string(),
        )),
    }
}

fn compile_search_regex(
    pattern: &str,
    target: SearchRegexTarget,
) -> Result<SearchRegexTerm, SearchError> {
    Ok(SearchRegexTerm {
        pattern: pattern.to_string(),
        target,
        regex: Regex::new(pattern).map_err(|error| {
            SearchError::InvalidQuery(format!("invalid regex /{pattern}/: {error}"))
        })?,
    })
}

fn collapse_expression(
    mut expressions: Vec<SearchExpr>,
    make_group: impl FnOnce(Vec<SearchExpr>) -> SearchExpr,
) -> SearchExpr {
    if expressions.len() == 1 {
        expressions.remove(0)
    } else {
        make_group(expressions)
    }
}

fn scoped_operator_from_term(term: &SearchTerm) -> Option<(SearchScope, Option<SearchTerm>)> {
    if term.quoted {
        return None;
    }

    let (prefix, value) = term.text.split_once(':')?;
    let scope = if prefix.eq_ignore_ascii_case("line") {
        SearchScope::Line
    } else if prefix.eq_ignore_ascii_case("block") {
        SearchScope::Block
    } else if prefix.eq_ignore_ascii_case("section") {
        SearchScope::Section
    } else {
        return None;
    };

    let inline_term = (!value.trim().is_empty()).then(|| SearchTerm {
        text: value.trim().to_string(),
        quoted: false,
        case_override: None,
    });
    Some((scope, inline_term))
}

fn is_or_token(token: &LexedToken) -> bool {
    matches!(
        token,
        LexedToken::Term(SearchTerm {
            text,
            quoted: false,
            ..
        }) if text.eq_ignore_ascii_case("or")
    )
}

#[allow(clippy::too_many_lines)]
fn extract_inline_filters(
    expression: SearchExpr,
    state: &mut InlineFilterState,
    negated: bool,
) -> Option<SearchExpr> {
    match expression {
        SearchExpr::Term(term) => {
            if !negated && !term.quoted {
                if let Some(value) = inline_filter_value(&term.text, "tag") {
                    state.tag = Some(value.to_string());
                    return None;
                }
                if let Some(value) = inline_filter_value(&term.text, "path") {
                    state.path_prefix = Some(value.to_string());
                    return None;
                }
                if let Some(value) = inline_filter_value(&term.text, "has")
                    .or_else(|| inline_filter_value(&term.text, "property"))
                {
                    state.has_property = Some(value.to_string());
                    return None;
                }
                if let Some(value) = inline_filter_value(&term.text, "file") {
                    state.file_terms.push(value.to_string());
                    state.positive_terms += 1;
                    return None;
                }
                if let Some(value) = inline_filter_value(&term.text, "content") {
                    state.content_terms.push(SearchTerm {
                        text: value.to_string(),
                        quoted: false,
                        case_override: None,
                    });
                    state.positive_terms += 1;
                    return None;
                }
                if let Some(value) = inline_filter_value(&term.text, "match-case") {
                    state.match_case_terms.push(value.to_string());
                    state.positive_terms += 1;
                    return Some(SearchExpr::Term(SearchTerm {
                        text: value.to_string(),
                        quoted: false,
                        case_override: Some(true),
                    }));
                }
                if let Some(value) = inline_filter_value(&term.text, "ignore-case") {
                    state.ignore_case_terms.push(value.to_string());
                    state.positive_terms += 1;
                    return Some(SearchExpr::Term(SearchTerm {
                        text: value.to_string(),
                        quoted: false,
                        case_override: Some(false),
                    }));
                }
                if let Some(value) = inline_filter_value(&term.text, "task") {
                    state.task_terms.push(value.to_string());
                    state.positive_terms += 1;
                    return Some(SearchExpr::Term(SearchTerm {
                        text: value.to_string(),
                        quoted: false,
                        case_override: None,
                    }));
                }
                if let Some(value) = inline_filter_value(&term.text, "task-todo") {
                    state.task_todo_terms.push(value.to_string());
                    state.positive_terms += 1;
                    return Some(SearchExpr::Term(SearchTerm {
                        text: value.to_string(),
                        quoted: false,
                        case_override: None,
                    }));
                }
                if let Some(value) = inline_filter_value(&term.text, "task-done") {
                    state.task_done_terms.push(value.to_string());
                    state.positive_terms += 1;
                    return Some(SearchExpr::Term(SearchTerm {
                        text: value.to_string(),
                        quoted: false,
                        case_override: None,
                    }));
                }
            }
            if !negated {
                state.positive_terms += 1;
            }
            Some(SearchExpr::Term(term))
        }
        SearchExpr::BracketFilter(filter) => {
            if negated {
                state.invalid_filter = Some(format!(
                    "negated bracket filters are not supported: -[{filter}]"
                ));
                return None;
            }

            match bracket_filter_expression(&filter) {
                Ok(filter_expression) => {
                    state.filters.push(format!("[{filter}]"));
                    state.filter_expressions.push(filter_expression);
                    state.positive_terms += 1;
                }
                Err(error) => {
                    state.invalid_filter = Some(error.to_string());
                }
            }
            None
        }
        SearchExpr::Regex(regex) => {
            if !negated {
                state.positive_terms += 1;
            }
            Some(SearchExpr::Regex(regex))
        }
        SearchExpr::Scoped { scope, expression } => {
            extract_inline_filters(*expression, state, negated).map(|expression| {
                SearchExpr::Scoped {
                    scope,
                    expression: Box::new(expression),
                }
            })
        }
        SearchExpr::And(children) => {
            collapse_rewritten_group(children, state, negated, SearchExpr::And)
        }
        SearchExpr::Or(children) => {
            collapse_rewritten_group(children, state, negated, SearchExpr::Or)
        }
        SearchExpr::Not(child) => extract_inline_filters(*child, state, !negated)
            .map(|rewritten| SearchExpr::Not(Box::new(rewritten))),
    }
}

fn collapse_rewritten_group(
    children: Vec<SearchExpr>,
    state: &mut InlineFilterState,
    negated: bool,
    make_group: impl FnOnce(Vec<SearchExpr>) -> SearchExpr,
) -> Option<SearchExpr> {
    let rewritten = children
        .into_iter()
        .filter_map(|child| extract_inline_filters(child, state, negated))
        .collect::<Vec<_>>();

    match rewritten.len() {
        0 => None,
        1 => rewritten.into_iter().next(),
        _ => Some(make_group(rewritten)),
    }
}

fn render_fts_expression(
    expression: &SearchExpr,
    fuzzy_map: &HashMap<String, Vec<String>>,
    parent_precedence: u8,
) -> String {
    let (rendered, precedence) = match expression {
        SearchExpr::Term(term) => (render_fts_term(term, fuzzy_map), 4),
        SearchExpr::BracketFilter(_) | SearchExpr::Regex(_) => (String::new(), 4),
        SearchExpr::Scoped { expression, .. } => (
            render_fts_expression(expression, fuzzy_map, parent_precedence),
            4,
        ),
        SearchExpr::Not(child) => (
            format!("NOT {}", render_fts_expression(child, fuzzy_map, 3)),
            3,
        ),
        SearchExpr::And(children) => (render_fts_and_children(children, fuzzy_map), 2),
        SearchExpr::Or(children) => (
            children
                .iter()
                .map(|child| render_fts_expression(child, fuzzy_map, 1))
                .collect::<Vec<_>>()
                .join(" OR "),
            1,
        ),
    };

    if precedence < parent_precedence {
        format!("({rendered})")
    } else {
        rendered
    }
}

fn section_candidate_query(prepared: &PreparedSearchQuery) -> Option<String> {
    let expression = prepared.expression.as_ref()?;
    let fuzzy_map = fuzzy_expansion_map(&prepared.fuzzy_expansions);
    let base_query = render_candidate_fts_expression(expression, &fuzzy_map, 0);
    let content_query = render_content_filters(&prepared.content_terms);
    Some(combine_fts_clauses(
        (!base_query.trim().is_empty()).then_some(base_query.as_str()),
        content_query.as_deref(),
    ))
}

fn render_candidate_fts_expression(
    expression: &SearchExpr,
    fuzzy_map: &HashMap<String, Vec<String>>,
    parent_precedence: u8,
) -> String {
    let (rendered, precedence) = match expression {
        SearchExpr::Term(term) => (render_fts_term(term, fuzzy_map), 4),
        SearchExpr::BracketFilter(_) | SearchExpr::Regex(_) => (String::new(), 4),
        SearchExpr::Scoped { scope, expression } => {
            if *scope == SearchScope::Section {
                (render_section_scope_terms(expression, fuzzy_map), 4)
            } else {
                (
                    render_candidate_fts_expression(expression, fuzzy_map, parent_precedence),
                    4,
                )
            }
        }
        SearchExpr::Not(child) => (
            format!(
                "NOT {}",
                render_candidate_fts_expression(child, fuzzy_map, 3)
            ),
            3,
        ),
        SearchExpr::And(children) => (
            children
                .iter()
                .enumerate()
                .map(|(index, child)| {
                    let piece = render_candidate_fts_expression(child, fuzzy_map, 2);
                    if index > 0 && !matches!(child, SearchExpr::Not(_)) {
                        format!("AND {piece}")
                    } else {
                        piece
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
            2,
        ),
        SearchExpr::Or(children) => (
            children
                .iter()
                .map(|child| render_candidate_fts_expression(child, fuzzy_map, 1))
                .collect::<Vec<_>>()
                .join(" OR "),
            1,
        ),
    };

    if rendered.trim().is_empty() {
        return rendered;
    }

    if precedence < parent_precedence {
        format!("({rendered})")
    } else {
        rendered
    }
}

fn render_section_scope_terms(
    expression: &SearchExpr,
    fuzzy_map: &HashMap<String, Vec<String>>,
) -> String {
    let mut terms = Vec::new();
    collect_positive_search_terms(expression, false, &mut terms);
    match terms.len() {
        0 => String::new(),
        1 => render_fts_term(&terms[0], fuzzy_map),
        _ => format!(
            "({})",
            terms
                .iter()
                .map(|term| render_fts_term(term, fuzzy_map))
                .collect::<Vec<_>>()
                .join(" OR ")
        ),
    }
}

fn render_fts_term(term: &SearchTerm, fuzzy_map: &HashMap<String, Vec<String>>) -> String {
    let base = quote_fts_term(&term.text);
    if term.quoted {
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

fn render_content_filters(terms: &[SearchTerm]) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    Some(
        terms
            .iter()
            .map(|term| format!("{{content}} : {}", quote_fts_term(&term.text)))
            .collect::<Vec<_>>()
            .join(" AND "),
    )
}

fn combine_fts_clauses(base_query: Option<&str>, extra_query: Option<&str>) -> String {
    let mut clauses = Vec::new();
    if let Some(base_query) = base_query.filter(|value| !value.trim().is_empty()) {
        clauses.push(base_query.to_string());
    }
    if let Some(extra_query) = extra_query.filter(|value| !value.trim().is_empty()) {
        clauses.push(extra_query.to_string());
    }

    match clauses.len() {
        0 => String::new(),
        1 => clauses.remove(0),
        _ => clauses
            .into_iter()
            .map(|clause| format!("({clause})"))
            .collect::<Vec<_>>()
            .join(" AND "),
    }
}

fn render_fts_and_children(
    children: &[SearchExpr],
    fuzzy_map: &HashMap<String, Vec<String>>,
) -> String {
    let mut rendered = String::new();

    for (index, child) in children.iter().enumerate() {
        let piece = render_fts_expression(child, fuzzy_map, 2);
        if index > 0 {
            if matches!(child, SearchExpr::Not(_)) {
                rendered.push(' ');
            } else {
                rendered.push_str(" AND ");
            }
        }
        rendered.push_str(&piece);
    }

    rendered
}

fn collect_semantic_terms_vec(expression: &SearchExpr) -> Vec<String> {
    let mut terms = Vec::new();
    collect_semantic_terms(expression, false, &mut terms);
    terms
}

fn collect_semantic_terms(expression: &SearchExpr, negated: bool, terms: &mut Vec<String>) {
    match expression {
        SearchExpr::Term(term) if !negated => terms.push(term.text.clone()),
        SearchExpr::Term(_) | SearchExpr::BracketFilter(_) | SearchExpr::Regex(_) => {}
        SearchExpr::Scoped { expression, .. } => collect_semantic_terms(expression, negated, terms),
        SearchExpr::And(children) | SearchExpr::Or(children) => {
            for child in children {
                collect_semantic_terms(child, negated, terms);
            }
        }
        SearchExpr::Not(child) => collect_semantic_terms(child, !negated, terms),
    }
}

fn collect_positive_search_terms(
    expression: &SearchExpr,
    negated: bool,
    terms: &mut Vec<SearchTerm>,
) {
    match expression {
        SearchExpr::Term(term) if !negated => terms.push(term.clone()),
        SearchExpr::Term(_) | SearchExpr::BracketFilter(_) | SearchExpr::Regex(_) => {}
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
        SearchExpr::BracketFilter(filter) => {
            lines.push(format!("{prefix}FILTER [{filter}]"));
        }
        SearchExpr::Regex(regex) => {
            lines.push(format!("{prefix}{}", display_search_regex(regex)));
        }
        SearchExpr::Scoped { scope, expression } => {
            lines.push(format!("{prefix}{}", display_search_scope(*scope)));
            append_expression_lines(expression, indent + 1, lines);
        }
        SearchExpr::And(children) => {
            lines.push(format!("{prefix}AND"));
            for child in children {
                append_expression_lines(child, indent + 1, lines);
            }
        }
        SearchExpr::Or(children) => {
            lines.push(format!("{prefix}OR"));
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

fn display_search_term(term: &SearchTerm) -> String {
    if term.quoted {
        format!("\"{}\"", term.text)
    } else {
        term.text.clone()
    }
}

fn display_search_scope(scope: SearchScope) -> &'static str {
    match scope {
        SearchScope::Line => "LINE",
        SearchScope::Block => "BLOCK",
        SearchScope::Section => "SECTION",
    }
}

fn display_search_regex(regex: &SearchRegexTerm) -> String {
    match regex.target {
        SearchRegexTarget::Content => format!("REGEX /{}/", regex.pattern),
        SearchRegexTarget::Path => format!("FILTER path:/{}/", regex.pattern),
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

fn no_result_suggestions(raw_query: &str, prepared: &PreparedSearchQuery) -> Vec<String> {
    let mut suggestions = unknown_operator_suggestions(raw_query);
    if !prepared.task_terms.is_empty() {
        suggestions.push("SUGGESTION no tasks found in matched files for `task:`".to_string());
    }
    if !prepared.task_todo_terms.is_empty() {
        suggestions.push("SUGGESTION no tasks found in matched files for `task-todo:`".to_string());
    }
    if !prepared.task_done_terms.is_empty() {
        suggestions.push("SUGGESTION no tasks found in matched files for `task-done:`".to_string());
    }
    if prepared.match_case == Some(true) {
        suggestions.push(
            "SUGGESTION try `ignore-case:` on one term or rerun without global match-case"
                .to_string(),
        );
    }
    suggestions
}

fn unknown_operator_suggestions(raw_query: &str) -> Vec<String> {
    let known = [
        "tag",
        "path",
        "has",
        "property",
        "file",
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
    let mut suggestions = Vec::new();
    let mut seen = HashSet::new();

    for token in raw_query
        .split(|character: char| character.is_whitespace() || matches!(character, '(' | ')'))
        .filter(|token| !token.is_empty())
    {
        let normalized = token.trim_start_matches('-');
        let Some((prefix, _)) = normalized.split_once(':') else {
            continue;
        };
        if prefix.is_empty()
            || known
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(prefix))
        {
            continue;
        }

        let lower_prefix = prefix.to_lowercase();
        let suggestion = known
            .iter()
            .filter_map(|candidate| {
                let distance = levenshtein(&lower_prefix, candidate);
                (distance <= 2).then_some((distance, *candidate))
            })
            .min_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(right.1)))
            .map(|(_, candidate)| candidate);

        if let Some(candidate) = suggestion {
            let message = format!("SUGGESTION did you mean `{candidate}:` instead of `{prefix}:`?");
            if seen.insert(message.clone()) {
                suggestions.push(message);
            }
        }
    }

    suggestions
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

fn compose_optional_fts_query(
    expression: &SearchExpr,
    fuzzy_map: &HashMap<String, Vec<String>>,
) -> Option<String> {
    let rendered = render_fts_expression(expression, fuzzy_map, 0);
    if rendered.trim().is_empty() {
        return None;
    }

    Some(rendered)
}

fn fuzzy_expansions(
    connection: &Connection,
    prepared: &PreparedSearchQuery,
) -> Result<Vec<SearchFuzzyExpansion>, SearchError> {
    let vocabulary = load_search_vocabulary(connection)?;
    let mut expansions = Vec::new();
    let mut seen = HashSet::new();
    if let Some(expression) = prepared.expression.as_ref() {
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
        SearchExpr::Term(_) | SearchExpr::BracketFilter(_) | SearchExpr::Regex(_) => {}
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
        let fuzzy_map = expansions
            .iter()
            .map(|expansion| {
                (
                    normalize_term(&expansion.term)
                        .unwrap_or_else(|| expansion.term.to_lowercase()),
                    expansion.candidates.clone(),
                )
            })
            .collect::<HashMap<_, _>>();
        let base_query = self
            .expression
            .as_ref()
            .and_then(|expression| compose_optional_fts_query(expression, &fuzzy_map));
        let content_query = render_content_filters(&self.content_terms);
        self.effective_query = combine_fts_clauses(base_query.as_deref(), content_query.as_deref());
        self.fuzzy_fallback_used = true;
        self.fuzzy_expansions = expansions;
    }

    fn plan(&self, suggestions: &[String]) -> SearchPlan {
        let mut parsed_query_explanation = self.expression.as_ref().map_or_else(
            || vec![format!("RAW FTS5: {}", self.effective_query)],
            explain_search_expression,
        );
        if let Some(tag) = self.tag.as_deref() {
            parsed_query_explanation.push(format!("FILTER tag:{tag}"));
        }
        if let Some(path_prefix) = self.path_prefix.as_deref() {
            parsed_query_explanation.push(format!("FILTER path:{path_prefix}"));
        }
        if let Some(has_property) = self.has_property.as_deref() {
            parsed_query_explanation.push(format!("FILTER has:{has_property}"));
        }
        parsed_query_explanation.extend(
            self.file_terms
                .iter()
                .map(|term| format!("FILTER file:{term}")),
        );
        parsed_query_explanation.extend(
            self.content_terms
                .iter()
                .map(|term| format!("FILTER content:{}", display_search_term(term))),
        );
        parsed_query_explanation.extend(
            self.match_case_terms
                .iter()
                .map(|term| format!("FILTER match-case:{term}")),
        );
        parsed_query_explanation.extend(
            self.ignore_case_terms
                .iter()
                .map(|term| format!("FILTER ignore-case:{term}")),
        );
        parsed_query_explanation.extend(
            self.task_terms
                .iter()
                .map(|term| format!("FILTER task:{term}")),
        );
        parsed_query_explanation.extend(
            self.task_todo_terms
                .iter()
                .map(|term| format!("FILTER task-todo:{term}")),
        );
        parsed_query_explanation.extend(
            self.task_done_terms
                .iter()
                .map(|term| format!("FILTER task-done:{term}")),
        );
        if self.match_case == Some(true) {
            parsed_query_explanation.push("FILTER match-case:*".to_string());
        } else if self.match_case == Some(false) {
            parsed_query_explanation.push("FILTER ignore-case:*".to_string());
        }
        parsed_query_explanation
            .extend(self.filters.iter().map(|filter| format!("WHERE {filter}")));
        parsed_query_explanation.push(format!("SORT {}", display_search_sort(self.sort)));
        parsed_query_explanation.extend_from_slice(suggestions);

        SearchPlan {
            effective_query: self.effective_query.clone(),
            semantic_text: self.semantic_text.clone(),
            tag: self.tag.clone(),
            path_prefix: self.path_prefix.clone(),
            has_property: self.has_property.clone(),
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
mod tests {
    use super::*;
    use crate::permissions::{PathPermission, ResourceSpecifier};
    use crate::{scan_vault, CacheDatabase, ScanMode};
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn section_context_fixture() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "
            CREATE TABLE documents (id INTEGER PRIMARY KEY, path TEXT);
            CREATE TABLE chunks (id INTEGER PRIMARY KEY, heading_path TEXT, sequence_index INTEGER);
            CREATE TABLE search_chunk_content (chunk_id INTEGER, document_id INTEGER, content TEXT);
            INSERT INTO documents VALUES (1, 'Large.md'), (2, 'Other.md');
        ",
            )
            .unwrap();
        for index in 0..1024 {
            connection
                .execute(
                    "INSERT INTO chunks VALUES (?1, ?2, ?1)",
                    rusqlite::params![index, format!("[\"Heading {}\"]", index % 512)],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO search_chunk_content VALUES (?1, 1, ?2)",
                    rusqlite::params![
                        index,
                        format!(
                            "{} {}",
                            if index < 512 { "alpha" } else { "beta" },
                            index % 512
                        )
                    ],
                )
                .unwrap();
        }
        connection.execute("INSERT INTO search_chunk_content SELECT chunk_id, 2, content FROM search_chunk_content WHERE document_id = 1", []).unwrap();
        connection
    }

    #[test]
    fn section_context_reuse_bounds_bytes_and_preserves_repeated_heading_order() {
        let connection = section_context_fixture();
        let mut cache = SectionContextCache::new(SECTION_CONTEXT_CACHE_BYTES);
        let start = std::time::Instant::now();
        for _ in 0..8 {
            let sections = cache.get(&connection, "Large.md").unwrap();
            assert_eq!(sections.len(), 512);
            for (index, section) in sections.iter().enumerate() {
                assert_eq!(section, &format!("alpha {index}\n\nbeta {index}"));
            }
        }
        assert_eq!(cache.loads, 1);
        assert!(cache.peak_bytes <= cache.budget);
        let charge = cache.bytes;
        let mut bounded = SectionContextCache::new(charge);
        for path in ["Large.md", "Other.md", "Large.md"] {
            assert_eq!(bounded.get(&connection, path).unwrap().len(), 512);
            assert!(bounded.bytes <= charge);
            assert_eq!(bounded.entries.len(), 1);
        }
        assert_eq!(bounded.loads, 3); // Evicted contexts reload correctly.
        let mut oversized = SectionContextCache::new(charge - 1);
        assert_eq!(oversized.get(&connection, "Large.md").unwrap().len(), 512);
        assert_eq!(oversized.bytes, 0);
        assert!(oversized.entries.is_empty());
        eprintln!("section fixture: 1024 chunks, 512 headings, 8 batches; loads 8 -> {}; retained charge {charge} bytes; elapsed {:?}", cache.loads, start.elapsed());
    }

    #[test]
    fn section_context_reuse_survives_rejected_batches_and_zero_limit() {
        let connection = section_context_fixture();
        let prepared = prepare_search_query(&SearchQuery {
            text: "section:(alpha beta) /accept/".into(),
            ..Default::default()
        })
        .unwrap();
        let run = |budget, limit| {
            let mut cache = SectionContextCache::new(budget);
            let rows = (0..1024).map(|index| {
                Ok(SearchCandidate {
                    hit: SearchHit {
                        document_path: "Large.md".into(),
                        chunk_id: index.to_string(),
                        heading_path: vec![],
                        snippet: String::new(),
                        matched_line: None,
                        section_id: None,
                        line_spans: vec![],
                        rank: f64::from(index),
                        explain: None,
                    },
                    content: if index < 900 { "reject" } else { "accept" }.into(),
                    document_title: String::new(),
                    aliases: String::new(),
                    headings: String::new(),
                })
            });
            let hits = collect_filtered_batches(rows, limit, |candidates| {
                filter_search_candidates(&connection, candidates, &prepared, &mut cache)
            })
            .unwrap();
            (hits, cache)
        };
        let (baseline, uncached) = run(0, usize::MAX);
        let (all, cached) = run(SECTION_CONTEXT_CACHE_BYTES, usize::MAX);
        assert_eq!(all, baseline);
        assert_eq!(all.len(), 124);
        assert_eq!(uncached.loads, 8);
        assert_eq!(cached.loads, 1);
        let (limited, cache) = run(SECTION_CONTEXT_CACHE_BYTES, 3);
        assert_eq!(limited, all[..3]);
        assert_eq!(cache.loads, 1);
        let (zero, cache) = run(SECTION_CONTEXT_CACHE_BYTES, 0);
        assert!(zero.is_empty());
        assert_eq!(cache.loads, 0);
    }

    #[test]
    fn candidate_stream_is_bounded_and_continues_after_rejected_batches() {
        let read = std::cell::Cell::new(0);
        let rows = (0..10_000).map(|index| {
            read.set(read.get() + 1);
            Ok(SearchCandidate {
                hit: SearchHit {
                    document_path: format!("{index}.md"),
                    chunk_id: index.to_string(),
                    heading_path: vec![],
                    snippet: String::new(),
                    matched_line: None,
                    section_id: None,
                    line_spans: vec![],
                    rank: 0.0,
                    explain: None,
                },
                content: index.to_string(),
                document_title: String::new(),
                aliases: String::new(),
                headings: String::new(),
            })
        });
        let hits = collect_filtered_batches(rows, 3, |batch| {
            assert!(batch.len() <= SEARCH_CANDIDATE_BATCH_SIZE);
            batch.retain(|candidate| {
                candidate.content.parse::<usize>().unwrap() >= 2 * SEARCH_CANDIDATE_BATCH_SIZE
            });
            Ok(())
        })
        .unwrap();
        assert_eq!(hits.len(), 3);
        assert_eq!(
            hits[0].document_path,
            format!("{}.md", 2 * SEARCH_CANDIDATE_BATCH_SIZE)
        );
        assert_eq!(read.get(), 3 * SEARCH_CANDIDATE_BATCH_SIZE);
        assert!(collect_filtered_batches(
            std::iter::once(Err(rusqlite::Error::InvalidQuery)),
            0,
            |_| unreachable!()
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn batched_regex_and_section_limits_preserve_sorted_results() {
        let temporary = TempDir::new().unwrap();
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir_all(paths.vulcan_dir()).unwrap();
        for index in 0..300 {
            let text = if index < 260 {
                "# Heading\nalpha only\n"
            } else {
                "# Heading\nalpha beta\n"
            };
            fs::write(temporary.path().join(format!("{index:03}.md")), text).unwrap();
        }
        scan_vault(&paths, ScanMode::Full).unwrap();
        for text in ["/beta/", "section:(alpha beta)", "alpha OR /beta/"] {
            for sort in [
                SearchSort::PathAsc,
                SearchSort::PathDesc,
                SearchSort::Relevance,
            ] {
                let mut query = SearchQuery {
                    text: text.into(),
                    sort: Some(sort),
                    limit: None,
                    explain: true,
                    ..Default::default()
                };
                let all = search_vault(&paths, &query).unwrap();
                assert!(all.hits.len() >= 3);
                query.limit = Some(3);
                let limited = search_vault(&paths, &query).unwrap();
                assert_eq!(limited.hits, all.hits[..3], "{text} {sort:?}");
            }
        }
    }

    #[test]
    fn score_first_ranking_returns_exactly_what_the_full_query_ranks() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        // Identical notes tie on score, so their order is the path order
        // (bytes: upper case before lower, folders interleaved); notes that
        // repeat a term score apart; headed notes have several chunks.
        let mut notes = Vec::new();
        for index in 0..24 {
            let folder = ["", "b/", "B/", "a/z/"][index % 4];
            notes.push((
                format!("{folder}tie-{:02}.md", 23 - index),
                "alpha shared words\n".to_string(),
            ));
        }
        for repeat in 1..=8 {
            notes.push((
                format!("Score {repeat}.md"),
                format!("{}shared\n", "alpha ".repeat(repeat)),
            ));
        }
        for index in 0..6 {
            notes.push((
                format!("headed/h{index}.md"),
                "# One\nalpha shared\n\n# Two\nalpha shared\n\n# Three\nbeta only\n".to_string(),
            ));
        }
        for (path, text) in &notes {
            let path = vault_root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let search = |text: &str, limit: Option<usize>, explain: bool| {
            search_vault(
                &paths,
                &SearchQuery {
                    text: text.to_string(),
                    limit,
                    explain,
                    ..SearchQuery::default()
                },
            )
            .expect("search should succeed")
        };
        let set = |disabled: bool, tie_join_max: Option<usize>| {
            TOP_RANKED_TEST.with(|test| {
                test.disabled.set(disabled);
                test.tie_join_max.set(tie_join_max);
            });
        };
        let mut compared = 0;
        for text in [
            "alpha",
            "shared",
            "alpha shared",
            "alpha OR beta",
            "words",
            "absent",
        ] {
            for limit in [
                Some(0),
                Some(1),
                Some(3),
                Some(7),
                Some(20),
                Some(45),
                Some(500),
            ] {
                for explain in [false, true] {
                    set(true, None);
                    let expected = search(text, limit, explain);
                    // Joining the tie group whole, then walking notes in path order.
                    for tie_join_max in [None, Some(0)] {
                        set(false, tie_join_max);
                        let actual = search(text, limit, explain);
                        assert_eq!(
                            actual, expected,
                            "{text:?} limit {limit:?} explain {explain} tie join {tie_join_max:?}"
                        );
                        compared += 1;
                    }
                }
            }
        }
        set(false, None);
        assert_eq!(compared, 6 * 7 * 2 * 2);
        assert!(
            TOP_RANKED_TEST.with(|test| test.used.get()) > 100,
            "the score-first ranking ran"
        );
    }

    #[test]
    fn search_returns_ranked_chunk_hits_with_snippets() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "dashboard".to_string(),
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        assert_eq!(report.hits.len(), 1);
        assert_eq!(report.hits[0].document_path, "Home.md");
        assert!(report.hits[0].snippet.contains("[dashboard]"));
    }

    #[test]
    fn search_hits_include_note_sections_and_line_spans() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "references".to_string(),
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        assert_eq!(report.hits.len(), 1);
        let hit = &report.hits[0];
        assert_eq!(hit.document_path, "Projects/Alpha.md");
        assert_eq!(hit.section_id.as_deref(), Some("alpha/status@12"));
        assert_eq!(hit.line_spans.len(), 1);
        assert!(hit.line_spans[0].start_line <= 14);
        assert!(hit.line_spans[0].end_line >= 14);
    }

    #[test]
    fn search_matches_aliases_and_filters_by_tag_and_path_prefix() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let alias_report = search_vault(
            &paths,
            &SearchQuery {
                text: "Robert".to_string(),
                ..SearchQuery::default()
            },
        )
        .expect("alias search should succeed");
        assert_eq!(
            alias_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["People/Bob.md".to_string()]
        );

        let tag_report = search_vault(
            &paths,
            &SearchQuery {
                text: "Owned".to_string(),
                tag: Some("project".to_string()),
                ..SearchQuery::default()
            },
        )
        .expect("tag-filtered search should succeed");
        assert_eq!(
            tag_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Projects/Alpha.md".to_string()]
        );

        let path_report = search_vault(
            &paths,
            &SearchQuery {
                text: "Bob".to_string(),
                path_prefix: Some("People/".to_string()),
                ..SearchQuery::default()
            },
        )
        .expect("path-filtered search should succeed");
        assert_eq!(
            path_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["People/Bob.md".to_string()]
        );
    }

    #[test]
    fn search_matches_extracted_attachment_text() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("attachments", &vault_root);
        write_attachment_sidecar(
            &vault_root,
            "assets/guide.pdf.txt",
            "dashboard manual reference",
        );
        write_attachment_sidecar(&vault_root, "assets/logo.png.txt", "dashboard logo");
        write_attachment_extraction_config(&vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "manual".to_string(),
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        assert!(report
            .hits
            .iter()
            .any(|hit| hit.document_path == "assets/guide.pdf"));
    }

    #[test]
    fn search_filters_by_property_presence_and_where_clauses() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("mixed-properties", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "release".to_string(),
                has_property: Some("empty_text".to_string()),
                filters: vec!["reviewed = true".to_string()],
                ..SearchQuery::default()
            },
        )
        .expect("property-filtered search should succeed");
        assert_eq!(
            report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Done.md".to_string()]
        );
    }

    #[test]
    fn search_excludes_dataview_query_metadata_but_keeps_inline_field_values() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(
            vault_root.join("Search.md"),
            concat!(
                "topic:: crimsonnectar\n\n",
                "`= choice(true, \"expressiontoken\", null)`\n\n",
                "```dataview\n",
                "TABLE dqlsentinel\n",
                "FROM #project\n",
                "```\n\n",
                "```dataviewjs\n",
                "dv.table([\"jssentinel\"], [[this.topic]])\n",
                "```\n",
            ),
        )
        .expect("note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let inline_value_report = search_vault(
            &paths,
            &SearchQuery {
                text: "crimsonnectar".to_string(),
                ..SearchQuery::default()
            },
        )
        .expect("inline field value search should succeed");
        assert_eq!(
            inline_value_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Search.md".to_string()]
        );

        for hidden_term in ["expressiontoken", "dqlsentinel", "jssentinel"] {
            let report = search_vault(
                &paths,
                &SearchQuery {
                    text: hidden_term.to_string(),
                    ..SearchQuery::default()
                },
            )
            .expect("metadata-only term search should succeed");
            assert!(
                report.hits.is_empty(),
                "{hidden_term} should stay out of FTS-indexed note content"
            );
        }
    }

    #[test]
    fn static_search_index_export_includes_chunk_content_and_headings() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = export_static_search_index(&paths).expect("export should succeed");

        assert_eq!(report.version, 1);
        assert_eq!(report.documents, 3);
        assert_eq!(report.chunks, report.entries.len());
        assert!(report.entries.iter().any(|entry| {
            entry.document_path == "Home.md"
                && entry.heading_path == vec!["Home".to_string()]
                && entry.content.contains("dashboard")
        }));
    }

    #[test]
    fn static_search_index_export_omits_denied_documents_and_content() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        std::fs::create_dir_all(vault_root.join("Public")).expect("public directory");
        std::fs::create_dir_all(vault_root.join("Private")).expect("private directory");
        fs::write(
            vault_root.join("Public/Home.md"),
            "# Public\n\nVisible publication content.\n",
        )
        .expect("public note");
        fs::write(
            vault_root.join("Private/Secret.md"),
            "# Private\n\nClassified search sentinel.\n",
        )
        .expect("private note");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let filter = PermissionFilter::new(PathPermission {
            allow: vec![ResourceSpecifier::Folder("Public/**".to_string())],
            deny: Vec::new(),
        });

        let report = export_static_search_index_with_filter(&paths, Some(&filter))
            .expect("filtered export should succeed");

        assert_eq!(report.documents, 1);
        assert!(report
            .entries
            .iter()
            .all(|entry| entry.document_path == "Public/Home.md"));
        assert!(!serde_json::to_string(&report)
            .expect("report should serialize")
            .contains("Classified search sentinel"));
    }

    #[test]
    fn search_parses_inline_filters_and_explain_plan() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "tag:project \"Owned by\" -Robert".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        assert_eq!(report.tag.as_deref(), Some("project"));
        assert_eq!(report.hits[0].document_path, "Projects/Alpha.md");
        let plan = report.plan.expect("plan should be populated");
        assert_eq!(plan.effective_query, "\"Owned by\" NOT \"Robert\"");
        assert!(plan
            .parsed_query_explanation
            .iter()
            .any(|line| line == "AND"));
        assert!(plan
            .parsed_query_explanation
            .iter()
            .any(|line| line == "FILTER tag:project"));
        assert!(!report.hits[0]
            .explain
            .as_ref()
            .expect("hit explain should be populated")
            .strategy
            .is_empty());
    }

    #[test]
    fn search_parenthesized_grouping_preserves_or_scope() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(vault_root.join("Alpha.md"), "alpha project").expect("note should write");
        fs::write(vault_root.join("Beta.md"), "beta project").expect("note should write");
        fs::write(vault_root.join("Gamma.md"), "alpha only").expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "(alpha or beta) project".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        let mut hit_paths = report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>();
        hit_paths.sort();
        assert_eq!(
            hit_paths,
            vec!["Alpha.md".to_string(), "Beta.md".to_string()]
        );
        assert_eq!(
            report.plan.expect("plan should exist").effective_query,
            "(\"alpha\" OR \"beta\") AND \"project\""
        );
    }

    #[test]
    fn search_grouped_negation_requires_all_terms_in_negated_group() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(vault_root.join("Both.md"), "alpha work meetup").expect("note should write");
        fs::write(vault_root.join("Work.md"), "alpha work").expect("note should write");
        fs::write(vault_root.join("Meetup.md"), "alpha meetup").expect("note should write");
        fs::write(vault_root.join("Other.md"), "alpha unrelated").expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "alpha -(work meetup)".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        let mut hit_paths = report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>();
        hit_paths.sort();
        assert_eq!(
            hit_paths,
            vec![
                "Meetup.md".to_string(),
                "Other.md".to_string(),
                "Work.md".to_string(),
            ]
        );
        assert_eq!(
            report.plan.expect("plan should exist").effective_query,
            "\"alpha\" NOT (\"work\" AND \"meetup\")"
        );
    }

    #[test]
    fn search_file_operator_matches_filename_without_fts_terms() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(vault_root.join("Alpha.md"), "project").expect("note should write");
        fs::write(vault_root.join("Beta.md"), "project").expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "file:Beta".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        assert_eq!(
            report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Beta.md".to_string()]
        );
        assert!(report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "FILTER file:Beta"));
    }

    #[test]
    fn search_content_operator_ignores_title_only_matches() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(
            vault_root.join("AliasOnly.md"),
            "---\naliases:\n  - ReleaseAlias\n---\n\n# Notes\nNothing else here.",
        )
        .expect("note should write");
        fs::write(
            vault_root.join("BodyOnly.md"),
            "# Notes\nReleaseAlias checklist",
        )
        .expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "content:ReleaseAlias".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        assert_eq!(
            report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["BodyOnly.md".to_string()]
        );
        assert!(report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "FILTER content:ReleaseAlias"));
    }

    #[test]
    fn search_match_case_operator_filters_case_sensitive_hits() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(vault_root.join("Upper.md"), "Bob builds dashboards.")
            .expect("note should write");
        fs::write(vault_root.join("Lower.md"), "bob builds dashboards.")
            .expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "match-case:Bob".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        assert_eq!(
            report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Upper.md".to_string()]
        );
        assert_eq!(report.hits[0].matched_line, Some(1));
        assert!(report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "FILTER match-case:Bob"));
    }

    #[test]
    fn search_global_match_case_and_ignore_case_override_work() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(vault_root.join("Upper.md"), "Bob builds dashboards.")
            .expect("note should write");
        fs::write(vault_root.join("Lower.md"), "bob builds dashboards.")
            .expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let strict_report = search_vault(
            &paths,
            &SearchQuery {
                text: "Bob".to_string(),
                match_case: Some(true),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("global match-case search should succeed");
        assert_eq!(
            strict_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Upper.md".to_string()]
        );
        assert!(strict_report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "FILTER match-case:*"));

        let override_report = search_vault(
            &paths,
            &SearchQuery {
                text: "ignore-case:Bob".to_string(),
                match_case: Some(true),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("ignore-case override search should succeed");
        assert_eq!(
            override_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Lower.md".to_string(), "Upper.md".to_string()]
        );
        assert!(override_report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "FILTER ignore-case:Bob"));
    }

    #[test]
    fn search_line_operator_requires_terms_on_same_line() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(vault_root.join("SameLine.md"), "mix flour\noven ready")
            .expect("note should write");
        fs::write(vault_root.join("SplitLine.md"), "mix\nflour").expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "line:(mix flour)".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        assert_eq!(
            report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["SameLine.md".to_string()]
        );
        assert_eq!(report.hits[0].matched_line, Some(1));
        assert!(report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "LINE"));
    }

    #[test]
    fn search_explain_adds_no_result_suggestions() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(vault_root.join("Release.md"), "release notes only").expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "contents:release task-todo:ship".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        assert!(report.hits.is_empty());
        let explanation = &report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation;
        assert!(explanation
            .iter()
            .any(|line| line == "SUGGESTION did you mean `content:` instead of `contents:`?"));
        assert!(explanation
            .iter()
            .any(|line| line == "SUGGESTION no tasks found in matched files for `task-todo:`"));
    }

    #[test]
    fn search_rejects_global_match_case_with_raw_query() {
        let error = prepare_search_query(&SearchQuery {
            text: "Bob".to_string(),
            raw_query: true,
            match_case: Some(true),
            ..SearchQuery::default()
        })
        .expect_err("raw query with global match-case should fail");

        assert_eq!(
            error.to_string(),
            "global match-case is not supported with --raw-query"
        );
    }

    #[test]
    fn search_block_operator_requires_terms_in_same_block() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(
            vault_root.join("SameBlock.md"),
            "mix flour\nstir well\n\nserve",
        )
        .expect("note should write");
        fs::write(vault_root.join("SplitBlock.md"), "mix\n\nflour").expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "block:(mix flour)".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        assert_eq!(
            report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["SameBlock.md".to_string()]
        );
        assert!(report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "BLOCK"));
    }

    #[test]
    fn search_section_operator_matches_across_chunks_in_same_heading() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(
            vault_root.join("SameSection.md"),
            "# Plan\n\ndog checklist\n\ncat summary",
        )
        .expect("note should write");
        fs::write(
            vault_root.join("SplitSection.md"),
            "# Dogs\n\ndog checklist\n\n# Cats\n\ncat summary",
        )
        .expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "section:(dog cat)".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");

        let mut hit_paths = report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>();
        hit_paths.sort();
        hit_paths.dedup();
        assert_eq!(hit_paths, vec!["SameSection.md".to_string()]);
        assert!(report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "SECTION"));
    }

    #[test]
    fn search_task_operators_filter_by_task_state() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(
            vault_root.join("Tasks.md"),
            "- [ ] write docs\n- [x] ship release\nplain write docs note",
        )
        .expect("note should write");
        fs::write(vault_root.join("Body.md"), "write docs outside of tasks")
            .expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let any_report = search_vault(
            &paths,
            &SearchQuery {
                text: "task:write".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("task search should succeed");
        assert_eq!(
            any_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Tasks.md".to_string()]
        );
        assert!(any_report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "FILTER task:write"));

        let todo_report = search_vault(
            &paths,
            &SearchQuery {
                text: "task-todo:write".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("task-todo search should succeed");
        assert_eq!(
            todo_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Tasks.md".to_string()]
        );
        assert!(todo_report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "FILTER task-todo:write"));

        let done_report = search_vault(
            &paths,
            &SearchQuery {
                text: "task-done:ship".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("task-done search should succeed");
        assert_eq!(
            done_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Tasks.md".to_string()]
        );
        assert!(done_report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "FILTER task-done:ship"));
    }

    #[test]
    fn search_bracket_property_filters_match_existing_filter_paths() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("mixed-properties", &vault_root);
        copy_fixture_vault("basic", &vault_root.join("basic"));

        let mixed_paths = VaultPaths::new(&vault_root);
        scan_vault(&mixed_paths, ScanMode::Full).expect("scan should succeed");

        let search_paths = |text: &str, filters: &[&str]| {
            search_vault(
                &mixed_paths,
                &SearchQuery {
                    text: text.to_string(),
                    filters: filters.iter().map(|filter| (*filter).to_string()).collect(),
                    ..SearchQuery::default()
                },
            )
            .expect("search should succeed")
            .hits
            .into_iter()
            .map(|hit| hit.document_path)
            .collect::<Vec<_>>()
        };
        let explained_search = |text: &str| {
            search_vault(
                &mixed_paths,
                &SearchQuery {
                    text: text.to_string(),
                    explain: true,
                    ..SearchQuery::default()
                },
            )
            .expect("explained search should succeed")
        };

        assert_eq!(
            search_paths("release [status:done]", &[]),
            search_paths("release", &["status = done"])
        );
        assert_eq!(
            search_paths("release [notes:null]", &[]),
            search_paths("release", &["notes = null"])
        );

        let bracket_exists = explained_search("[aliases]");
        let mut bracket_exists_paths = bracket_exists
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>();
        bracket_exists_paths.sort();
        assert_eq!(
            bracket_exists_paths,
            vec![
                "basic/Home.md".to_string(),
                "basic/People/Bob.md".to_string(),
            ]
        );
        assert!(bracket_exists
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "WHERE [aliases]"));

        let mut bracket_or_paths = search_paths("[status:done OR backlog]", &[]);
        bracket_or_paths.sort();
        assert_eq!(
            bracket_or_paths,
            vec!["Backlog.md".to_string(), "Done.md".to_string()]
        );
    }

    #[test]
    fn search_filters_mean_their_expressions_and_precede_limits() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        for (path, contents) in [
            // The densest match ranks first but is filtered out.
            (
                "Done.md",
                "---\nstatus: done\n---\nrelease release release release\n",
            ),
            (
                "Open.md",
                "---\nstatus: open\ndue date: soon\n---\nrelease notes\n",
            ),
            ("None.md", "release plan\n"),
        ] {
            std::fs::write(vault_root.join(path), contents).expect("note should be written");
        }
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let search = |text: &str, filters: &[&str], limit: Option<usize>| {
            let mut found = search_vault(
                &paths,
                &SearchQuery {
                    text: text.to_string(),
                    filters: filters.iter().map(|filter| (*filter).to_string()).collect(),
                    limit,
                    ..SearchQuery::default()
                },
            )
            .expect("search should succeed")
            .hits
            .into_iter()
            .map(|hit| hit.document_path)
            .collect::<Vec<_>>();
            found.sort();
            found.dedup();
            found
        };
        // A missing status is null, so `!=` keeps notes without one.
        assert_eq!(
            search("release", &["status != done"], None),
            ["None.md", "Open.md"]
        );
        // Limits apply to filtered hits, not to the ranked candidates.
        assert_eq!(search("release", &["status != done"], Some(1)).len(), 1);
        assert_eq!(search("release", &["status = done"], Some(1)), ["Done.md"]);
        // Bracket filters accept any key spelling.
        assert_eq!(search("release [due date]", &[], None), ["Open.md"]);
        assert_eq!(search("release [due date:soon]", &[], None), ["Open.md"]);
        assert_eq!(
            search("release", &["status = \"open\" || status = null"], None),
            ["None.md", "Open.md"]
        );
    }

    #[test]
    fn search_inline_regex_filters_content_and_paths() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join("Journal")).expect("journal dir should exist");
        fs::write(vault_root.join("Notes.md"), "Meeting on 2026-03-26.")
            .expect("note should write");
        fs::write(
            vault_root.join("Journal/2026-03-26.md"),
            "Daily notes without a date in body.",
        )
        .expect("note should write");
        fs::write(vault_root.join("Other.md"), "Nothing relevant here.")
            .expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let content_report = search_vault(
            &paths,
            &SearchQuery {
                text: "/\\d{4}-\\d{2}-\\d{2}/".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("regex content search should succeed");
        assert_eq!(
            content_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Notes.md".to_string()]
        );
        assert!(content_report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "REGEX /\\d{4}-\\d{2}-\\d{2}/"));

        let path_report = search_vault(
            &paths,
            &SearchQuery {
                text: "path:/2026-03-\\d{2}/".to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("regex path search should succeed");
        assert_eq!(
            path_report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Journal/2026-03-26.md".to_string()]
        );
        assert!(path_report
            .plan
            .expect("plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "FILTER path:/2026-03-\\d{2}/"));
    }

    #[test]
    fn search_fuzzy_fallback_matches_nearby_terms() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: "dashbord".to_string(),
                fuzzy: true,
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("fuzzy search should succeed");

        assert_eq!(
            report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>(),
            vec!["Home.md".to_string()]
        );
        let plan = report.plan.expect("plan should be present");
        assert!(plan.fuzzy_fallback_used);
        assert!(plan
            .fuzzy_expansions
            .iter()
            .any(|expansion| expansion.term == "dashbord"));
    }

    #[test]
    fn search_sort_orders_results_and_explain_plan() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::write(vault_root.join("Alpha.md"), "# Alpha\n\ndashboard").expect("note should write");
        fs::write(vault_root.join("Beta.md"), "# Beta\n\ndashboard").expect("note should write");
        fs::write(vault_root.join("Gamma.md"), "# Gamma\n\ndashboard").expect("note should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let set_mtime = |path: &str, mtime: i64| {
            database
                .connection()
                .execute(
                    "UPDATE documents SET file_mtime = ? WHERE path = ?",
                    rusqlite::params![mtime, path],
                )
                .expect("document mtime should update");
        };
        let hit_paths = |report: &SearchReport| {
            report
                .hits
                .iter()
                .map(|hit| hit.document_path.clone())
                .collect::<Vec<_>>()
        };
        set_mtime("Alpha.md", 300);
        set_mtime("Beta.md", 100);
        set_mtime("Gamma.md", 200);

        let sorted_search = |sort| {
            search_vault(
                &paths,
                &SearchQuery {
                    text: "dashboard".to_string(),
                    sort: Some(sort),
                    explain: true,
                    ..SearchQuery::default()
                },
            )
            .expect("sorted search should succeed")
        };

        let path_desc = sorted_search(SearchSort::PathDesc);
        assert_eq!(
            hit_paths(&path_desc),
            vec![
                "Gamma.md".to_string(),
                "Beta.md".to_string(),
                "Alpha.md".to_string(),
            ]
        );
        assert!(path_desc
            .plan
            .expect("path-desc plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "SORT path-desc"));

        let modified_newest = sorted_search(SearchSort::ModifiedNewest);
        assert_eq!(
            hit_paths(&modified_newest),
            vec![
                "Alpha.md".to_string(),
                "Gamma.md".to_string(),
                "Beta.md".to_string(),
            ]
        );
        assert!(modified_newest
            .plan
            .expect("modified plan should exist")
            .parsed_query_explanation
            .iter()
            .any(|line| line == "SORT modified-newest"));

        let created_oldest = search_vault(
            &paths,
            &SearchQuery {
                text: "dashboard".to_string(),
                sort: Some(SearchSort::CreatedOldest),
                ..SearchQuery::default()
            },
        )
        .expect("created-oldest search should succeed");
        assert_eq!(
            hit_paths(&created_oldest),
            vec![
                "Beta.md".to_string(),
                "Gamma.md".to_string(),
                "Alpha.md".to_string(),
            ]
        );
    }

    fn copy_fixture_vault(name: &str, destination: &Path) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults")
            .join(name);

        copy_dir_recursive(&source, destination);
        fs::create_dir_all(destination.join(".vulcan")).expect(".vulcan dir should be created");
    }

    fn write_attachment_extraction_config(vault_root: &Path) {
        fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should exist");
        fs::write(
            vault_root.join(".vulcan/config.local.toml"),
            "[extraction]\ncommand = \"sh\"\nargs = [\"-c\", \"cat \\\"$1.txt\\\"\", \"sh\", \"{path}\"]\nextensions = [\"pdf\", \"png\"]\nmax_output_bytes = 4096\n",
        )
        .expect("config should write");
    }

    fn write_attachment_sidecar(vault_root: &Path, relative_path: &str, contents: &str) {
        let path = vault_root.join(relative_path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("sidecar parent should exist");
        }
        fs::write(path, contents).expect("sidecar should write");
    }

    fn copy_dir_recursive(source: &Path, destination: &Path) {
        fs::create_dir_all(destination).expect("destination directory should be created");

        for entry in fs::read_dir(source).expect("source directory should be readable") {
            let entry = entry.expect("directory entry should be readable");
            let file_type = entry.file_type().expect("file type should be readable");
            let target = destination.join(entry.file_name());

            if file_type.is_dir() {
                copy_dir_recursive(&entry.path(), &target);
            } else if file_type.is_file() {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).expect("parent directory should exist");
                }
                fs::copy(entry.path(), target).expect("file should be copied");
            }
        }
    }
}
