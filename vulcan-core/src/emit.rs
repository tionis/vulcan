//! The HTML emitter: a [`DocumentTree`] to HTML, escaped by construction
//! (contract: `docs/specs/wiki-shell.md` §3.4).
//!
//! Text and attribute values are escaped as they are written; URLs pass a
//! scheme allowlist (http, https, mailto, relative); raw HTML is sanitized
//! with ammonia one balanced element at a time, with the Markdown rendered
//! inside it slotted back in afterwards. What the emitter cannot render
//! itself (link targets, embeds, tag pages) it asks an [`EmitContext`] for,
//! and HTML from elsewhere enters only as [`SafeHtml`].

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use crate::html::HtmlRawHtmlPolicy;
use crate::parser::tree::{
    Alignment, Block, BlockKind, Callout, CalloutFold, DocumentTree, Embed, Image, Inline,
    InlineKind, Link, LinkSyntax, ListItem, TableCell,
};

/// HTML the renderer vouches for: made by the emitter, by the renderer's
/// own writers (which escape what they write), or sanitized.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SafeHtml(String);

impl SafeHtml {
    /// HTML whose every untrusted part is already escaped or sanitized.
    #[must_use]
    pub(crate) fn trusted(html: String) -> Self {
        Self(html)
    }

    /// `text`, escaped.
    #[must_use]
    pub fn text(text: &str) -> Self {
        let mut html = String::new();
        push_text(&mut html, text);
        Self(html)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

/// Where a link goes, as the renderer resolved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A note or file of the vault, at this href.
    Internal(String),
    /// Somewhere outside the vault.
    External(String),
    /// A note that is missing, or one the reader may not see: marked, with
    /// no href.
    Unresolved,
    /// The link text alone, without a link.
    Text,
}

/// What the emitter asks the renderer.
pub trait EmitContext {
    fn link(&mut self, link: &Link) -> LinkTarget;
    /// The `src` of an image, or `None` to show its alt text instead.
    fn image_source(&mut self, image: &Image) -> Option<String>;
    /// An embed's HTML; `block` when it stands as a block of its own.
    fn embed(&mut self, embed: &Embed, range: &Range<usize>, block: bool) -> SafeHtml;
    /// The page of a tag, if there is one.
    fn tag_href(&mut self, tag: &str) -> Option<String>;
}

#[derive(Debug, Clone, Copy)]
pub struct EmitOptions<'a> {
    /// Obsidian's `strictLineBreaks`: a single line break is a space.
    pub strict_line_breaks: bool,
    /// The source the tree's ranges point into, for `data-line` on block
    /// elements; `None` leaves them out (embedded notes, query output).
    pub lines: Option<&'a str>,
    /// Prefixes heading and footnote ids, so an embedded note's ids do not
    /// clash with the page's (`e1` makes `h-e1.title`).
    pub id_namespace: Option<&'a str>,
    pub raw_html: HtmlRawHtmlPolicy,
}

impl Default for EmitOptions<'_> {
    fn default() -> Self {
        Self {
            strict_line_breaks: false,
            lines: None,
            id_namespace: None,
            raw_html: HtmlRawHtmlPolicy::Sanitize,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmittedHeading {
    pub level: u8,
    pub text: String,
    pub id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Emitted {
    pub html: String,
    pub headings: Vec<EmittedHeading>,
    /// Raw HTML tags met, groups the sanitizer changed, and tags stripped.
    pub raw_html_tags: usize,
    pub raw_html_sanitized: usize,
    pub raw_html_stripped: usize,
}

/// The slug of a heading's text: lowercase, whitespace runs as `-`,
/// punctuation dropped, letters and digits of any script kept.
#[must_use]
pub fn heading_slug(text: &str) -> String {
    let mut slug = String::new();
    let mut pending_dash = false;
    for character in text.trim().chars() {
        if character.is_whitespace() {
            pending_dash = !slug.is_empty();
        } else if character.is_alphanumeric() || matches!(character, '-' | '_') {
            if pending_dash {
                slug.push('-');
                pending_dash = false;
            }
            slug.extend(character.to_lowercase());
        }
    }
    if slug.is_empty() {
        "section".to_string()
    } else {
        slug
    }
}

/// The id of the first heading with `text`, and the fragment of a link to
/// it: `h-` and its slug.
#[must_use]
pub fn heading_id(text: &str) -> String {
    format!("h-{}", heading_slug(text))
}

/// Emit `tree` as HTML. `fragments` are the HTML of its
/// [`BlockKind::Rendered`] and [`InlineKind::Rendered`] nodes.
#[must_use]
pub fn emit(
    tree: &DocumentTree,
    fragments: &[SafeHtml],
    context: &mut dyn EmitContext,
    options: &EmitOptions<'_>,
) -> Emitted {
    let mut emitter = Emitter {
        out: String::new(),
        fragments,
        context,
        options,
        line_starts: options.lines.map(line_starts),
        ids: HashSet::new(),
        headings: Vec::new(),
        footnotes: HashMap::new(),
        footnote_refs: HashSet::new(),
        raw_html_tags: 0,
        raw_html_sanitized: 0,
        raw_html_stripped: 0,
        nonce: ulid::Ulid::new().to_string(),
    };
    for footnote in &tree.footnotes {
        let number = emitter.footnotes.len() + 1;
        emitter
            .footnotes
            .entry(footnote.label.clone())
            .or_insert(number);
    }
    emitter.blocks(&tree.blocks);
    emitter.footnote_section(tree);
    Emitted {
        html: emitter.out,
        headings: emitter.headings,
        raw_html_tags: emitter.raw_html_tags,
        raw_html_sanitized: emitter.raw_html_sanitized,
        raw_html_stripped: emitter.raw_html_stripped,
    }
}

struct Emitter<'a, 'o> {
    out: String,
    fragments: &'a [SafeHtml],
    context: &'a mut dyn EmitContext,
    options: &'a EmitOptions<'o>,
    line_starts: Option<Vec<usize>>,
    ids: HashSet<String>,
    headings: Vec<EmittedHeading>,
    footnotes: HashMap<String, usize>,
    footnote_refs: HashSet<usize>,
    raw_html_tags: usize,
    raw_html_sanitized: usize,
    raw_html_stripped: usize,
    nonce: String,
}

/// One part of a raw HTML element: a tag as written, or HTML the emitter
/// made for the Markdown between its tags.
enum Part<'t> {
    Raw(&'t str),
    Safe(String),
}

impl Emitter<'_, '_> {
    /// Run `write` into a fresh buffer and return what it wrote.
    fn capture(&mut self, write: impl FnOnce(&mut Self)) -> String {
        let saved = std::mem::take(&mut self.out);
        write(self);
        std::mem::replace(&mut self.out, saved)
    }

    fn line_attribute(&mut self, range: &Range<usize>) {
        if let Some(starts) = &self.line_starts {
            let line = starts.partition_point(|&start| start <= range.start) - 1;
            let _ = write!(self.out, " data-line=\"{line}\"");
        }
    }

    fn anchor_attribute(&mut self, anchor: Option<&String>) {
        if let Some(anchor) = anchor {
            let id = format!("^{anchor}");
            if self.ids.insert(id.clone()) {
                self.out.push_str(" id=\"");
                push_attribute(&mut self.out, &id);
                self.out.push('"');
            }
        }
    }

    fn open(&mut self, tag: &str, block: &Block) {
        self.out.push('<');
        self.out.push_str(tag);
        self.anchor_attribute(block.anchor.as_ref());
        self.line_attribute(&block.range);
        self.out.push('>');
    }

    fn blocks(&mut self, blocks: &[Block]) {
        let mut index = 0;
        while index < blocks.len() {
            if matches!(blocks[index].kind, BlockKind::Html(_)) {
                let end = group_end(blocks, index, |block| match &block.kind {
                    BlockKind::Html(html) => Some(html.as_str()),
                    _ => None,
                });
                let parts = blocks[index..=end]
                    .iter()
                    .map(|block| match &block.kind {
                        BlockKind::Html(html) => Part::Raw(html.as_str()),
                        _ => Part::Safe(self.capture(|emitter| emitter.block(block))),
                    })
                    .collect::<Vec<_>>();
                let html = self.raw_group(&parts);
                self.out.push_str(&html);
                if !html.ends_with('\n') {
                    self.out.push('\n');
                }
                index = end + 1;
                continue;
            }
            self.block(&blocks[index]);
            index += 1;
        }
    }

    fn block(&mut self, block: &Block) {
        match &block.kind {
            BlockKind::Paragraph(inlines) => {
                self.open("p", block);
                self.inlines(inlines);
                self.out.push_str("</p>\n");
            }
            BlockKind::Plain(inlines) => {
                if block.anchor.is_some() {
                    self.out.push_str("<span");
                    self.anchor_attribute(block.anchor.as_ref());
                    self.out.push('>');
                    self.inlines(inlines);
                    self.out.push_str("</span>");
                } else {
                    self.inlines(inlines);
                }
            }
            BlockKind::Heading { level, content } => self.heading(block, *level, content),
            BlockKind::Quote(blocks) => {
                self.open("blockquote", block);
                self.out.push('\n');
                self.blocks(blocks);
                self.out.push_str("</blockquote>\n");
            }
            BlockKind::Callout(callout) => self.callout(block, callout),
            BlockKind::Code { info, text } => self.code(block, info, text),
            BlockKind::Html(html) => {
                let html = self.raw_group(&[Part::Raw(html)]);
                self.out.push_str(&html);
            }
            BlockKind::List { start, items } => self.list(block, *start, items),
            BlockKind::Table {
                alignments,
                head,
                rows,
            } => self.table(block, alignments, head, rows),
            BlockKind::Rule => {
                self.out.push_str("<hr");
                self.line_attribute(&block.range);
                self.out.push_str(">\n");
            }
            BlockKind::Embed(embed) => {
                let html = self.context.embed(embed, &block.range, true);
                if block.anchor.is_some() {
                    self.open("div", block);
                    self.out.push_str(html.as_str());
                    self.out.push_str("</div>\n");
                } else {
                    self.out.push_str(html.as_str());
                    self.out.push('\n');
                }
            }
            BlockKind::Rendered(index) => {
                if let Some(fragment) = self.fragments.get(*index) {
                    self.out.push_str(fragment.as_str());
                    self.out.push('\n');
                }
            }
        }
    }

    fn heading(&mut self, block: &Block, level: u8, content: &[Inline]) {
        let level = level.clamp(1, 6);
        let text = Inline::plain_text(content).trim().to_string();
        let id = self.unique_id(&format!("h-{}", self.namespace()), &heading_slug(&text));
        if self.options.id_namespace.is_none() {
            self.headings.push(EmittedHeading {
                level,
                text,
                id: id.clone(),
            });
        }
        let _ = write!(self.out, "<h{level} id=\"");
        push_attribute(&mut self.out, &id);
        self.out.push('"');
        self.line_attribute(&block.range);
        self.out.push('>');
        self.inlines(content);
        let _ = writeln!(self.out, "</h{level}>");
    }

    fn namespace(&self) -> String {
        self.options
            .id_namespace
            .map_or_else(String::new, |namespace| format!("{namespace}."))
    }

    /// `prefix` and `slug`, with `-1`, `-2`, … for repeats.
    fn unique_id(&mut self, prefix: &str, slug: &str) -> String {
        let base = format!("{prefix}{slug}");
        let mut id = base.clone();
        let mut count = 0;
        while !self.ids.insert(id.clone()) {
            count += 1;
            id = format!("{base}-{count}");
        }
        id
    }

    fn callout(&mut self, block: &Block, callout: &Callout) {
        let foldable = callout.fold != CalloutFold::None;
        let (tag, title_tag, inner_tag) = if foldable {
            ("details", "summary", "span")
        } else {
            ("div", "div", "div")
        };
        let _ = write!(self.out, "<{tag} class=\"callout\"");
        self.anchor_attribute(block.anchor.as_ref());
        self.line_attribute(&block.range);
        self.out.push_str(" data-callout=\"");
        push_attribute(&mut self.out, &callout.kind);
        self.out.push('"');
        match callout.fold {
            CalloutFold::None => {}
            CalloutFold::Open => self.out.push_str(" data-callout-fold=\"+\" open=\"\""),
            CalloutFold::Closed => self.out.push_str(" data-callout-fold=\"-\""),
        }
        let _ = write!(
            self.out,
            "><{title_tag} class=\"callout-title\"><{inner_tag} class=\"callout-title-inner\">"
        );
        if callout.title.is_empty() {
            push_text(&mut self.out, &default_callout_title(&callout.kind));
        } else {
            self.inlines(&callout.title);
        }
        let _ = writeln!(
            self.out,
            "</{inner_tag}></{title_tag}><div class=\"callout-content\">"
        );
        self.blocks(&callout.body);
        let _ = writeln!(self.out, "</div></{tag}>");
    }

    fn code(&mut self, block: &Block, info: &str, text: &str) {
        let language = info.split_whitespace().next().unwrap_or_default();
        self.out.push_str("<pre");
        self.anchor_attribute(block.anchor.as_ref());
        self.line_attribute(&block.range);
        if language.eq_ignore_ascii_case("mermaid") {
            self.out.push_str(" data-site-mermaid-source=\"true\"");
        }
        self.out.push_str("><code");
        if !language.is_empty() {
            self.out.push_str(" class=\"language-");
            push_attribute(&mut self.out, language);
            self.out.push('"');
        }
        self.out.push('>');
        push_text(&mut self.out, text);
        self.out.push_str("</code></pre>\n");
    }

    fn list(&mut self, block: &Block, start: Option<u64>, items: &[ListItem]) {
        let tag = if start.is_some() { "ol" } else { "ul" };
        let _ = write!(self.out, "<{tag}");
        self.anchor_attribute(block.anchor.as_ref());
        self.line_attribute(&block.range);
        if let Some(start) = start.filter(|start| *start != 1) {
            let _ = write!(self.out, " start=\"{start}\"");
        }
        if items.iter().any(|item| item.task.is_some()) {
            self.out.push_str(" class=\"contains-task-list\"");
        }
        self.out.push_str(">\n");
        for item in items {
            self.out.push_str("<li");
            self.anchor_attribute(item.anchor.as_ref());
            self.line_attribute(&item.range);
            if let Some(status) = item.task {
                self.out.push_str(" class=\"task-list-item\" data-task=\"");
                if status != ' ' {
                    push_attribute(&mut self.out, &status.to_string());
                }
                self.out.push_str(
                    "\"><input type=\"checkbox\" class=\"task-list-item-checkbox\" disabled=\"\"",
                );
                if status != ' ' {
                    self.out.push_str(" checked=\"\"");
                }
                self.out.push_str("> ");
            } else {
                self.out.push('>');
            }
            let loose = item
                .blocks
                .iter()
                .any(|block| !matches!(block.kind, BlockKind::Plain(_)));
            if loose {
                self.out.push('\n');
            }
            self.blocks(&item.blocks);
            self.out.push_str("</li>\n");
        }
        let _ = writeln!(self.out, "</{tag}>");
    }

    fn table(
        &mut self,
        block: &Block,
        alignments: &[Alignment],
        head: &[TableCell],
        rows: &[Vec<TableCell>],
    ) {
        self.open("table", block);
        self.out.push_str("\n<thead>\n<tr>");
        for (index, cell) in head.iter().enumerate() {
            self.cell("th", alignments.get(index), cell);
        }
        self.out.push_str("</tr>\n</thead>\n");
        if !rows.is_empty() {
            self.out.push_str("<tbody>\n");
            for row in rows {
                self.out.push_str("<tr>");
                for (index, cell) in row.iter().enumerate() {
                    self.cell("td", alignments.get(index), cell);
                }
                self.out.push_str("</tr>\n");
            }
            self.out.push_str("</tbody>\n");
        }
        self.out.push_str("</table>\n");
    }

    fn cell(&mut self, tag: &str, alignment: Option<&Alignment>, cell: &TableCell) {
        let class = match alignment {
            Some(Alignment::Left) => " class=\"align-left\"",
            Some(Alignment::Center) => " class=\"align-center\"",
            Some(Alignment::Right) => " class=\"align-right\"",
            Some(Alignment::None) | None => "",
        };
        let _ = write!(self.out, "<{tag}{class}>");
        self.inlines(&cell.content);
        let _ = write!(self.out, "</{tag}>");
    }

    fn inlines(&mut self, inlines: &[Inline]) {
        let mut index = 0;
        while index < inlines.len() {
            if matches!(inlines[index].kind, InlineKind::Html(_)) {
                let end = group_end(inlines, index, |inline| match &inline.kind {
                    InlineKind::Html(html) => Some(html.as_str()),
                    _ => None,
                });
                let parts = inlines[index..=end]
                    .iter()
                    .map(|inline| match &inline.kind {
                        InlineKind::Html(html) => Part::Raw(html.as_str()),
                        _ => Part::Safe(self.capture(|emitter| emitter.inline(inline))),
                    })
                    .collect::<Vec<_>>();
                let html = self.raw_group(&parts);
                self.out.push_str(&html);
                index = end + 1;
                continue;
            }
            self.inline(&inlines[index]);
            index += 1;
        }
    }

    fn inline(&mut self, inline: &Inline) {
        match &inline.kind {
            InlineKind::Text(text) => push_text(&mut self.out, text),
            InlineKind::Code(code) => {
                self.out.push_str("<code>");
                push_text(&mut self.out, code);
                self.out.push_str("</code>");
            }
            InlineKind::Math { display, tex } => {
                let kind = if *display { "display" } else { "inline" };
                let _ = write!(
                    self.out,
                    "<span class=\"math math-{kind}\" data-site-math=\"{kind}\">"
                );
                push_text(&mut self.out, tex);
                self.out.push_str("</span>");
            }
            InlineKind::Html(html) => {
                let html = self.raw_group(&[Part::Raw(html)]);
                self.out.push_str(&html);
            }
            InlineKind::SoftBreak if self.options.strict_line_breaks => self.out.push('\n'),
            InlineKind::SoftBreak | InlineKind::HardBreak => self.out.push_str("<br>\n"),
            InlineKind::Emphasis(children) => self.wrap("em", children),
            InlineKind::Strong(children) => self.wrap("strong", children),
            InlineKind::Strikethrough(children) => self.wrap("del", children),
            InlineKind::Highlight(children) => self.wrap("mark", children),
            InlineKind::Link(link) => self.link(link),
            InlineKind::Image(image) => self.image(image),
            InlineKind::Embed(embed) => {
                let html = self.context.embed(embed, &inline.range, false);
                self.out.push_str(html.as_str());
            }
            InlineKind::Tag(tag) => {
                if let Some(href) = self.context.tag_href(tag).filter(|href| safe_url(href)) {
                    self.out.push_str("<a class=\"tag\" href=\"");
                    push_attribute(&mut self.out, &href);
                    self.out.push_str("\">#");
                    push_text(&mut self.out, tag);
                    self.out.push_str("</a>");
                } else {
                    self.out.push_str("<span class=\"tag\">#");
                    push_text(&mut self.out, tag);
                    self.out.push_str("</span>");
                }
            }
            InlineKind::FootnoteReference(label) => self.footnote_reference(label),
            InlineKind::Rendered(index) => {
                if let Some(fragment) = self.fragments.get(*index) {
                    self.out.push_str(fragment.as_str());
                }
            }
        }
    }

    fn wrap(&mut self, tag: &str, children: &[Inline]) {
        let _ = write!(self.out, "<{tag}>");
        self.inlines(children);
        let _ = write!(self.out, "</{tag}>");
    }

    fn link(&mut self, link: &Link) {
        let target = match self.context.link(link) {
            LinkTarget::Internal(href) | LinkTarget::External(href) if !safe_url(&href) => {
                LinkTarget::Text
            }
            target => target,
        };
        match target {
            LinkTarget::Internal(href) => {
                self.out.push_str("<a class=\"internal-link\" href=\"");
                push_attribute(&mut self.out, &href);
                self.out.push('"');
            }
            LinkTarget::External(href) => {
                self.out.push_str("<a class=\"external-link\" href=\"");
                push_attribute(&mut self.out, &href);
                self.out.push_str("\" rel=\"noopener nofollow\"");
            }
            LinkTarget::Unresolved => self
                .out
                .push_str("<a class=\"internal-link is-unresolved\""),
            LinkTarget::Text => {
                self.inlines(&link.content);
                return;
            }
        }
        if !link.title.is_empty() && link.syntax == LinkSyntax::Markdown {
            self.out.push_str(" title=\"");
            push_attribute(&mut self.out, &link.title);
            self.out.push('"');
        }
        self.out.push('>');
        self.inlines(&link.content);
        self.out.push_str("</a>");
    }

    fn image(&mut self, image: &Image) {
        let Some(source) = self
            .context
            .image_source(image)
            .filter(|source| safe_url(source))
        else {
            push_text(&mut self.out, &image.alt);
            return;
        };
        self.out.push_str("<img src=\"");
        push_attribute(&mut self.out, &source);
        self.out.push_str("\" alt=\"");
        push_attribute(&mut self.out, &image.alt);
        self.out.push('"');
        if !image.title.is_empty() {
            self.out.push_str(" title=\"");
            push_attribute(&mut self.out, &image.title);
            self.out.push('"');
        }
        if let Some(size) = image.size {
            let _ = write!(self.out, " width=\"{}\"", size.width);
            if let Some(height) = size.height {
                let _ = write!(self.out, " height=\"{height}\"");
            }
        }
        self.out.push('>');
    }

    fn footnote_reference(&mut self, label: &str) {
        let Some(&number) = self.footnotes.get(label) else {
            self.out.push_str("[^");
            push_text(&mut self.out, label);
            self.out.push(']');
            return;
        };
        let namespace = self.namespace();
        self.out
            .push_str("<sup class=\"footnote-ref\"><a href=\"#fn-");
        let _ = write!(self.out, "{namespace}{number}\"");
        if self.footnote_refs.insert(number) {
            let _ = write!(self.out, " id=\"fnref-{namespace}{number}\"");
        }
        let _ = write!(self.out, ">{number}</a></sup>");
    }

    fn footnote_section(&mut self, tree: &DocumentTree) {
        if tree.footnotes.is_empty() {
            return;
        }
        let namespace = self.namespace();
        self.out.push_str("<section class=\"footnotes\">\n<ol>\n");
        let mut seen = HashSet::new();
        for footnote in &tree.footnotes {
            if !seen.insert(footnote.label.as_str()) {
                continue;
            }
            let number = self.footnotes[&footnote.label];
            let _ = writeln!(self.out, "<li id=\"fn-{namespace}{number}\">");
            self.blocks(&footnote.blocks);
            if self.footnote_refs.contains(&number) {
                let _ = writeln!(
                    self.out,
                    "<a href=\"#fnref-{namespace}{number}\" class=\"footnote-backref\">↩</a>"
                );
            }
            self.out.push_str("</li>\n");
        }
        self.out.push_str("</ol>\n</section>\n");
    }

    /// One raw HTML element and what lies between its tags, as the policy
    /// says: sanitized with the Markdown inside slotted back, kept, or
    /// without its tags.
    fn raw_group(&mut self, parts: &[Part<'_>]) -> String {
        let raw_tags = parts
            .iter()
            .filter(|part| matches!(part, Part::Raw(_)))
            .count();
        self.raw_html_tags += raw_tags;
        match self.options.raw_html {
            HtmlRawHtmlPolicy::Passthrough => parts
                .iter()
                .map(|part| match part {
                    Part::Raw(raw) => *raw,
                    Part::Safe(html) => html.as_str(),
                })
                .collect(),
            HtmlRawHtmlPolicy::Strip => {
                self.raw_html_stripped += raw_tags;
                parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Raw(_) => None,
                        Part::Safe(html) => Some(html.as_str()),
                    })
                    .collect()
            }
            HtmlRawHtmlPolicy::Sanitize => {
                let (html, changed) = sanitize_group(parts, &self.nonce);
                if changed {
                    self.raw_html_sanitized += 1;
                }
                html
            }
        }
    }
}

/// The last index of the raw HTML element that starts at `start`: through
/// the sibling whose tag closes every tag opened since.
fn group_end<T>(siblings: &[T], start: usize, raw: impl Fn(&T) -> Option<&str>) -> usize {
    let mut depth = 0_usize;
    let mut index = start;
    loop {
        if let Some(html) = raw(&siblings[index]) {
            depth = tag_depth_change(depth, html);
        }
        if depth == 0 || index + 1 == siblings.len() {
            return index;
        }
        index += 1;
    }
}

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

fn tag_depth_change(mut depth: usize, html: &str) -> usize {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| {
        Regex::new(r"(?s)<!--.*?-->|<(/?)([A-Za-z][A-Za-z0-9-]*)(?:[^>]*?)(/?)>")
            .expect("tag pattern is valid")
    });
    for captures in tag.captures_iter(html) {
        let Some(name) = captures.get(2) else {
            continue;
        };
        let name = name.as_str().to_ascii_lowercase();
        if VOID_ELEMENTS.contains(&name.as_str()) || !captures[3].is_empty() {
            continue;
        }
        if captures[1].is_empty() {
            depth += 1;
        } else {
            depth = depth.saturating_sub(1);
        }
    }
    depth
}

/// Sanitize raw tags together with slots for the HTML between them, then
/// put that HTML into the slots. The slot marker carries a per-render
/// nonce, so the note cannot forge one. When a slot does not come back
/// exactly once as an element (a raw-text element such as `<title>` or
/// `<script>` turned it into text, an unclosed attribute swallowed it),
/// each tag is sanitized on its own instead and the HTML between them
/// kept as it is.
fn sanitize_group(parts: &[Part<'_>], nonce: &str) -> (String, bool) {
    let slot = |index: usize| format!("<vulcan-slot data-n=\"{nonce}-{index}\"></vulcan-slot>");
    let mut input = String::new();
    let mut raw_only = String::new();
    for (index, part) in parts.iter().enumerate() {
        match part {
            Part::Raw(raw) => {
                input.push_str(raw);
                raw_only.push_str(raw);
            }
            Part::Safe(_) => input.push_str(&slot(index)),
        }
    }
    let changed = sanitize_raw_html(&raw_only) != raw_only;
    if !parts.iter().any(|part| matches!(part, Part::Safe(_))) {
        return (sanitize_raw_html(&raw_only), changed);
    }
    let nonce_prefix = format!("{nonce}-");
    let mut sanitizer = raw_html_sanitizer();
    sanitizer
        .add_tags(["vulcan-slot"])
        .add_tag_attributes("vulcan-slot", ["data-n"])
        .attribute_filter(move |element, attribute, value| {
            if element == "vulcan-slot"
                && attribute == "data-n"
                && !value.starts_with(&nonce_prefix)
            {
                None
            } else {
                Some(value.into())
            }
        });
    let mut cleaned = sanitizer.clean(&input).to_string();
    for (index, part) in parts.iter().enumerate() {
        let Part::Safe(html) = part else {
            continue;
        };
        let marker = slot(index);
        if cleaned.matches(&marker).count() != 1 {
            return (sanitize_parts(parts), true);
        }
        cleaned = cleaned.replacen(&marker, html, 1);
    }
    let cleaned = cleaned.replace("<vulcan-slot></vulcan-slot>", "");
    (cleaned, changed)
}

/// Each raw tag sanitized on its own, the HTML between them as it is.
fn sanitize_parts(parts: &[Part<'_>]) -> String {
    parts
        .iter()
        .map(|part| match part {
            Part::Raw(raw) => sanitize_raw_html(raw),
            Part::Safe(html) => html.clone(),
        })
        .collect()
}

/// The policy for raw HTML in notes and in script output: ammonia's
/// defaults plus `class`, with URLs limited to http, https, mailto and
/// relative ones.
fn raw_html_sanitizer() -> ammonia::Builder<'static> {
    let mut sanitizer = ammonia::Builder::default();
    sanitizer
        .add_generic_attributes(["class"])
        .url_schemes(["http", "https", "mailto"].into_iter().collect());
    sanitizer
}

/// Raw HTML from a note or a script, sanitized on its own.
#[must_use]
pub fn sanitize_raw_html(raw: &str) -> String {
    raw_html_sanitizer().clean(raw).to_string()
}

/// Whether `url` may be an `href` or `src`: http, https, mailto, or
/// relative, without control characters or surrounding space.
#[must_use]
pub fn safe_url(url: &str) -> bool {
    if url.is_empty() || url.trim() != url || url.chars().any(char::is_control) {
        return false;
    }
    let Some(colon) = url.find(':') else {
        return true;
    };
    if url
        .find(['/', '?', '#'])
        .is_some_and(|delimiter| delimiter < colon)
    {
        return true;
    }
    matches!(
        url[..colon].to_ascii_lowercase().as_str(),
        "http" | "https" | "mailto"
    )
}

fn default_callout_title(kind: &str) -> String {
    let mut chars = kind.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn line_starts(source: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(source.match_indices('\n').map(|(at, _)| at + 1))
        .collect()
}

/// Text content escaped as the HTML serializer writes it.
pub(crate) fn push_text(out: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            other => out.push(other),
        }
    }
}

/// A double-quoted attribute value escaped as the HTML serializer writes
/// it.
pub(crate) fn push_attribute(out: &mut String, value: &str) {
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            other => out.push(other),
        }
    }
}

#[cfg(test)]
mod tests;
