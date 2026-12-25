//! Put the renderer's HTML for source ranges (query results, inline
//! fields) into a tree as [`BlockKind::Rendered`] and
//! [`InlineKind::Rendered`] nodes.

use std::ops::Range;

use super::{Block, BlockKind, DocumentTree, Inline, InlineKind};

impl DocumentTree {
    /// Replace what covers each range with a rendered node of its index.
    /// `source` is the text the tree was parsed from. A range that cuts a
    /// node other than text in two is not placed; their indices come
    /// back.
    pub fn splice_rendered(
        &mut self,
        source: &str,
        ranges: &[(Range<usize>, usize)],
    ) -> Vec<usize> {
        let mut missed = Vec::new();
        for (range, index) in ranges {
            if range.is_empty() {
                missed.push(*index);
                continue;
            }
            let placed = place_in_blocks(source, &mut self.blocks, range, *index)
                || self
                    .footnotes
                    .iter_mut()
                    .any(|footnote| place_in_blocks(source, &mut footnote.blocks, range, *index));
            if !placed {
                missed.push(*index);
            }
        }
        missed
    }
}

fn contains(outer: &Range<usize>, inner: &Range<usize>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

fn place_in_blocks(
    source: &str,
    blocks: &mut Vec<Block>,
    range: &Range<usize>,
    index: usize,
) -> bool {
    // Blocks wholly inside the range: a query block, a hoisted base embed.
    let inside = blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| contains(range, &block.range))
        .map(|(at, _)| at)
        .collect::<Vec<_>>();
    if let (Some(&first), Some(&last)) = (inside.first(), inside.last()) {
        let anchor = blocks[last].anchor.take();
        blocks.drain(first + 1..=last);
        blocks[first] = Block {
            kind: BlockKind::Rendered(index),
            range: range.clone(),
            anchor,
        };
        return true;
    }
    let Some(block) = blocks
        .iter_mut()
        .find(|block| contains(&block.range, range))
    else {
        return false;
    };
    match &mut block.kind {
        BlockKind::Paragraph(inlines) | BlockKind::Plain(inlines) => {
            place_in_inlines(source, inlines, range, index)
        }
        BlockKind::Heading { content, .. } => place_in_inlines(source, content, range, index),
        BlockKind::Quote(children) => place_in_blocks(source, children, range, index),
        BlockKind::Callout(callout) => {
            place_in_inlines(source, &mut callout.title, range, index)
                || place_in_blocks(source, &mut callout.body, range, index)
        }
        BlockKind::List { items, .. } => items
            .iter_mut()
            .filter(|item| contains(&item.range, range))
            .any(|item| place_in_blocks(source, &mut item.blocks, range, index)),
        BlockKind::Table { head, rows, .. } => head
            .iter_mut()
            .chain(rows.iter_mut().flatten())
            .filter(|cell| contains(&cell.range, range))
            .any(|cell| place_in_inlines(source, &mut cell.content, range, index)),
        // A range inside a leaf block (a query's fence without its
        // newline) stands for the block.
        BlockKind::Code { .. } | BlockKind::Html(_) | BlockKind::Embed(_) => {
            block.kind = BlockKind::Rendered(index);
            true
        }
        BlockKind::Rule | BlockKind::Rendered(_) => false,
    }
}

fn place_in_inlines(
    source: &str,
    inlines: &mut Vec<Inline>,
    range: &Range<usize>,
    index: usize,
) -> bool {
    let Some(first) = inlines
        .iter()
        .position(|inline| inline.range.end > range.start)
    else {
        return false;
    };
    let last = inlines
        .iter()
        .rposition(|inline| inline.range.start < range.end)
        .unwrap_or(first);
    if last < first {
        return false;
    }
    if first == last && !contains(range, &inlines[first].range) {
        let node = &mut inlines[first];
        if contains(&node.range, range) {
            let children = match &mut node.kind {
                InlineKind::Emphasis(children)
                | InlineKind::Strong(children)
                | InlineKind::Strikethrough(children)
                | InlineKind::Highlight(children) => Some(children),
                _ => None,
            };
            if let Some(children) = children {
                return place_in_inlines(source, children, range, index);
            }
        }
    }
    let head = cut(source, &inlines[first], ..range.start);
    let tail = cut(source, &inlines[last], range.end..);
    let (Ok(head), Ok(tail)) = (head, tail) else {
        return false;
    };
    let rendered = Inline {
        kind: InlineKind::Rendered(index),
        range: range.clone(),
    };
    let replacement = head
        .into_iter()
        .chain(std::iter::once(rendered))
        .chain(tail)
        .collect::<Vec<_>>();
    inlines.splice(first..=last, replacement);
    true
}

/// A node that is not text whose offsets are its source's.
struct Uncuttable;

/// The part of `inline` before (`..at`) or after (`at..`) a source
/// position, `None` when nothing is left.
fn cut(
    source: &str,
    inline: &Inline,
    bound: impl std::ops::RangeBounds<usize>,
) -> Result<Option<Inline>, Uncuttable> {
    use std::ops::Bound;
    let (start, end) = match (bound.start_bound(), bound.end_bound()) {
        (Bound::Unbounded, Bound::Excluded(&at)) => (inline.range.start, at),
        (Bound::Included(&at), Bound::Unbounded) => (at, inline.range.end),
        _ => return Err(Uncuttable),
    };
    if start >= end {
        return Ok(None);
    }
    if start <= inline.range.start && inline.range.end <= end {
        return Ok(Some(inline.clone()));
    }
    let InlineKind::Text(text) = &inline.kind else {
        return Err(Uncuttable);
    };
    if source.get(inline.range.clone()) != Some(text.as_str()) {
        return Err(Uncuttable);
    }
    let offset = inline.range.start;
    let part = text.get(start - offset..end - offset).ok_or(Uncuttable)?;
    Ok(Some(Inline {
        kind: InlineKind::Text(part.to_string()),
        range: start..end,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::parse_tree;
    use super::*;

    #[test]
    fn ranges_replace_blocks_inline_code_and_parts_of_text() {
        let source = "a key:: value b `= 1 + 1`\n\n```dataview\nLIST\n```\n\n*x [f:: 1] y*";
        let mut tree = parse_tree(source);
        let field = source.find("key::").unwrap();
        let code = source.find("`=").unwrap();
        let block = source.find("```dataview").unwrap();
        let bracket = source.find("[f::").unwrap();
        let missed = tree.splice_rendered(
            source,
            &[
                (field..field + 11, 0),
                (code..code + 9, 1),
                (block..block + 19, 2),
                (bracket..bracket + 7, 3),
            ],
        );
        assert!(missed.is_empty());
        let BlockKind::Paragraph(first) = &tree.blocks[0].kind else {
            panic!("paragraph");
        };
        let kinds = first.iter().map(|inline| &inline.kind).collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                &InlineKind::Text("a ".into()),
                &InlineKind::Rendered(0),
                &InlineKind::Text(" b ".into()),
                &InlineKind::Rendered(1),
            ]
        );
        assert_eq!(tree.blocks[1].kind, BlockKind::Rendered(2));
        let BlockKind::Paragraph(last) = &tree.blocks[2].kind else {
            panic!("paragraph");
        };
        let InlineKind::Emphasis(children) = &last[0].kind else {
            panic!("emphasis");
        };
        assert_eq!(children[1].kind, InlineKind::Rendered(3));
    }

    #[test]
    fn a_range_cutting_a_link_is_not_placed() {
        let source = "x [[Note|a b]] y";
        let mut tree = parse_tree(source);
        assert_eq!(tree.splice_rendered(source, &[(4..10, 0)]), vec![0]);
    }
}
