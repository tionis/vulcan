//! Index rows derived from the document tree: the links, tags, headings
//! and block identifiers the indexer stores, read off the same tree the
//! renderer emits, so the two cannot disagree (docs/specs/wiki-shell.md
//! §3.1). Frontmatter rows (its links, tags and aliases) stay with the
//! frontmatter parser.

use pulldown_cmark::LinkType;

use super::{
    parse_fragment_tree, Block, BlockKind, DocumentTree, EmbedSyntax, Inline, InlineKind,
    LinkSyntax,
};
use crate::parser::link_classifier::{classify_link, explicit_display_text};
use crate::parser::semantic_pass::escaped_at;
use crate::parser::tag_extractor::extract_inline_tags;
use crate::parser::types::{RawBlockRef, RawHeading, RawLink, RawTag};

/// The body rows of one note.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeRows {
    pub links: Vec<RawLink>,
    pub tags: Vec<RawTag>,
    pub headings: Vec<RawHeading>,
    pub block_refs: Vec<RawBlockRef>,
}

impl DocumentTree {
    /// The index rows of the body `source` was parsed into. Links written
    /// in comments are rows too, so renames rewrite them, though nothing
    /// a reader sees comes from them.
    #[must_use]
    pub fn rows(&self, source: &str) -> TreeRows {
        let mut rows = TreeRows::default();
        self.visit_inlines(&mut |inline| push_inline_rows(source, inline, &mut rows));
        for block in &self.blocks {
            push_block_rows(source, block, &mut rows);
        }
        for footnote in &self.footnotes {
            for block in &footnote.blocks {
                push_block_rows(source, block, &mut rows);
            }
        }
        for comment in &self.comments {
            let inner = &source[comment.clone()];
            let start = comment.start + inner.find("%%").map_or(0, |at| at + 2);
            let end = if inner.len() >= 4 && inner.ends_with("%%") {
                comment.end - 2
            } else {
                comment.end
            };
            let Some(text) = source.get(start..end) else {
                continue;
            };
            let tree = parse_fragment_tree(text);
            tree.visit_inlines(&mut |inline| {
                if matches!(
                    inline.kind,
                    InlineKind::Link(_) | InlineKind::Embed(_) | InlineKind::Image(_)
                ) {
                    let mut link_rows = TreeRows::default();
                    push_inline_rows(text, inline, &mut link_rows);
                    for mut link in link_rows.links {
                        link.byte_offset += start;
                        rows.links.push(link);
                    }
                }
            });
        }
        rows.links.sort_by_key(|link| link.byte_offset);
        rows.tags.sort_by_key(|tag| tag.byte_offset);
        rows.headings.sort_by_key(|heading| heading.byte_offset);
        rows.block_refs
            .sort_by_key(|block_ref| block_ref.target_block_byte_start);
        rows
    }
}

fn push_inline_rows(source: &str, inline: &Inline, rows: &mut TreeRows) {
    let raw = || source[inline.range.clone()].to_string();
    match &inline.kind {
        InlineKind::Link(link) => {
            let link_type = match link.syntax {
                LinkSyntax::Wiki => LinkType::WikiLink {
                    has_pothole: link.has_display,
                },
                LinkSyntax::Markdown => LinkType::Inline,
                LinkSyntax::Autolink => LinkType::Autolink,
            };
            let display = Inline::plain_text(&link.content);
            rows.links.push(classify_link(
                link_type,
                false,
                &link.destination,
                raw(),
                explicit_display_text(link_type, false, &display),
                inline.range.start,
            ));
            // Obsidian reads tags in Markdown link text.
            if link.syntax == LinkSyntax::Markdown {
                push_text_tags(source, &link.content, rows);
            }
        }
        InlineKind::Embed(embed) => {
            let link_type = match embed.syntax {
                EmbedSyntax::Wiki => LinkType::WikiLink {
                    has_pothole: embed.display.is_some() || embed.size.is_some(),
                },
                EmbedSyntax::Markdown => LinkType::Inline,
            };
            rows.links.push(classify_link(
                link_type,
                true,
                &embed.destination,
                raw(),
                embed.display.clone(),
                inline.range.start,
            ));
        }
        InlineKind::Image(image) => rows.links.push(classify_link(
            LinkType::Inline,
            true,
            &image.destination,
            raw(),
            Some(image.alt.clone()).filter(|alt| !alt.trim().is_empty()),
            inline.range.start,
        )),
        InlineKind::Tag(tag) => rows.tags.push(RawTag {
            tag_text: tag.clone(),
            byte_offset: inline.range.start,
        }),
        _ => {}
    }
}

/// Tags in text nodes a tag pass leaves alone (Markdown link text).
fn push_text_tags(source: &str, inlines: &[Inline], rows: &mut TreeRows) {
    for inline in inlines {
        match &inline.kind {
            InlineKind::Text(text) if source.get(inline.range.clone()) == Some(text.as_str()) => {
                rows.tags.extend(
                    extract_inline_tags(text, inline.range.start)
                        .into_iter()
                        .filter(|tag| !escaped_at(source.as_bytes(), tag.byte_offset)),
                );
            }
            InlineKind::Emphasis(children)
            | InlineKind::Strong(children)
            | InlineKind::Strikethrough(children)
            | InlineKind::Highlight(children) => push_text_tags(source, children, rows),
            _ => {}
        }
    }
}

fn push_block_rows(source: &str, block: &Block, rows: &mut TreeRows) {
    if let Some(anchor) = &block.anchor {
        rows.block_refs
            .push(block_ref(source, anchor, &block.range));
    }
    match &block.kind {
        BlockKind::Heading { level, content } => {
            let text = Inline::plain_text(content).trim().to_string();
            if !text.is_empty() {
                rows.headings.push(RawHeading {
                    level: *level,
                    text,
                    byte_offset: block.range.start,
                });
            }
        }
        BlockKind::Quote(blocks) => {
            for block in blocks {
                push_block_rows(source, block, rows);
            }
        }
        BlockKind::Callout(callout) => {
            for block in &callout.body {
                push_block_rows(source, block, rows);
            }
        }
        // A note embed hoisted out of its paragraph.
        BlockKind::Embed(embed) => push_inline_rows(
            source,
            &Inline::new(InlineKind::Embed(embed.clone()), block.range.clone()),
            rows,
        ),
        BlockKind::List { items, .. } => {
            for item in items {
                if let Some(anchor) = &item.anchor {
                    rows.block_refs.push(block_ref(source, anchor, &item.range));
                }
                for block in &item.blocks {
                    push_block_rows(source, block, rows);
                }
            }
        }
        _ => {}
    }
}

/// A block identifier row: the `^id` is the last `^id` written in the
/// target's source.
fn block_ref(source: &str, anchor: &str, range: &std::ops::Range<usize>) -> RawBlockRef {
    let marker = format!("^{anchor}");
    let text = source.get(range.clone()).unwrap_or_default();
    let offset = text
        .rfind(&marker)
        .map_or(range.start, |at| range.start + at);
    RawBlockRef {
        block_id_text: anchor.to_string(),
        block_id_byte_offset: offset,
        target_block_byte_start: range.start,
        target_block_byte_end: range.end,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::super::parse_tree;
    use crate::config::VaultConfig;
    use crate::parse_document;
    use crate::parser::types::{LinkKind, OriginContext};

    fn markdown_files(folder: &Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(folder).expect("folder should read") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                markdown_files(&path, files);
            } else if path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            {
                files.push(path);
            }
        }
    }

    /// Rows the parser and the tree disagree on, as `kind: row` strings.
    fn differences(source: &str) -> Vec<String> {
        let parsed = parse_document(source, &VaultConfig::default());
        let rows = parse_tree(source).rows(source);
        let mut differences = Vec::new();
        let link_key = |link: &crate::RawLink| {
            let display = if link.link_kind == LinkKind::Embed {
                None
            } else {
                link.display_text.clone()
            };
            format!(
                "{} {:?} {:?} {:?} {:?} {:?} embed={} {:?}",
                link.byte_offset,
                link.link_kind,
                link.target_path_candidate,
                link.target_heading,
                link.target_block,
                display,
                link.is_note_embed,
                link.raw_text,
            )
        };
        let index_links = parsed
            .links
            .iter()
            .filter(|link| link.origin_context != OriginContext::Frontmatter)
            .map(link_key);
        let tree_links = rows.links.iter().map(link_key);
        compare("link", index_links, tree_links, &mut differences);
        let inline_tag = |tag: &&crate::RawTag| source[tag.byte_offset..].starts_with('#');
        compare(
            "tag",
            parsed
                .tags
                .iter()
                .filter(inline_tag)
                .map(|tag| format!("{} {}", tag.byte_offset, tag.tag_text)),
            rows.tags
                .iter()
                .map(|tag| format!("{} {}", tag.byte_offset, tag.tag_text)),
            &mut differences,
        );
        let heading = |heading: &crate::RawHeading| {
            format!(
                "{} {} {:?}",
                heading.byte_offset, heading.level, heading.text
            )
        };
        compare(
            "heading",
            parsed.headings.iter().map(heading),
            rows.headings.iter().map(heading),
            &mut differences,
        );
        let block_ref = |block_ref: &crate::RawBlockRef| block_ref.block_id_text.clone();
        compare(
            "block ref",
            parsed.block_refs.iter().map(block_ref),
            rows.block_refs.iter().map(block_ref),
            &mut differences,
        );
        differences
    }

    fn compare(
        kind: &str,
        index: impl Iterator<Item = String>,
        tree: impl Iterator<Item = String>,
        differences: &mut Vec<String>,
    ) {
        let mut counts = BTreeMap::<String, i64>::new();
        for row in index {
            *counts.entry(row).or_default() += 1;
        }
        for row in tree {
            *counts.entry(row).or_default() -= 1;
        }
        for (row, count) in counts {
            match count {
                0 => {}
                count if count > 0 => differences.push(format!("{kind} only in the index: {row}")),
                _ => differences.push(format!("{kind} only in the tree: {row}")),
            }
        }
    }

    /// The staged switch of docs/specs/wiki-shell.md §3.1: over every
    /// fixture vault, the body rows derived from the tree equal the
    /// parser's.
    #[test]
    fn tree_rows_equal_the_parser_rows_over_every_fixture_vault() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults");
        let mut files = Vec::new();
        markdown_files(&fixtures, &mut files);
        files.sort();
        let mut found = Vec::new();
        for file in &files {
            let Ok(source) = std::fs::read_to_string(file) else {
                continue;
            };
            for difference in differences(&source) {
                let name = file.strip_prefix(&fixtures).unwrap_or(file).display();
                found.push(format!("{name}: {difference}"));
            }
        }
        assert!(
            files.len() > 100,
            "only {} notes were compared",
            files.len()
        );
        assert!(
            found.is_empty(),
            "{} differences:\n{}",
            found.len(),
            found.join("\n")
        );
    }
}
