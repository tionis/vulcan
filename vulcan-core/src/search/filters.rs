//! Note filters (`path:`, `file:`, `tag:`, `[prop]`, …) evaluated to sets
//! of notes: the query's top-level filter conjuncts narrow the notes the
//! index searches before ranking and limits, and filters nested in `OR` or
//! `-( )` are looked up per candidate. Every set lies within the notes the
//! caller may read.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rusqlite::{params_from_iter, types::Value as SqlValue, Connection};

use super::parse::{NoteFilter, SearchExpr};
use super::{
    keyword_search_hits, render_candidate_query, PreparedSearchQuery, SearchError, SearchMode,
    SearchQuery, SearchSort,
};
use crate::permissions::PermissionFilter;
use crate::properties::note_paths_matching_filters;
use crate::VaultPaths;

/// Narrows `prepared.filter_paths` by the `--where` filters and the
/// query's top-level filters, and works out the sets of the filters nested
/// in its text.
pub(super) fn resolve(
    paths: &VaultPaths,
    connection: &Connection,
    query: &SearchQuery,
    prepared: &mut PreparedSearchQuery,
    permission: Option<&PermissionFilter>,
) -> Result<(), SearchError> {
    if !prepared.note_filters.is_empty() {
        prepared.filter_paths = Some(note_paths_matching_filters(
            paths,
            &prepared.note_filters,
            permission,
        )?);
    }
    if prepared.filter_conjuncts.is_empty()
        && !prepared.text.as_ref().is_some_and(super::parse::has_filter)
    {
        return Ok(());
    }
    let mut context = FilterContext {
        paths,
        connection,
        query,
        permission,
        match_case: prepared.match_case,
        documents: None,
        universe: None,
        tags: None,
        keys: None,
    };
    for conjunct in &prepared.filter_conjuncts {
        let notes = context.evaluate(conjunct)?;
        prepared.filter_paths = Some(match prepared.filter_paths.take() {
            Some(current) => current.intersection(&notes).cloned().collect(),
            None => notes,
        });
    }
    if let Some(text) = prepared.text.clone() {
        context.nested_sets(&text, &mut prepared.filter_sets)?;
    }
    Ok(())
}

struct FilterContext<'a> {
    paths: &'a VaultPaths,
    connection: &'a Connection,
    query: &'a SearchQuery,
    permission: Option<&'a PermissionFilter>,
    match_case: Option<bool>,
    /// Readable notes: path and file name.
    documents: Option<Vec<(String, String)>>,
    /// The readable notes' paths, built once and shared by every `-` and
    /// tag or property filter.
    universe: Option<Rc<HashSet<String>>>,
    /// Tags by note path, lowercased.
    tags: Option<HashMap<String, Vec<String>>>,
    /// Property keys by note path.
    keys: Option<HashMap<String, HashSet<String>>>,
}

impl FilterContext<'_> {
    /// The notes a pure filter expression admits.
    fn evaluate(&mut self, expression: &SearchExpr) -> Result<HashSet<String>, SearchError> {
        Ok(match expression {
            SearchExpr::Filter(filter) => self.leaf(filter)?,
            SearchExpr::And(children) => {
                let mut notes: Option<HashSet<String>> = None;
                for child in children {
                    let next = self.evaluate(child)?;
                    notes = Some(match notes {
                        Some(current) => current.intersection(&next).cloned().collect(),
                        None => next,
                    });
                }
                notes.unwrap_or_default()
            }
            SearchExpr::Or(children) => {
                let mut notes = HashSet::new();
                for child in children {
                    notes.extend(self.evaluate(child)?);
                }
                notes
            }
            SearchExpr::Not(child) => {
                let excluded = self.evaluate(child)?;
                self.universe()?
                    .iter()
                    .filter(|path| !excluded.contains(*path))
                    .cloned()
                    .collect()
            }
            // Text inside a filter conjunct was lifted to `NoteFilter::Text`.
            SearchExpr::Term(_) | SearchExpr::Regex(_) | SearchExpr::Scoped { .. } => {
                HashSet::new()
            }
        })
    }

    /// The sets of the filters inside `expression`, keyed as the candidate
    /// check looks them up.
    fn nested_sets(
        &mut self,
        expression: &SearchExpr,
        sets: &mut HashMap<String, HashSet<String>>,
    ) -> Result<(), SearchError> {
        match expression {
            SearchExpr::Filter(filter) => {
                let key = super::parse::filter_key(filter);
                if let std::collections::hash_map::Entry::Vacant(slot) = sets.entry(key) {
                    slot.insert(self.leaf(filter)?);
                }
            }
            SearchExpr::Scoped { expression, .. } | SearchExpr::Not(expression) => {
                self.nested_sets(expression, sets)?;
            }
            SearchExpr::And(children) | SearchExpr::Or(children) => {
                for child in children {
                    self.nested_sets(child, sets)?;
                }
            }
            SearchExpr::Term(_) | SearchExpr::Regex(_) => {}
        }
        Ok(())
    }

    fn leaf(&mut self, filter: &NoteFilter) -> Result<HashSet<String>, SearchError> {
        Ok(match filter {
            NoteFilter::Path(value) => {
                let value = value.to_lowercase();
                self.documents_matching(|path, _| path.to_lowercase().contains(&value))?
            }
            NoteFilter::PathRegex(regex) => {
                self.documents_matching(|path, _| regex.regex.is_match(path))?
            }
            NoteFilter::Type(value) => {
                // Drawings by name: `.excalidraw` files and `.excalidraw.md`
                // notes, which are notes as well.
                let extensions: &[&str] = match value.as_str() {
                    "canvas" => &[".canvas"],
                    "excalidraw" => &[".excalidraw", ".excalidraw.md"],
                    _ => &[".md"],
                };
                self.documents_matching(|path, _| {
                    let path = path.to_ascii_lowercase();
                    extensions.iter().any(|extension| path.ends_with(extension))
                })?
            }
            NoteFilter::File(value) => {
                let value = value.to_lowercase();
                self.documents_matching(|_, name| name.to_lowercase().contains(&value))?
            }
            NoteFilter::Tag(value) => {
                let value = value.to_lowercase();
                let nested = format!("{value}/");
                let universe = self.universe()?;
                self.tags()?
                    .iter()
                    .filter(|(path, tags)| {
                        universe.contains(*path)
                            && tags
                                .iter()
                                .any(|tag| *tag == value || tag.starts_with(&nested))
                    })
                    .map(|(path, _)| path.clone())
                    .collect()
            }
            NoteFilter::Has(key) => {
                let universe = self.universe()?;
                self.keys()?
                    .iter()
                    .filter(|(path, keys)| universe.contains(*path) && keys.contains(key))
                    .map(|(path, _)| path.clone())
                    .collect()
            }
            NoteFilter::Property { expression, .. } => note_paths_matching_filters(
                self.paths,
                std::slice::from_ref(expression),
                self.permission,
            )?,
            NoteFilter::Text(expression) => self.text_matches(expression)?,
        })
    }

    /// Notes with a section matching `expression`, found as a search of
    /// that text alone.
    fn text_matches(&self, expression: &SearchExpr) -> Result<HashSet<String>, SearchError> {
        let mut sub = PreparedSearchQuery::blank(&SearchQuery::default());
        // Paths only: no snippets, no content unless a check needs it.
        sub.lean = true;
        sub.match_case = self.match_case;
        sub.effective_query =
            render_candidate_query(expression, &HashMap::new()).unwrap_or_default();
        sub.text = Some(expression.clone());
        sub.sort = SearchSort::PathAsc;
        let query = SearchQuery {
            limit: None,
            explain: false,
            mode: SearchMode::Keyword,
            context_size: 1,
            ..self.query.clone()
        };
        Ok(
            keyword_search_hits(self.connection, &query, &sub, None, self.permission)?
                .into_iter()
                .map(|hit| hit.document_path)
                .collect(),
        )
    }

    fn documents_matching(
        &mut self,
        keep: impl Fn(&str, &str) -> bool,
    ) -> Result<HashSet<String>, SearchError> {
        Ok(self
            .documents()?
            .iter()
            .filter(|(path, name)| keep(path, name))
            .map(|(path, _)| path.clone())
            .collect())
    }

    fn universe(&mut self) -> Result<Rc<HashSet<String>>, SearchError> {
        if let Some(universe) = &self.universe {
            return Ok(Rc::clone(universe));
        }
        let universe = Rc::new(
            self.documents()?
                .iter()
                .map(|(path, _)| path.clone())
                .collect::<HashSet<_>>(),
        );
        self.universe = Some(Rc::clone(&universe));
        Ok(universe)
    }

    fn documents(&mut self) -> Result<&[(String, String)], SearchError> {
        if self.documents.is_none() {
            let permission_sql = self
                .permission
                .map_or_default(|filter| filter.document_scope_sql("_search_filter_documents"));
            let mut sql = permission_sql.cte;
            sql.push_str(
                "SELECT documents.path, documents.filename FROM documents
                 WHERE documents.extension IN (",
            );
            sql.push_str(&crate::document_kinds::graph_node_extensions_sql());
            sql.push(')');
            sql.push_str(&permission_sql.clause);
            let params = permission_sql
                .params
                .into_iter()
                .map(SqlValue::Text)
                .collect::<Vec<_>>();
            let mut statement = self.connection.prepare(&sql)?;
            let rows = statement.query_map(params_from_iter(params.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            self.documents = Some(rows.collect::<Result<Vec<_>, _>>()?);
        }
        Ok(self.documents.as_deref().unwrap_or_default())
    }

    fn tags(&mut self) -> Result<&HashMap<String, Vec<String>>, SearchError> {
        if self.tags.is_none() {
            let mut statement = self.connection.prepare(
                "SELECT documents.path, tags.tag_text FROM tags
                 JOIN documents ON documents.id = tags.document_id",
            )?;
            let mut tags = HashMap::<String, Vec<String>>::new();
            for row in statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })? {
                let (path, tag) = row?;
                tags.entry(path)
                    .or_default()
                    .push(tag.trim_start_matches('#').to_lowercase());
            }
            self.tags = Some(tags);
        }
        Ok(self.tags.get_or_insert_with(HashMap::new))
    }

    fn keys(&mut self) -> Result<&HashMap<String, HashSet<String>>, SearchError> {
        if self.keys.is_none() {
            let mut statement = self.connection.prepare(
                "SELECT DISTINCT documents.path, property_values.key FROM property_values
                 JOIN documents ON documents.id = property_values.document_id",
            )?;
            let mut keys = HashMap::<String, HashSet<String>>::new();
            for row in statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })? {
                let (path, key) = row?;
                keys.entry(path).or_default().insert(key);
            }
            self.keys = Some(keys);
        }
        Ok(self.keys.get_or_insert_with(HashMap::new))
    }
}
