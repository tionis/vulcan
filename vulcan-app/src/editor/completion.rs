//! Completion of link targets, headings, block ids, tags, and properties.

use super::{is_markdown_path, EditorRange, EditorSession};
use crate::AppError;
use std::collections::{BTreeMap, HashMap};
use vulcan_core::editor::{completion_context, CompletionContext, TextPosition};
use vulcan_core::LinkKind;

/// Most items returned for one request; the result is then incomplete.
const MAX_ITEMS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorCompletionKind {
    Note,
    Alias,
    Attachment,
    Heading,
    Block,
    Tag,
    Property,
    /// A frontmatter value a matched mdbase type's schema allows.
    Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorCompletionItem {
    pub label: String,
    pub kind: EditorCompletionKind,
    /// Text replacing the completion range.
    pub insert_text: String,
    /// Text clients filter on, when it differs from `label`.
    pub filter_text: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorCompletion {
    /// The range every item's `insert_text` replaces.
    pub range: EditorRange,
    pub items: Vec<EditorCompletionItem>,
    /// More items match than were returned; clients should ask again as
    /// the user types.
    pub incomplete: bool,
}

impl EditorSession {
    /// Completion items for what is being typed at `position`.
    pub fn completion(
        &self,
        path: &str,
        position: TextPosition,
    ) -> Result<Option<EditorCompletion>, AppError> {
        let Some(document) = self.document(path) else {
            return Ok(None);
        };
        let Some(offset) = self.offset(path, position) else {
            return Ok(None);
        };
        let Some(context) = completion_context(&document.text, offset) else {
            return Ok(None);
        };
        let range = self.range(&document.text, &document.line_index, context.range());
        let items = match &context {
            CompletionContext::LinkTarget { query, .. } => self.link_target_items(path, query)?,
            CompletionContext::LinkHeading { note, query, .. } => {
                self.heading_items(path, note, query)?
            }
            CompletionContext::LinkBlock { note, query, .. } => {
                self.block_items(path, note, query)?
            }
            CompletionContext::Tag { query, .. } => self.tag_items(path, query),
            CompletionContext::PropertyKey { query, .. } => self.property_items(query),
            CompletionContext::InlineFieldKey { query, .. } => self
                .property_items(query)
                .into_iter()
                .map(|mut item| {
                    item.insert_text = format!("{}:: ", item.label);
                    item
                })
                .collect(),
            CompletionContext::PropertyValue { key, query, .. } => {
                let mut items = self.schema_value_items(path, &document.parsed, key, query);
                if key == "tags" {
                    items.extend(self.tag_items(path, query).into_iter().map(|mut item| {
                        item.insert_text = item.label.trim_start_matches('#').to_string();
                        item
                    }));
                }
                items
            }
        };
        let incomplete = items.len() > MAX_ITEMS;
        let mut items = items;
        items.truncate(MAX_ITEMS);
        Ok(Some(EditorCompletion {
            range,
            items,
            incomplete,
        }))
    }

    fn link_target_items(
        &self,
        path: &str,
        query: &str,
    ) -> Result<Vec<EditorCompletionItem>, AppError> {
        let resolver = self.resolver()?;
        if let Some(space) = resolver.space().filter(|space| space.covers(path)) {
            return Ok(space_target_items(space, path, query));
        }
        let documents = resolver.documents();
        // A file name shared by several files needs its path to be unique.
        let mut name_counts = HashMap::<String, usize>::new();
        for document in documents {
            *name_counts
                .entry(link_name(&document.path).to_lowercase())
                .or_default() += 1;
        }
        let mut items = Vec::new();
        for document in documents {
            let name = link_name(&document.path);
            let target = if name_counts[&name.to_lowercase()] > 1 {
                link_path(&document.path)
            } else {
                name.clone()
            };
            let markdown = is_markdown_path(&document.path);
            if matches_query(query, &document.path) {
                items.push(EditorCompletionItem {
                    label: name.clone(),
                    kind: if markdown {
                        EditorCompletionKind::Note
                    } else {
                        EditorCompletionKind::Attachment
                    },
                    insert_text: target.clone(),
                    filter_text: Some(document.path.clone()),
                    detail: Some(document.path.clone()),
                });
            }
            for alias in &document.aliases {
                if matches_query(query, alias) {
                    items.push(EditorCompletionItem {
                        label: alias.clone(),
                        kind: EditorCompletionKind::Alias,
                        insert_text: format!("{target}|{alias}"),
                        filter_text: Some(alias.clone()),
                        detail: Some(format!("alias of {}", document.path)),
                    });
                }
            }
        }
        items.sort_by(|left, right| {
            rank(query, &left.label)
                .cmp(&rank(query, &right.label))
                .then_with(|| left.label.cmp(&right.label))
        });
        Ok(items)
    }

    fn heading_items(
        &self,
        path: &str,
        note: &str,
        query: &str,
    ) -> Result<Vec<EditorCompletionItem>, AppError> {
        let Some(view) = self.subpath_target(path, note)? else {
            return Ok(Vec::new());
        };
        if vulcan_core::dialect_at(self.config(), path)
            == vulcan_core::MarkdownDialect::SilverBullet
        {
            // SilverBullet matches ATX header text exactly.
            return Ok(vulcan_core::silverbullet::page_targets(&view.text)
                .headers
                .into_iter()
                .filter(|header| matches_query(query, &header.text))
                .map(|header| EditorCompletionItem {
                    label: header.text.clone(),
                    kind: EditorCompletionKind::Heading,
                    insert_text: header.text,
                    filter_text: None,
                    detail: Some(format!("line {}", header.line)),
                })
                .collect());
        }
        Ok(view
            .parsed
            .headings
            .iter()
            .filter(|heading| matches_query(query, &heading.text))
            .map(|heading| EditorCompletionItem {
                label: heading.text.clone(),
                kind: EditorCompletionKind::Heading,
                insert_text: heading.text.clone(),
                filter_text: None,
                detail: Some("#".repeat(usize::from(heading.level))),
            })
            .collect())
    }

    fn block_items(
        &self,
        path: &str,
        note: &str,
        query: &str,
    ) -> Result<Vec<EditorCompletionItem>, AppError> {
        let Some(view) = self.subpath_target(path, note)? else {
            return Ok(Vec::new());
        };
        Ok(view
            .parsed
            .block_refs
            .iter()
            .filter(|block_ref| matches_query(query, &block_ref.block_id_text))
            .map(|block_ref| {
                let preview = view
                    .text
                    .get(block_ref.target_block_byte_start..block_ref.target_block_byte_end)
                    .and_then(|block| block.lines().next())
                    .map(|line| line.trim().to_string());
                EditorCompletionItem {
                    label: block_ref.block_id_text.clone(),
                    kind: EditorCompletionKind::Block,
                    insert_text: block_ref.block_id_text.clone(),
                    filter_text: None,
                    detail: preview,
                }
            })
            .collect())
    }

    /// The document a `[[note#...` subpath refers to; an empty note part is
    /// the current document.
    fn subpath_target(
        &self,
        path: &str,
        note: &str,
    ) -> Result<Option<super::DocumentView>, AppError> {
        let target = if note.is_empty() {
            Some(path.to_string())
        } else {
            self.resolver()?
                .resolve_target(
                    path,
                    Some(note),
                    LinkKind::Wikilink,
                    self.config().link_resolution,
                )
                .resolved_target_id
        };
        Ok(target.and_then(|target| self.view(&target)))
    }

    fn tag_items(&self, path: &str, query: &str) -> Vec<EditorCompletionItem> {
        let mut counts = BTreeMap::<String, usize>::new();
        let filter = self.read_filter();
        if let Ok(tags) = vulcan_core::list_tags_with_filter(self.paths(), filter.as_ref()) {
            for tag in tags {
                counts.insert(tag.name, tag.count);
            }
        }
        if let Some(document) = self.document(path) {
            // The tag being typed is not a suggestion for itself.
            for tag in document
                .parsed
                .tags
                .iter()
                .filter(|tag| tag.tag_text != query)
            {
                counts.entry(tag.tag_text.clone()).or_insert(0);
            }
        }
        counts
            .into_iter()
            .filter(|(name, _)| matches_query(query, name))
            .map(|(name, count)| EditorCompletionItem {
                label: format!("#{name}"),
                kind: EditorCompletionKind::Tag,
                insert_text: name.clone(),
                filter_text: Some(name),
                detail: Some(format!("{count} note{}", if count == 1 { "" } else { "s" })),
            })
            .collect()
    }

    /// The values the schemas of the note's matched mdbase types allow for
    /// `key`, matched against the buffer's own frontmatter. Notes outside
    /// an mdbase collection, and collections whose types cannot be read,
    /// offer none.
    fn schema_value_items(
        &self,
        path: &str,
        parsed: &vulcan_core::ParsedDocument,
        key: &str,
        query: &str,
    ) -> Vec<EditorCompletionItem> {
        use vulcan_core::mdbase;
        let filter = self.read_filter();
        if filter
            .as_ref()
            .is_some_and(|filter| !filter.is_allowed("mdbase.yaml"))
        {
            return Vec::new();
        }
        let Ok(Some(collection)) = mdbase::load_mdbase_collection(self.paths().vault_root()) else {
            return Vec::new();
        };
        if !mdbase::is_mdbase_record_path(&collection, path).unwrap_or(false) {
            return Vec::new();
        }
        let Ok(registry) =
            mdbase::load_mdbase_type_registry_authorized(&collection, filter.as_ref())
        else {
            return Vec::new();
        };
        let frontmatter = parsed
            .frontmatter
            .as_ref()
            .and_then(|frontmatter| serde_json::to_value(frontmatter).ok())
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
        let matched = mdbase::match_mdbase_record_types(&collection, &registry, path, &frontmatter);
        let mut items = Vec::<EditorCompletionItem>::new();
        for type_name in &matched.types {
            let Some(definition) = registry.get(type_name) else {
                continue;
            };
            for allowed in mdbase::mdbase_schema_property_values(&definition.schema, key) {
                let Some(label) = scalar_text(&allowed.value) else {
                    continue;
                };
                if !matches_query(query, &label) {
                    continue;
                }
                if let Some(item) = items.iter_mut().find(|item| item.label == label) {
                    // Another matched type allows the same value.
                    if let Some(detail) = &mut item.detail {
                        detail.push_str(", ");
                        detail.push_str(&definition.name);
                    }
                    continue;
                }
                items.push(EditorCompletionItem {
                    insert_text: yaml_scalar(&allowed.value, &label),
                    filter_text: None,
                    detail: Some(match allowed.description {
                        Some(description) => format!("{description} ({})", definition.name),
                        None => definition.name.clone(),
                    }),
                    label,
                    kind: EditorCompletionKind::Value,
                });
            }
        }
        items
    }

    fn property_items(&self, query: &str) -> Vec<EditorCompletionItem> {
        let filter = self.read_filter();
        vulcan_core::list_properties_with_filter(self.paths(), filter.as_ref())
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| matches_query(query, &entry.key))
            .map(|entry| EditorCompletionItem {
                insert_text: format!("{}: ", entry.key),
                filter_text: Some(entry.key.clone()),
                detail: Some(format!(
                    "{} ({} notes)",
                    entry.types.join(" | "),
                    entry.count
                )),
                label: entry.key,
                kind: EditorCompletionKind::Property,
            })
            .collect()
    }
}

/// The name a wikilink uses for a file: the stem of a note, the full file
/// name of an attachment.
fn link_name(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    if is_markdown_path(path) {
        file[..file.len() - 3].to_string()
    } else {
        file.to_string()
    }
}

/// The vault path a wikilink uses for a file, without a note's `.md`.
fn link_path(path: &str) -> String {
    if is_markdown_path(path) {
        path[..path.len() - 3].to_string()
    } else {
        path.to_string()
    }
}

/// A scalar schema value as the text shown for it; arrays and objects are
/// not offered.
fn scalar_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        serde_json::Value::Bool(flag) => Some(flag.to_string()),
        serde_json::Value::Null => Some("null".to_string()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => None,
    }
}

/// `text` as a YAML scalar that reads back as `value`: a string YAML would
/// read as something else (`true`, `1`, `a: b`, an empty string) is quoted.
fn yaml_scalar(value: &serde_json::Value, text: &str) -> String {
    let serde_json::Value::String(string) = value else {
        return text.to_string();
    };
    let reads_back = yaml_serde::from_str::<yaml_serde::Value>(string)
        .is_ok_and(|parsed| parsed.as_str() == Some(string.as_str()));
    if reads_back {
        string.clone()
    } else {
        serde_json::Value::String(string.clone()).to_string()
    }
}

/// Whether every character of `query` appears in `candidate` in order,
/// ignoring case.
fn matches_query(query: &str, candidate: &str) -> bool {
    let mut candidate = candidate.chars().flat_map(char::to_lowercase);
    query
        .chars()
        .flat_map(char::to_lowercase)
        .all(|wanted| candidate.any(|character| character == wanted))
}

/// Sort key: prefix matches first, then substring matches, then the rest.
fn rank(query: &str, label: &str) -> u8 {
    let query = query.to_lowercase();
    let label = label.to_lowercase();
    if label.starts_with(&query) {
        0
    } else if label.contains(&query) {
        1
    } else {
        2
    }
}

/// Link targets for a note in a SilverBullet space: the files of its own
/// space, each inserted as SilverBullet writes it (the bare page name when
/// that reaches it unambiguously, else its space path without `.md`).
fn space_target_items(
    space: &vulcan_core::silverbullet::SpaceLinks,
    path: &str,
    query: &str,
) -> Vec<EditorCompletionItem> {
    let mut items = space
        .files_beside(path)
        .into_iter()
        .filter(|(_, space_path)| matches_query(query, space_path))
        .filter_map(|(vault_path, space_path)| {
            let insert_text = space.wiki_target(path, &vault_path, true)?;
            Some(EditorCompletionItem {
                label: link_name(&vault_path),
                kind: if is_markdown_path(&vault_path) {
                    EditorCompletionKind::Note
                } else {
                    EditorCompletionKind::Attachment
                },
                insert_text,
                filter_text: Some(space_path),
                detail: Some(vault_path),
            })
        })
        .collect::<Vec<_>>();
    items.sort_by(|left, right| {
        rank(query, &left.label)
            .cmp(&rank(query, &right.label))
            .then_with(|| left.label.cmp(&right.label))
    });
    items
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    fn labels(completion: &EditorCompletion) -> Vec<&str> {
        completion
            .items
            .iter()
            .map(|item| item.label.as_str())
            .collect()
    }

    /// Complete at the `|` marker in `text`.
    fn complete(session: &mut EditorSession, text: &str) -> EditorCompletion {
        let (before, after) = text.split_once('|').unwrap_or((text, ""));
        let full = format!("{before}{after}");
        session.open("Draft.md", 1, full.clone());
        let cursor = position_of(&full, &full, before.len());
        session.completion("Draft.md", cursor).unwrap().unwrap()
    }

    fn session() -> (tempfile::TempDir, EditorSession) {
        vault(&[
            (
                "Projects/Alpha.md",
                "---\naliases: [First]\nstatus: open\n---\n# Alpha\n## Status\n- x ^task\n#proj\n",
            ),
            ("Archive/Alpha.md", "# Old\n"),
            ("Beta.md", "# Beta\n"),
            ("img.png", "x"),
        ])
    }

    #[test]
    fn completes_link_targets_with_unique_names() {
        let (_dir, mut session) = session();
        let completion = complete(&mut session, "See [[al");
        assert_eq!(labels(&completion), vec!["Alpha", "Alpha"]);
        let inserts = completion
            .items
            .iter()
            .map(|item| item.insert_text.as_str())
            .collect::<Vec<_>>();
        assert!(inserts.contains(&"Projects/Alpha"));
        assert!(inserts.contains(&"Archive/Alpha"));
        assert_eq!(completion.range.start, TextPosition { line: 0, column: 6 });

        let completion = complete(&mut session, "[[fir");
        assert_eq!(completion.items[0].kind, EditorCompletionKind::Alias);
        assert_eq!(completion.items[0].insert_text, "Projects/Alpha|First");

        let completion = complete(&mut session, "[[img");
        assert_eq!(completion.items[0].insert_text, "img.png");
        assert_eq!(completion.items[0].kind, EditorCompletionKind::Attachment);
    }

    #[test]
    fn completes_headings_blocks_and_unsaved_notes() {
        let (_dir, mut session) = session();
        let completion = complete(&mut session, "[[First#sta");
        assert_eq!(labels(&completion), vec!["Status"]);
        let completion = complete(&mut session, "[[Projects/Alpha#^");
        assert_eq!(labels(&completion), vec!["task"]);
        // A note that exists only as an open buffer completes too.
        session.open("Fresh.md", 1, "# Brand new\n".into());
        let completion = complete(&mut session, "[[Fresh#");
        assert_eq!(labels(&completion), vec!["Brand new"]);
    }

    #[test]
    fn completes_tags_and_properties() {
        let (_dir, mut session) = session();
        let completion = complete(&mut session, "x #pr");
        assert_eq!(labels(&completion), vec!["#proj"]);
        assert_eq!(completion.items[0].insert_text, "proj");

        let completion = complete(&mut session, "---\nsta|\n---\n");
        assert_eq!(labels(&completion), vec!["status"]);
        assert_eq!(completion.items[0].insert_text, "status: ");

        let completion = complete(&mut session, "---\ntags: pr|\n---\n");
        assert_eq!(labels(&completion), vec!["#proj"]);
        assert_eq!(completion.items[0].insert_text, "proj");

        let completion = complete(&mut session, "- [ ] Task [sta|");
        assert_eq!(labels(&completion), vec!["status"]);
        assert_eq!(completion.items[0].insert_text, "status:: ");
    }

    #[test]
    fn completes_values_from_matched_mdbase_type_schemas() {
        let task_type = "---\nkind: mdbase.type\nname: task\nmatch:\n  where:\n    type: task\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n    properties:\n      status:\n        enum: [open, done, 'true']\n      priority:\n        oneOf:\n          - {const: 1, title: High}\n          - {const: 2, title: Low}\n      labels:\n        type: array\n        items: {enum: [red, blue]}\n---\n";
        let (_dir, mut session) = vault(&[
            ("mdbase.yaml", "spec_version: '0.3.0'\n"),
            ("_types/task.md", task_type),
            ("Other.md", "# x\n"),
        ]);
        // The unsaved buffer's own frontmatter selects the type.
        let completion = complete(&mut session, "---\ntype: task\nstatus: |\n---\n");
        assert_eq!(labels(&completion), vec!["open", "done", "true"]);
        assert_eq!(completion.items[0].kind, EditorCompletionKind::Value);
        assert_eq!(completion.items[0].detail.as_deref(), Some("task"));
        // A string YAML would read as a boolean is quoted.
        assert_eq!(completion.items[2].insert_text, "\"true\"");

        let completion = complete(&mut session, "---\ntype: task\nstatus: do|\n---\n");
        assert_eq!(labels(&completion), vec!["done"]);

        let completion = complete(&mut session, "---\ntype: task\npriority: |\n---\n");
        assert_eq!(labels(&completion), vec!["1", "2"]);
        assert_eq!(completion.items[0].detail.as_deref(), Some("High (task)"));

        let completion = complete(&mut session, "---\ntype: task\nlabels:\n  - r|\n---\n");
        assert_eq!(labels(&completion), vec!["red"]);

        // Without the matching frontmatter no type applies.
        let completion = complete(&mut session, "---\ntype: note\nstatus: |\n---\n");
        assert!(completion.items.is_empty());
    }
}
