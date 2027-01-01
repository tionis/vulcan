use crate::chunking::chunk_blocks;
use crate::config::VaultConfig;
use crate::parser::block_ref::{detect_block_refs, is_block_id_block};
use crate::parser::comment_scanner::{overlaps_comment, visible_subranges};
use crate::parser::dataview::{extract_dataview_metadata, is_dataview_code_block};
use crate::parser::link_classifier::{classify_link, explicit_display_text};
use crate::parser::parse_document_fragment;
use crate::parser::tag_extractor::extract_inline_tags;
use crate::parser::types::{
    OriginContext, ParseDiagnostic, ParseDiagnosticKind, ParsedDocument, RawHeading, SemanticBlock,
    SemanticBlockKind,
};
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Tag, TagEnd};
use regex::Regex;
use std::ops::Range;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Mutex, OnceLock};

const PARSER_EVENT_BATCH_SIZE: usize = 128;

pub fn process_events<'a, I>(
    source: &'a str,
    config: &VaultConfig,
    comment_regions: &[Range<usize>],
    mut events: I,
    extract_dataview: bool,
) -> ParsedDocument
where
    I: Iterator<Item = (Event<'a>, Range<usize>)>,
{
    let mut state = SemanticProcessor::new(source, config, comment_regions);

    loop {
        let batch = match collect_event_batch(&mut events) {
            Ok(batch) => batch,
            Err(message) => {
                state.record_parser_panic(&message);
                break;
            }
        };
        if batch.is_empty() {
            break;
        }
        for (event, range) in batch {
            state.process_event(event, range);
        }
    }

    state.finish(extract_dataview)
}

fn collect_event_batch<'a, I>(events: &mut I) -> Result<Vec<(Event<'a>, Range<usize>)>, String>
where
    I: Iterator<Item = (Event<'a>, Range<usize>)>,
{
    catch_unwind_quietly(|| {
        let mut batch = Vec::with_capacity(PARSER_EVENT_BATCH_SIZE);
        for _ in 0..PARSER_EVENT_BATCH_SIZE {
            let Some(event) = events.next() else {
                break;
            };
            batch.push(event);
        }
        batch
    })
    .map_err(|payload| format_panic_payload(payload.as_ref()))
}

/// The diagnostic message of a link inside a `%%` comment; typed
/// relationships match it to leave such links out.
pub(crate) const LINK_IN_COMMENT_MESSAGE: &str = "Link appears inside an Obsidian comment";

pub(crate) fn catch_unwind_quietly<F, T>(operation: F) -> std::thread::Result<T>
where
    F: FnOnce() -> T,
{
    let _hook_lock = panic_hook_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let hook = panic::take_hook();
    panic::set_hook(Box::new(|_| {}));
    let result = panic::catch_unwind(AssertUnwindSafe(operation));
    panic::set_hook(hook);
    result
}

fn panic_hook_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub(crate) fn format_panic_payload(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else {
        "unknown panic payload".to_string()
    }
}

struct SemanticProcessor<'a> {
    source: &'a str,
    config: &'a VaultConfig,
    comment_regions: &'a [Range<usize>],
    parsed: ParsedDocument,
    heading_path: Vec<String>,
    current_heading: Option<HeadingAccumulator>,
    current_block: Option<BlockAccumulator>,
    current_metadata: Option<MetadataAccumulator>,
    current_links: Vec<LinkAccumulator>,
    semantic_blocks: Vec<SemanticBlock>,
    code_ranges: Vec<Range<usize>>,
    saw_body_content: bool,
    /// Open tables, where `[[a\|b]]` escapes the pipe that separates the
    /// target from the display text.
    table_depth: usize,
}

impl<'a> SemanticProcessor<'a> {
    fn new(source: &'a str, config: &'a VaultConfig, comment_regions: &'a [Range<usize>]) -> Self {
        Self {
            source,
            config,
            comment_regions,
            parsed: ParsedDocument::default(),
            heading_path: Vec::new(),
            current_heading: None,
            current_block: None,
            current_metadata: None,
            current_links: Vec::new(),
            semantic_blocks: Vec::new(),
            code_ranges: Vec::new(),
            saw_body_content: false,
            table_depth: 0,
        }
    }

    fn process_event(&mut self, event: Event<'a>, range: Range<usize>) {
        if matches!(event, Event::Start(Tag::CodeBlock(_)) | Event::Code(_)) {
            self.code_ranges.push(range.clone());
        }
        match event {
            Event::Start(tag) => {
                if matches!(tag, Tag::Table(_)) {
                    self.table_depth += 1;
                }
                self.handle_start(tag, range);
            }
            Event::End(tag_end) => {
                if tag_end == TagEnd::Table {
                    self.table_depth = self.table_depth.saturating_sub(1);
                }
                self.handle_end(tag_end, range);
            }
            Event::Text(text) => self.handle_text(&text, range),
            Event::Code(text) => self.handle_inline_code(&text, range),
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.handle_literal(&text, range);
            }
            Event::Html(text) | Event::InlineHtml(text) => self.handle_html(&text, range),
            Event::FootnoteReference(label) => self.handle_literal(&format!("[^{label}]"), range),
            Event::SoftBreak | Event::HardBreak => self.push_text_to_active("\n"),
            Event::TaskListMarker(checked) => {
                self.push_text_to_active(if checked { "[x] " } else { "[ ] " });
            }
            Event::Rule => self.push_text_to_active("\n---\n"),
        }
    }

    fn record_parser_panic(&mut self, message: &str) {
        self.parsed.diagnostics.push(ParseDiagnostic {
            kind: ParseDiagnosticKind::UnsupportedSyntax,
            message: format!(
                "Markdown parser panicked on malformed input; partial results may be incomplete: {message}"
            ),
            byte_range: None,
        });
    }

    fn handle_start(&mut self, tag: Tag<'a>, range: Range<usize>) {
        // A block nested in one of its own kind (a sublist, a quote in a
        // quote) must not end the outer block at its own end tag.
        if let Some(block) = self.current_block.as_mut() {
            if same_block_end(block.end_tag, tag.to_end()) {
                block.nesting += 1;
            }
        }
        match tag {
            Tag::Heading { level, .. } => {
                self.current_heading = Some(HeadingAccumulator {
                    level: level as u8,
                    byte_offset: range.start,
                    text: String::new(),
                });
            }
            Tag::MetadataBlock(_) => {
                self.current_metadata = Some(MetadataAccumulator {
                    raw_text: String::new(),
                    byte_offset_start: None,
                });
            }
            Tag::Paragraph if self.current_block.is_none() => {
                self.start_block(
                    SemanticBlockKind::Paragraph,
                    TagEnd::Paragraph,
                    range.start,
                    None,
                );
            }
            Tag::BlockQuote(_) if self.current_block.is_none() => {
                self.start_block(
                    SemanticBlockKind::BlockQuote,
                    TagEnd::BlockQuote(None),
                    range.start,
                    None,
                );
            }
            Tag::CodeBlock(kind) if self.current_block.is_none() => {
                self.start_block(
                    SemanticBlockKind::CodeBlock,
                    TagEnd::CodeBlock,
                    range.start,
                    code_block_language(kind),
                );
            }
            Tag::HtmlBlock if self.current_block.is_none() => {
                self.start_block(
                    SemanticBlockKind::HtmlBlock,
                    TagEnd::HtmlBlock,
                    range.start,
                    None,
                );
            }
            Tag::List(ordered) if self.current_block.is_none() => {
                self.start_block(
                    SemanticBlockKind::List,
                    TagEnd::List(ordered.is_some()),
                    range.start,
                    None,
                );
            }
            Tag::Table(_) if self.current_block.is_none() => {
                self.start_block(SemanticBlockKind::Table, TagEnd::Table, range.start, None);
            }
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => self.current_links.push(LinkAccumulator {
                byte_offset: range.start,
                display_text: String::new(),
                dest_url: dest_url.to_string(),
                is_image: false,
                link_type,
            }),
            Tag::Image {
                link_type,
                dest_url,
                ..
            } => self.current_links.push(LinkAccumulator {
                byte_offset: range.start,
                display_text: String::new(),
                dest_url: dest_url.to_string(),
                is_image: true,
                link_type,
            }),
            _ => {}
        }
    }

    fn handle_end(&mut self, tag_end: TagEnd, range: Range<usize>) {
        match tag_end {
            TagEnd::Heading(level) => {
                if let Some(heading) = self.current_heading.take() {
                    let text = heading.text.trim().to_string();
                    if !text.is_empty() {
                        self.parsed.headings.push(RawHeading {
                            level: heading.level,
                            text: text.clone(),
                            byte_offset: heading.byte_offset,
                        });
                        self.heading_path.truncate(level as usize - 1);
                        self.heading_path.push(text);
                    }
                }
            }
            TagEnd::MetadataBlock(_) => self.finalize_metadata(),
            TagEnd::Paragraph
            | TagEnd::BlockQuote(_)
            | TagEnd::CodeBlock
            | TagEnd::HtmlBlock
            | TagEnd::List(_)
            | TagEnd::Table => self.finalize_block(tag_end, range.end),
            TagEnd::Link | TagEnd::Image => self.finalize_link(range.end),
            TagEnd::Item | TagEnd::TableRow | TagEnd::TableCell => {
                self.push_text_to_active("\n");
            }
            _ => {}
        }
    }

    fn handle_text(&mut self, _text: &str, range: Range<usize>) {
        if let Some(metadata) = self.current_metadata.as_mut() {
            metadata.byte_offset_start.get_or_insert(range.start);
            metadata.raw_text.push_str(&self.source[range.clone()]);
            return;
        }

        if self
            .current_block
            .as_ref()
            .is_some_and(|block| block.block_kind == SemanticBlockKind::CodeBlock)
        {
            let raw_text = &self.source[range];
            if !raw_text.trim().is_empty() {
                self.saw_body_content = true;
            }
            self.push_text_to_active(raw_text);
            return;
        }

        for visible_range in visible_subranges(range.clone(), self.comment_regions) {
            let visible_text = &self.source[visible_range.clone()];
            let clean_text = strip_highlight_markers(visible_text);
            if !clean_text.trim().is_empty() {
                self.saw_body_content = true;
            }
            self.push_text_to_active(&clean_text);

            if let Some(heading) = self.current_heading.as_mut() {
                heading.text.push_str(&clean_text);
            }

            for link in &mut self.current_links {
                link.display_text.push_str(&clean_text);
            }

            // A wikilink's text is its target or display text, so
            // `[[#Heading]]` names a heading, not a tag.
            let in_wikilink = self
                .current_links
                .iter()
                .any(|link| matches!(link.link_type, LinkType::WikiLink { .. }));
            if !in_wikilink {
                // `\#tag` is literal text, as in Obsidian; `\\#tag` is an
                // escaped backslash before a tag.
                let source = self.source.as_bytes();
                self.parsed.tags.extend(
                    extract_inline_tags(visible_text, visible_range.start)
                        .into_iter()
                        .filter(|tag| !escaped_at(source, tag.byte_offset)),
                );
            }
        }

        if overlaps_comment(&range, self.comment_regions) {
            self.push_comment_gap();
        }
    }

    fn handle_literal(&mut self, text: &str, range: Range<usize>) {
        if let Some(metadata) = self.current_metadata.as_mut() {
            metadata.byte_offset_start.get_or_insert(range.start);
            metadata.raw_text.push_str(text);
            return;
        }

        if overlaps_comment(&range, self.comment_regions) {
            return;
        }

        if !text.trim().is_empty() {
            self.saw_body_content = true;
        }
        self.push_text_to_active(text);

        if let Some(heading) = self.current_heading.as_mut() {
            heading.text.push_str(text);
        }

        for link in &mut self.current_links {
            link.display_text.push_str(text);
        }
    }

    fn handle_inline_code(&mut self, text: &str, range: Range<usize>) {
        if overlaps_comment(&range, self.comment_regions) {
            return;
        }

        if is_meta_bind_inline(text) {
            self.parsed
                .meta_bind_fields
                .push(crate::parser::types::RawMetaBindField {
                    kind: crate::parser::types::MetaBindSourceKind::Inline,
                    text: text.to_string(),
                    byte_range: range.clone(),
                    line_number: line_number_for_offset(self.source, range.start),
                });
            return;
        }

        if let Some((mode, expression)) = inline_numerals_trigger(&self.config.numerals, text) {
            self.parsed
                .inline_numerals
                .push(crate::parser::types::RawInlineNumerals {
                    mode,
                    expression: expression.to_string(),
                    byte_range: range.clone(),
                    line_number: line_number_for_offset(self.source, range.start),
                });
            return;
        }

        // The JS prefix goes first: with the defaults neither prefix starts
        // the other, but a configured pair may.
        let inline_js_prefix = self.config.dataview.inline_js_query_prefix.as_str();
        if !inline_js_prefix.is_empty() {
            if let Some(expression) = text.strip_prefix(inline_js_prefix).map(str::trim) {
                if !expression.is_empty() {
                    self.parsed
                        .inline_js_expressions
                        .push(crate::RawInlineExpression {
                            expression: expression.to_string(),
                            byte_range: range.clone(),
                            line_number: line_number_for_offset(self.source, range.start),
                        });
                }
                return;
            }
        }

        let inline_query_prefix = self.config.dataview.inline_query_prefix.as_str();
        if !inline_query_prefix.is_empty() {
            if let Some(expression) = text.strip_prefix(inline_query_prefix).map(str::trim) {
                if !expression.is_empty() {
                    self.parsed
                        .inline_expressions
                        .push(crate::RawInlineExpression {
                            expression: expression.to_string(),
                            byte_range: range.clone(),
                            line_number: line_number_for_offset(self.source, range.start),
                        });
                }
                return;
            }
        }

        self.handle_literal(text, range);
    }

    fn handle_html(&mut self, text: &str, range: Range<usize>) {
        if let Some(metadata) = self.current_metadata.as_mut() {
            metadata.byte_offset_start.get_or_insert(range.start);
            metadata.raw_text.push_str(text);
            return;
        }

        if contains_html_link(text) {
            self.parsed.diagnostics.push(ParseDiagnostic {
                kind: ParseDiagnosticKind::HtmlLink,
                message: "HTML link detected; HTML links are not tracked in the graph".to_string(),
                byte_range: Some(range.clone()),
            });
        }

        if overlaps_comment(&range, self.comment_regions) {
            return;
        }

        if !text.trim().is_empty() {
            self.saw_body_content = true;
        }
        self.push_text_to_active(text);
    }

    fn push_comment_gap(&mut self) {
        if let Some(block) = self.current_block.as_mut() {
            if !block.text.ends_with(' ') {
                block.text.push(' ');
            }
        }
    }

    fn push_text_to_active(&mut self, text: &str) {
        if let Some(block) = self.current_block.as_mut() {
            block.text.push_str(text);
        }
    }

    fn start_block(
        &mut self,
        kind: SemanticBlockKind,
        end_tag: TagEnd,
        byte_offset_start: usize,
        code_language: Option<String>,
    ) {
        self.current_block = Some(BlockAccumulator {
            block_kind: kind,
            byte_offset_start,
            end_tag,
            heading_path: self.heading_path.clone(),
            text: String::new(),
            code_language,
            nesting: 0,
        });
    }

    fn finalize_block(&mut self, tag_end: TagEnd, byte_offset_end: usize) {
        let Some(mut block) = self.current_block.take() else {
            return;
        };
        if !same_block_end(block.end_tag, tag_end) {
            self.current_block = Some(block);
            return;
        }
        if block.nesting > 0 {
            block.nesting -= 1;
            self.current_block = Some(block);
            return;
        }

        let text = if block.block_kind == SemanticBlockKind::CodeBlock {
            block.text.trim_end_matches(['\n', '\r']).to_string()
        } else {
            block.text.trim().to_string()
        };
        if text.trim().is_empty() {
            return;
        }

        self.semantic_blocks.push(SemanticBlock {
            block_kind: block.block_kind,
            text,
            byte_offset_start: block.byte_offset_start,
            byte_offset_end,
            heading_path: block.heading_path,
            code_language: block.code_language,
        });
    }

    fn finalize_link(&mut self, byte_offset_end: usize) {
        let Some(mut link) = self.current_links.pop() else {
            return;
        };
        // `[[a\|b]]` in a table: the escaped pipe separates target and
        // display, and pulldown-cmark keeps the backslash in the target.
        if self.table_depth > 0
            && matches!(link.link_type, LinkType::WikiLink { has_pothole: true })
            && link.dest_url.ends_with('\\')
        {
            link.dest_url.pop();
        }

        if self.is_misparsed_linked_wikilink_embed(&link, byte_offset_end) {
            return;
        }

        let raw_text = complete_raw_link_text(self.source, link.byte_offset, byte_offset_end);
        let parsed_link = classify_link(
            link.link_type,
            link.is_image,
            &link.dest_url,
            raw_text,
            explicit_display_text(link.link_type, link.is_image, &link.display_text),
            link.byte_offset,
        );

        if overlaps_comment(&(link.byte_offset..byte_offset_end), self.comment_regions) {
            self.parsed.diagnostics.push(ParseDiagnostic {
                kind: ParseDiagnosticKind::LinkInComment,
                message: LINK_IN_COMMENT_MESSAGE.to_string(),
                byte_range: Some(link.byte_offset..byte_offset_end),
            });
        }

        self.parsed.links.push(parsed_link);
    }

    /// pulldown-cmark 0.13 misparses a wikilink embed used as link text, the
    /// Obsidian Web Clipper's `[![[image.png]]](https://…)`: it reports inline
    /// images pointing at the outer URL (or nothing at all), drops the embed,
    /// and corrupts neighbouring events when several share a line. Such image
    /// events are discarded here and recovered from source in `finish`.
    fn is_misparsed_linked_wikilink_embed(&self, link: &LinkAccumulator, end: usize) -> bool {
        link.is_image
            && !matches!(link.link_type, LinkType::WikiLink { .. })
            && self.source[link.byte_offset..end].starts_with("![[")
    }

    fn recover_linked_wikilink_embeds(&mut self) {
        for captures in linked_wikilink_embed_regex().captures_iter(self.source) {
            let whole = captures.get(0).expect("match");
            if overlaps_comment(&whole.range(), self.comment_regions)
                || overlaps_comment(&whole.range(), &self.code_ranges)
            {
                continue;
            }
            let embed = captures.name("embed").expect("embed group");
            let inner = captures.name("inner").expect("inner group").as_str();
            let (target, display) = match inner.split_once('|') {
                Some((target, display)) => (target, Some(display.to_string())),
                None => (inner, None),
            };
            self.parsed.links.push(classify_link(
                LinkType::WikiLink {
                    has_pothole: display.is_some(),
                },
                true,
                target,
                embed.as_str().to_string(),
                display,
                embed.start(),
            ));
            self.parsed.links.push(classify_link(
                LinkType::Inline,
                false,
                captures.name("url").expect("url group").as_str(),
                whole.as_str().to_string(),
                None,
                whole.start(),
            ));
        }
    }

    /// HedgeDoc/markdown-it image sizes such as `![](a.png =30%x)` are not
    /// `CommonMark`, so the image is neither rendered by Obsidian nor indexed.
    fn report_sized_image_syntax(&mut self) {
        for found in sized_image_regex().find_iter(self.source) {
            let range = found.range();
            if overlaps_comment(&range, self.comment_regions)
                || overlaps_comment(&range, &self.code_ranges)
            {
                continue;
            }
            self.parsed.diagnostics.push(ParseDiagnostic {
                kind: ParseDiagnosticKind::UnsupportedSyntax,
                message: format!(
                    "Image size suffix `{}` is HedgeDoc syntax; the image is not rendered or indexed",
                    found.as_str()
                ),
                byte_range: Some(range),
            });
        }
    }

    fn finalize_metadata(&mut self) {
        let Some(metadata) = self.current_metadata.take() else {
            return;
        };

        let is_leading_frontmatter =
            !self.saw_body_content && self.parsed.raw_frontmatter.is_none();
        if !is_leading_frontmatter {
            let fragment = parse_document_fragment(
                &metadata.raw_text,
                self.config,
                metadata.byte_offset_start.unwrap_or_default(),
            );
            self.merge_fragment(fragment);
            return;
        }

        self.parsed.raw_frontmatter = Some(metadata.raw_text.clone());
        self.parsed.links.extend(extract_metadata_links(
            &metadata.raw_text,
            metadata.byte_offset_start,
            self.config,
        ));
        match parse_frontmatter_with_recovery(&metadata.raw_text) {
            Ok(frontmatter) => {
                self.parsed.aliases = extract_aliases(&frontmatter);
                self.parsed
                    .tags
                    .extend(extract_frontmatter_tags(&frontmatter));
                self.parsed.frontmatter = Some(frontmatter);
            }
            Err(error) => {
                self.parsed.diagnostics.push(ParseDiagnostic {
                    kind: ParseDiagnosticKind::MalformedFrontmatter,
                    message: format!("Failed to parse frontmatter: {error}"),
                    byte_range: None,
                });
            }
        }
    }

    fn merge_fragment(&mut self, parsed: ParsedDocument) {
        self.parsed.headings.extend(parsed.headings);
        self.parsed.block_refs.extend(parsed.block_refs);
        self.parsed.links.extend(parsed.links);
        self.parsed.tags.extend(parsed.tags);
        self.parsed.aliases.extend(parsed.aliases);
        self.parsed.inline_fields.extend(parsed.inline_fields);
        self.parsed.list_items.extend(parsed.list_items);
        self.parsed.tasks.extend(parsed.tasks);
        self.parsed.dataview_blocks.extend(parsed.dataview_blocks);
        self.parsed.tasks_blocks.extend(parsed.tasks_blocks);
        self.parsed
            .inline_expressions
            .extend(parsed.inline_expressions);
        self.parsed.chunk_texts.extend(parsed.chunk_texts);
        self.parsed.diagnostics.extend(parsed.diagnostics);
    }

    fn finish(mut self, extract_dataview: bool) -> ParsedDocument {
        self.parsed.block_refs = detect_block_refs(self.source, &self.semantic_blocks);
        self.report_sized_image_syntax();
        self.recover_linked_wikilink_embeds();
        if extract_dataview {
            let dataview =
                extract_dataview_metadata(self.source, self.comment_regions, &self.semantic_blocks);
            self.parsed.inline_fields = dataview.inline_fields;
            self.parsed.list_items = dataview.list_items;
            self.parsed.tasks = dataview.tasks;
            self.parsed.dataview_blocks = dataview.dataview_blocks;
            self.parsed.tasks_blocks = dataview.tasks_blocks;
            self.parsed.numerals_blocks = dataview.numerals_blocks;
            // Blocks and inline fields together, in document order.
            self.parsed
                .meta_bind_fields
                .extend(dataview.meta_bind_blocks);
            self.parsed
                .meta_bind_fields
                .sort_by_key(|field| field.byte_range.start);
            for property_range in dataview.property_value_ranges {
                for link in &mut self.parsed.links {
                    if property_range.start <= link.byte_offset
                        && link.byte_offset < property_range.end
                    {
                        link.origin_context = OriginContext::Property;
                    }
                }
            }
        }
        let semantic_blocks = self
            .semantic_blocks
            .iter()
            .filter(|block| !is_block_id_block(block) && !is_dataview_code_block(block))
            .cloned()
            .collect::<Vec<_>>();
        self.parsed.chunk_texts = chunk_blocks(&semantic_blocks, &self.config.chunking);
        self.parsed.aliases = dedupe_strings(self.parsed.aliases);
        self.parsed.tags = dedupe_tags(self.parsed.tags);
        self.parsed.links.sort_by_key(|link| link.byte_offset);
        self.parsed
            .headings
            .sort_by_key(|heading| heading.byte_offset);
        self.parsed
            .block_refs
            .sort_by_key(|block_ref| block_ref.block_id_byte_offset);
        self.parsed.tags.sort_by_key(|tag| tag.byte_offset);
        self.parsed
    }
}

struct HeadingAccumulator {
    level: u8,
    byte_offset: usize,
    text: String,
}

struct BlockAccumulator {
    block_kind: SemanticBlockKind,
    byte_offset_start: usize,
    end_tag: TagEnd,
    heading_path: Vec<String>,
    text: String,
    code_language: Option<String>,
    /// Open blocks of the same kind nested inside this one.
    nesting: usize,
}

/// Whether `end` closes a block that ends with `block_end`. Quotes match
/// regardless of their alert kind.
fn same_block_end(block_end: TagEnd, end: TagEnd) -> bool {
    match (block_end, end) {
        (TagEnd::BlockQuote(_), TagEnd::BlockQuote(_)) => true,
        _ => block_end == end,
    }
}

struct MetadataAccumulator {
    raw_text: String,
    byte_offset_start: Option<usize>,
}

struct LinkAccumulator {
    byte_offset: usize,
    display_text: String,
    dest_url: String,
    is_image: bool,
    link_type: pulldown_cmark::LinkType,
}

fn strip_highlight_markers(text: &str) -> String {
    text.replace("==", "")
}

fn contains_html_link(text: &str) -> bool {
    let lowercase = text.to_ascii_lowercase();
    (lowercase.contains("<a ") && lowercase.contains("href="))
        || (lowercase.contains("<img ") && lowercase.contains("src="))
}

fn extract_metadata_links(
    raw_text: &str,
    byte_offset_start: Option<usize>,
    config: &VaultConfig,
) -> Vec<crate::RawLink> {
    let Some(byte_offset_start) = byte_offset_start else {
        return Vec::new();
    };
    if raw_text.is_empty() {
        return Vec::new();
    }

    let mut parsed = crate::parser::parse_document(raw_text, config);
    for link in &mut parsed.links {
        link.byte_offset += byte_offset_start;
        link.origin_context = OriginContext::Frontmatter;
    }

    parsed.links
}

fn parse_frontmatter_with_recovery(raw_text: &str) -> Result<yaml_serde::Value, yaml_serde::Error> {
    match yaml_serde::from_str(raw_text) {
        Ok(frontmatter) => Ok(frontmatter),
        Err(error) => {
            let Some(repaired) = repair_block_scalar_frontmatter(raw_text) else {
                return Err(error);
            };
            yaml_serde::from_str(&repaired).map_err(|_| error)
        }
    }
}

fn repair_block_scalar_frontmatter(raw_text: &str) -> Option<String> {
    let normalized = normalize_yaml_newlines(raw_text);
    let mut repaired = Vec::new();
    let mut changed = normalized != raw_text;
    let mut block_scalar_indent = None;

    for line in normalized.split('\n') {
        let indent = count_leading_spaces(line);

        if let Some(required_indent) = block_scalar_indent {
            if line.trim().is_empty() {
                repaired.push(line.to_string());
                continue;
            }

            if indent < required_indent && !looks_like_yaml_mapping_key(line) {
                repaired.push(format!(
                    "{}{}",
                    " ".repeat(required_indent),
                    line.trim_start()
                ));
                changed = true;
                continue;
            }

            if indent < required_indent {
                block_scalar_indent = None;
            }
        }

        repaired.push(line.to_string());
        block_scalar_indent = block_scalar_content_indent(line).or(block_scalar_indent);
    }

    changed.then(|| repaired.join("\n"))
}

fn normalize_yaml_newlines(raw_text: &str) -> String {
    raw_text.replace("\r\n", "\n").replace('\r', "\n")
}

fn count_leading_spaces(line: &str) -> usize {
    line.as_bytes()
        .iter()
        .take_while(|byte| **byte == b' ')
        .count()
}

fn block_scalar_content_indent(line: &str) -> Option<usize> {
    let indent = count_leading_spaces(line);
    let trimmed = line[indent..].trim_end();
    let (_, value) = trimmed.split_once(':')?;
    let indicator = value.trim_start();
    matches!(indicator.chars().next(), Some('|' | '>')).then_some(indent + 2)
}

fn looks_like_yaml_mapping_key(line: &str) -> bool {
    let indent = count_leading_spaces(line);
    let trimmed = line[indent..].trim_end();
    let Some((key, _)) = trimmed.split_once(':') else {
        return false;
    };

    !key.is_empty()
        && key
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

fn complete_raw_link_text(source: &str, start: usize, end: usize) -> String {
    let mut current_end = floor_char_boundary(source, end.min(source.len()));
    let mut raw = &source[start..current_end];
    let expected_suffix = if raw.starts_with("[[") || raw.starts_with("![[") {
        "]]"
    } else if raw.starts_with('[') || raw.starts_with("![") {
        ")"
    } else {
        ""
    };

    while !expected_suffix.is_empty()
        && !raw.ends_with(expected_suffix)
        && current_end < source.len()
    {
        current_end = next_char_boundary(source, current_end);
        raw = &source[start..current_end];
    }

    raw.to_string()
}

fn floor_char_boundary(source: &str, index: usize) -> usize {
    let mut boundary = index.min(source.len());
    while boundary > 0 && !source.is_char_boundary(boundary) {
        boundary -= 1;
    }
    boundary
}

fn next_char_boundary(source: &str, index: usize) -> usize {
    if index >= source.len() {
        return source.len();
    }

    let mut chars = source[index..].chars();
    index + chars.next().map_or(0, char::len_utf8)
}

fn extract_aliases(frontmatter: &yaml_serde::Value) -> Vec<String> {
    extract_string_list(frontmatter, "aliases")
}

fn extract_frontmatter_tags(frontmatter: &yaml_serde::Value) -> Vec<crate::parser::types::RawTag> {
    extract_string_list(frontmatter, "tags")
        .into_iter()
        .flat_map(|value| {
            value
                .split([',', ' '])
                .filter(|candidate| !candidate.is_empty())
                .map(|tag| crate::parser::types::RawTag {
                    tag_text: tag.trim_start_matches('#').to_string(),
                    byte_offset: 0,
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

fn extract_string_list(frontmatter: &yaml_serde::Value, key: &str) -> Vec<String> {
    let Some(mapping) = frontmatter.as_mapping() else {
        return Vec::new();
    };
    let Some(value) = mapping.get(yaml_serde::Value::String(key.to_string())) else {
        return Vec::new();
    };

    match value {
        yaml_serde::Value::String(value) => vec![value.clone()],
        yaml_serde::Value::Sequence(values) => values
            .iter()
            .filter_map(yaml_serde::Value::as_str)
            .map(ToOwned::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn dedupe_strings(values: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut deduped = Vec::new();

    for value in values {
        if seen.insert(value.clone()) {
            deduped.push(value);
        }
    }

    deduped
}

fn code_block_language(kind: CodeBlockKind<'_>) -> Option<String> {
    match kind {
        CodeBlockKind::Fenced(info) => info
            .split_ascii_whitespace()
            .next()
            .map(str::to_ascii_lowercase),
        CodeBlockKind::Indented => None,
    }
}

fn line_number_for_offset(source: &str, offset: usize) -> usize {
    1 + source[..offset].matches('\n').count()
}

fn dedupe_tags(values: Vec<crate::parser::types::RawTag>) -> Vec<crate::parser::types::RawTag> {
    let mut seen = std::collections::HashSet::new();
    let mut deduped = Vec::new();

    for value in values {
        if seen.insert((value.tag_text.clone(), value.byte_offset)) {
            deduped.push(value);
        }
    }

    deduped
}

fn linked_wikilink_embed_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"\[(?P<embed>!\[\[(?P<inner>[^\]\n]+)\]\])\]\((?P<url>[^()\s]+)\)")
            .expect("linked wikilink embed regex should compile")
    })
}

fn sized_image_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"!\[[^\]\n]*\]\([^()\s]+\s+=\d*%?x\d*%?\)")
            .expect("sized image regex should compile")
    })
}

/// The inline Numerals calculation `text` holds, by the configured triggers
/// (longest first, as the plugin matches them); `None` when Numerals or its
/// inline calculations are off.
/// Inline code Meta Bind reads as a field: untrimmed text that starts with
/// `INPUT[`, `VIEW[`, or `BUTTON[` and ends with `]`.
fn is_meta_bind_inline(text: &str) -> bool {
    (text.starts_with("INPUT[") || text.starts_with("VIEW[") || text.starts_with("BUTTON["))
        && text.ends_with(']')
}

fn inline_numerals_trigger<'t>(
    config: &crate::config::NumeralsConfig,
    text: &'t str,
) -> Option<(crate::parser::types::InlineNumeralsMode, &'t str)> {
    use crate::parser::types::InlineNumeralsMode;
    if !config.enabled || !config.inline {
        return None;
    }
    let mut triggers = [
        (
            config.inline_result_trigger.as_str(),
            InlineNumeralsMode::Result,
        ),
        (
            config.inline_equation_trigger.as_str(),
            InlineNumeralsMode::Equation,
        ),
        (
            config.inline_tex_result_trigger.as_str(),
            InlineNumeralsMode::TexResult,
        ),
        (
            config.inline_tex_equation_trigger.as_str(),
            InlineNumeralsMode::TexEquation,
        ),
    ];
    triggers.sort_by_key(|(trigger, _)| std::cmp::Reverse(trigger.len()));
    triggers.into_iter().find_map(|(trigger, mode)| {
        if trigger.is_empty() {
            return None;
        }
        let expression = text.strip_prefix(trigger)?.trim();
        (!expression.is_empty()).then_some((mode, expression))
    })
}

/// Whether the byte at `offset` follows an odd run of backslashes.
pub(crate) fn escaped_at(source: &[u8], offset: usize) -> bool {
    source[..offset]
        .iter()
        .rev()
        .take_while(|byte| **byte == b'\\')
        .count()
        % 2
        == 1
}

#[cfg(test)]
mod tests {
    use super::{complete_raw_link_text, process_events};
    use crate::config::VaultConfig;
    use crate::parser::types::ParseDiagnosticKind;
    use pulldown_cmark::Parser;

    #[test]
    fn completes_markdown_links_without_slicing_inside_utf8() {
        let source = "prefix [Doc](docs/\u{00a0}name.md) suffix";
        let start = source.find('[').unwrap();
        let nbsp = source.find('\u{00a0}').unwrap();
        let raw = complete_raw_link_text(source, start, nbsp + 1);

        assert_eq!(raw, "[Doc](docs/\u{00a0}name.md)");
    }

    /// A parser panic mid-document keeps the batches extracted before it
    /// and reports a diagnostic instead of aborting the scan. No known input
    /// panics the pinned pulldown-cmark, so the event stream panics here.
    #[test]
    fn a_parser_panic_keeps_earlier_batches_as_a_diagnostic() {
        // Three events per heading: the panic lands in the second batch.
        let source = "# Heading\n\n".repeat(60);
        let mut events = Parser::new(&source).into_offset_iter();
        let mut remaining = super::PARSER_EVENT_BATCH_SIZE + 30;
        let panicking = std::iter::from_fn(move || {
            assert!(remaining > 0, "simulated parser panic");
            remaining -= 1;
            events.next()
        });

        let parsed = process_events(&source, &VaultConfig::default(), &[], panicking, false);

        assert!(parsed.diagnostics.iter().any(|diagnostic| {
            diagnostic.kind == ParseDiagnosticKind::UnsupportedSyntax
                && diagnostic
                    .message
                    .contains("partial results may be incomplete")
                && diagnostic.message.contains("simulated parser panic")
        }));
        let kept = parsed.headings.len();
        assert!(kept > 0 && kept < 60, "kept {kept} headings");
    }
}
