//! Classification of indexed documents into [`DocumentKind`]s, shared by every
//! count and query that tells notes, bases, canvases, drawings, and
//! attachments apart, so a new kind is added here and in
//! [`DocumentKind::from_extension`] only.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::DocumentKind;

/// File extensions (lowercase, as the cache stores them) of the kinds that are
/// graph nodes: notes, canvases, and `.excalidraw` drawings.
pub const GRAPH_NODE_EXTENSIONS: &[&str] = &["md", "canvas", "excalidraw"];

impl DocumentKind {
    /// The kind of a document with this file extension (any case).
    #[must_use]
    pub fn from_extension(extension: &str) -> Self {
        match extension.to_ascii_lowercase().as_str() {
            "md" => Self::Note,
            "base" => Self::Base,
            "canvas" => Self::Canvas,
            "excalidraw" => Self::Excalidraw,
            _ => Self::Attachment,
        }
    }

    /// Whether documents of this kind are nodes of the link graph.
    #[must_use]
    pub fn is_graph_node(self) -> bool {
        matches!(self, Self::Note | Self::Canvas | Self::Excalidraw)
    }
}

/// `'md', 'canvas', 'excalidraw'`: [`GRAPH_NODE_EXTENSIONS`] as an SQL list for
/// `extension IN (...)`.
#[must_use]
pub fn graph_node_extensions_sql() -> String {
    GRAPH_NODE_EXTENSIONS
        .iter()
        .map(|extension| format!("'{extension}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Indexed documents counted by kind. Every document is in exactly one count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentKindCounts {
    pub notes: usize,
    pub bases: usize,
    pub canvases: usize,
    /// `.excalidraw` drawings; drawings in `.excalidraw.md` notes are notes.
    pub drawings: usize,
    /// Every other file.
    pub attachments: usize,
}

impl DocumentKindCounts {
    /// All indexed documents.
    #[must_use]
    pub fn total(&self) -> usize {
        self.notes + self.bases + self.canvases + self.drawings + self.attachments
    }

    fn add(&mut self, kind: DocumentKind, count: usize) {
        let slot = match kind {
            DocumentKind::Note => &mut self.notes,
            DocumentKind::Base => &mut self.bases,
            DocumentKind::Canvas => &mut self.canvases,
            DocumentKind::Excalidraw => &mut self.drawings,
            DocumentKind::Attachment => &mut self.attachments,
        };
        *slot += count;
    }
}

/// Counts the cache's documents by kind.
pub fn count_document_kinds(connection: &Connection) -> rusqlite::Result<DocumentKindCounts> {
    let mut statement =
        connection.prepare("SELECT extension, COUNT(*) FROM documents GROUP BY extension")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut counts = DocumentKindCounts::default();
    for row in rows {
        let (extension, count) = row?;
        counts.add(
            DocumentKind::from_extension(&extension),
            usize::try_from(count).unwrap_or(usize::MAX),
        );
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_map_to_kinds_case_insensitively() {
        assert_eq!(DocumentKind::from_extension("md"), DocumentKind::Note);
        assert_eq!(DocumentKind::from_extension("MD"), DocumentKind::Note);
        assert_eq!(DocumentKind::from_extension("base"), DocumentKind::Base);
        assert_eq!(DocumentKind::from_extension("Canvas"), DocumentKind::Canvas);
        assert_eq!(
            DocumentKind::from_extension("excalidraw"),
            DocumentKind::Excalidraw
        );
        assert_eq!(
            DocumentKind::from_extension("png"),
            DocumentKind::Attachment
        );
        assert_eq!(DocumentKind::from_extension(""), DocumentKind::Attachment);
    }

    #[test]
    fn graph_node_extensions_match_graph_node_kinds() {
        for extension in ["md", "base", "canvas", "excalidraw", "png", "pdf"] {
            assert_eq!(
                GRAPH_NODE_EXTENSIONS.contains(&extension),
                DocumentKind::from_extension(extension).is_graph_node(),
                "{extension}"
            );
        }
        assert_eq!(graph_node_extensions_sql(), "'md', 'canvas', 'excalidraw'");
    }

    #[test]
    fn counts_documents_by_kind() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE documents (path TEXT, extension TEXT);
                 INSERT INTO documents VALUES
                   ('a.md', 'md'), ('b.md', 'md'), ('d.excalidraw.md', 'md'),
                   ('v.base', 'base'), ('c.canvas', 'canvas'),
                   ('x.excalidraw', 'excalidraw'), ('i.png', 'png'), ('f.pdf', 'pdf');",
            )
            .unwrap();
        let counts = count_document_kinds(&connection).unwrap();
        assert_eq!(
            counts,
            DocumentKindCounts {
                notes: 3,
                bases: 1,
                canvases: 1,
                drawings: 1,
                attachments: 2,
            }
        );
        assert_eq!(counts.total(), 8);
    }
}
