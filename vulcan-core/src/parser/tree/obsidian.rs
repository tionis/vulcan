//! Obsidian passes over a freshly built tree, in stripped-source
//! coordinates: callouts, custom task statuses, highlights, tags, block
//! anchors, and embeds hoisted out of paragraphs.

use std::ops::Range;

use super::{
    Block, BlockKind, Callout, CalloutFold, FootnoteDefinition, Inline, InlineKind, ListItem,
};
use crate::parser::block_ref::parse_block_id;
use crate::parser::semantic_pass::escaped_at;
use crate::parser::tag_extractor::extract_inline_tags;

pub(super) fn apply(text: &str, blocks: &mut Vec<Block>, footnotes: &mut [FootnoteDefinition]) {
    let pass = Pass { text };
    pass.blocks(blocks);
    for footnote in footnotes {
        pass.blocks(&mut footnote.blocks);
    }
}

struct Pass<'a> {
    text: &'a str,
}

impl Pass<'_> {
    fn blocks(&self, blocks: &mut Vec<Block>) {
        for block in blocks.iter_mut() {
            self.block(block);
        }
        self.anchors(blocks);
        hoist_embeds(blocks);
    }

    fn block(&self, block: &mut Block) {
        if let BlockKind::Quote(children) = &mut block.kind {
            if let Some(callout) = self.callout(children) {
                block.kind = BlockKind::Callout(callout);
            }
        }
        match &mut block.kind {
            BlockKind::Paragraph(inlines) | BlockKind::Plain(inlines) => self.inlines(inlines),
            BlockKind::Heading { content, .. } => self.inlines(content),
            BlockKind::Quote(children) => {
                self.blocks(children);
                // A quote's trailing `^id` labels the quote.
                block.anchor = take_last_anchor(children);
            }
            BlockKind::Callout(callout) => {
                self.inlines(&mut callout.title);
                self.blocks(&mut callout.body);
                block.anchor = take_last_anchor(&mut callout.body);
            }
            BlockKind::List { items, .. } => {
                for item in items {
                    self.item(item);
                }
            }
            BlockKind::Table { head, rows, .. } => {
                for cell in head.iter_mut().chain(rows.iter_mut().flatten()) {
                    self.inlines(&mut cell.content);
                }
            }
            BlockKind::Code { .. }
            | BlockKind::Html(_)
            | BlockKind::Rule
            | BlockKind::Embed(_)
            | BlockKind::Rendered(_) => {}
        }
    }

    fn item(&self, item: &mut ListItem) {
        if item.task.is_none() {
            item.task = self.custom_task_status(&mut item.blocks);
        }
        self.blocks(&mut item.blocks);
        // A `^id` ending the item's own text labels the item.
        if let Some(first) = item.blocks.first_mut() {
            if matches!(first.kind, BlockKind::Paragraph(_) | BlockKind::Plain(_)) {
                item.anchor = first.anchor.take();
            }
        }
    }

    /// `- [/] text`: a task with a status other than ` `, `x` and `X`,
    /// which the parser leaves as text.
    fn custom_task_status(&self, blocks: &mut [Block]) -> Option<char> {
        let first = blocks.first_mut()?;
        let (BlockKind::Paragraph(inlines) | BlockKind::Plain(inlines)) = &mut first.kind else {
            return None;
        };
        let start = inlines.first()?.range.start;
        if !matches!(inlines[0].kind, InlineKind::Text(_)) || start != first.range.start {
            return None;
        }
        let rest = self.text.get(start..)?.strip_prefix('[')?;
        let status = rest.chars().next()?;
        let after = rest[status.len_utf8()..].strip_prefix(']')?;
        if status == '\n' || status == ']' || status == '[' {
            return None;
        }
        let marker = 1 + status.len_utf8() + 1;
        let gap = match after.chars().next() {
            None | Some('\n' | '\r') => 0,
            Some(' ' | '\t') => 1,
            Some(_) => return None,
        };
        trim_prefix(self.text, inlines, start + marker + gap);
        first.range.start = inlines
            .first()
            .map_or(first.range.end, |inline| inline.range.start);
        Some(status)
    }

    /// A quote whose first line is `[!type]±`: an Obsidian callout.
    fn callout(&self, children: &mut Vec<Block>) -> Option<Callout> {
        let first = children.first()?;
        let BlockKind::Paragraph(inlines) = &first.kind else {
            return None;
        };
        let start = inlines.first()?.range.start;
        let rest = self.text.get(start..)?.strip_prefix("[!")?;
        let close = rest.find(']')?;
        let kind = &rest[..close];
        if kind.is_empty() || kind.chars().any(char::is_whitespace) {
            return None;
        }
        let after = &rest[close + 1..];
        let fold = match after.chars().next() {
            Some('-') => CalloutFold::Closed,
            Some('+') => CalloutFold::Open,
            _ => CalloutFold::None,
        };
        let mut marker = 2 + close + 1 + usize::from(fold != CalloutFold::None);
        marker += self.text[start + marker..]
            .bytes()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count();
        let kind = kind.to_lowercase();
        let first = children.remove(0);
        let BlockKind::Paragraph(mut inlines) = first.kind else {
            unreachable!("checked above");
        };
        trim_prefix(self.text, &mut inlines, start + marker);
        let mut title = inlines;
        let mut body = Vec::new();
        if let Some(at) = title
            .iter()
            .position(|inline| matches!(inline.kind, InlineKind::SoftBreak | InlineKind::HardBreak))
        {
            let rest = title.split_off(at + 1);
            title.pop();
            if !rest.is_empty() {
                let range = rest[0].range.start..first.range.end;
                body.push(Block::new(BlockKind::Paragraph(rest), range));
            }
        }
        body.append(children);
        Some(Callout {
            kind,
            fold,
            title,
            body,
        })
    }

    fn inlines(&self, inlines: &mut Vec<Inline>) {
        for inline in inlines.iter_mut() {
            match &mut inline.kind {
                InlineKind::Emphasis(children)
                | InlineKind::Strong(children)
                | InlineKind::Strikethrough(children) => self.inlines(children),
                // Link text keeps `#` and `==` as written: a tag link or a
                // mark inside a link would nest interactive content.
                InlineKind::Link(link) => self.highlights(&mut link.content),
                _ => {}
            }
        }
        self.highlights(inlines);
        self.tags(inlines);
    }

    /// `==text==` marks, paired across the sibling nodes of one container.
    fn highlights(&self, inlines: &mut Vec<Inline>) {
        let mut from = 0;
        while let Some(((open_index, open_at), (close_index, close_at))) =
            Self::next_highlight(inlines, from)
        {
            let mut after = inlines.split_off(close_index + 1);
            let closing = inlines.pop().expect("the closing node");
            let mut middle = inlines.split_off(open_index);
            let opening = if open_index == close_index {
                closing.clone()
            } else {
                middle.remove(0)
            };
            let open_len = text_len(&opening);
            let close_len = text_len(&closing);
            let start = sub_range(self.text, &opening, open_at..open_at).start;
            let end = sub_range(self.text, &closing, close_at + 2..close_at + 2).end;
            let mut inner = Vec::new();
            if open_index == close_index {
                inner.extend(piece(self.text, &opening, open_at + 2..close_at));
            } else {
                inner.extend(piece(self.text, &opening, open_at + 2..open_len));
                inner.append(&mut middle);
                inner.extend(piece(self.text, &closing, 0..close_at));
            }
            inlines.extend(piece(self.text, &opening, 0..open_at));
            inlines.push(Inline::new(InlineKind::Highlight(inner), start..end));
            from = inlines.len();
            inlines.extend(piece(self.text, &closing, close_at + 2..close_len));
            inlines.append(&mut after);
        }
    }

    /// The next pair of `==` markers at or after node `from`: an opener
    /// followed by a non-space and a closer preceded by one.
    fn next_highlight(inlines: &[Inline], from: usize) -> Option<((usize, usize), (usize, usize))> {
        let mut open = None;
        for (index, inline) in inlines.iter().enumerate().skip(from) {
            let InlineKind::Text(text) = &inline.kind else {
                continue;
            };
            let mut search = 0;
            while let Some(found) = text[search..].find("==") {
                let at = search + found;
                search = at + 2;
                let before = text[..at].chars().next_back().map_or_else(
                    || neighbour_is_content(inlines, index, false),
                    |c| !c.is_whitespace(),
                );
                let after = text[at + 2..].chars().next().map_or_else(
                    || neighbour_is_content(inlines, index, true),
                    |c| !c.is_whitespace() && c != '=',
                );
                match open {
                    Some(start) if before => return Some((start, (index, at))),
                    None if after => open = Some((index, at)),
                    _ => {}
                }
            }
        }
        None
    }

    /// `#tag` in text, except where escaped (`\#tag`).
    fn tags(&self, inlines: &mut Vec<Inline>) {
        let mut index = 0;
        while index < inlines.len() {
            let inline = &inlines[index];
            let InlineKind::Text(text) = &inline.kind else {
                index += 1;
                continue;
            };
            if !precise(self.text, inline) {
                index += 1;
                continue;
            }
            let bytes = self.text.as_bytes();
            let Some(tag) = extract_inline_tags(text, inline.range.start)
                .into_iter()
                .find(|tag| !escaped_at(bytes, tag.byte_offset))
            else {
                index += 1;
                continue;
            };
            let at = tag.byte_offset - inline.range.start;
            let end = at + 1 + tag.tag_text.len();
            let len = text.len();
            let inline = inlines.remove(index);
            let mut insert = index;
            if let Some(before) = piece(self.text, &inline, 0..at) {
                inlines.insert(insert, before);
                insert += 1;
            }
            let range = tag.byte_offset..tag.byte_offset + 1 + tag.tag_text.len();
            inlines.insert(insert, Inline::new(InlineKind::Tag(tag.tag_text), range));
            insert += 1;
            if let Some(after) = piece(self.text, &inline, end..len) {
                inlines.insert(insert, after);
            }
            index = insert;
        }
    }

    /// Block identifiers: `text ^id` ending a paragraph, and a paragraph of
    /// just `^id` labelling the block before it.
    fn anchors(&self, blocks: &mut Vec<Block>) {
        let mut index = 0;
        while index < blocks.len() {
            let standalone = match &blocks[index].kind {
                BlockKind::Paragraph(inlines) => match inlines.as_slice() {
                    [Inline {
                        kind: InlineKind::Text(text),
                        ..
                    }] => parse_block_id(text),
                    _ => None,
                },
                _ => None,
            };
            if let Some(id) = standalone {
                if index > 0 {
                    let target = &mut blocks[index - 1];
                    if target.anchor.is_none() {
                        target.anchor = Some(id);
                    }
                    blocks.remove(index);
                    continue;
                }
            }
            let block = &mut blocks[index];
            if let BlockKind::Paragraph(inlines) | BlockKind::Plain(inlines) = &mut block.kind {
                if let Some(id) = self.trailing_anchor(inlines) {
                    block.anchor = Some(id);
                }
            }
            index += 1;
        }
    }

    /// Strip a trailing ` ^id` written after other content on the last line.
    fn trailing_anchor(&self, inlines: &mut Vec<Inline>) -> Option<String> {
        let last = inlines.last()?;
        let InlineKind::Text(text) = &last.kind else {
            return None;
        };
        let trimmed = text.trim_end();
        let caret = trimmed.rfind('^')?;
        let id = parse_block_id(&trimmed[caret..])?;
        let before = &trimmed[..caret];
        if !before.chars().next_back().is_some_and(char::is_whitespace) {
            return None;
        }
        let line_has_content = if before.trim().is_empty() {
            inlines.len() >= 2
                && !matches!(
                    inlines[inlines.len() - 2].kind,
                    InlineKind::SoftBreak | InlineKind::HardBreak
                )
        } else {
            !before
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .trim()
                .is_empty()
        };
        if !line_has_content {
            return None;
        }
        let keep = before.trim_end().len();
        let last = inlines.pop().expect("checked above");
        let kept = cut_back(self.text, &last, text_len(&last) - keep);
        if keep > 0 {
            inlines.push(kept);
        }
        Some(id)
    }
}

/// Move a trailing anchor of the last paragraph in `blocks` to their
/// container.
fn take_last_anchor(blocks: &mut [Block]) -> Option<String> {
    let last = blocks.last_mut()?;
    match last.kind {
        BlockKind::Paragraph(_) | BlockKind::Plain(_) => last.anchor.take(),
        _ => None,
    }
}

/// Note embeds are block content: a paragraph holding one splits around
/// it.
fn hoist_embeds(blocks: &mut Vec<Block>) {
    let mut index = 0;
    while index < blocks.len() {
        let (BlockKind::Paragraph(inlines) | BlockKind::Plain(inlines)) = &blocks[index].kind
        else {
            index += 1;
            continue;
        };
        let Some(at) = inlines
            .iter()
            .position(|inline| matches!(&inline.kind, InlineKind::Embed(embed) if embed.is_note()))
        else {
            index += 1;
            continue;
        };
        let block = blocks.remove(index);
        let plain = matches!(block.kind, BlockKind::Plain(_));
        let (BlockKind::Paragraph(mut inlines) | BlockKind::Plain(mut inlines)) = block.kind else {
            unreachable!("matched above");
        };
        let mut after = inlines.split_off(at);
        let embed = after.remove(0);
        let mut insert = index;
        let wrap = |inlines: Vec<Inline>| {
            let inlines = trim_blank_edges(inlines);
            if inlines.is_empty() {
                return None;
            }
            let range = inlines[0].range.start..inlines[inlines.len() - 1].range.end;
            Some(Block::new(
                if plain {
                    BlockKind::Plain(inlines)
                } else {
                    BlockKind::Paragraph(inlines)
                },
                range,
            ))
        };
        if let Some(mut before) = wrap(inlines) {
            before.range.start = before.range.start.min(block.range.start);
            blocks.insert(insert, before);
            insert += 1;
        }
        let InlineKind::Embed(note) = embed.kind else {
            unreachable!("found above");
        };
        let mut hoisted = Block::new(BlockKind::Embed(note), embed.range);
        if after.is_empty() {
            hoisted.anchor.clone_from(&block.anchor);
        }
        blocks.insert(insert, hoisted);
        insert += 1;
        if let Some(mut rest) = wrap(after) {
            rest.anchor = block.anchor;
            blocks.insert(insert, rest);
        }
        // The rest may hold another embed.
        index = insert;
    }
}

fn trim_blank_edges(mut inlines: Vec<Inline>) -> Vec<Inline> {
    let blank = |inline: &Inline| match &inline.kind {
        InlineKind::SoftBreak | InlineKind::HardBreak => true,
        InlineKind::Text(text) => text.trim().is_empty(),
        _ => false,
    };
    while inlines.last().is_some_and(blank) {
        inlines.pop();
    }
    let leading = inlines.iter().take_while(|inline| blank(inline)).count();
    inlines.drain(..leading);
    inlines
}

/// Whether the node next to `index` (after it when `forward`) is content
/// a highlight marker may touch: anything but a line break.
fn neighbour_is_content(inlines: &[Inline], index: usize, forward: bool) -> bool {
    let neighbour = if forward {
        inlines.get(index + 1)
    } else {
        index.checked_sub(1).and_then(|at| inlines.get(at))
    };
    match neighbour.map(|inline| &inline.kind) {
        None | Some(InlineKind::SoftBreak | InlineKind::HardBreak) => false,
        Some(InlineKind::Text(text)) => {
            let edge = if forward {
                text.chars().next()
            } else {
                text.chars().next_back()
            };
            edge.is_some_and(|c| !c.is_whitespace())
        }
        Some(_) => true,
    }
}

fn text_len(inline: &Inline) -> usize {
    match &inline.kind {
        InlineKind::Text(text) => text.len(),
        _ => 0,
    }
}

/// Whether a text node's text is its source slice, so offsets into the
/// text are offsets into the source.
fn precise(source: &str, inline: &Inline) -> bool {
    match &inline.kind {
        InlineKind::Text(text) => source.get(inline.range.clone()) == Some(text.as_str()),
        _ => false,
    }
}

fn sub_range(source: &str, inline: &Inline, part: Range<usize>) -> Range<usize> {
    if precise(source, inline) {
        inline.range.start + part.start..inline.range.start + part.end
    } else {
        inline.range.clone()
    }
}

/// Bytes `part` of a text node's text as a node, `None` when empty.
fn piece(source: &str, inline: &Inline, part: Range<usize>) -> Option<Inline> {
    let InlineKind::Text(text) = &inline.kind else {
        return None;
    };
    (part.start < part.end).then(|| {
        Inline::new(
            InlineKind::Text(text[part.clone()].to_string()),
            sub_range(source, inline, part),
        )
    })
}

/// A text node without its first `count` bytes.
fn cut_front(source: &str, inline: &Inline, count: usize) -> Inline {
    let InlineKind::Text(text) = &inline.kind else {
        return inline.clone();
    };
    let count = count.min(text.len());
    Inline::new(
        InlineKind::Text(text[count..].to_string()),
        sub_range(source, inline, count..text.len()),
    )
}

/// A text node without its last `count` bytes.
fn cut_back(source: &str, inline: &Inline, count: usize) -> Inline {
    let InlineKind::Text(text) = &inline.kind else {
        return inline.clone();
    };
    let end = text.len().saturating_sub(count);
    Inline::new(
        InlineKind::Text(text[..end].to_string()),
        sub_range(source, inline, 0..end),
    )
}

/// Drop the source before byte `upto` from the front of `inlines`.
fn trim_prefix(source: &str, inlines: &mut Vec<Inline>, upto: usize) {
    while let Some(first) = inlines.first() {
        if first.range.end <= upto {
            inlines.remove(0);
            continue;
        }
        if first.range.start < upto {
            if precise(source, first) {
                let cut = cut_front(source, first, upto - first.range.start);
                inlines[0] = cut;
            } else {
                inlines.remove(0);
                continue;
            }
        }
        break;
    }
    if inlines
        .first()
        .is_some_and(|first| text_len(first) == 0 && matches!(first.kind, InlineKind::Text(_)))
    {
        inlines.remove(0);
    }
}
