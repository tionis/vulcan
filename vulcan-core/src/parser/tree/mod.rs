//! The document tree: a note parsed once into owned blocks and inlines,
//! with Obsidian syntax (comments, callouts, block anchors, highlights,
//! embeds, tags, custom task statuses) as real nodes. The HTML emitter
//! renders it (`crate::emit`); every range is a byte range of the original
//! source, comments included, so positions stay those that move-rewrite and
//! the refactors consume.
//!
//! Comments are removed before block parsing (contract: `docs/specs/wiki-shell.md`
//! §3.1). Their regions are kept in [`DocumentTree::comments`]; nothing in
//! them becomes a node.

mod build;
mod obsidian;
mod rows;
mod splice;
#[cfg(test)]
mod tests;

use std::ops::Range;

pub use pulldown_cmark::Alignment;
pub use rows::TreeRows;

/// A parsed note.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocumentTree {
    /// The leading YAML frontmatter, fences included.
    pub frontmatter: Option<Range<usize>>,
    pub blocks: Vec<Block>,
    /// Footnote definitions, in source order; references point here by
    /// label.
    pub footnotes: Vec<FootnoteDefinition>,
    /// Obsidian `%%` comment regions, removed before parsing. An unclosed
    /// `%%` hides the rest of the note.
    pub comments: Vec<Range<usize>>,
    /// Problems found while building the tree, such as a document over the
    /// size limit or a parser panic.
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub kind: BlockKind,
    pub range: Range<usize>,
    /// An Obsidian block identifier (`^id`) labelling this block.
    pub anchor: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BlockKind {
    Paragraph(Vec<Inline>),
    /// Inline content of a tight list item, rendered without `<p>`.
    Plain(Vec<Inline>),
    Heading {
        level: u8,
        content: Vec<Inline>,
    },
    Quote(Vec<Block>),
    Callout(Callout),
    Code {
        /// The fence's info string; empty for indented code.
        info: String,
        text: String,
    },
    /// Raw HTML as written; the emitter sanitizes it.
    Html(String),
    List {
        /// The first number of an ordered list.
        start: Option<u64>,
        items: Vec<ListItem>,
    },
    Table {
        alignments: Vec<Alignment>,
        head: Vec<TableCell>,
        rows: Vec<Vec<TableCell>>,
    },
    Rule,
    /// A note, heading, block, `.base` or canvas embed hoisted out of its
    /// paragraph.
    Embed(Embed),
    /// HTML the renderer made for this range (a query's result), by index
    /// into the fragments handed to the emitter. Parsing never makes one.
    Rendered(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Callout {
    /// The callout type, lowercased (`note`, `warning`, …).
    pub kind: String,
    pub fold: CalloutFold,
    /// The title written after the marker; empty means the default title.
    pub title: Vec<Inline>,
    pub body: Vec<Block>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalloutFold {
    /// Not foldable.
    None,
    /// `[!type]+`: foldable, open.
    Open,
    /// `[!type]-`: foldable, folded.
    Closed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListItem {
    pub range: Range<usize>,
    /// The status character of a task item (`' '`, `'x'`, `'/'`, …).
    pub task: Option<char>,
    pub blocks: Vec<Block>,
    pub anchor: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableCell {
    pub range: Range<usize>,
    pub content: Vec<Inline>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FootnoteDefinition {
    pub label: String,
    pub range: Range<usize>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Inline {
    pub kind: InlineKind,
    pub range: Range<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InlineKind {
    Text(String),
    Code(String),
    Math {
        display: bool,
        tex: String,
    },
    /// One raw HTML tag as written; the emitter sanitizes it together with
    /// the rest of its element.
    Html(String),
    SoftBreak,
    HardBreak,
    Emphasis(Vec<Inline>),
    Strong(Vec<Inline>),
    Strikethrough(Vec<Inline>),
    Highlight(Vec<Inline>),
    Link(Link),
    Image(Image),
    Embed(Embed),
    /// An inline `#tag`, without the `#`.
    Tag(String),
    FootnoteReference(String),
    /// HTML the renderer made for this range (an inline field, an inline
    /// query), by index into the fragments handed to the emitter. Parsing
    /// never makes one.
    Rendered(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkSyntax {
    /// `[[target]]`, `[[target|display]]`.
    Wiki,
    /// `[text](destination)` and reference links.
    Markdown,
    /// `<https://…>` and `<mail@example.org>`.
    Autolink,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub syntax: LinkSyntax,
    /// The destination as written, fragment included (`Note#Heading`).
    pub destination: String,
    pub title: String,
    /// The link text: the display text, or for `[[target]]` the target.
    pub content: Vec<Inline>,
    /// Whether the author wrote a display text (`[[a|b]]`, `[b](a)`).
    pub has_display: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub destination: String,
    pub title: String,
    pub alt: String,
    pub size: Option<ImageSize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSize {
    pub width: u32,
    pub height: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedSyntax {
    /// `![[target]]`.
    Wiki,
    /// `![alt](Note.md)`: a Markdown image naming a note.
    Markdown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Embed {
    pub syntax: EmbedSyntax,
    /// The destination as written, subpath included (`Note#^block`).
    pub destination: String,
    /// The display text after `|`, without an image size.
    pub display: Option<String>,
    pub size: Option<ImageSize>,
}

impl Embed {
    /// The destination's path part, without `#subpath`.
    #[must_use]
    pub fn path(&self) -> &str {
        self.destination
            .split_once('#')
            .map_or(self.destination.as_str(), |(path, _)| path)
    }

    /// Whether the embed shows a note (or a heading, block, base or canvas
    /// in one) rather than an attachment such as an image.
    #[must_use]
    pub fn is_note(&self) -> bool {
        match self.path().rsplit_once('.') {
            Some((_, extension)) => !super::is_attachment_extension(extension),
            None => true,
        }
    }
}

impl Block {
    fn new(kind: BlockKind, range: Range<usize>) -> Self {
        Self {
            kind,
            range,
            anchor: None,
        }
    }
}

impl Inline {
    fn new(kind: InlineKind, range: Range<usize>) -> Self {
        Self { kind, range }
    }

    /// The text a reader sees, without markup: link text, code, math
    /// source, tags with their `#`.
    #[must_use]
    pub fn plain_text(inlines: &[Inline]) -> String {
        let mut text = String::new();
        push_plain_text(inlines, &mut text);
        text
    }
}

fn push_plain_text(inlines: &[Inline], text: &mut String) {
    for inline in inlines {
        match &inline.kind {
            InlineKind::Text(value) | InlineKind::Code(value) => text.push_str(value),
            InlineKind::Math { tex, .. } => text.push_str(tex),
            InlineKind::Tag(tag) => {
                text.push('#');
                text.push_str(tag);
            }
            InlineKind::SoftBreak | InlineKind::HardBreak => text.push(' '),
            InlineKind::Emphasis(children)
            | InlineKind::Strong(children)
            | InlineKind::Strikethrough(children)
            | InlineKind::Highlight(children) => push_plain_text(children, text),
            InlineKind::Link(link) => push_plain_text(&link.content, text),
            InlineKind::Image(image) => text.push_str(&image.alt),
            InlineKind::Embed(_)
            | InlineKind::Html(_)
            | InlineKind::FootnoteReference(_)
            | InlineKind::Rendered(_) => {}
        }
    }
}

impl DocumentTree {
    /// Call `visit` with every inline node, containers before their
    /// children, in document order; footnote definitions last.
    pub fn visit_inlines<'t>(&'t self, visit: &mut dyn FnMut(&'t Inline)) {
        for block in &self.blocks {
            visit_block_inlines(block, visit);
        }
        for footnote in &self.footnotes {
            for block in &footnote.blocks {
                visit_block_inlines(block, visit);
            }
        }
    }
}

fn visit_block_inlines<'t>(block: &'t Block, visit: &mut dyn FnMut(&'t Inline)) {
    match &block.kind {
        BlockKind::Paragraph(inlines) | BlockKind::Plain(inlines) => {
            visit_inline_list(inlines, visit);
        }
        BlockKind::Heading { content, .. } => visit_inline_list(content, visit),
        BlockKind::Quote(blocks) => {
            for block in blocks {
                visit_block_inlines(block, visit);
            }
        }
        BlockKind::Callout(callout) => {
            visit_inline_list(&callout.title, visit);
            for block in &callout.body {
                visit_block_inlines(block, visit);
            }
        }
        BlockKind::List { items, .. } => {
            for block in items.iter().flat_map(|item| &item.blocks) {
                visit_block_inlines(block, visit);
            }
        }
        BlockKind::Table { head, rows, .. } => {
            for cell in head.iter().chain(rows.iter().flatten()) {
                visit_inline_list(&cell.content, visit);
            }
        }
        BlockKind::Code { .. }
        | BlockKind::Html(_)
        | BlockKind::Rule
        | BlockKind::Embed(_)
        | BlockKind::Rendered(_) => {}
    }
}

fn visit_inline_list<'t>(inlines: &'t [Inline], visit: &mut dyn FnMut(&'t Inline)) {
    for inline in inlines {
        visit(inline);
        match &inline.kind {
            InlineKind::Emphasis(children)
            | InlineKind::Strong(children)
            | InlineKind::Strikethrough(children)
            | InlineKind::Highlight(children) => visit_inline_list(children, visit),
            InlineKind::Link(link) => visit_inline_list(&link.content, visit),
            _ => {}
        }
    }
}

/// Parse `source`, a whole note with its frontmatter, into a tree.
#[must_use]
pub fn parse_tree(source: &str) -> DocumentTree {
    build::build_tree(source, true, crate::parser::MarkdownDialect::Obsidian)
}

/// [`parse_tree`] (or, without `full_document`, [`parse_fragment_tree`])
/// for a note written in `dialect`: a SilverBullet page keeps `%%` and
/// `$…$` as text and holds no links inside `${…}`.
#[must_use]
pub fn parse_tree_in_dialect(
    source: &str,
    full_document: bool,
    dialect: crate::parser::MarkdownDialect,
) -> DocumentTree {
    build::build_tree(source, full_document, dialect)
}

/// Parse `source`, Markdown without frontmatter (a hub post, a query
/// result's text), into a tree.
#[must_use]
pub fn parse_fragment_tree(source: &str) -> DocumentTree {
    build::build_tree(source, false, crate::parser::MarkdownDialect::Obsidian)
}
