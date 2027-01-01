pub(crate) mod block_ref;
pub(crate) mod comment_scanner;
mod dataview;
mod link_classifier;
mod options;
mod semantic_pass;
pub(crate) use semantic_pass::LINK_IN_COMMENT_MESSAGE;
mod tag_extractor;
pub mod tree;
pub mod types;

pub(crate) use link_classifier::is_attachment_extension;
pub use options::{fragment_parser_options, parser_options};
pub use types::{
    ChunkText, InlineNumeralsMode, LinkKind, MetaBindSourceKind, OriginContext, ParseDiagnostic,
    ParseDiagnosticKind, ParsedDocument, RawBlockRef, RawDataviewBlock, RawHeading,
    RawInlineExpression, RawInlineField, RawInlineNumerals, RawLink, RawListItem, RawMetaBindField,
    RawNumeralsBlock, RawTag, RawTask, RawTaskField, RawTasksBlock,
};

use crate::config::VaultConfig;
pub use comment_scanner::scan_comment_regions;
use pulldown_cmark::Parser;
use semantic_pass::process_events;

/// `source` without its Obsidian `%%` comments, which reading view hides.
/// Markers in code, math, and frontmatter are literal and stay, as does an
/// unclosed `%%`. A removed comment leaves its line breaks, so lines keep
/// their numbers and section ids still apply. For text cut from a note,
/// such as an excerpt or a section, strip before cutting: a cut can
/// separate a comment from its closing marker.
#[must_use]
pub fn strip_comments(source: &str) -> std::borrow::Cow<'_, str> {
    let regions = scan_comment_regions(source, parser_options());
    if regions.is_empty() {
        return std::borrow::Cow::Borrowed(source);
    }
    let mut stripped = String::with_capacity(source.len());
    let mut start = 0;
    for region in regions {
        stripped.push_str(&source[start..region.start]);
        let breaks = source[region.clone()].matches('\n').count();
        stripped.extend(std::iter::repeat_n('\n', breaks));
        start = region.end;
    }
    stripped.push_str(&source[start..]);
    std::borrow::Cow::Owned(stripped)
}

#[must_use]
pub fn parse_document(source: &str, config: &VaultConfig) -> ParsedDocument {
    parse_document_internal(source, config, true, MarkdownDialect::Obsidian)
}

/// The Markdown dialect a note is written in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MarkdownDialect {
    #[default]
    Obsidian,
    /// A note in a `[silverbullet]` space folder. SilverBullet has no TeX
    /// math: `$` starts anchors (`$name`, `[[$name]]`) and directives
    /// (`${…}`), so `$…$` is plain text.
    SilverBullet,
}

/// [`parse_document`] for a note written in `dialect`.
#[must_use]
pub fn parse_document_in_dialect(
    source: &str,
    config: &VaultConfig,
    dialect: MarkdownDialect,
) -> ParsedDocument {
    parse_document_internal(source, config, true, dialect)
}

/// [`parse_document`] for the note at `vault_path`, in the dialect its
/// folder is written in: SilverBullet inside `[silverbullet]` space
/// folders, Obsidian elsewhere.
#[must_use]
pub fn parse_document_at(source: &str, config: &VaultConfig, vault_path: &str) -> ParsedDocument {
    parse_document_internal(source, config, true, dialect_at(config, vault_path))
}

/// The dialect of the note at `vault_path`; Obsidian unless
/// `[silverbullet]` declares a space folder holding it.
#[must_use]
pub fn dialect_at(config: &VaultConfig, vault_path: &str) -> MarkdownDialect {
    if !crate::silverbullet::SpaceScopes::configured(config) {
        return MarkdownDialect::Obsidian;
    }
    crate::silverbullet::SpaceScopes::from_config(config).dialect_of(vault_path)
}

#[must_use]
pub(crate) fn parse_document_fragment(
    source: &str,
    config: &VaultConfig,
    base_offset: usize,
) -> ParsedDocument {
    let mut parsed = parse_document_internal(source, config, false, MarkdownDialect::Obsidian);
    parsed.inline_fields.clear();
    parsed.list_items.clear();
    parsed.tasks.clear();
    parsed.dataview_blocks.clear();
    parsed.tasks_blocks.clear();
    parsed.inline_expressions.clear();
    parsed.inline_js_expressions.clear();
    parsed.numerals_blocks.clear();
    parsed.inline_numerals.clear();
    parsed.meta_bind_fields.clear();
    shift_parsed_document_offsets(&mut parsed, base_offset);
    parsed
}

fn parse_document_internal(
    source: &str,
    config: &VaultConfig,
    include_metadata_blocks: bool,
    dialect: MarkdownDialect,
) -> ParsedDocument {
    if source.len() > crate::resource_limits::MAX_DOCUMENT_INPUT_BYTES {
        return ParsedDocument {
            diagnostics: vec![ParseDiagnostic {
                kind: ParseDiagnosticKind::ResourceLimit,
                message: format!(
                    "document input exceeds maximum size of {} bytes",
                    crate::resource_limits::MAX_DOCUMENT_INPUT_BYTES
                ),
                byte_range: None,
            }],
            ..ParsedDocument::default()
        };
    }
    let mut options = if include_metadata_blocks {
        parser_options()
    } else {
        fragment_parser_options()
    };
    if dialect == MarkdownDialect::SilverBullet {
        options.remove(pulldown_cmark::Options::ENABLE_MATH);
    }
    // SilverBullet has no `%%` comments: the text stays.
    let comment_regions = if dialect == MarkdownDialect::SilverBullet {
        Vec::new()
    } else {
        scan_comment_regions(source, options)
    };
    let parser = Parser::new_ext(source, options).into_offset_iter();
    let mut parsed = process_events(
        source,
        config,
        &comment_regions,
        parser,
        include_metadata_blocks,
    );
    parsed.comment_regions = comment_regions;
    if dialect == MarkdownDialect::SilverBullet {
        apply_silverbullet_constructs(source, &mut parsed);
    }
    parsed
}

/// SilverBullet reads `${…}` as Lua, so the links and tags pulldown finds
/// inside one (`${query[[…]]}`) are not links or tags; constructs it would
/// not read as written become diagnostics.
fn apply_silverbullet_constructs(source: &str, parsed: &mut ParsedDocument) {
    if !source.contains("${") && !source.contains("<!--#lua") && !source.contains("```") {
        return;
    }
    let constructs = crate::silverbullet::page_constructs(source);
    parsed
        .links
        .retain(|link| !constructs.in_directive(link.byte_offset));
    parsed
        .tags
        .retain(|tag| !constructs.in_directive(tag.byte_offset));
    parsed.diagnostics.extend(
        constructs
            .problems
            .into_iter()
            .map(|problem| ParseDiagnostic {
                kind: ParseDiagnosticKind::UnsupportedSyntax,
                message: problem.message,
                byte_range: Some(problem.range),
            }),
    );
}

fn shift_parsed_document_offsets(parsed: &mut ParsedDocument, base_offset: usize) {
    for heading in &mut parsed.headings {
        heading.byte_offset += base_offset;
    }
    for block_ref in &mut parsed.block_refs {
        block_ref.block_id_byte_offset += base_offset;
        block_ref.target_block_byte_start += base_offset;
        block_ref.target_block_byte_end += base_offset;
    }
    for link in &mut parsed.links {
        link.byte_offset += base_offset;
    }
    for tag in &mut parsed.tags {
        tag.byte_offset += base_offset;
    }
    for inline_field in &mut parsed.inline_fields {
        inline_field.byte_range.start += base_offset;
        inline_field.byte_range.end += base_offset;
        inline_field.value_byte_range.start += base_offset;
        inline_field.value_byte_range.end += base_offset;
    }
    for list_item in &mut parsed.list_items {
        list_item.byte_offset += base_offset;
        for inline_field in &mut list_item.inline_fields {
            inline_field.byte_range.start += base_offset;
            inline_field.byte_range.end += base_offset;
            inline_field.value_byte_range.start += base_offset;
            inline_field.value_byte_range.end += base_offset;
        }
    }
    for task in &mut parsed.tasks {
        task.byte_offset += base_offset;
        for inline_field in &mut task.inline_fields {
            inline_field.byte_range.start += base_offset;
            inline_field.byte_range.end += base_offset;
            inline_field.value_byte_range.start += base_offset;
            inline_field.value_byte_range.end += base_offset;
        }
    }
    for block in &mut parsed.dataview_blocks {
        block.byte_range.start += base_offset;
        block.byte_range.end += base_offset;
    }
    for block in &mut parsed.tasks_blocks {
        block.byte_range.start += base_offset;
        block.byte_range.end += base_offset;
    }
    for expression in parsed
        .inline_expressions
        .iter_mut()
        .chain(&mut parsed.inline_js_expressions)
    {
        expression.byte_range.start += base_offset;
        expression.byte_range.end += base_offset;
    }
    for region in &mut parsed.comment_regions {
        region.start += base_offset;
        region.end += base_offset;
    }
    for chunk in &mut parsed.chunk_texts {
        chunk.byte_offset_start += base_offset;
        chunk.byte_offset_end += base_offset;
    }
    for diagnostic in &mut parsed.diagnostics {
        if let Some(range) = diagnostic.byte_range.as_mut() {
            range.start += base_offset;
            range.end += base_offset;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ChunkingConfig, ChunkingStrategy};
    use crate::config::{LinkResolutionMode, LinkStylePreference};

    #[test]
    fn parses_space_folder_notes_in_the_silverbullet_dialect() {
        let config = VaultConfig {
            silverbullet: crate::config::SilverBulletConfig {
                spaces: vec!["Space".into()],
                ..Default::default()
            },
            ..VaultConfig::default()
        };
        assert_eq!(
            dialect_at(&config, "Space/Page.md"),
            MarkdownDialect::SilverBullet
        );
        assert_eq!(dialect_at(&config, "Page.md"), MarkdownDialect::Obsidian);
        assert_eq!(
            dialect_at(&VaultConfig::default(), "Space/Page.md"),
            MarkdownDialect::Obsidian
        );
        let source = "$x$ and [[Page]]\n";
        assert_eq!(
            parse_document_at(source, &config, "Space/Page.md"),
            parse_document_in_dialect(source, &config, MarkdownDialect::SilverBullet)
        );
        assert_eq!(
            parse_document_at(source, &config, "Page.md"),
            parse_document(source, &config)
        );
    }

    #[test]
    fn reads_silverbullet_constructs_in_the_silverbullet_dialect() {
        let config = VaultConfig::default();
        let source = "# Plan #urgent\n\n| a | b |\n|---|---|\n| #row | x |\n\n\
             %% kept %% [[Real]] ${query[[from index.tag \"page\"]]} ${\"#nottag\"}\n\n\
             ${open\n";
        let parsed = parse_document_in_dialect(source, &config, MarkdownDialect::SilverBullet);
        let targets = parsed
            .links
            .iter()
            .map(|link| link.raw_text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(targets, ["[[Real]]"]);
        assert!(parsed.comment_regions.is_empty());
        let tags = parsed
            .tags
            .iter()
            .map(|tag| tag.tag_text.as_str())
            .collect::<Vec<_>>();
        // Hashtags in headers and table rows count; none inside `${…}`.
        assert!(
            tags.contains(&"urgent") || tags.contains(&"#urgent"),
            "{tags:?}"
        );
        assert!(tags.contains(&"row") || tags.contains(&"#row"), "{tags:?}");
        assert!(!tags.iter().any(|tag| tag.contains("nottag")), "{tags:?}");
        assert!(parsed.diagnostics.iter().any(|diagnostic| diagnostic.kind
            == ParseDiagnosticKind::UnsupportedSyntax
            && diagnostic.message.contains("Unclosed")));
        // The Obsidian dialect keeps `%%` comments and indexes the query link.
        let obsidian = parse_document(source, &config);
        assert!(!obsidian.comment_regions.is_empty());
    }

    #[test]
    fn parses_links_embeds_and_subpaths() {
        let parsed = parse_document(
            "See [[Note]], [[Note|Display]], [Doc](docs/doc.md#Section), ![[image.png]], ![[Note#^block]], [Open](obsidian://open?vault=V&file=N).",
            &VaultConfig::default(),
        );

        assert_eq!(parsed.links.len(), 6);
        assert_eq!(parsed.links[0].link_kind, LinkKind::Wikilink);
        assert_eq!(
            parsed.links[0].target_path_candidate.as_deref(),
            Some("Note")
        );
        assert_eq!(parsed.links[0].display_text, None);
        assert_eq!(parsed.links[1].display_text.as_deref(), Some("Display"));
        assert_eq!(parsed.links[2].link_kind, LinkKind::Markdown);
        assert_eq!(parsed.links[2].target_heading.as_deref(), Some("Section"));
        assert_eq!(parsed.links[3].link_kind, LinkKind::Embed);
        assert!(!parsed.links[3].is_note_embed);
        assert_eq!(parsed.links[4].target_block.as_deref(), Some("block"));
        assert!(parsed.links[4].is_note_embed);
        assert_eq!(parsed.links[5].link_kind, LinkKind::External);
    }

    #[test]
    fn frontmatter_aliases_and_tags_are_extracted() {
        let parsed = parse_document(
            "---\naliases:\n  - One\ntags:\n  - project\n  - work\n---\n\n# Note\nBody",
            &VaultConfig::default(),
        );

        assert_eq!(parsed.aliases, vec!["One".to_string()]);
        assert_eq!(
            parsed
                .tags
                .iter()
                .map(|tag| tag.tag_text.clone())
                .collect::<Vec<_>>(),
            vec!["project".to_string(), "work".to_string()]
        );
        assert_eq!(parsed.headings[0].text, "Note");
        assert_eq!(parsed.chunk_texts.len(), 1);
    }

    #[test]
    fn frontmatter_links_use_property_context_and_preserve_source_offsets() {
        let source = concat!(
            "---\n",
            "related:\n",
            "  - \"[[Projects/Alpha]]\"\n",
            "reference: \"[Alpha doc](Projects/Alpha.md#Status)\"\n",
            "---\n",
            "\n",
            "# Note\n",
        );
        let parsed = parse_document(source, &VaultConfig::default());

        assert_eq!(parsed.links.len(), 2);
        assert!(parsed
            .links
            .iter()
            .all(|link| link.origin_context == OriginContext::Frontmatter));
        assert_eq!(parsed.links[0].raw_text, "[[Projects/Alpha]]");
        assert_eq!(
            parsed.links[1].raw_text,
            "[Alpha doc](Projects/Alpha.md#Status)"
        );
        for link in &parsed.links {
            let end = link.byte_offset + link.raw_text.len();
            assert_eq!(&source[link.byte_offset..end], link.raw_text);
        }
    }

    #[test]
    fn malformed_frontmatter_emits_diagnostic() {
        let parsed = parse_document("---\na: [\n---\nBody", &VaultConfig::default());

        assert!(parsed.frontmatter.is_none());
        assert_eq!(parsed.diagnostics.len(), 1);
        assert_eq!(
            parsed.diagnostics[0].kind,
            ParseDiagnosticKind::MalformedFrontmatter
        );
    }

    #[test]
    fn escaped_pipes_separate_wikilink_aliases_only_in_tables() {
        let parsed = parse_document(
            "| page |\n| - |\n| [[Alpha\\|First]] |\n| > ![[b.png\\|small]] |\n\n[[Beta\\|x]]\n",
            &VaultConfig::default(),
        );
        let links = parsed
            .links
            .iter()
            .map(|link| {
                (
                    link.target_path_candidate.clone(),
                    link.display_text.clone(),
                    link.raw_text.clone(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            links,
            vec![
                (
                    Some("Alpha".to_string()),
                    Some("First".to_string()),
                    "[[Alpha\\|First]]".to_string()
                ),
                (
                    Some("b.png".to_string()),
                    Some("small".to_string()),
                    "![[b.png\\|small]]".to_string()
                ),
                // Outside a table the backslash is part of the target, as
                // the syntax tree reads it.
                (
                    Some("Beta\\".to_string()),
                    Some("x".to_string()),
                    "[[Beta\\|x]]".to_string()
                ),
            ]
        );
    }

    #[test]
    fn web_clipper_linked_wikilink_embeds_keep_embed_and_url() {
        // pulldown-cmark 0.13 turns these into images pointing at the URL and
        // corrupts neighbouring events when two share a line.
        let parsed = parse_document(
            "[![[a.png]]](https://example.com) and [![[b.png|small]]](https://x.org/a)\n\n`[![[c.png]]](https://code.example)`\n",
            &VaultConfig::default(),
        );

        let links = parsed
            .links
            .iter()
            .map(|link| {
                (
                    link.link_kind,
                    link.target_path_candidate.clone(),
                    link.raw_text.clone(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            links,
            vec![
                (
                    LinkKind::External,
                    None,
                    "[![[a.png]]](https://example.com)".to_string()
                ),
                (
                    LinkKind::Embed,
                    Some("a.png".to_string()),
                    "![[a.png]]".to_string()
                ),
                (
                    LinkKind::External,
                    None,
                    "[![[b.png|small]]](https://x.org/a)".to_string()
                ),
                (
                    LinkKind::Embed,
                    Some("b.png".to_string()),
                    "![[b.png|small]]".to_string()
                ),
            ]
        );
        assert_eq!(parsed.links[3].display_text.as_deref(), Some("small"));
    }

    #[test]
    fn hedgedoc_image_size_suffix_is_reported_outside_code() {
        let parsed = parse_document(
            "![](a.png =30%x)\n\n- ![x](b.png =100x200)\n\n```\n![](c.png =10x)\n```\n\n`![](d.png =x5)`\n",
            &VaultConfig::default(),
        );

        let reported = parsed
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.kind == ParseDiagnosticKind::UnsupportedSyntax)
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>();
        assert_eq!(reported.len(), 2, "{reported:?}");
        assert!(reported[0].contains("`![](a.png =30%x)`"));
        assert!(reported[1].contains("`![x](b.png =100x200)`"));
        assert!(parsed.links.is_empty());
    }

    #[test]
    fn frontmatter_repairs_unindented_markdown_lines_in_block_scalars() {
        let source = concat!(
            "---\n",
            "title: Panam Palmer\n",
            "cardFirstMessage: |-\n",
            "  **Panam:** First line.\n",
            "![AnyText or No Text](assets/example.webp)\"Come ooonnn babe\"\n",
            "cardSummary: Summary\n",
            "---\n",
            "\n",
            "# Panam Palmer Card\n",
        );
        let parsed = parse_document(source, &VaultConfig::default());

        assert!(parsed.frontmatter.is_some());
        assert!(!parsed
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == ParseDiagnosticKind::MalformedFrontmatter));
        let frontmatter = parsed.frontmatter.expect("frontmatter should parse");
        assert!(frontmatter["cardFirstMessage"]
            .as_str()
            .expect("block scalar should parse to text")
            .contains("![AnyText or No Text](assets/example.webp)"));
    }

    #[test]
    fn frontmatter_repairs_crlf_block_scalar_continuations() {
        let source = concat!(
            "---\n",
            "title: Panam\n",
            "cardPersonality: |-\n",
            "  Intro line.\n",
            "  [Open: image](assets/example.gif)\r\n",
            "![Tumblr](assets/example.gif) @laezels on Tumblr\n",
            "cardScenario: Scenario text\n",
            "---\n",
            "\n",
            "# Panam\n",
        );
        let parsed = parse_document(source, &VaultConfig::default());

        assert!(parsed.frontmatter.is_some());
        assert!(!parsed
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == ParseDiagnosticKind::MalformedFrontmatter));
        let frontmatter = parsed.frontmatter.expect("frontmatter should parse");
        assert!(frontmatter["cardPersonality"]
            .as_str()
            .expect("block scalar should parse to text")
            .contains("![Tumblr](assets/example.gif)"));
    }

    #[test]
    fn non_leading_metadata_block_is_treated_as_body_content() {
        let source = concat!(
            "---\n",
            "title: Session\n",
            "---\n",
            "\n",
            "# User\n",
            "Before the separator.\n",
            "\n",
            "--- \n",
            "## Model\n",
            "\n",
            "[[Inside]]\n",
        );
        let parsed = parse_document(source, &VaultConfig::default());

        assert!(parsed.frontmatter.is_some());
        assert_eq!(parsed.links.len(), 1);
        assert_eq!(
            parsed.links[0].target_path_candidate.as_deref(),
            Some("Inside")
        );
        assert!(parsed.headings.iter().any(|heading| heading.text == "User"));
        assert!(parsed
            .headings
            .iter()
            .any(|heading| heading.text == "Model"));
        assert!(parsed
            .chunk_texts
            .iter()
            .any(|chunk| chunk.content.contains("Before the separator.")));
        assert!(parsed
            .chunk_texts
            .iter()
            .any(|chunk| chunk.content.contains("Inside")));
        assert!(!parsed
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == ParseDiagnosticKind::MalformedFrontmatter));
    }

    #[test]
    fn thematic_break_sections_after_frontmatter_do_not_emit_parse_failures() {
        let source = concat!(
            "---\n",
            "title: Elara\n",
            "status: inbox\n",
            "---\n",
            "\n",
            "# Elara Card\n",
            "\n",
            "### Personality\n",
            "\n",
            "**Elara**\n",
            "---\n",
            "---\n",
            "*It was one cool evening.*\n",
            "---\n",
            "---\n",
            "***Part 3/4 of the elf slave series.***\n",
            "---\n",
            "---\n",
            "[Av.Rose](https://example.com)\n",
            "\n",
            "### Description\n",
            "\n",
            "Body text.\n",
        );
        let parsed = parse_document(source, &VaultConfig::default());

        assert!(parsed.frontmatter.is_some());
        assert!(parsed
            .headings
            .iter()
            .any(|heading| heading.text == "Elara Card"));
        assert!(parsed
            .links
            .iter()
            .any(|link| link.raw_text.contains("https://example.com")));
        assert!(!parsed
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == ParseDiagnosticKind::MalformedFrontmatter));
    }

    #[test]
    fn list_items_after_a_nested_sublist_are_kept() {
        let parsed = parse_document(
            "- a\n  - b\n- c\n- [ ] d\n\n> quote\n> > nested\n> after [[Target]]\n",
            &VaultConfig::default(),
        );

        let items = parsed
            .list_items
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(items, ["a", "b", "c", "d"]);
        assert_eq!(parsed.tasks.len(), 1);
        assert_eq!(parsed.tasks[0].text, "d");
        assert!(parsed
            .links
            .iter()
            .any(|link| link.target_path_candidate.as_deref() == Some("Target")));
    }

    #[test]
    fn comments_are_stripped_from_chunks_but_links_inside_are_reported() {
        let parsed = parse_document(
            "Visible %% hidden [[Secret]] %% still visible\n\n[[Open]]",
            &VaultConfig::default(),
        );

        assert_eq!(parsed.links.len(), 2);
        assert!(parsed
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == ParseDiagnosticKind::LinkInComment));
        let chunk_text = parsed
            .chunk_texts
            .iter()
            .map(|chunk| chunk.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!chunk_text.contains("hidden"));
        assert!(!chunk_text.contains("Secret"));
        assert!(chunk_text.contains("Visible"));
        assert!(chunk_text.contains("Open"));
    }

    #[test]
    fn highlights_and_nested_tags_are_cleaned() {
        let parsed = parse_document(
            "# Note\nThis is ==very== bright and tagged #tag/subtag/deep.",
            &VaultConfig::default(),
        );

        assert_eq!(parsed.tags.len(), 1);
        assert_eq!(parsed.tags[0].tag_text, "tag/subtag/deep");
        assert!(parsed.chunk_texts[0].content.contains("very"));
        assert!(!parsed.chunk_texts[0].content.contains("=="));
    }

    #[test]
    fn strip_comments_removes_closed_comments_only() {
        let source = concat!(
            "---\nnote: \"%%kept%%\"\n---\n",
            "Intro %%inline secret%% text\n\n%%\nblock secret\n\nstill secret\n%%\n",
            "`%%code%%` after\n",
        );
        let stripped = super::strip_comments(source);
        assert!(!stripped.contains("secret"), "{stripped}");
        assert!(stripped.contains("note: \"%%kept%%\""), "{stripped}");
        assert!(stripped.contains("Intro  text"), "{stripped}");
        assert_eq!(
            stripped.lines().count(),
            source.lines().count(),
            "{stripped}"
        );
        assert!(stripped.contains("`%%code%%` after"), "{stripped}");
        assert!(matches!(
            super::strip_comments("no comments"),
            std::borrow::Cow::Borrowed(_)
        ));
        assert_eq!(super::strip_comments("open %% only"), "open %% only");
    }

    #[test]
    fn same_note_heading_links_are_not_tags() {
        let parsed = parse_document(
            "See [[#Same]], [[Other#Part|#shown]] and ![[#Embedded]] but #real.\n\n# Same\n",
            &VaultConfig::default(),
        );

        let tags = parsed
            .tags
            .iter()
            .map(|tag| tag.tag_text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(tags, ["real"]);
        let headings = parsed
            .links
            .iter()
            .map(|link| link.target_heading.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(headings, [Some("Same"), Some("Part"), Some("Embedded")]);
    }

    #[test]
    fn escaped_hashes_are_not_tags() {
        let parsed = parse_document(
            "Ship \\#public, then #real and a\\#b.\n- 2026-12-19: Decision: \\#secret: yes\n",
            &VaultConfig::default(),
        );
        let tags = parsed
            .tags
            .iter()
            .map(|tag| tag.tag_text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(tags, ["real"]);
    }

    #[test]
    fn only_an_odd_run_of_backslashes_escapes_a_hash() {
        let parsed = parse_document(
            "one \\\\#kept two \\\\\\#gone three \\\\\\\\#also\n",
            &VaultConfig::default(),
        );
        let tags = parsed
            .tags
            .iter()
            .map(|tag| tag.tag_text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(tags, ["kept", "also"]);
    }

    #[test]
    fn dataviewjs_code_blocks_preserve_equality_operators() {
        let parsed = parse_document(
            concat!(
                "```dataviewjs\n",
                "const checks = [\n",
                "  typeof \"x\" === \"string\",\n",
                "  1 == 1,\n",
                "  1 != 2,\n",
                "  2 !== 3,\n",
                "  \"%%keep%%\",\n",
                "  \"#notatag\",\n",
                "];\n",
                "```\n",
            ),
            &VaultConfig::default(),
        );

        assert_eq!(parsed.dataview_blocks.len(), 1);
        assert!(parsed.tags.is_empty());
        assert!(parsed.dataview_blocks[0].text.contains("=== \"string\""));
        assert!(parsed.dataview_blocks[0].text.contains("1 == 1"));
        assert!(parsed.dataview_blocks[0].text.contains("1 != 2"));
        assert!(parsed.dataview_blocks[0].text.contains("2 !== 3"));
        assert!(parsed.dataview_blocks[0].text.contains("\"%%keep%%\""));
        assert!(parsed.dataview_blocks[0].text.contains("\"#notatag\""));
    }

    #[test]
    fn generic_code_blocks_preserve_comment_markers_whitespace_and_tags() {
        let parsed = parse_document(
            concat!(
                "```js\n",
                "\n",
                "  const marker = \"%%keep%%\";\n",
                "  const tag = \"#notatag\";\n",
                "```\n",
            ),
            &VaultConfig::default(),
        );

        assert!(parsed.tags.is_empty());
        assert_eq!(parsed.chunk_texts.len(), 1);
        assert!(parsed.chunk_texts[0]
            .content
            .starts_with("\n  const marker"));
        assert!(parsed.chunk_texts[0].content.contains("\"%%keep%%\""));
        assert!(parsed.chunk_texts[0].content.contains("\"#notatag\""));
    }

    #[test]
    fn comment_markers_in_code_do_not_pair_with_later_comments() {
        let parsed = parse_document(
            concat!(
                "```sql\nSELECT 1 WHERE a LIKE '%%x';\n```\n\n",
                "Important searchable paragraph.\n\n",
                "%%secret%%\n",
            ),
            &VaultConfig::default(),
        );
        let chunk_text = parsed
            .chunk_texts
            .iter()
            .map(|chunk| chunk.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(chunk_text.contains("Important searchable paragraph."));
        assert!(!chunk_text.contains("secret"));
    }

    #[test]
    fn html_links_and_block_refs_are_detected() {
        let parsed = parse_document(
            "Paragraph\n\n^para\n\n- item\n- item two\n\n^list\n\n> quote\n\n^quote\n\n```\ncode\n```\n\n^code\n\n<a href=\"https://example.com\">html</a>",
            &VaultConfig::default(),
        );

        assert_eq!(parsed.block_refs.len(), 4);
        assert!(parsed
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == ParseDiagnosticKind::HtmlLink));
    }

    #[test]
    fn inline_html_anchor_markup_is_not_part_of_heading_text() {
        let parsed = parse_document(
            "# <span id=\"page-9-0\"></span>READ <em>THIS</em> FIRST\n",
            &VaultConfig::default(),
        );

        assert_eq!(parsed.headings.len(), 1);
        assert_eq!(parsed.headings[0].text, "READ THIS FIRST");
    }

    #[test]
    fn footnotes_and_callouts_keep_links_visible() {
        let parsed = parse_document(
            "> [!NOTE]\n> Callout [[Callout Note]]\n\nReference[^1]\n\n[^1]: Footnote [[Footnote Note]]",
            &VaultConfig::default(),
        );

        assert_eq!(parsed.links.len(), 2);
        assert_eq!(
            parsed
                .links
                .iter()
                .map(|link| link.target_path_candidate.clone().unwrap_or_default())
                .collect::<Vec<_>>(),
            vec!["Callout Note".to_string(), "Footnote Note".to_string()]
        );
    }

    #[test]
    fn unicode_and_frontmatter_only_documents_do_not_panic() {
        let parsed = parse_document("---\ntitle: Привет\n---", &VaultConfig::default());

        assert!(parsed.chunk_texts.is_empty());
        assert!(parsed.headings.is_empty());
    }

    #[test]
    fn markdown_links_with_nonbreaking_spaces_do_not_panic() {
        let parsed = parse_document(
            "Prelude\u{00a0}text [Doc](docs/\u{00a0}name.md#Section)",
            &VaultConfig::default(),
        );

        assert_eq!(parsed.links.len(), 1);
        assert_eq!(parsed.links[0].link_kind, LinkKind::Markdown);
        assert_eq!(
            parsed.links[0].raw_text,
            "[Doc](docs/\u{00a0}name.md#Section)"
        );
        assert_eq!(
            parsed.links[0].target_path_candidate.as_deref(),
            Some("docs/\u{00a0}name.md")
        );
        assert_eq!(parsed.links[0].target_heading.as_deref(), Some("Section"));
    }

    #[test]
    fn empty_files_and_unclosed_wikilinks_are_safe() {
        let empty = parse_document("", &VaultConfig::default());
        let broken = parse_document("Text [[oops", &VaultConfig::default());

        assert!(empty.chunk_texts.is_empty());
        assert!(broken.links.is_empty());
        assert_eq!(broken.chunk_texts.len(), 1);
    }

    #[test]
    fn chunking_respects_configurable_strategy() {
        let config = VaultConfig {
            chunking: ChunkingConfig {
                strategy: ChunkingStrategy::Paragraph,
                target_size: 8,
                overlap: 0,
            },
            ..VaultConfig::default()
        };
        let parsed = parse_document("# Title\n\nOne\n\nTwo", &config);

        assert_eq!(parsed.chunk_texts.len(), 2);
        assert_eq!(parsed.chunk_texts[0].chunk_strategy, "paragraph");
    }

    #[test]
    fn dataview_metadata_is_extracted_without_polluting_chunks() {
        let parsed = parse_document(
            concat!(
                "status:: draft\n",
                "- [ ] Write docs [due:: 2026-04-01]\n",
                "\n",
                "`= this.status`\n",
                "\n",
                "```dataview\n",
                "TABLE status\n",
                "FROM #project\n",
                "```\n",
                "\n",
                "```dataviewjs\n",
                "dv.table([\"Status\"], [[this.status]])\n",
                "```\n",
            ),
            &VaultConfig::default(),
        );

        assert_eq!(parsed.inline_fields.len(), 1);
        assert_eq!(parsed.inline_fields[0].key, "status");
        assert_eq!(parsed.tasks.len(), 1);
        assert_eq!(parsed.tasks[0].inline_fields[0].key, "due");
        assert_eq!(parsed.inline_expressions.len(), 1);
        assert_eq!(parsed.inline_expressions[0].expression, "this.status");
        assert_eq!(parsed.dataview_blocks.len(), 2);
        assert_eq!(parsed.dataview_blocks[0].language, "dataview");
        assert_eq!(parsed.dataview_blocks[1].language, "dataviewjs");
        assert_eq!(parsed.tasks_blocks.len(), 0);

        assert!(parsed
            .chunk_texts
            .iter()
            .all(|chunk| !chunk.content.contains("TABLE status")));
        assert!(parsed
            .chunk_texts
            .iter()
            .all(|chunk| !chunk.content.contains("this.status")));
        assert!(parsed
            .chunk_texts
            .iter()
            .all(|chunk| !chunk.content.contains("dv.table")));
    }

    #[test]
    fn fragment_parsing_does_not_reenter_dataview_list_extraction() {
        let parsed =
            parse_document_fragment("- item #project [[Target]]", &VaultConfig::default(), 0);

        assert!(parsed.list_items.is_empty());
        assert_eq!(parsed.tags.len(), 1);
        assert_eq!(parsed.links.len(), 1);
    }

    #[test]
    fn parses_tasks_query_blocks_as_metadata() {
        let parsed = parse_document(
            concat!(
                "```tasks\n",
                "not done\n",
                "path includes Projects\n",
                "```\n",
            ),
            &VaultConfig::default(),
        );

        assert!(parsed.dataview_blocks.is_empty());
        assert_eq!(parsed.tasks_blocks.len(), 1);
        assert_eq!(parsed.tasks_blocks[0].block_index, 0);
        assert_eq!(
            parsed.tasks_blocks[0].text,
            "not done\npath includes Projects"
        );
        assert!(parsed
            .chunk_texts
            .iter()
            .all(|chunk| !chunk.content.contains("path includes Projects")));
    }

    #[test]
    fn inline_expression_prefix_comes_from_dataview_config() {
        let mut config = VaultConfig::default();
        config.dataview.inline_query_prefix = "dv:".to_string();

        let parsed = parse_document("`dv: this.status`\n`= this.other`\n", &config);

        assert_eq!(parsed.inline_expressions.len(), 1);
        assert_eq!(parsed.inline_expressions[0].expression, "this.status");
    }

    #[test]
    fn config_defaults_remain_sane() {
        let config = VaultConfig::default();

        assert_eq!(config.link_resolution, LinkResolutionMode::Shortest);
        assert_eq!(config.link_style, LinkStylePreference::Wikilink);
    }

    #[test]
    fn oversized_documents_fail_with_a_resource_limit_diagnostic() {
        let source = "x".repeat(crate::resource_limits::MAX_DOCUMENT_INPUT_BYTES + 1);
        let parsed = parse_document(&source, &VaultConfig::default());

        assert!(parsed.chunk_texts.is_empty());
        assert_eq!(parsed.diagnostics.len(), 1);
        assert_eq!(
            parsed.diagnostics[0].kind,
            ParseDiagnosticKind::ResourceLimit
        );
    }
}
