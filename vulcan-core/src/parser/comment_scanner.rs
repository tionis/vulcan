use std::ops::Range;

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag};

/// Finds Obsidian `%%` comment regions.
///
/// `%%` is only a comment delimiter in ordinary Markdown text: markers inside code spans,
/// code blocks, math, frontmatter, link destinations, and URLs are literal and never open or
/// close a comment. An unclosed `%%` is literal text here.
#[must_use]
pub fn scan_comment_regions(source: &str, options: Options) -> Vec<Range<usize>> {
    scan(source, options, false)
}

/// [`scan_comment_regions`], except that an unclosed `%%` hides the rest of the source, as
/// pages readers see treat it.
#[must_use]
pub fn scan_comment_regions_to_end(source: &str, options: Options) -> Vec<Range<usize>> {
    scan(source, options, true)
}

fn scan(source: &str, options: Options, hide_unclosed: bool) -> Vec<Range<usize>> {
    if !source.contains("%%") {
        return Vec::new();
    }

    let literal_regions = literal_regions(source, options);
    let bytes = source.as_bytes();
    let mut regions = Vec::new();
    let mut open_region = None;
    let mut literal_index = 0;
    let mut index = 0;

    while index + 1 < bytes.len() {
        while literal_index < literal_regions.len() && literal_regions[literal_index].end <= index {
            literal_index += 1;
        }
        if let Some(literal) = literal_regions.get(literal_index) {
            if literal.start <= index {
                index = literal.end;
                continue;
            }
        }

        if bytes[index] == b'%' && bytes[index + 1] == b'%' {
            if let Some(start) = open_region.take() {
                regions.push(start..index + 2);
            } else {
                open_region = Some(index);
            }
            index += 2;
        } else {
            index += 1;
        }
    }
    if let Some(start) = open_region.filter(|_| hide_unclosed) {
        regions.push(start..source.len());
    }

    regions
}

/// Byte ranges whose content is literal for comment detection, sorted by start offset.
fn literal_regions(source: &str, options: Options) -> Vec<Range<usize>> {
    let mut regions = Parser::new_ext(source, options)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Start(
                Tag::CodeBlock(_)
                | Tag::MetadataBlock(_)
                | Tag::Link {
                    link_type: LinkType::Autolink | LinkType::Email,
                    ..
                },
            ) => Some(range),
            // The destination of `[text](destination)`.
            Event::Start(
                Tag::Link {
                    link_type: LinkType::Inline,
                    ..
                }
                | Tag::Image {
                    link_type: LinkType::Inline,
                    ..
                },
            ) => source[range.clone()]
                .rfind("](")
                .map(|at| range.start + at..range.end),
            _ => None,
        })
        .collect::<Vec<_>>();
    regions.extend(bare_url_regions(source));
    regions.sort_by_key(|range| range.start);
    regions
}

/// Bare `http(s)://` URLs in text. A `%%` that ends one (before whitespace or the end) still
/// closes a comment, so `%%https://example.org%%` is a comment.
fn bare_url_regions(source: &str) -> Vec<Range<usize>> {
    let mut regions = Vec::new();
    let mut from = 0;
    while let Some(found) = source[from..].find("://") {
        let colon = from + found;
        from = colon + 3;
        // Counting ASCII bytes keeps the start on a char boundary after non-ASCII text.
        let scheme_start = colon
            - source.as_bytes()[..colon]
                .iter()
                .rev()
                .take_while(|byte| byte.is_ascii_alphabetic())
                .count();
        if !matches!(
            source[scheme_start..colon].to_ascii_lowercase().as_str(),
            "http" | "https"
        ) {
            continue;
        }
        let mut end = source[colon..]
            .find(char::is_whitespace)
            .map_or(source.len(), |at| colon + at);
        while source[..end].ends_with("%%") {
            end -= 2;
        }
        regions.push(scheme_start..end);
        from = from.max(end);
    }
    regions
}

#[must_use]
pub fn overlaps_comment(range: &Range<usize>, comment_regions: &[Range<usize>]) -> bool {
    comment_regions
        .iter()
        .any(|comment| comment.start < range.end && range.start < comment.end)
}

#[must_use]
pub fn visible_subranges(
    range: Range<usize>,
    comment_regions: &[Range<usize>],
) -> Vec<Range<usize>> {
    let mut visible = Vec::new();
    let mut cursor = range.start;

    for comment in comment_regions
        .iter()
        .filter(|comment| comment.start < range.end && range.start < comment.end)
    {
        if cursor < comment.start {
            visible.push(cursor..comment.start.min(range.end));
        }
        cursor = cursor.max(comment.end.min(range.end));
        if cursor >= range.end {
            break;
        }
    }

    if cursor < range.end {
        visible.push(cursor..range.end);
    }

    visible
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parser_options;

    fn scan(source: &str) -> Vec<Range<usize>> {
        scan_comment_regions(source, parser_options())
    }

    #[test]
    fn paired_comments_are_recorded() {
        let source = "alpha %%secret%% beta";

        assert_eq!(scan(source), vec![6..16]);
    }

    #[test]
    fn nested_markers_pair_linearly() {
        let source = "%%outer %% inner %%";

        assert_eq!(scan(source), vec![0..10]);
    }

    #[test]
    fn unclosed_comments_are_treated_as_literal_text() {
        let source = "alpha %%secret";

        assert!(scan(source).is_empty());
    }

    #[test]
    fn adjacent_comments_are_recorded_as_single_region() {
        let source = "%%%%";

        assert_eq!(scan(source), vec![0..4]);
    }

    #[test]
    fn markers_inside_code_are_literal() {
        let source = concat!(
            "```sql\nSELECT 1 WHERE a LIKE '%%x';\n```\n\n",
            "Visible `50%%` text.\n\n",
            "%%secret%%\n",
        );
        let start = source.find("%%secret").expect("comment should exist");

        assert_eq!(scan(source), vec![start..start + 10]);
    }

    #[test]
    fn markers_inside_frontmatter_and_math_are_literal() {
        let source = "---\nformat: \"%%\"\n---\n$a %% b$ then %%hidden%%";
        let start = source.find("%%hidden").expect("comment should exist");

        assert_eq!(scan(source), vec![start..start + 10]);
    }

    #[test]
    fn unclosed_comments_hide_the_rest_when_asked() {
        let source = "alpha %%secret\nmore";

        assert_eq!(
            scan_comment_regions_to_end(source, parser_options()),
            vec![6..source.len()]
        );
    }

    #[test]
    fn markers_inside_link_destinations_and_urls_are_literal() {
        let source = "[a](https://x.org/%%20) and https://y.org/a%%b %%hidden%%";
        let start = source.find("%%hidden").expect("comment should exist");

        assert_eq!(scan(source), vec![start..start + 10]);
        // A `%%` ending a bare URL still closes the comment it is in.
        assert_eq!(scan("%%https://y.org%% after"), vec![0..17]);
    }

    // Found by the `links` fuzz target: a scheme after a multi-byte character.
    #[test]
    fn a_url_scheme_after_non_ascii_text_is_found() {
        assert_eq!(
            bare_url_regions("\u{FFFD}\u{FFFD}:///%%"),
            Vec::<Range<usize>>::new()
        );
        assert_eq!(bare_url_regions("éhttps://x.org %%a%%"), vec![2..15]);
        assert_eq!(scan("éhttps://x.org/a%%b %%c%%"), vec![21..26]);
    }

    #[test]
    fn comments_may_span_code_blocks() {
        let source = "%%\n```\ncode\n```\n%%\nafter";

        assert_eq!(scan(source), vec![0..source.find("\nafter").unwrap()]);
    }
}
