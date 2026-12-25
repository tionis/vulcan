//! Builds a [`DocumentTree`] from pulldown-cmark events over the source
//! with its comments removed, then maps every range back to the original
//! source.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

use super::{
    obsidian, Alignment, Block, BlockKind, DocumentTree, Embed, EmbedSyntax, FootnoteDefinition,
    Image, ImageSize, Inline, InlineKind, Link, LinkSyntax, ListItem, TableCell,
};
use crate::parser::comment_scanner::scan_comment_regions_to_end;
use crate::parser::{fragment_parser_options, parser_options};

pub(super) fn build_tree(
    source: &str,
    full_document: bool,
    dialect: crate::parser::MarkdownDialect,
) -> DocumentTree {
    let silverbullet = dialect == crate::parser::MarkdownDialect::SilverBullet;
    if source.len() > crate::resource_limits::MAX_DOCUMENT_INPUT_BYTES {
        return DocumentTree {
            diagnostics: vec![format!(
                "document input exceeds maximum size of {} bytes",
                crate::resource_limits::MAX_DOCUMENT_INPUT_BYTES
            )],
            ..DocumentTree::default()
        };
    }
    let mut options = tree_options(full_document);
    // SilverBullet has no TeX math and no `%%` comments.
    let comments = if silverbullet {
        options.remove(Options::ENABLE_MATH);
        Vec::new()
    } else {
        scan_comment_regions_to_end(source, options)
    };
    let stripped = Stripped::new(source, &comments);
    let mut tree = DocumentTree {
        comments,
        ..DocumentTree::default()
    };
    let mut builder = Builder::new(&stripped.text);
    match collect_events(&stripped.text, options) {
        Ok(events) => {
            for (event, range) in events {
                builder.event(event, range);
            }
        }
        Err(message) => tree.diagnostics.push(format!(
            "Markdown parser panicked on malformed input; the note is shown as text: {message}"
        )),
    }
    let (mut blocks, mut footnotes, frontmatter) = builder.finish();
    if blocks.is_empty() && !tree.diagnostics.is_empty() {
        blocks.push(Block::new(
            BlockKind::Paragraph(vec![Inline::new(
                InlineKind::Text(stripped.text.clone()),
                0..stripped.text.len(),
            )]),
            0..stripped.text.len(),
        ));
    }
    obsidian::apply(&stripped.text, &mut blocks, &mut footnotes);
    let map = |range: &mut Range<usize>| *range = stripped.original(range);
    for block in &mut blocks {
        map_block(block, &map);
    }
    for footnote in &mut footnotes {
        map(&mut footnote.range);
        for block in &mut footnote.blocks {
            map_block(block, &map);
        }
    }
    if silverbullet && source.contains("${") {
        // SilverBullet reads `${…}` as Lua: no links or tags inside.
        let constructs = crate::silverbullet::page_constructs(source);
        let inside = |offset: usize| constructs.in_directive(offset);
        for block in blocks.iter_mut().chain(
            footnotes
                .iter_mut()
                .flat_map(|footnote| footnote.blocks.iter_mut()),
        ) {
            demote_block(block, source, &inside);
        }
    }
    tree.frontmatter = frontmatter.map(|range| stripped.original(&range));
    tree.blocks = blocks;
    tree.footnotes = footnotes;
    tree
}

/// The parser options of the index, except that GitHub alerts stay
/// quotes: the callout pass reads `[!type]` itself, with its title.
fn tree_options(full_document: bool) -> Options {
    let mut options = if full_document {
        parser_options()
    } else {
        fragment_parser_options()
    };
    options.remove(Options::ENABLE_GFM);
    options
}

fn collect_events(text: &str, options: Options) -> Result<Vec<(Event<'_>, Range<usize>)>, String> {
    crate::parser::semantic_pass::catch_unwind_quietly(|| {
        Parser::new_ext(text, options)
            .into_offset_iter()
            .collect::<Vec<_>>()
    })
    .map_err(|payload| crate::parser::semantic_pass::format_panic_payload(payload.as_ref()))
}

/// The source without its comments. A removed comment leaves its line
/// breaks, so blocks keep their shape and lines their numbers.
pub(super) struct Stripped {
    pub(super) text: String,
    /// `(stripped offset, original offset)` where a run of kept text
    /// starts, ascending.
    segments: Vec<(usize, usize)>,
}

impl Stripped {
    pub(super) fn new(source: &str, comments: &[Range<usize>]) -> Self {
        let mut text = String::with_capacity(source.len());
        let mut segments = vec![(0, 0)];
        let mut cursor = 0;
        for region in comments {
            text.push_str(&source[cursor..region.start]);
            for (at, _) in source[region.clone()].match_indices('\n') {
                segments.push((text.len(), region.start + at));
                text.push('\n');
            }
            segments.push((text.len(), region.end));
            cursor = region.end;
        }
        text.push_str(&source[cursor..]);
        Self { text, segments }
    }

    /// The original range of a stripped one. An end at a removed comment
    /// stays before it.
    pub(super) fn original(&self, range: &Range<usize>) -> Range<usize> {
        let start = self.position(range.start, false);
        let end = self.position(range.end, true).max(start);
        start..end
    }

    fn position(&self, offset: usize, end: bool) -> usize {
        let index = self
            .segments
            .partition_point(|&(stripped, _)| stripped < offset || (!end && stripped == offset));
        let (stripped, original) = self.segments[index.saturating_sub(1)];
        original + (offset - stripped)
    }
}

fn map_block(block: &mut Block, map: &dyn Fn(&mut Range<usize>)) {
    map(&mut block.range);
    match &mut block.kind {
        BlockKind::Paragraph(inlines) | BlockKind::Plain(inlines) => map_inlines(inlines, map),
        BlockKind::Heading { content, .. } => map_inlines(content, map),
        BlockKind::Quote(blocks) => {
            for block in blocks {
                map_block(block, map);
            }
        }
        BlockKind::Callout(callout) => {
            map_inlines(&mut callout.title, map);
            for block in &mut callout.body {
                map_block(block, map);
            }
        }
        BlockKind::List { items, .. } => {
            for item in items {
                map(&mut item.range);
                for block in &mut item.blocks {
                    map_block(block, map);
                }
            }
        }
        BlockKind::Table { head, rows, .. } => {
            for cell in head.iter_mut().chain(rows.iter_mut().flatten()) {
                map(&mut cell.range);
                map_inlines(&mut cell.content, map);
            }
        }
        BlockKind::Code { .. }
        | BlockKind::Html(_)
        | BlockKind::Rule
        | BlockKind::Embed(_)
        | BlockKind::Rendered(_) => {}
    }
}

/// Turns links, embeds, and tags starting where `inside` holds into the
/// text they were written as.
fn demote_block(block: &mut Block, source: &str, inside: &dyn Fn(usize) -> bool) {
    match &mut block.kind {
        BlockKind::Paragraph(inlines) | BlockKind::Plain(inlines) => {
            demote_inlines(inlines, source, inside);
        }
        BlockKind::Heading { content, .. } => demote_inlines(content, source, inside),
        BlockKind::Quote(blocks) => {
            for block in blocks {
                demote_block(block, source, inside);
            }
        }
        BlockKind::Callout(callout) => {
            demote_inlines(&mut callout.title, source, inside);
            for block in &mut callout.body {
                demote_block(block, source, inside);
            }
        }
        BlockKind::List { items, .. } => {
            for item in items {
                for block in &mut item.blocks {
                    demote_block(block, source, inside);
                }
            }
        }
        BlockKind::Table { head, rows, .. } => {
            for cell in head.iter_mut().chain(rows.iter_mut().flatten()) {
                demote_inlines(&mut cell.content, source, inside);
            }
        }
        BlockKind::Code { .. }
        | BlockKind::Html(_)
        | BlockKind::Rule
        | BlockKind::Embed(_)
        | BlockKind::Rendered(_) => {}
    }
}

fn demote_inlines(inlines: &mut [Inline], source: &str, inside: &dyn Fn(usize) -> bool) {
    for inline in inlines {
        let demote = matches!(
            inline.kind,
            InlineKind::Link(_) | InlineKind::Embed(_) | InlineKind::Image(_) | InlineKind::Tag(_)
        ) && inside(inline.range.start);
        if demote {
            let text = source
                .get(inline.range.clone())
                .unwrap_or_default()
                .to_string();
            inline.kind = InlineKind::Text(text);
            continue;
        }
        match &mut inline.kind {
            InlineKind::Emphasis(children)
            | InlineKind::Strong(children)
            | InlineKind::Strikethrough(children)
            | InlineKind::Highlight(children) => demote_inlines(children, source, inside),
            InlineKind::Link(link) => demote_inlines(&mut link.content, source, inside),
            _ => {}
        }
    }
}

fn map_inlines(inlines: &mut [Inline], map: &dyn Fn(&mut Range<usize>)) {
    for inline in inlines {
        map(&mut inline.range);
        match &mut inline.kind {
            InlineKind::Emphasis(children)
            | InlineKind::Strong(children)
            | InlineKind::Strikethrough(children)
            | InlineKind::Highlight(children) => map_inlines(children, map),
            InlineKind::Link(link) => map_inlines(&mut link.content, map),
            _ => {}
        }
    }
}

enum Open {
    Root,
    Paragraph,
    Heading(u8),
    Quote,
    Code {
        info: String,
    },
    Html,
    List(Option<u64>),
    Item {
        task: Option<bool>,
    },
    Table(Vec<Alignment>),
    TableHead,
    TableRow,
    TableCell,
    Footnote(String),
    Metadata,
    Emphasis,
    Strong,
    Strikethrough,
    Link(LinkType, String, String),
    Image(LinkType, String, String),
    /// Containers the parser options never produce.
    Other,
}

struct Frame {
    open: Open,
    range: Range<usize>,
    blocks: Vec<Block>,
    inlines: Vec<Inline>,
    text: String,
    items: Vec<ListItem>,
    cells: Vec<TableCell>,
    rows: Vec<Vec<TableCell>>,
    head: Vec<TableCell>,
}

impl Frame {
    fn new(open: Open, range: Range<usize>) -> Self {
        Self {
            open,
            range,
            blocks: Vec::new(),
            inlines: Vec::new(),
            text: String::new(),
            items: Vec::new(),
            cells: Vec::new(),
            rows: Vec::new(),
            head: Vec::new(),
        }
    }

    /// Inline content written straight into a block container (a tight
    /// list item) becomes a plain block before the next block.
    fn flush_plain(&mut self) {
        if self.inlines.is_empty() {
            return;
        }
        let inlines = std::mem::take(&mut self.inlines);
        let range = inlines[0].range.start..inlines[inlines.len() - 1].range.end;
        self.blocks
            .push(Block::new(BlockKind::Plain(inlines), range));
    }
}

struct Builder<'a> {
    text: &'a str,
    stack: Vec<Frame>,
    footnotes: Vec<FootnoteDefinition>,
    frontmatter: Option<Range<usize>>,
    in_table: usize,
}

impl<'a> Builder<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            stack: vec![Frame::new(Open::Root, 0..text.len())],
            footnotes: Vec::new(),
            frontmatter: None,
            in_table: 0,
        }
    }

    fn top(&mut self) -> &mut Frame {
        self.stack.last_mut().expect("the root frame stays")
    }

    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(end) => self.end(end),
            Event::Text(text) => {
                let top = self.top();
                if matches!(top.open, Open::Code { .. } | Open::Metadata) {
                    top.text.push_str(&text);
                } else {
                    self.inline(InlineKind::Text(text.into_string()), range);
                }
            }
            Event::Code(code) => self.inline(InlineKind::Code(code.into_string()), range),
            Event::InlineMath(tex) => self.inline(
                InlineKind::Math {
                    display: false,
                    tex: tex.into_string(),
                },
                range,
            ),
            Event::DisplayMath(tex) => self.inline(
                InlineKind::Math {
                    display: true,
                    tex: tex.into_string(),
                },
                range,
            ),
            Event::Html(html) => self.top().text.push_str(&html),
            Event::InlineHtml(html) => self.inline(InlineKind::Html(html.into_string()), range),
            Event::FootnoteReference(label) => {
                self.inline(InlineKind::FootnoteReference(label.into_string()), range);
            }
            Event::SoftBreak => self.inline(InlineKind::SoftBreak, range),
            Event::HardBreak => self.inline(InlineKind::HardBreak, range),
            Event::Rule => self.block(Block::new(BlockKind::Rule, range)),
            Event::TaskListMarker(checked) => {
                if let Some(frame) = self
                    .stack
                    .iter_mut()
                    .rev()
                    .find(|frame| matches!(frame.open, Open::Item { .. }))
                {
                    frame.open = Open::Item {
                        task: Some(checked),
                    };
                }
            }
        }
    }

    fn inline(&mut self, kind: InlineKind, range: Range<usize>) {
        self.top().inlines.push(Inline::new(kind, range));
    }

    fn block(&mut self, block: Block) {
        let top = self.top();
        top.flush_plain();
        top.blocks.push(block);
    }

    fn start(&mut self, tag: Tag<'_>, range: Range<usize>) {
        let open = match tag {
            Tag::Paragraph => Open::Paragraph,
            Tag::Heading { level, .. } => Open::Heading(level as u8),
            Tag::BlockQuote(_) => Open::Quote,
            Tag::CodeBlock(kind) => Open::Code {
                info: match kind {
                    CodeBlockKind::Fenced(info) => info.into_string(),
                    CodeBlockKind::Indented => String::new(),
                },
            },
            Tag::HtmlBlock => Open::Html,
            Tag::List(start) => Open::List(start),
            Tag::Item => Open::Item { task: None },
            Tag::Table(alignments) => {
                self.in_table += 1;
                Open::Table(alignments)
            }
            Tag::TableHead => Open::TableHead,
            Tag::TableRow => Open::TableRow,
            Tag::TableCell => Open::TableCell,
            Tag::FootnoteDefinition(label) => Open::Footnote(label.into_string()),
            Tag::MetadataBlock(_) => Open::Metadata,
            Tag::Emphasis => Open::Emphasis,
            Tag::Strong => Open::Strong,
            Tag::Strikethrough => Open::Strikethrough,
            Tag::Link {
                link_type,
                dest_url,
                title,
                ..
            } => Open::Link(link_type, dest_url.into_string(), title.into_string()),
            Tag::Image {
                link_type,
                dest_url,
                title,
                ..
            } => Open::Image(link_type, dest_url.into_string(), title.into_string()),
            _ => Open::Other,
        };
        // Containers nested deeper than any note needs merge into their
        // parent, so walking the tree cannot exhaust the stack.
        let open = if self.stack.len() > MAX_NESTING && nests(&open) {
            Open::Other
        } else {
            open
        };
        if is_block_container(&open) {
            self.top().flush_plain();
        }
        self.stack.push(Frame::new(open, range));
    }

    #[allow(clippy::too_many_lines)]
    fn end(&mut self, _end: TagEnd) {
        if self.stack.len() < 2 {
            return;
        }
        let mut frame = self.stack.pop().expect("checked above");
        let range = frame.range.clone();
        match std::mem::replace(&mut frame.open, Open::Root) {
            Open::Root => {}
            Open::Paragraph => {
                self.block(Block::new(BlockKind::Paragraph(frame.inlines), range));
            }
            Open::Heading(level) => self.block(Block::new(
                BlockKind::Heading {
                    level,
                    content: frame.inlines,
                },
                range,
            )),
            Open::Quote => {
                frame.flush_plain();
                self.block(Block::new(BlockKind::Quote(frame.blocks), range));
            }
            Open::Code { info } => self.block(Block::new(
                BlockKind::Code {
                    info,
                    text: frame.text,
                },
                range,
            )),
            Open::Html => self.block(Block::new(BlockKind::Html(frame.text), range)),
            Open::List(start) => self.block(Block::new(
                BlockKind::List {
                    start,
                    items: frame.items,
                },
                range,
            )),
            Open::Item { task } => {
                frame.flush_plain();
                let item = ListItem {
                    range,
                    task: task.map(|checked| if checked { 'x' } else { ' ' }),
                    blocks: frame.blocks,
                    anchor: None,
                };
                if let Some(Open::List(_)) = self.stack.last().map(|frame| &frame.open) {
                    self.top().items.push(item);
                }
            }
            Open::Table(alignments) => {
                self.in_table = self.in_table.saturating_sub(1);
                self.block(Block::new(
                    BlockKind::Table {
                        alignments,
                        head: frame.head,
                        rows: frame.rows,
                    },
                    range,
                ));
            }
            Open::TableHead => {
                if let Some(table) = self.stack.last_mut() {
                    table.head = frame.cells;
                }
            }
            Open::TableRow => {
                if let Some(table) = self.stack.last_mut() {
                    table.rows.push(frame.cells);
                }
            }
            Open::TableCell => {
                if let Some(row) = self.stack.last_mut() {
                    row.cells.push(TableCell {
                        range,
                        content: frame.inlines,
                    });
                }
            }
            Open::Footnote(label) => {
                frame.flush_plain();
                self.footnotes.push(FootnoteDefinition {
                    label,
                    range,
                    blocks: frame.blocks,
                });
            }
            Open::Metadata => self.metadata(range),
            Open::Emphasis => self.inline(InlineKind::Emphasis(frame.inlines), range),
            Open::Strong => self.inline(InlineKind::Strong(frame.inlines), range),
            Open::Strikethrough => self.inline(InlineKind::Strikethrough(frame.inlines), range),
            Open::Link(link_type, destination, title) => {
                let kind = self.link(link_type, destination, title, frame.inlines);
                self.inline(kind, range);
            }
            Open::Image(link_type, destination, title) => {
                let kind = image(link_type, destination, title, &frame.inlines);
                self.inline(kind, range);
            }
            Open::Other => {
                let top = self.top();
                top.inlines.extend(frame.inlines);
                top.blocks.extend(frame.blocks);
            }
        }
    }

    fn link(
        &self,
        link_type: LinkType,
        mut destination: String,
        title: String,
        content: Vec<Inline>,
    ) -> InlineKind {
        let (syntax, has_display) = match link_type {
            LinkType::WikiLink { has_pothole } => {
                // `[[a\|b]]` in a table: the escaped pipe separates target
                // and display, and the parser keeps the backslash.
                if self.in_table > 0 && has_pothole && destination.ends_with('\\') {
                    destination.pop();
                }
                (LinkSyntax::Wiki, has_pothole)
            }
            LinkType::Autolink | LinkType::Email => (LinkSyntax::Autolink, false),
            _ => (LinkSyntax::Markdown, true),
        };
        if matches!(link_type, LinkType::Email) && !destination.starts_with("mailto:") {
            destination.insert_str(0, "mailto:");
        }
        InlineKind::Link(Link {
            syntax,
            destination,
            title,
            content,
            has_display,
        })
    }

    /// Frontmatter is the metadata block before any content. A later one
    /// (`---` after a paragraph) is ordinary Markdown in Obsidian: a rule
    /// and a setext heading, parsed again without metadata blocks.
    fn metadata(&mut self, range: Range<usize>) {
        let root = &self.stack[0];
        if self.stack.len() == 1
            && root.blocks.is_empty()
            && root.inlines.is_empty()
            && self.frontmatter.is_none()
        {
            self.frontmatter = Some(range);
            return;
        }
        let slice = &self.text[range.clone()];
        let mut nested = Builder::new(slice);
        for (event, inner) in Parser::new_ext(slice, tree_options(false)).into_offset_iter() {
            nested.event(event, range.start + inner.start..range.start + inner.end);
        }
        let (blocks, footnotes, _) = nested.finish();
        self.footnotes.extend(footnotes);
        for block in blocks {
            self.block(block);
        }
    }

    fn finish(mut self) -> (Vec<Block>, Vec<FootnoteDefinition>, Option<Range<usize>>) {
        while self.stack.len() > 1 {
            self.end(TagEnd::Paragraph);
        }
        let mut root = self.stack.pop().expect("the root frame stays");
        root.flush_plain();
        (root.blocks, self.footnotes, self.frontmatter)
    }
}

/// How deep containers nest before deeper ones merge into their parent.
const MAX_NESTING: usize = 64;

/// Containers that can hold their own kind, so nesting is unbounded.
fn nests(open: &Open) -> bool {
    matches!(
        open,
        Open::Quote
            | Open::List(_)
            | Open::Item { .. }
            | Open::Footnote(_)
            | Open::Emphasis
            | Open::Strong
            | Open::Strikethrough
            | Open::Link(..)
            | Open::Image(..)
    )
}

fn is_block_container(open: &Open) -> bool {
    matches!(
        open,
        Open::Paragraph
            | Open::Heading(_)
            | Open::Quote
            | Open::Code { .. }
            | Open::Html
            | Open::List(_)
            | Open::Table(_)
            | Open::Footnote(_)
            | Open::Metadata
    )
}

fn image(link_type: LinkType, destination: String, title: String, alt: &[Inline]) -> InlineKind {
    let alt = Inline::plain_text(alt);
    if let LinkType::WikiLink { has_pothole } = link_type {
        let (display, size) = if has_pothole {
            split_size(&alt)
        } else {
            (None, None)
        };
        return InlineKind::Embed(Embed {
            syntax: EmbedSyntax::Wiki,
            destination,
            display,
            size,
        });
    }
    let (display, size) = split_size(&alt);
    let embed = Embed {
        syntax: EmbedSyntax::Markdown,
        destination,
        display,
        size,
    };
    // A destination with a scheme (`https:`, `data:`) is not a vault path.
    let scheme = embed
        .destination
        .find(':')
        .is_some_and(|colon| !embed.destination[..colon].contains(['/', '?', '#']));
    if !scheme && embed.is_note() {
        return InlineKind::Embed(embed);
    }
    InlineKind::Image(Image {
        destination: embed.destination,
        title,
        alt: embed.display.unwrap_or_default(),
        size,
    })
}

/// Split Obsidian's image size off a display text: `alt|100`, `100x80`.
fn split_size(display: &str) -> (Option<String>, Option<ImageSize>) {
    let (rest, last) = match display.rsplit_once('|') {
        Some((rest, last)) => (Some(rest), last),
        None => (None, display),
    };
    match parse_size(last.trim()) {
        Some(size) => (rest.map(ToOwned::to_owned), Some(size)),
        None if display.is_empty() => (None, None),
        None => (Some(display.to_string()), None),
    }
}

fn parse_size(text: &str) -> Option<ImageSize> {
    let digits = |value: &str| {
        (!value.is_empty() && value.len() <= 5 && value.bytes().all(|b| b.is_ascii_digit()))
            .then(|| value.parse::<u32>().ok())
            .flatten()
    };
    match text.split_once('x') {
        Some((width, height)) => Some(ImageSize {
            width: digits(width)?,
            height: Some(digits(height)?),
        }),
        None => Some(ImageSize {
            width: digits(text)?,
            height: None,
        }),
    }
}
