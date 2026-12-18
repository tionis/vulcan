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
/// frontmatter `title` (when it is text) and the first level-one heading.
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
    titles_from(&crate::open_cache_connection(paths)?)
}

fn titles_from(connection: &Connection) -> Result<HashMap<String, NoteTitle>, GraphQueryError> {
    let mut statement = connection.prepare(
        "SELECT d.path,
                (SELECT p.value_text FROM property_values p
                  WHERE p.document_id = d.id AND p.key = 'title'
                    AND p.origin = 'frontmatter' AND p.value_type = 'text'),
                (SELECT h.text FROM headings h
                  WHERE h.document_id = d.id AND h.level = 1
                  ORDER BY h.byte_offset LIMIT 1)
           FROM documents d WHERE d.extension = 'md'",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut titles = HashMap::new();
    for row in rows {
        let (path, property, heading) = row?;
        let title = note_title(property.as_deref(), heading.as_deref(), &path);
        titles.insert(path, title);
    }
    Ok(titles)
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
    }
}
