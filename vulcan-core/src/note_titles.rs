//! A note's title as readers see it (`docs/specs/wiki-shell.md` §4, the
//! article header contract): the `title` property, else the first level-one
//! heading, else the file name without `.md`.

use std::collections::HashMap;

use rusqlite::Connection;
use serde::Serialize;

use crate::graph::GraphQueryError;
use crate::VaultPaths;

/// The title a reader sees, and whether the note's first level-one heading
/// says the same, so a page may leave a leading one out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteTitle {
    pub title: String,
    pub h1_is_title: bool,
}

/// The title of the note at `path` with the `title` property
/// `title_property` (a text value from its frontmatter) and first
/// level-one heading `first_h1`. Blank values count as absent.
#[must_use]
pub fn note_title(title_property: Option<&str>, first_h1: Option<&str>, path: &str) -> NoteTitle {
    let first_h1 = present(first_h1);
    let title = present(title_property)
        .or(first_h1)
        .map_or_else(|| file_stem(path).to_string(), ToOwned::to_owned);
    NoteTitle {
        h1_is_title: first_h1 == Some(title.as_str()),
        title,
    }
}

fn present(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// The file name of `path` without its `.md` extension.
fn file_stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md")
        .or_else(|| name.strip_suffix(".MD"))
        .unwrap_or(name)
}

/// The title of every indexed note, by vault path, from the index: the
/// frontmatter `title` (when it is a string: text, a link or a date) and the
/// first level-one heading.
///
/// # Errors
///
/// When the cache is missing or cannot be read.
pub fn indexed_note_titles(
    paths: &VaultPaths,
) -> Result<HashMap<String, NoteTitle>, GraphQueryError> {
    if !paths.cache_db().exists() {
        return Err(GraphQueryError::CacheMissing);
    }
    titles_from(&crate::open_cache_connection(paths)?, None)
}

/// The title of the indexed note at `path`, by the same rule as
/// [`indexed_note_titles`], so a page and a listing never disagree; `None`
/// when the note is not indexed.
///
/// # Errors
///
/// When the cache is missing or cannot be read.
pub fn indexed_note_title(
    paths: &VaultPaths,
    path: &str,
) -> Result<Option<NoteTitle>, GraphQueryError> {
    if !paths.cache_db().exists() {
        return Err(GraphQueryError::CacheMissing);
    }
    Ok(titles_from(&crate::open_cache_connection(paths)?, Some(path))?.remove(path))
}

/// Titles of the indexed notes (or of the one at `only`), from three
/// linear reads joined here: correlated subqueries let SQLite pick the
/// `(key, origin)` index and rescan every `title` row per note.
pub(crate) fn titles_from(
    connection: &Connection,
    only: Option<&str>,
) -> Result<HashMap<String, NoteTitle>, GraphQueryError> {
    let scope = if only.is_some() {
        " AND d.path = ?1"
    } else {
        ""
    };
    let read = |sql: &str| -> Result<HashMap<String, String>, GraphQueryError> {
        let mut statement = connection.prepare(&sql.replace("{scope}", scope))?;
        let map = |row: &rusqlite::Row<'_>| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        };
        let rows = match only {
            Some(path) => statement
                .query_map([path], map)?
                .collect::<Result<Vec<_>, _>>()?,
            None => statement
                .query_map([], map)?
                .collect::<Result<Vec<_>, _>>()?,
        };
        Ok(rows
            .into_iter()
            .filter_map(|(path, value)| value.map(|value| (path, value)))
            .collect())
    };
    let properties = read(
        "SELECT d.path, COALESCE(p.value_text, p.value_date)
           FROM property_values p JOIN documents d ON d.id = p.document_id
          WHERE p.key = 'title' AND p.origin = 'frontmatter'
            AND p.value_type IN ('text', 'link', 'date'){scope}",
    )?;
    // SQLite takes the bare `h.text` from the row holding the minimum.
    let headings = read(
        "SELECT d.path, h.text, MIN(h.byte_offset)
           FROM headings h JOIN documents d ON d.id = h.document_id
          WHERE h.level = 1{scope} GROUP BY h.document_id",
    )?;
    let documents = read("SELECT d.path, d.path FROM documents d WHERE d.extension = 'md'{scope}")?;
    Ok(documents
        .into_keys()
        .map(|path| {
            let title = note_title(
                properties.get(&path).map(String::as_str),
                headings.get(&path).map(String::as_str),
                &path,
            );
            (path, title)
        })
        .collect())
}

/// Every indexed note's headings, in document order, by note path.
///
/// # Errors
///
/// When the index is missing or cannot be read.
pub fn indexed_note_headings(
    paths: &VaultPaths,
) -> Result<HashMap<String, Vec<String>>, GraphQueryError> {
    if !paths.cache_db().exists() {
        return Err(GraphQueryError::CacheMissing);
    }
    let connection = crate::open_cache_connection(paths)?;
    let mut statement = connection.prepare(
        "SELECT documents.path, headings.text FROM headings
         JOIN documents ON documents.id = headings.document_id
         ORDER BY documents.path, headings.byte_offset",
    )?;
    let mut headings = HashMap::<String, Vec<String>>::new();
    for row in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (path, text) = row?;
        headings.entry(path).or_default().push(text);
    }
    Ok(headings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{scan_vault, ScanMode};

    #[test]
    fn the_title_property_wins_then_the_first_h1_then_the_file_name() {
        assert_eq!(
            note_title(Some("Shown"), Some("Heading"), "a/b.md"),
            NoteTitle {
                title: "Shown".into(),
                h1_is_title: false
            }
        );
        assert_eq!(
            note_title(Some("Same"), Some("Same"), "a/b.md"),
            NoteTitle {
                title: "Same".into(),
                h1_is_title: true
            }
        );
        assert_eq!(
            note_title(None, Some(" Heading "), "a/b.md"),
            NoteTitle {
                title: "Heading".into(),
                h1_is_title: true
            }
        );
        assert_eq!(
            note_title(Some("  "), None, "a/Some Note.md"),
            NoteTitle {
                title: "Some Note".into(),
                h1_is_title: false
            }
        );
        assert_eq!(note_title(None, Some(""), "Top.md").title, "Top");
    }

    #[test]
    fn indexed_titles_follow_the_rule() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        for (path, content) in [
            ("Prop.md", "---\ntitle: From Property\n---\n# Heading\n"),
            (
                "Heading.md",
                "Intro.\n\n## Second\n\n# First One\n\n# Later\n",
            ),
            ("Bare.md", "No headings.\n"),
            ("Number.md", "---\ntitle: 42\n---\nText.\n"),
            ("Dated.md", "---\ntitle: 2024-01-01\n---\n# Dated\n"),
            ("Linked.md", "---\ntitle: \"[[Prop]]\"\n---\nText.\n"),
        ] {
            std::fs::write(root.join(path), content).unwrap();
        }
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        let titles = indexed_note_titles(&paths).unwrap();
        assert_eq!(titles["Prop.md"].title, "From Property");
        assert!(!titles["Prop.md"].h1_is_title);
        assert_eq!(titles["Heading.md"].title, "First One");
        assert!(titles["Heading.md"].h1_is_title);
        assert_eq!(titles["Bare.md"].title, "Bare");
        // A number is not a text title.
        assert_eq!(titles["Number.md"].title, "Number");
        assert_eq!(titles["Dated.md"].title, "2024-01-01");
        assert_eq!(titles["Linked.md"].title, "[[Prop]]");
        assert_eq!(
            indexed_note_title(&paths, "Dated.md").unwrap(),
            Some(titles["Dated.md"].clone())
        );
        assert_eq!(indexed_note_title(&paths, "Missing.md").unwrap(), None);
    }

    /// Regression: correlated subqueries let SQLite pick the `(key,
    /// origin)` index on the real schema and rescan every `title` row per
    /// note (1.3 s at 3,000 notes, quadratic). Linear reads finish at once.
    #[test]
    fn many_titled_notes_are_read_in_linear_time() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        std::fs::write(root.join("n.md"), "---\ntitle: Titled\n---\n# Head\n").unwrap();
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        let connection = crate::open_cache_connection(&paths).unwrap();
        // Copy the scanned note's rows 6,000 times on the real schema.
        let copy = |table: &str, replace: &[(&str, &str)]| {
            let columns = connection
                .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            let values = columns
                .iter()
                .map(|column| {
                    replace
                        .iter()
                        .find(|(name, _)| name == column)
                        .map_or_else(|| column.clone(), |(_, value)| (*value).to_string())
                })
                .collect::<Vec<_>>();
            connection
                .execute_batch(&format!(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 6000)
                     INSERT INTO {table} ({}) SELECT {} FROM {table}, n",
                    columns.join(", "),
                    values.join(", ")
                ))
                .unwrap();
        };
        copy(
            "documents",
            &[
                ("id", "id || '-' || i"),
                ("path", "'n' || i || '.md'"),
                ("filename", "'n' || i"),
            ],
        );
        let id = "(SELECT id FROM documents WHERE path = 'n.md') || '-' || i";
        copy(
            "property_values",
            &[("id", "id || '-' || i"), ("document_id", id)],
        );
        copy("headings", &[("id", "id || '-' || i"), ("document_id", id)]);
        let started = std::time::Instant::now();
        let titles = indexed_note_titles(&paths).unwrap();
        let elapsed = started.elapsed();
        assert_eq!(titles.len(), 6_001);
        assert_eq!(titles["n42.md"].title, "Titled");
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "reading 6,001 titles took {elapsed:?}"
        );
    }
}
