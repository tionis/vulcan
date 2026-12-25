//! What SilverBullet references can point at inside a page: `$name`
//! anchors, ATX headers, and positions. Follows `plugs/index/anchor.ts`,
//! the `NamedAnchor` inline parser in `client/markdown_parser/parser.ts`,
//! and `getOffsetFromHeader` and `getOffsetFromLineColumn` in
//! `plug-api/lib/ref.ts` at the reviewed release.

use super::refs::{is_js_whitespace, RefDetail};
use pulldown_cmark::{CodeBlockKind, Event, LinkType, MetadataBlockKind, Options, Parser, Tag};
use serde::Serialize;

/// `[A-Za-z_][A-Za-z0-9_/:-]*`: a name may not start with a digit (`$100`
/// is an amount) and holds no periods, so `The $tsk1.` ends at the name.
#[must_use]
pub fn is_valid_anchor_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(is_anchor_character)
}

fn is_anchor_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '/' | ':' | '-')
}

/// Where an anchor is declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AnchorHost {
    /// `$name` in a paragraph, item, task, or header.
    Inline,
    /// A `$ref:` frontmatter field, naming the page itself.
    Frontmatter,
    /// A `$ref:` field in a fenced data block (```` ```#tag ````).
    DataBlock,
}

impl AnchorHost {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Frontmatter => "frontmatter",
            Self::DataBlock => "data-block",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "inline" => Some(Self::Inline),
            "frontmatter" => Some(Self::Frontmatter),
            "data-block" => Some(Self::DataBlock),
            _ => None,
        }
    }
}

/// One anchor a page declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AnchorDefinition {
    pub name: String,
    pub host: AnchorHost,
    /// Where the `$name` (or the `$ref:` line) starts, in bytes.
    pub byte_offset: usize,
    /// The 1-based line of `byte_offset`.
    pub line: usize,
}

/// An ATX header a `Page#header` reference can name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeaderTarget {
    /// The text SilverBullet compares: the line after the opening `#` run,
    /// leading and trailing whitespace dropped (a closing `#` run stays).
    pub text: String,
    pub byte_offset: usize,
    /// The 1-based line of the header.
    pub line: usize,
}

/// The anchors and headers a page offers SilverBullet references.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageTargets {
    pub anchors: Vec<AnchorDefinition>,
    /// ATX headers; setext headers are not header targets upstream.
    pub headers: Vec<HeaderTarget>,
}

impl PageTargets {
    /// Whether `Page#header` finds a header: an exact, case-sensitive
    /// comparison with the trimmed reference.
    #[must_use]
    pub fn has_header(&self, header: &str) -> bool {
        let wanted = header.trim_matches(is_js_whitespace);
        self.headers
            .iter()
            .any(|candidate| candidate.text == wanted)
    }

    #[must_use]
    pub fn has_anchor(&self, name: &str) -> bool {
        self.anchors.iter().any(|anchor| anchor.name == name)
    }
}

/// Collects the anchors and headers of a page.
///
/// Inline anchors are found in text the way SilverBullet's inline parser
/// finds them: anywhere in prose, items, tasks, headers, and table cells,
/// but not in code, HTML, wiki links, link destinations, after a
/// backslash, or inside a `${…}` directive. Upstream lets a directive run
/// to the end of its paragraph; this scan stops one at a blank line.
#[must_use]
pub fn page_targets(source: &str) -> PageTargets {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_WIKILINKS);
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_YAML_STYLE_METADATA_BLOCKS);

    let mut targets = PageTargets::default();
    let mut runs: Vec<std::ops::Range<usize>> = Vec::new();
    let mut wikilink_depth = 0_usize;
    let mut code: Option<(bool, usize)> = None;
    let mut metadata: Option<usize> = None;
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(
                Tag::Link {
                    link_type: LinkType::WikiLink { .. },
                    ..
                }
                | Tag::Image {
                    link_type: LinkType::WikiLink { .. },
                    ..
                },
            ) => wikilink_depth += 1,
            Event::End(pulldown_cmark::TagEnd::Link | pulldown_cmark::TagEnd::Image)
                if wikilink_depth > 0 =>
            {
                wikilink_depth -= 1;
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let data_block =
                    matches!(&kind, CodeBlockKind::Fenced(info) if info.starts_with('#'));
                code = Some((data_block, range.start));
            }
            Event::End(pulldown_cmark::TagEnd::CodeBlock) => code = None,
            Event::Start(Tag::MetadataBlock(MetadataBlockKind::YamlStyle)) => {
                metadata = Some(range.start);
            }
            Event::End(pulldown_cmark::TagEnd::MetadataBlock(_)) => metadata = None,
            Event::Start(Tag::Heading { .. }) => {
                if let Some(text) = atx_header_text(&source[range.clone()]) {
                    targets.headers.push(HeaderTarget {
                        text,
                        byte_offset: range.start,
                        line: line_of(source, range.start),
                    });
                }
            }
            Event::Text(text) => {
                if let Some(start) = metadata {
                    push_ref_field(&mut targets, source, &text, start, AnchorHost::Frontmatter);
                } else if let Some((data_block, start)) = code {
                    if data_block {
                        push_ref_field(&mut targets, source, &text, start, AnchorHost::DataBlock);
                    }
                } else if wikilink_depth == 0 {
                    match runs.last_mut() {
                        Some(last) if last.end == range.start => last.end = range.end,
                        _ => runs.push(range),
                    }
                }
            }
            _ => {}
        }
    }
    let mut skip_until = 0;
    for run in runs {
        scan_run(source, run, &mut skip_until, &mut targets.anchors);
    }
    targets.anchors.sort_by_key(|anchor| anchor.byte_offset);
    targets
}

/// Finds `$name` anchors in one run of text.
fn scan_run(
    source: &str,
    run: std::ops::Range<usize>,
    skip_until: &mut usize,
    anchors: &mut Vec<AnchorDefinition>,
) {
    let bytes = source.as_bytes();
    let mut index = run.start.max(*skip_until);
    while index < run.end {
        if bytes[index] != b'$' || escaped(bytes, index) {
            index += 1;
            continue;
        }
        if bytes.get(index + 1) == Some(&b'{') {
            if let Some(end) = directive_end(source, index) {
                *skip_until = end;
                index = end;
                continue;
            }
        }
        let name_end = source[index + 1..run.end]
            .find(|character: char| !is_anchor_character(character))
            .map_or(run.end, |offset| index + 1 + offset);
        let name = &source[index + 1..name_end];
        if is_valid_anchor_name(name) {
            anchors.push(AnchorDefinition {
                name: name.to_string(),
                host: AnchorHost::Inline,
                byte_offset: index,
                line: line_of(source, index),
            });
            index = name_end;
        } else {
            index += 1;
        }
    }
}

/// Whether the byte at `index` follows an odd run of backslashes.
fn escaped(bytes: &[u8], index: usize) -> bool {
    bytes[..index]
        .iter()
        .rev()
        .take_while(|byte| **byte == b'\\')
        .count()
        % 2
        == 1
}

/// The end of a `${…}` directive starting at `start`: just past its
/// balancing `}`, skipping quoted strings. `None` when it does not close
/// before a blank line, so the `$` is no directive.
fn directive_end(source: &str, start: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut quote: Option<char> = None;
    let mut previous_newline = false;
    let mut characters = source[start + 1..].char_indices();
    while let Some((offset, character)) = characters.next() {
        if character == '\n' {
            if previous_newline {
                return None;
            }
            previous_newline = true;
            continue;
        }
        if !character.is_whitespace() {
            previous_newline = false;
        }
        if let Some(open) = quote {
            if character == '\\' {
                characters.next();
            } else if character == open {
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(start + 1 + offset + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Adds the anchor of a `$ref:` field in YAML (frontmatter or a data block).
fn push_ref_field(
    targets: &mut PageTargets,
    source: &str,
    yaml: &str,
    block_start: usize,
    host: AnchorHost,
) {
    let Ok(yaml_serde::Value::Mapping(mapping)) = yaml_serde::from_str::<yaml_serde::Value>(yaml)
    else {
        return;
    };
    let Some(yaml_serde::Value::String(name)) = mapping.get("$ref") else {
        return;
    };
    if !is_valid_anchor_name(name) {
        return;
    }
    let byte_offset = source[block_start..]
        .find("$ref")
        .map_or(block_start, |offset| block_start + offset);
    targets.anchors.push(AnchorDefinition {
        name: name.clone(),
        host,
        byte_offset,
        line: line_of(source, byte_offset),
    });
}

/// The text SilverBullet compares a header reference with, for an ATX
/// header; `None` for a setext header.
fn atx_header_text(heading: &str) -> Option<String> {
    let line = heading.lines().next().unwrap_or_default();
    let marked = line.trim_start_matches(' ');
    if line.len() - marked.len() > 3 || !marked.starts_with('#') {
        return None;
    }
    let text = marked.trim_start_matches('#');
    Some(text.trim_matches(is_js_whitespace).to_string())
}

/// The 1-based line holding `byte_offset`.
#[must_use]
pub fn line_of(source: &str, byte_offset: usize) -> usize {
    source[..byte_offset.min(source.len())]
        .matches('\n')
        .count()
        + 1
}

/// Whether a position detail points inside the page. SilverBullet clamps
/// positions past the end to the nearest place it can; Vulcan reports
/// them instead. Line and column count from 1, columns in UTF-16 code
/// units up to one past the line's end; `@<offset>` may be the page's
/// length. Header and anchor details are not positions and always pass.
#[must_use]
pub fn position_in_page(source: &str, detail: &RefDetail) -> bool {
    match detail {
        RefDetail::Position(offset) => {
            usize::try_from(*offset).is_ok_and(|offset| offset <= source.encode_utf16().count())
        }
        RefDetail::LineColumn { line, column } => {
            let Some(text) = usize::try_from(*line)
                .ok()
                .and_then(|line| line.checked_sub(1))
                .and_then(|index| source.split('\n').nth(index))
            else {
                return false;
            };
            usize::try_from(*column)
                .is_ok_and(|column| column >= 1 && column - 1 <= text.encode_utf16().count())
        }
        RefDetail::Header(_) | RefDetail::Anchor(_) => true,
    }
}

/// The byte offset in `source` a reference detail points to: the header
/// or `$name` it names, or the position, clamped to the page as
/// SilverBullet clamps it. `None` for a header or anchor the page lacks.
#[must_use]
pub fn detail_offset(source: &str, detail: &RefDetail) -> Option<usize> {
    let utf16_to_byte = |text: &str, units: usize| {
        let mut count = 0;
        for (at, character) in text.char_indices() {
            if count >= units {
                return at;
            }
            count += character.len_utf16();
        }
        text.len()
    };
    match detail {
        RefDetail::Header(header) => {
            let targets = page_targets(source);
            let wanted = header.trim_matches(is_js_whitespace);
            targets
                .headers
                .iter()
                .find(|candidate| candidate.text == wanted)
                .map(|candidate| candidate.byte_offset)
        }
        RefDetail::Anchor(name) => page_targets(source)
            .anchors
            .iter()
            .find(|anchor| &anchor.name == name)
            .map(|anchor| anchor.byte_offset),
        RefDetail::Position(offset) => Some(utf16_to_byte(
            source,
            usize::try_from(*offset).unwrap_or(usize::MAX),
        )),
        RefDetail::LineColumn { line, column } => {
            let index = usize::try_from(*line)
                .unwrap_or(usize::MAX)
                .saturating_sub(1);
            let mut start = 0;
            for (number, text) in source.split('\n').enumerate() {
                if number == index {
                    let column = usize::try_from(*column)
                        .unwrap_or(usize::MAX)
                        .saturating_sub(1);
                    return Some(start + utf16_to_byte(text, column));
                }
                start += text.len() + 1;
            }
            Some(source.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_where_a_detail_points() {
        let source = "# Top\nPete $pete\n😀x\n";
        let offset = |detail: RefDetail| detail_offset(source, &detail);
        assert_eq!(offset(RefDetail::Header("Top".into())), Some(0));
        assert_eq!(offset(RefDetail::Header("top".into())), None);
        assert_eq!(offset(RefDetail::Anchor("pete".into())), Some(11));
        assert_eq!(offset(RefDetail::Anchor("gone".into())), None);
        assert_eq!(offset(RefDetail::Position(6)), Some(6));
        // Columns count UTF-16 units: the emoji takes two.
        assert_eq!(
            offset(RefDetail::LineColumn { line: 3, column: 3 }),
            Some(21)
        );
        assert_eq!(
            offset(RefDetail::LineColumn { line: 9, column: 1 }),
            Some(source.len())
        );
        assert_eq!(offset(RefDetail::Position(999)), Some(source.len()));
    }

    fn names(source: &str) -> Vec<String> {
        page_targets(source)
            .anchors
            .into_iter()
            .map(|anchor| anchor.name)
            .collect()
    }

    // Upstream `parser.test.ts`, "Anchor parsing".
    #[test]
    fn finds_anchors_like_upstream() {
        let source = "
This paragraph carries an anchor $toc1 inline.

- Item with anchor $tasks/7

- [ ] Task body $work-1

# Header with anchor $sec1

Inline code with `$ignored` should not parse as anchor.

```
fenced $alsoIgnored
```

Bare $ alone is not an anchor.

A $100 dollar bill (digit-leading is not an anchor).
";
        assert_eq!(names(source), ["toc1", "tasks/7", "work-1", "sec1"]);
    }

    #[test]
    fn skips_wikilinks_html_escapes_and_directives() {
        let source = "See [[$elsewhere]] and [label $inlabel](Page$dest).\n\n\
                      <!-- $comment -->\n\n\
                      An escaped \\$money and ${query[[from p = $notme]]} then $after.\n\n\
                      The $tsk1. Unclosed ${ brace $kept\n";
        assert_eq!(names(source), ["inlabel", "after", "tsk1", "kept"]);
    }

    #[test]
    fn reads_ref_fields_in_frontmatter_and_data_blocks() {
        let source = "---\ntitle: Long\n$ref: today\n---\n\n```#person\nname: Pete\n$ref: pete\n```\n\n```yaml\n$ref: nope\n```\n";
        let targets = page_targets(source);
        let found = targets
            .anchors
            .iter()
            .map(|anchor| (anchor.name.as_str(), anchor.host, anchor.line))
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            [
                ("today", AnchorHost::Frontmatter, 3),
                ("pete", AnchorHost::DataBlock, 8)
            ]
        );
    }

    #[test]
    fn records_offsets_and_lines() {
        let targets = page_targets("# Title\n\nText $here\n");
        assert_eq!(
            targets.anchors,
            [AnchorDefinition {
                name: "here".to_string(),
                host: AnchorHost::Inline,
                byte_offset: 14,
                line: 3,
            }]
        );
    }

    #[test]
    fn header_targets_are_atx_and_exact() {
        let targets =
            page_targets("# First  \n\nSetext\n======\n\n## Second $sec #\n\n    # code\n");
        let headers = targets
            .headers
            .iter()
            .map(|header| (header.text.as_str(), header.line))
            .collect::<Vec<_>>();
        assert_eq!(headers, [("First", 1), ("Second $sec #", 6)]);
        assert!(targets.has_header(" First "));
        assert!(!targets.has_header("first"));
        assert!(!targets.has_header("Setext"));
    }

    #[test]
    fn positions_must_fall_inside_the_page() {
        let source = "ab\ncdé\n";
        assert!(position_in_page(source, &RefDetail::Position(7)));
        assert!(!position_in_page(source, &RefDetail::Position(8)));
        let line_column = |line, column| RefDetail::LineColumn { line, column };
        assert!(position_in_page(source, &line_column(2, 4)));
        assert!(!position_in_page(source, &line_column(2, 5)));
        assert!(position_in_page(source, &line_column(3, 1)));
        assert!(!position_in_page(source, &line_column(4, 1)));
        assert!(!position_in_page(source, &line_column(0, 1)));
        assert!(!position_in_page(source, &line_column(1, 0)));
    }
}
