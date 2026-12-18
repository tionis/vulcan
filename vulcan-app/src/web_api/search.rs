//! The search palette's API (`docs/specs/wiki-shell.md` §6): full-text
//! results grouped by note, the operators the backend supports, completion
//! of tags, properties, values, folders and files, and a title index for
//! instant matching. Everything covers the site's pages the reader may
//! read: a value or name only an unreadable note holds never appears.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{json, Value};
use vulcan_core::search::grouped::{self, GroupedSearchOptions, RankedSearch};
use vulcan_core::{PermissionGuard as _, SearchError, SearchMode, SearchQuery, SEARCH_OPERATORS};

use super::sites::NoteSet;
use super::{Query, Reader, Refusal, WebApiResponse};
use crate::mcp_protocol::McpMethodError;

/// Notes a results page holds by default, and at most.
const SEARCH_DEFAULT_LIMIT: usize = 20;
const SEARCH_MAX_LIMIT: usize = 50;
/// What readers see when hybrid search falls back to keyword search.
pub(super) const HYBRID_FALLBACK_WARNING: &str =
    "hybrid search is unavailable; showing keyword results";
/// Completions returned at most.
const COMPLETION_LIMIT: usize = 50;

fn invalid(message: impl Into<String>, field: &str) -> Refusal {
    Refusal::Method(McpMethodError::invalid_argument(
        message,
        Some(field.to_string()),
    ))
}

fn failed(error: impl std::fmt::Display) -> Refusal {
    Refusal::Method(McpMethodError::tool(error.to_string()))
}

/// The notes a search may find: the site's pages, else the reader's
/// universe (`None`: every note the read filter admits).
fn search_scope(reader: &Reader<'_>) -> Result<Option<NoteSet>, Refusal> {
    Ok(match reader.site.pages()? {
        Some(pages) => Some(pages),
        None => reader.site.universe()?,
    })
}

fn number(query: &Query, key: &str, default: usize, max: usize) -> Result<usize, Refusal> {
    match query.get(key) {
        None | Some("") => Ok(default),
        Some(value) => value
            .parse::<usize>()
            .ok()
            .filter(|value| *value <= max)
            .ok_or_else(|| invalid(format!("`{key}` is a number up to {max}"), key)),
    }
}

/// `search?q=…[&offset=…][&limit=…][&mode=hybrid]`: notes matching the
/// query, best first, each with up to three matching sections and
/// highlight ranges. A query that does not parse is a 400 with the
/// parser's message, suggestions and position.
pub(super) fn search(reader: &Reader<'_>, query: &Query) -> Result<Value, Refusal> {
    let text = query.get("q").unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(json!({
            "query": text, "notes": [], "total": 0, "capped": false,
            "offset": 0, "has_more": false,
        }));
    }
    let options = GroupedSearchOptions {
        offset: number(query, "offset", 0, 10_000)?,
        limit: number(query, "limit", SEARCH_DEFAULT_LIMIT, SEARCH_MAX_LIMIT)?.max(1),
        ..GroupedSearchOptions::default()
    };
    let mode = match query.get("mode") {
        None | Some("" | "keyword") => SearchMode::Keyword,
        Some("hybrid") => SearchMode::Hybrid,
        Some(_) => return Err(invalid("`mode` is `keyword` or `hybrid`", "mode")),
    };
    let tag = query.get("tag").filter(|tag| !tag.is_empty());
    let path_prefix = query.get("path_prefix").filter(|prefix| !prefix.is_empty());
    let search = SearchQuery {
        text: text.to_string(),
        mode,
        // The options earlier clients sent, kept beside the query's own operators.
        tag: tag.map(str::to_string),
        path_prefix: path_prefix.map(str::to_string),
        context_size: 1,
        ..SearchQuery::default()
    };
    let scope = search_scope(reader)?;
    let mut warnings = Vec::new();
    let ranked = match ranked(reader, scope.as_ref(), &search) {
        // Hybrid search needs an embedding provider: without one, keyword.
        Err(error)
            if mode == SearchMode::Hybrid
                && !matches!(error, SearchError::Parse(_) | SearchError::CacheMissing) =>
        {
            // Readers get a fixed message; the cause (provider settings,
            // endpoints, index paths) is for the operator's log.
            reader.log.replace(Some(format!(
                "hybrid search fell back to keyword search: {error}"
            )));
            warnings.push(HYBRID_FALLBACK_WARNING.to_string());
            ranked(
                reader,
                scope.as_ref(),
                &SearchQuery {
                    mode: SearchMode::Keyword,
                    ..search
                },
            )
        }
        other => other,
    };
    let report = ranked
        .and_then(|ranked| grouped::page(reader.paths, &ranked, options))
        .map_err(search_refusal)?;
    let mut body = serde_json::to_value(&report).map_err(failed)?;
    if !warnings.is_empty() {
        warnings.extend(report.warnings);
        body["warnings"] = json!(warnings);
    }
    body["site"] = json!(reader.site.site.name);
    Ok(body)
}

/// The query's notes in rank order, from the host's cache while it holds,
/// so paging through results ranks once.
fn ranked(
    reader: &Reader<'_>,
    scope: Option<&NoteSet>,
    search: &SearchQuery,
) -> Result<Arc<RankedSearch>, SearchError> {
    let build = || {
        grouped::rank_notes(
            reader.paths,
            search,
            Some(&reader.guard.read_filter()),
            scope.map(AsRef::as_ref),
        )
        .map(Arc::new)
    };
    match reader.site.cache() {
        Some(cache) => {
            let request = serde_json::to_string(&(
                &search.text,
                matches!(search.mode, SearchMode::Hybrid),
                &search.tag,
                &search.path_prefix,
            ))
            .expect("request serializes");
            cache.ranked(
                reader.paths,
                &reader.site.site,
                reader.guard,
                request,
                build,
            )
        }
        None => build(),
    }
}

/// How a search error answers: a query that does not parse is a 400 with
/// the parser's message, suggestions and position.
fn search_refusal(error: SearchError) -> Refusal {
    match error {
        SearchError::Parse(error) => Refusal::Response(Box::new(WebApiResponse {
            status: 400,
            body: json!({ "error": {
                "code": "invalid_query",
                "message": error.message,
                "suggestions": error.suggestions,
                "start": error.start,
                "end": error.end,
            }}),
            file: None,
            log: None,
        })),
        SearchError::CacheMissing => Refusal::Response(Box::new(WebApiResponse::error(
            503,
            "index_missing",
            "the vault is not indexed yet",
        ))),
        error => failed(error),
    }
}

/// `search/capabilities`: the operators hints and completion may offer.
pub(super) fn capabilities() -> Value {
    json!({
        "backend": "live",
        "syntax": "obsidian",
        "operators": SEARCH_OPERATORS,
        "sections_per_note": vulcan_core::search::grouped::DEFAULT_SECTIONS_PER_NOTE,
    })
}

/// `search/complete?kind=tag|property|value|folder|file&prefix=…[&key=…]`:
/// what the reader may complete, from the site's pages only, matching
/// `prefix` case-insensitively, most used first.
pub(super) fn complete(reader: &Reader<'_>, query: &Query) -> Result<Value, Refusal> {
    let kind = query.get("kind").unwrap_or_default();
    let prefix = query.get("prefix").unwrap_or_default().to_lowercase();
    let listing = reader.site.listing()?;
    let filter = listing.as_ref();
    let paths = reader.paths;
    let mut items: Vec<(String, usize)> = match kind {
        "tag" => vulcan_core::list_tags_with_filter(paths, filter)
            .map_err(failed)?
            .into_iter()
            .map(|tag| (tag.name.trim_start_matches('#').to_string(), tag.count))
            .collect(),
        "property" => vulcan_core::list_properties_with_filter(paths, filter)
            .map_err(failed)?
            .into_iter()
            .filter(|entry| entry.count > 0)
            .map(|entry| (entry.key, entry.count))
            .collect(),
        "value" => {
            let key = query
                .get("key")
                .filter(|key| !key.is_empty())
                .ok_or_else(|| invalid("`key` is required for values", "key"))?;
            vulcan_core::list_property_values_with_filter(paths, key, filter)
                .map_err(failed)?
                .into_iter()
                .map(|entry| (entry.value, entry.count))
                .collect()
        }
        "folder" | "file" => {
            let notes =
                vulcan_core::list_note_identities_with_filter(paths, filter).map_err(failed)?;
            let mut counts = BTreeMap::<String, usize>::new();
            for note in &notes {
                if kind == "file" {
                    let name = note.filename.trim_end_matches(".md").to_string();
                    *counts.entry(name).or_default() += 1;
                } else {
                    let mut folder = note.path.as_str();
                    while let Some((parent, _)) = folder.rsplit_once('/') {
                        *counts.entry(parent.to_string()).or_default() += 1;
                        folder = parent;
                    }
                }
            }
            counts.into_iter().collect()
        }
        _ => {
            return Err(invalid(
                "`kind` is `tag`, `property`, `value`, `folder` or `file`",
                "kind",
            ))
        }
    };
    items.retain(|(value, _)| {
        let lower = value.to_lowercase();
        // Folders and tags also match at a segment (`arch` finds `wiki/Architecture`).
        lower.starts_with(&prefix)
            || ((kind == "folder" || kind == "tag")
                && lower.split('/').any(|segment| segment.starts_with(&prefix)))
    });
    items.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    items.truncate(COMPLETION_LIMIT);
    Ok(json!({
        "kind": kind,
        "items": items
            .into_iter()
            .map(|(value, count)| json!({ "value": value, "count": count }))
            .collect::<Vec<_>>(),
    }))
}

/// `search/titles`: every page's title, aliases and headings, for instant
/// matching as the reader types. Kept per (site, profile, store clock)
/// where the host has a cache.
pub(super) fn titles(reader: &Reader<'_>) -> Result<Value, Refusal> {
    let value = match reader.site.cache() {
        Some(cache) => cache.titles(reader.paths, &reader.site.site, reader.guard, || {
            build_titles(reader)
        })?,
        None => build_titles(reader)?,
    };
    Ok((*value).clone())
}

pub(super) fn build_titles(reader: &Reader<'_>) -> Result<Arc<Value>, Refusal> {
    let listing = reader.site.listing()?;
    let notes = vulcan_core::list_note_identities_with_filter(reader.paths, listing.as_ref())
        .map_err(failed)?;
    let titles = vulcan_core::indexed_note_titles(reader.paths).map_err(failed)?;
    let mut headings = vulcan_core::indexed_note_headings(reader.paths).map_err(failed)?;
    let entries = notes
        .iter()
        .map(|note| {
            let title = titles.get(&note.path).map_or_else(
                || vulcan_core::note_title(None, None, &note.path).title,
                |title| title.title.clone(),
            );
            let mut own = headings.remove(&note.path).unwrap_or_default();
            own.retain(|heading| *heading != title);
            own.dedup();
            json!({
                "path": note.path,
                "title": title,
                "aliases": note.aliases,
                "headings": own,
            })
        })
        .collect::<Vec<_>>();
    Ok(Arc::new(json!({
        "site": reader.site.site.name,
        "entries": entries,
    })))
}
