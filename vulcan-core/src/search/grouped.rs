//! Search results grouped by note (`docs/specs/wiki-shell.md` §6): each
//! note once, with up to a few of its matching sections, highlighted
//! snippets, and a ranking that puts title and alias matches first, then
//! heading matches, then the body's BM25 order. Paged by note.

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;

use super::{
    collect_positive_search_terms, open_existing_cache, prepare_search_query, search_vault_scoped,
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

/// Searches like [`search_vault_scoped`] and groups the hits by note.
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
    let prepared = prepare_search_query(query)?;
    let mut terms = Vec::new();
    if let Some(text) = prepared.text.as_ref() {
        collect_positive_search_terms(text, false, &mut terms);
    }
    let regexes = prepared
        .text
        .as_ref()
        .map_or_else(Vec::new, positive_regexes);
    let terms = terms
        .into_iter()
        .map(|term| term.text.to_lowercase())
        .filter(|term| !term.trim().is_empty())
        .collect::<Vec<_>>();
    let report = search_vault_scoped(
        paths,
        &SearchQuery {
            limit: Some(GROUPED_CANDIDATE_CAP),
            explain: false,
            ..query.clone()
        },
        filter,
        scope,
    )?;
    let capped = report.hits.len() >= GROUPED_CANDIDATE_CAP;
    let texts = chunk_texts(paths, report.hits.iter().map(|hit| hit.chunk_id.as_str()))?;

    // Notes in the order of their best section, sections in rank order.
    let mut order = Vec::<String>::new();
    let mut by_note = HashMap::<String, Vec<super::SearchHit>>::new();
    for hit in report.hits {
        if !by_note.contains_key(&hit.document_path) {
            order.push(hit.document_path.clone());
        }
        by_note
            .entry(hit.document_path.clone())
            .or_default()
            .push(hit);
    }
    let mut notes = order
        .into_iter()
        .map(|path| {
            let hits = by_note.remove(&path).unwrap_or_default();
            let tier = match_tier(&terms, &hits, &texts);
            (tier, path, hits)
        })
        .collect::<Vec<_>>();
    notes.sort_by_key(|(tier, _, _)| *tier);
    let total = notes.len();
    let notes = notes
        .into_iter()
        .skip(options.offset)
        .take(options.limit)
        .map(|(tier, path, hits)| {
            let more_sections = hits.len().saturating_sub(options.sections_per_note);
            let sections = hits
                .into_iter()
                .take(options.sections_per_note)
                .map(|hit| {
                    let content = texts
                        .get(&hit.chunk_id)
                        .map_or("", |text| text.content.as_str());
                    let (snippet, highlights) = snippet(content, &terms, &regexes);
                    SectionMatch {
                        heading_path: hit.heading_path,
                        section_id: hit.section_id,
                        line: hit.line_spans.first().map(|span| span.start_line),
                        snippet,
                        highlights,
                    }
                })
                .collect();
            NoteMatch {
                path,
                matched: ["title", "heading", "body"][tier],
                sections,
                more_sections,
            }
        })
        .collect::<Vec<_>>();
    Ok(GroupedSearchReport {
        query: query.text.clone(),
        has_more: options.offset + notes.len() < total,
        notes,
        total,
        capped,
        offset: options.offset,
        warnings: prepared.warnings,
    })
}

struct ChunkText {
    content: String,
    /// Title and aliases, lowercased.
    names: String,
}

fn chunk_texts<'a>(
    paths: &VaultPaths,
    ids: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, ChunkText>, SearchError> {
    let ids = ids.collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let database = open_existing_cache(paths)?;
    let mut statement = database.connection().prepare(
        "SELECT search_chunk_content.chunk_id, search_chunk_content.content,
                search_chunk_content.document_title, search_chunk_content.aliases
         FROM search_chunk_content
         WHERE search_chunk_content.chunk_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = statement.query_map(
        [serde_json::to_string(&ids).expect("ids serialize")],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                ChunkText {
                    content: row.get(1)?,
                    names: format!("{}\n{}", row.get::<_, String>(2)?, row.get::<_, String>(3)?)
                        .to_lowercase(),
                },
            ))
        },
    )?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// 0 when a term is in the note's title or aliases, 1 when in a heading of
/// a matching section, else 2. A query without terms ranks everything 2.
fn match_tier(
    terms: &[String],
    hits: &[super::SearchHit],
    texts: &HashMap<String, ChunkText>,
) -> usize {
    let names = hits
        .first()
        .and_then(|hit| texts.get(&hit.chunk_id))
        .map_or("", |text| text.names.as_str());
    if terms.iter().any(|term| names.contains(term.as_str())) {
        return 0;
    }
    let in_heading = hits.iter().any(|hit| {
        hit.heading_path.iter().any(|heading| {
            let heading = heading.to_lowercase();
            terms.iter().any(|term| heading.contains(term.as_str()))
        })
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
