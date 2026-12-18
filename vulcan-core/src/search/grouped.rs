//! Search results grouped by note (`docs/specs/wiki-shell.md` §6): each
//! note once, with up to a few of its matching sections, highlighted
//! snippets, and a ranking that puts title and alias matches first, then
//! heading matches, then the body's BM25 order. Paged by note.

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;

use rusqlite::Connection;

use super::{
    annotate_hit_note_structure, collect_positive_search_terms, open_existing_cache, scoped_hits,
    SearchError, SearchExpr, SearchQuery,
};
use crate::permissions::PermissionFilter;
use crate::VaultPaths;

/// Matching sections a note shows at most by default.
pub const DEFAULT_SECTIONS_PER_NOTE: usize = 3;
/// Sections the engine is asked for at most; notes beyond them are not
/// found (the report says `capped`).
pub const GROUPED_CANDIDATE_CAP: usize = 2_000;
/// Characters of context a snippet shows around its first match.
const SNIPPET_BEFORE: usize = 60;
const SNIPPET_LENGTH: usize = 220;

#[derive(Debug, Clone, Copy)]
pub struct GroupedSearchOptions {
    /// Notes to skip (the page's start).
    pub offset: usize,
    /// Notes per page.
    pub limit: usize,
    pub sections_per_note: usize,
}

impl Default for GroupedSearchOptions {
    fn default() -> Self {
        Self {
            offset: 0,
            limit: 20,
            sections_per_note: DEFAULT_SECTIONS_PER_NOTE,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GroupedSearchReport {
    pub query: String,
    pub notes: Vec<NoteMatch>,
    /// Notes found (up to the engine's cap).
    pub total: usize,
    /// Whether the engine stopped at [`GROUPED_CANDIDATE_CAP`] sections,
    /// so more notes may match.
    pub capped: bool,
    pub offset: usize,
    pub has_more: bool,
    /// Hints about text that parsed but looks like a mistake.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NoteMatch {
    pub path: String,
    /// The title readers see ([`crate::note_title`]).
    pub title: String,
    /// What ranked it: `title` (title or alias), `heading` or `body`.
    pub matched: &'static str,
    pub sections: Vec<SectionMatch>,
    /// Matching sections not shown.
    pub more_sections: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SectionMatch {
    pub heading_path: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub snippet: String,
    /// Matches in `snippet` as `[start, end)` offsets in UTF-16 code units
    /// (JavaScript string indexes).
    pub highlights: Vec<[usize; 2]>,
}

/// A query's matching notes in rank order, without content: what a page
/// of [`GroupedSearchReport`] is cut from. Cheap to keep and page through.
#[derive(Debug, Clone)]
pub struct RankedSearch {
    query: String,
    notes: Vec<RankedNote>,
    capped: bool,
    warnings: Vec<String>,
    /// Positive terms, lowercased, and positive regexes, for highlights.
    terms: Vec<String>,
    regexes: Vec<regex::Regex>,
}

#[derive(Debug, Clone)]
struct RankedNote {
    path: String,
    tier: usize,
    /// Matching sections in rank order; none for a note found by filters
    /// that has no indexed text.
    hits: Vec<super::SearchHit>,
}

impl RankedSearch {
    /// Notes found (up to the engine's cap).
    #[must_use]
    pub fn total(&self) -> usize {
        self.notes.len()
    }
}

/// Ranks the notes matching `query` within `scope` (see
/// [`super::search_vault_scoped`]): ids, heading paths and scores only, grouped by
/// note, title and alias matches first, then headings, then the body.
///
/// # Errors
///
/// When the index is missing or the query does not parse.
pub fn rank_notes(
    paths: &VaultPaths,
    query: &SearchQuery,
    filter: Option<&PermissionFilter>,
    scope: Option<&BTreeSet<String>>,
) -> Result<RankedSearch, SearchError> {
    let database = open_existing_cache(paths)?;
    let connection = database.connection();
    let (hits, prepared) = scoped_hits(
        paths,
        connection,
        &SearchQuery {
            limit: Some(GROUPED_CANDIDATE_CAP),
            explain: false,
            ..query.clone()
        },
        filter,
        scope,
        true,
    )?;
    let mut terms = Vec::new();
    if let Some(text) = prepared.text.as_ref() {
        collect_positive_search_terms(text, false, &mut terms);
    }
    let terms = terms
        .into_iter()
        .map(|term| term.text.to_lowercase())
        .filter(|term| !term.trim().is_empty())
        .collect::<Vec<_>>();
    let regexes = prepared
        .text
        .as_ref()
        .map_or_else(Vec::new, positive_regexes);
    let capped = hits.len() >= GROUPED_CANDIDATE_CAP;

    // Notes in the order of their best section, sections in rank order.
    let mut order = Vec::<String>::new();
    let mut by_note = HashMap::<String, Vec<super::SearchHit>>::new();
    for hit in hits {
        if !by_note.contains_key(&hit.document_path) {
            order.push(hit.document_path.clone());
        }
        by_note
            .entry(hit.document_path.clone())
            .or_default()
            .push(hit);
    }
    let names = if terms.is_empty() {
        HashMap::new()
    } else {
        note_names(connection, &order)?
    };
    let mut notes = order
        .into_iter()
        .map(|path| {
            let hits = by_note
                .remove(&path)
                .unwrap_or_default()
                .into_iter()
                .filter(|hit| !hit.chunk_id.is_empty())
                .collect::<Vec<_>>();
            let tier = match_tier(&terms, names.get(&path).map_or("", String::as_str), &hits);
            RankedNote { path, tier, hits }
        })
        .collect::<Vec<_>>();
    notes.sort_by_key(|note| note.tier);
    Ok(RankedSearch {
        query: query.text.clone(),
        notes,
        capped,
        warnings: prepared.warnings,
        terms,
        regexes,
    })
}

/// One page of `ranked`: snippets, highlights, section ids and titles are
/// loaded for the page's notes only.
///
/// # Errors
///
/// When the index is missing or cannot be read.
pub fn page(
    paths: &VaultPaths,
    ranked: &RankedSearch,
    options: GroupedSearchOptions,
) -> Result<GroupedSearchReport, SearchError> {
    let database = open_existing_cache(paths)?;
    let connection = database.connection();
    let chosen = ranked
        .notes
        .iter()
        .skip(options.offset)
        .take(options.limit)
        .collect::<Vec<_>>();
    let mut shown = chosen
        .iter()
        .flat_map(|note| note.hits.iter().take(options.sections_per_note).cloned())
        .collect::<Vec<_>>();
    annotate_hit_note_structure(paths, connection, &mut shown)?;
    let texts = chunk_texts(connection, shown.iter().map(|hit| hit.chunk_id.as_str()))?;
    let mut shown = shown.into_iter();
    let notes = chosen
        .into_iter()
        .map(|note| {
            let count = note.hits.len().min(options.sections_per_note);
            let sections = shown
                .by_ref()
                .take(count)
                .map(|hit| {
                    let content = texts.get(&hit.chunk_id).map_or("", String::as_str);
                    let (snippet, highlights) = snippet(content, &ranked.terms, &ranked.regexes);
                    SectionMatch {
                        heading_path: hit.heading_path,
                        section_id: hit.section_id,
                        line: hit.line_spans.first().map(|span| span.start_line),
                        snippet,
                        highlights,
                    }
                })
                .collect();
            let title = crate::note_titles::titles_from(connection, Some(&note.path))
                .ok()
                .and_then(|mut titles| titles.remove(&note.path))
                .unwrap_or_else(|| crate::note_title(None, None, &note.path))
                .title;
            NoteMatch {
                path: note.path.clone(),
                title,
                matched: ["title", "heading", "body"][note.tier],
                sections,
                more_sections: note.hits.len() - count,
            }
        })
        .collect::<Vec<_>>();
    let total = ranked.notes.len();
    Ok(GroupedSearchReport {
        query: ranked.query.clone(),
        has_more: options.offset + notes.len() < total,
        notes,
        total,
        capped: ranked.capped,
        offset: options.offset,
        warnings: ranked.warnings.clone(),
    })
}

/// [`rank_notes`] and its [`page`] in one call.
///
/// # Errors
///
/// When the index is missing or the query does not parse.
pub fn search_notes(
    paths: &VaultPaths,
    query: &SearchQuery,
    filter: Option<&PermissionFilter>,
    scope: Option<&BTreeSet<String>>,
    options: GroupedSearchOptions,
) -> Result<GroupedSearchReport, SearchError> {
    page(paths, &rank_notes(paths, query, filter, scope)?, options)
}

/// The content of each chunk, by id.
fn chunk_texts<'a>(
    connection: &Connection,
    ids: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, String>, SearchError> {
    let ids = ids.collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut statement = connection.prepare(
        "SELECT search_chunk_content.chunk_id, search_chunk_content.content
         FROM search_chunk_content
         WHERE search_chunk_content.chunk_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = statement.query_map(
        [serde_json::to_string(&ids).expect("ids serialize")],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Each note's title and aliases, lowercased, by path.
fn note_names(
    connection: &Connection,
    paths: &[String],
) -> Result<HashMap<String, String>, SearchError> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }
    let mut statement = connection.prepare(
        "SELECT documents.path, search_chunk_content.document_title, search_chunk_content.aliases
         FROM documents
         JOIN search_chunk_content ON search_chunk_content.document_id = documents.id
         WHERE documents.path IN (SELECT value FROM json_each(?1))
         GROUP BY documents.path",
    )?;
    let rows = statement.query_map(
        [serde_json::to_string(paths).expect("paths serialize")],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                format!("{}\n{}", row.get::<_, String>(1)?, row.get::<_, String>(2)?)
                    .to_lowercase(),
            ))
        },
    )?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// 0 when every term is in the note's title or aliases, 1 when every term
/// is in the headings over one matching section, else 2. A query without
/// terms ranks everything 2.
fn match_tier(terms: &[String], names: &str, hits: &[super::SearchHit]) -> usize {
    if terms.is_empty() {
        return 2;
    }
    if terms.iter().all(|term| names.contains(term.as_str())) {
        return 0;
    }
    let in_heading = hits.iter().any(|hit| {
        let headings = hit.heading_path.join("\n").to_lowercase();
        terms.iter().all(|term| headings.contains(term.as_str()))
    });
    if in_heading {
        1
    } else {
        2
    }
}

fn positive_regexes(expression: &SearchExpr) -> Vec<regex::Regex> {
    fn walk(expression: &SearchExpr, negated: bool, out: &mut Vec<regex::Regex>) {
        match expression {
            SearchExpr::Regex(regex) if !negated => out.push(regex.regex.clone()),
            SearchExpr::Scoped { expression, .. } => walk(expression, negated, out),
            SearchExpr::Not(child) => walk(child, !negated, out),
            SearchExpr::And(children) | SearchExpr::Or(children) => {
                for child in children {
                    walk(child, negated, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(expression, false, &mut out);
    out
}

/// A window of `content` around its first match, on whitespace, with
/// every match in it as UTF-16 ranges.
fn snippet(content: &str, terms: &[String], regexes: &[regex::Regex]) -> (String, Vec<[usize; 2]>) {
    let characters = content.chars().collect::<Vec<_>>();
    let ranges = match_ranges(&characters, terms, regexes);
    let first = ranges.first().map_or(0, |range| range.0);
    let mut start = first.saturating_sub(SNIPPET_BEFORE);
    while start > 0 && start < first && !characters[start - 1].is_whitespace() {
        start += 1;
    }
    let mut end = (start + SNIPPET_LENGTH).min(characters.len());
    while end < characters.len() && end > start && !characters[end - 1].is_whitespace() {
        end -= 1;
    }
    if end <= first {
        end = (start + SNIPPET_LENGTH).min(characters.len());
    }
    let window = &characters[start..end];
    let leading = start > 0;
    let mut text = String::new();
    if leading {
        text.push('…');
    }
    let offset = usize::from(leading);
    let body = window.iter().collect::<String>();
    let trimmed_end = body.trim_end().chars().count();
    text.extend(window[..trimmed_end].iter());
    if end < characters.len() {
        text.push('…');
    }
    let text_chars = text.chars().collect::<Vec<_>>();
    let utf16 = |index: usize| -> usize { text_chars[..index].iter().map(|c| c.len_utf16()).sum() };
    let highlights = ranges
        .into_iter()
        .filter(|(from, to)| *from >= start && *to <= start + trimmed_end)
        .map(|(from, to)| [utf16(from - start + offset), utf16(to - start + offset)])
        .collect();
    (text, highlights)
}

/// Non-overlapping matches of `terms` (case-insensitive) and `regexes`
/// in `characters`, as character ranges in order.
fn match_ranges(
    characters: &[char],
    terms: &[String],
    regexes: &[regex::Regex],
) -> Vec<(usize, usize)> {
    let lower = characters
        .iter()
        .map(|character| character.to_lowercase().next().unwrap_or(*character))
        .collect::<Vec<_>>();
    let mut ranges = Vec::new();
    for term in terms {
        let needle = term.chars().collect::<Vec<_>>();
        if needle.is_empty() || needle.len() > lower.len() {
            continue;
        }
        let mut index = 0;
        while index + needle.len() <= lower.len() {
            if lower[index..index + needle.len()] == needle[..] {
                ranges.push((index, index + needle.len()));
                index += needle.len();
            } else {
                index += 1;
            }
        }
    }
    if !regexes.is_empty() {
        let text = characters.iter().collect::<String>();
        let char_index = |byte: usize| text[..byte].chars().count();
        for regex in regexes {
            for found in regex.find_iter(&text).filter(|found| !found.is_empty()) {
                ranges.push((char_index(found.start()), char_index(found.end())));
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (from, to) in ranges {
        match merged.last_mut() {
            Some(last) if from < last.1 => last.1 = last.1.max(to),
            _ => merged.push((from, to)),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{scan_vault, ScanMode};

    #[test]
    fn snippets_window_the_first_match_and_mark_every_match() {
        let content = format!(
            "{} the Sync engine syncs. {}",
            "word ".repeat(40),
            "tail ".repeat(60)
        );
        let (text, highlights) = snippet(&content, &["sync".to_string()], &[]);
        assert!(text.starts_with('…') && text.ends_with('…'));
        let units = text.encode_utf16().collect::<Vec<_>>();
        let marked = highlights
            .iter()
            .map(|[from, to]| String::from_utf16(&units[*from..*to]).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(marked, ["Sync", "sync"]);
        // UTF-16 offsets past characters outside the BMP.
        let (text, highlights) = snippet("😀 café sync", &["sync".to_string()], &[]);
        let units = text.encode_utf16().collect::<Vec<_>>();
        assert_eq!(
            String::from_utf16(&units[highlights[0][0]..highlights[0][1]]).unwrap(),
            "sync"
        );
    }

    #[test]
    fn notes_group_rank_by_title_then_heading_then_body_and_page() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        std::fs::write(root.join("Body.md"), "zebra zebra zebra zebra zebra\n\n# A\nzebra\n\n# B\nzebra\n\n# C\nzebra\n\n# D\nzebra\n").unwrap();
        std::fs::write(root.join("Heading.md"), "# Zebra facts\nThey run.\n").unwrap();
        std::fs::write(root.join("Zebra.md"), "Nothing else here, one zebra.\n").unwrap();
        std::fs::write(
            root.join("Alias.md"),
            "---\naliases: [Zebra crossing]\n---\nroads\n",
        )
        .unwrap();
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        let query = SearchQuery {
            text: "zebra".to_string(),
            ..SearchQuery::default()
        };
        let report =
            search_notes(&paths, &query, None, None, GroupedSearchOptions::default()).unwrap();
        let order = report
            .notes
            .iter()
            .map(|note| (note.path.as_str(), note.matched))
            .collect::<Vec<_>>();
        assert_eq!(order.len(), 4);
        assert!(order[..2].iter().all(|(_, matched)| *matched == "title"));
        assert_eq!(order[2], ("Heading.md", "heading"));
        assert_eq!(order[3], ("Body.md", "body"));
        let body = &report.notes[3];
        assert_eq!(body.sections.len(), 3);
        assert_eq!(body.more_sections, 2);
        assert!(!body.sections[0].highlights.is_empty());

        let page = search_notes(
            &paths,
            &query,
            None,
            None,
            GroupedSearchOptions {
                offset: 3,
                limit: 2,
                ..GroupedSearchOptions::default()
            },
        )
        .unwrap();
        assert_eq!(page.total, 4);
        assert_eq!(page.notes.len(), 1);
        assert!(!page.has_more);
    }
}
