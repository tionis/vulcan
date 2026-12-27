//! Typed relationship edges, derived from the indexed links and properties.
//!
//! Every edge is a projection of one indexed link: an annotated body
//! wikilink, or a link inside a frontmatter property named after a registry
//! type. The links stay in the untyped link graph as they are; the edges add
//! the type beside them and are rebuilt from the index on every read.

use super::{parse_alias_annotations, wikilink_alias, wikilink_target, RelationshipsConfig};
use rusqlite::{params_from_iter, Connection};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// Where a typed relationship is declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipOrigin {
    /// A `@type` annotation in a body wikilink's alias.
    Alias,
    /// A link in the frontmatter property named after the type.
    Frontmatter,
}

impl RelationshipOrigin {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alias => "alias",
            Self::Frontmatter => "frontmatter",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "alias" => Some(Self::Alias),
            "frontmatter" => Some(Self::Frontmatter),
            _ => None,
        }
    }
}

/// One typed relationship from a note to a link target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelationshipEdge {
    /// The note declaring the relationship.
    pub source_path: String,
    /// The registry key.
    #[serde(rename = "type")]
    pub relationship: String,
    pub label: String,
    pub origin: RelationshipOrigin,
    /// The link as written.
    pub raw_text: String,
    /// The link target as written, subpath included (`ADR 1#Context`).
    pub target: String,
    /// The note or file the link resolves to, if any.
    pub target_path: Option<String>,
    /// Where the link starts in the source note.
    pub byte_offset: usize,
}

impl RelationshipEdge {
    /// The target compared across forms: the resolved path, else the
    /// written target without its subpath, lowercased.
    #[must_use]
    pub fn target_key(&self) -> String {
        self.target_path.clone().unwrap_or_else(|| {
            self.target
                .split('#')
                .next()
                .unwrap_or_default()
                .trim()
                .to_lowercase()
        })
    }
}

/// An annotation-shaped word in a body wikilink that is not a relationship:
/// an unknown type or a lone `@`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrayAnnotation {
    pub source_path: String,
    pub raw_text: String,
    pub byte_offset: usize,
    /// The word after `@`; empty for a lone `@`.
    pub word: String,
    /// Whether the alias holds nothing but `@words`, so the word reads as an
    /// intended annotation rather than text.
    pub annotations_only: bool,
    /// Whether the same alias also holds a registry type.
    pub beside_types: bool,
}

/// A value under a registry key's frontmatter property that holds no link:
/// a number, a mapping, or text without a link.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontmatterRelationshipValue {
    pub source_path: String,
    pub key: String,
    /// The list position, for list properties.
    pub index: Option<usize>,
    pub value: Value,
}

/// Everything relationship-shaped the index holds for the selected notes.
#[derive(Debug, Clone, Default)]
pub struct RelationshipScan {
    pub edges: Vec<RelationshipEdge>,
    pub stray_annotations: Vec<StrayAnnotation>,
    pub non_link_values: Vec<FrontmatterRelationshipValue>,
}

pub type RelationshipEdgeError = rusqlite::Error;

/// The parser's diagnostic for a link inside a `%%` comment: such links are
/// indexed, hidden when rendered, and never relationships.
const IN_COMMENT: &str = crate::parser::LINK_IN_COMMENT_MESSAGE;

/// The typed relationships of the notes with the given document ids, or of
/// every note, ordered by source path and position.
pub fn load_relationship_edges(
    connection: &Connection,
    config: &RelationshipsConfig,
    document_ids: Option<&[String]>,
) -> Result<Vec<RelationshipEdge>, RelationshipEdgeError> {
    Ok(scan_relationships(connection, config, document_ids)?.edges)
}

/// [`load_relationship_edges`] with the annotation-shaped words and
/// non-link property values doctor reports.
pub fn scan_relationships(
    connection: &Connection,
    config: &RelationshipsConfig,
    document_ids: Option<&[String]>,
) -> Result<RelationshipScan, RelationshipEdgeError> {
    let mut scan = RelationshipScan::default();
    let registry = config.usable_types();
    if registry.is_empty() {
        return Ok(scan);
    }
    let ids = document_ids.map(|ids| serde_json::to_string(ids).expect("ids serialize"));
    let label = |key: &str| {
        registry
            .iter()
            .find(|entry| entry.key == key)
            .map_or_else(String::new, |entry| entry.display_label().to_string())
    };

    let scope = if ids.is_some() {
        " AND src.id IN (SELECT value FROM json_each(?1))"
    } else {
        ""
    };
    let mut statement = connection.prepare(&format!(
        "SELECT src.path, links.raw_text, links.byte_offset, tgt.path
         FROM links
         JOIN documents src ON src.id = links.source_document_id
         LEFT JOIN documents tgt ON tgt.id = links.resolved_target_id
         WHERE links.origin_context = 'body' AND links.raw_text LIKE '%|%@%'{scope}
           AND NOT EXISTS (
               SELECT 1 FROM diagnostics
               WHERE diagnostics.document_id = links.source_document_id
                 AND diagnostics.message = '{IN_COMMENT}'
                 AND json_extract(diagnostics.detail, '$.byte_range.start') = links.byte_offset
           )
         ORDER BY src.path, links.byte_offset"
    ))?;
    let rows = statement.query_map(params_from_iter(ids.iter()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })?;
    for row in rows {
        let (source_path, raw_text, byte_offset, target_path) = row?;
        let Some(alias) = wikilink_alias(&raw_text) else {
            continue;
        };
        let Some(target) = wikilink_target(&raw_text) else {
            continue;
        };
        let byte_offset = usize::try_from(byte_offset).unwrap_or_default();
        let annotations = parse_alias_annotations(alias, config);
        for key in annotations.keys() {
            scan.edges.push(RelationshipEdge {
                source_path: source_path.clone(),
                relationship: key.to_string(),
                label: label(key),
                origin: RelationshipOrigin::Alias,
                raw_text: raw_text.clone(),
                target: target.to_string(),
                target_path: target_path.clone(),
                byte_offset,
            });
        }
        let stray = annotations
            .unknown
            .iter()
            .map(|annotation| annotation.key.clone())
            .chain(annotations.empty.iter().map(|_| String::new()));
        for word in stray {
            scan.stray_annotations.push(StrayAnnotation {
                source_path: source_path.clone(),
                raw_text: raw_text.clone(),
                byte_offset,
                word,
                annotations_only: annotations.annotations_only,
                beside_types: !annotations.types.is_empty(),
            });
        }
    }
    drop(statement);

    load_frontmatter_relationships(connection, config, ids.as_deref(), &label, &mut scan)?;
    scan.edges.sort_by(|left, right| {
        left.source_path
            .cmp(&right.source_path)
            .then(left.origin.cmp(&right.origin))
            .then(left.byte_offset.cmp(&right.byte_offset))
    });
    Ok(scan)
}

fn load_frontmatter_relationships(
    connection: &Connection,
    config: &RelationshipsConfig,
    ids: Option<&str>,
    label: &dyn Fn(&str) -> String,
    scan: &mut RelationshipScan,
) -> Result<(), RelationshipEdgeError> {
    let keys = config
        .usable_types()
        .iter()
        .map(|entry| entry.key.clone())
        .collect::<Vec<_>>();
    let keys_json = serde_json::to_string(&keys).expect("keys serialize");
    let scope = if ids.is_some() {
        " AND src.id IN (SELECT value FROM json_each(?2))"
    } else {
        ""
    };
    let mut statement = connection.prepare(&format!(
        "SELECT src.id, src.path, properties.raw_yaml, properties.canonical_json
         FROM properties
         JOIN documents src ON src.id = properties.document_id
         WHERE EXISTS (
             SELECT 1 FROM json_each(properties.canonical_json) AS entry
             WHERE entry.key IN (SELECT value FROM json_each(?1))
         ){scope}
         ORDER BY src.path"
    ))?;
    let params = std::iter::once(keys_json.as_str())
        .chain(ids)
        .collect::<Vec<_>>();
    let documents = statement
        .query_map(params_from_iter(params.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(statement);

    let mut links = connection.prepare(
        "SELECT links.raw_text, links.byte_offset, links.target_path_candidate, tgt.path
         FROM links
         LEFT JOIN documents tgt ON tgt.id = links.resolved_target_id
         WHERE links.source_document_id = ?1 AND links.origin_context = 'frontmatter'
         ORDER BY links.byte_offset",
    )?;
    for (document_id, source_path, raw_yaml, canonical_json) in documents {
        let frontmatter_links = links
            .query_map([&document_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let spans = top_level_key_spans(&raw_yaml);
        // Link offsets count from the start of the file, key spans from the
        // start of the YAML; the first link fixes the difference.
        let base = frontmatter_links.first().and_then(|(raw, offset, _, _)| {
            let offset = usize::try_from(*offset).ok()?;
            offset.checked_sub(raw_yaml.find(raw.as_str())?)
        });
        let mut by_key = BTreeMap::<&str, Vec<&str>>::new();
        for (raw_text, offset, candidate, target_path) in &frontmatter_links {
            let Some(offset) = usize::try_from(*offset).ok() else {
                continue;
            };
            let Some(key) = base
                .and_then(|base| offset.checked_sub(base))
                .and_then(|relative| key_at(&spans, relative))
            else {
                continue;
            };
            let Some(entry) = keys.iter().find(|registry_key| *registry_key == key) else {
                continue;
            };
            by_key.entry(entry.as_str()).or_default().push(raw_text);
            scan.edges.push(RelationshipEdge {
                source_path: source_path.clone(),
                relationship: entry.clone(),
                label: label(entry),
                origin: RelationshipOrigin::Frontmatter,
                raw_text: raw_text.clone(),
                target: wikilink_target(raw_text)
                    .map(ToOwned::to_owned)
                    .or_else(|| candidate.clone())
                    .unwrap_or_default(),
                target_path: target_path.clone(),
                byte_offset: offset,
            });
        }

        if let Ok(Value::Object(frontmatter)) = serde_json::from_str::<Value>(&canonical_json) {
            report_non_link_values(&source_path, &frontmatter, &keys, &by_key, scan);
        }
    }
    Ok(())
}

/// Record the values under registry keys that hold none of the links the
/// index found under that key.
fn report_non_link_values(
    source_path: &str,
    frontmatter: &serde_json::Map<String, Value>,
    keys: &[String],
    by_key: &BTreeMap<&str, Vec<&str>>,
    scan: &mut RelationshipScan,
) {
    for key in keys {
        let Some(value) = frontmatter.get(key) else {
            continue;
        };
        let key_links = by_key.get(key.as_str()).cloned().unwrap_or_default();
        let holds_link = |text: &str| key_links.iter().any(|raw| text.contains(raw));
        let mut report = |index: Option<usize>, value: &Value| {
            scan.non_link_values.push(FrontmatterRelationshipValue {
                source_path: source_path.to_string(),
                key: key.clone(),
                index,
                value: value.clone(),
            });
        };
        match value {
            Value::Null => {}
            Value::String(text) if holds_link(text) => {}
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    match item {
                        Value::String(text) if holds_link(text) => {}
                        _ => report(Some(index), item),
                    }
                }
            }
            _ => report(None, value),
        }
    }
}

/// A body wikilink (not an embed, not in a `%%` comment): what
/// `frontmatter-to-alias` reconciliation can annotate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyWikilink {
    pub source_path: String,
    pub raw_text: String,
    pub byte_offset: usize,
    pub target_path: Option<String>,
}

/// The body wikilinks of the notes at `source_paths`, by position.
pub fn load_body_wikilinks(
    connection: &Connection,
    source_paths: &[String],
) -> Result<Vec<BodyWikilink>, RelationshipEdgeError> {
    let paths = serde_json::to_string(source_paths).expect("paths serialize");
    let mut statement = connection.prepare(&format!(
        "SELECT src.path, links.raw_text, links.byte_offset, tgt.path
         FROM links
         JOIN documents src ON src.id = links.source_document_id
         LEFT JOIN documents tgt ON tgt.id = links.resolved_target_id
         WHERE links.origin_context = 'body' AND links.raw_text LIKE '[[%'
           AND src.path IN (SELECT value FROM json_each(?1))
           AND NOT EXISTS (
               SELECT 1 FROM diagnostics
               WHERE diagnostics.document_id = links.source_document_id
                 AND diagnostics.message = '{IN_COMMENT}'
                 AND json_extract(diagnostics.detail, '$.byte_range.start') = links.byte_offset
           )
         ORDER BY src.path, links.byte_offset"
    ))?;
    let rows = statement.query_map([&paths], |row| {
        Ok(BodyWikilink {
            source_path: row.get(0)?,
            raw_text: row.get(1)?,
            byte_offset: usize::try_from(row.get::<_, i64>(2)?).unwrap_or_default(),
            target_path: row.get(3)?,
        })
    })?;
    rows.collect()
}

/// The byte span of each top-level key's entry in a YAML mapping: from its
/// key line to the next top-level key line.
fn top_level_key_spans(yaml: &str) -> Vec<(String, std::ops::Range<usize>)> {
    let mut starts = Vec::<(String, usize)>::new();
    let mut offset = 0;
    for line in yaml.split_inclusive('\n') {
        if let Some(key) = top_level_key(line) {
            starts.push((key, offset));
        }
        offset += line.len();
    }
    let mut spans = Vec::with_capacity(starts.len());
    for (index, (key, start)) in starts.iter().enumerate() {
        let end = starts.get(index + 1).map_or(yaml.len(), |next| next.1);
        spans.push((key.clone(), *start..end));
    }
    spans
}

fn top_level_key(line: &str) -> Option<String> {
    let first = line.chars().next()?;
    if first.is_whitespace() || matches!(first, '#' | '-' | '[' | '{' | '}' | ']') {
        return None;
    }
    for quote in ['"', '\''] {
        if let Some(rest) = line.strip_prefix(quote) {
            let (key, after) = rest.split_once(quote)?;
            return after.trim_start().starts_with(':').then(|| key.to_string());
        }
    }
    let (key, _) = line.split_once(':')?;
    Some(key.trim_end().to_string())
}

fn key_at(spans: &[(String, std::ops::Range<usize>)], offset: usize) -> Option<&str> {
    spans
        .iter()
        .find(|(_, span)| span.contains(&offset))
        .map(|(key, _)| key.as_str())
}

/// The `file.relationships` objects of each note among `document_ids`:
/// `type`, `origin`, `target` (the resolved path, else the target as
/// written), and `link` (the link as written). Under `filter`, edges to
/// notes it hides are left out.
pub fn note_relationship_values(
    connection: &Connection,
    config: &RelationshipsConfig,
    document_ids: &[String],
    filter: Option<&crate::permissions::PermissionFilter>,
) -> Result<HashMap<String, Vec<Value>>, RelationshipEdgeError> {
    let mut values = HashMap::<String, Vec<Value>>::new();
    if config.usable_types().is_empty() || document_ids.is_empty() {
        return Ok(values);
    }
    for edge in load_relationship_edges(connection, config, Some(document_ids))? {
        if edge
            .target_path
            .as_deref()
            .is_some_and(|target| filter.is_some_and(|filter| !filter.is_allowed(target)))
        {
            continue;
        }
        values
            .entry(edge.source_path.clone())
            .or_default()
            .push(serde_json::json!({
                "type": edge.relationship,
                "origin": edge.origin.as_str(),
                "target": edge.target_path.clone().unwrap_or_else(|| edge.target.clone()),
                "link": edge.raw_text,
            }));
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_top_level_key_spans() {
        let yaml =
            "supersedes:\n  - \"[[A]]\"\n\"depends_on\": \"[[B]]\"\n# note\nnested:\n  key: x\n";
        let spans = top_level_key_spans(yaml);
        assert_eq!(
            spans
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>(),
            ["supersedes", "depends_on", "nested"]
        );
        assert_eq!(
            key_at(&spans, yaml.find("[[A]]").unwrap()),
            Some("supersedes")
        );
        assert_eq!(
            key_at(&spans, yaml.find("[[B]]").unwrap()),
            Some("depends_on")
        );
    }
}
