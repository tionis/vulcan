//! Finding the external URLs a note links to and the archive annotations
//! already next to them.

use super::snapshot::{is_archive_url, parse_snapshot_url, ArchiveSnapshot};
use super::ArchiveProfile;
use crate::link_titles::{bare_urls, is_inline_field_value, link_destination, LineIndex};
use crate::parser::comment_scanner::scan_comment_regions;
use crate::parser::parser_options;
use pulldown_cmark::{Event, LinkType, MetadataBlockKind, Parser, Tag, TagEnd};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::sync::LazyLock;

/// Where a candidate URL is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveLinkKind {
    /// `[text](url)`.
    Link,
    /// `[text][ref]`, whose URL is in a reference definition.
    ReferenceLink,
    /// `<https://...>`.
    Autolink,
    /// A bare URL in text.
    BareUrl,
    /// `![alt](url)`.
    Image,
    /// `<a href="url">...</a>`.
    HtmlLink,
    /// `<img src="url">`.
    HtmlImage,
    /// A frontmatter property value.
    Property,
}

impl ArchiveLinkKind {
    fn is_html(self) -> bool {
        matches!(self, Self::HtmlLink | Self::HtmlImage)
    }
}

/// An archive annotation already recorded for a candidate: an annotation
/// link right after it, or a value of its `archive_<key>` property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExistingAnnotation {
    /// The annotation link's bytes; empty for frontmatter values.
    #[serde(skip)]
    pub span: Range<usize>,
    pub snapshot: ArchiveSnapshot,
}

/// One URL to archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveCandidate {
    pub kind: ArchiveLinkKind,
    /// The URL as written.
    pub url: String,
    /// 1-based line.
    pub line: usize,
    /// The whole link (an annotation goes right after it); empty for
    /// properties.
    #[serde(skip)]
    pub span: Range<usize>,
    /// The destination's bytes, when replace mode can swap them.
    #[serde(skip)]
    pub url_span: Option<Range<usize>>,
    /// The frontmatter key, for properties.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
    /// For properties: the value is a list or holds several URLs, so its
    /// snapshots go in a list.
    #[serde(skip)]
    pub property_list: bool,
    /// Annotations already next to the link, in order.
    #[serde(skip)]
    pub annotations: Vec<ExistingAnnotation>,
}

/// Why a URL was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveSkipReason {
    /// The URL already points into a web archive.
    ArchiveUrl,
    /// The profile's `exclude_domains`, `domains`, `exclude`, or `include`
    /// rule leaves it out.
    Excluded,
    /// A bare URL that is a Dataview inline field value.
    InlineField,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveSkip {
    pub url: String,
    pub line: usize,
    pub reason: ArchiveSkipReason,
    /// The profile rule, for `excluded`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveScan {
    pub candidates: Vec<ArchiveCandidate>,
    pub skipped: Vec<ArchiveSkip>,
    /// The parsed frontmatter mapping, when the note has one.
    pub frontmatter: Option<yaml_serde::Mapping>,
}

#[derive(Debug, Clone)]
struct BodyLink {
    kind: ArchiveLinkKind,
    url: String,
    span: Range<usize>,
    url_span: Option<Range<usize>>,
}

static HTML_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<(a|img)\b[^>]*?\s(?:href|src)\s*=\s*(?:"([^"]*)"|'([^']*)')[^>]*>"#)
        .expect("valid pattern")
});

static MARKDOWN_DESTINATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\]\((https?://[^)\s]+)\)").expect("valid pattern"));

fn is_web_url(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// The external URLs in `source` that `profile` would archive, in source
/// order, each with the annotations already recorded for it.
///
/// Markdown links, reference links, autolinks, HTML `<a>` elements, and
/// (with `bare_urls`) bare URLs count; images and `<img>` sources with
/// `images`, frontmatter property values with `properties`. Code, math,
/// comments, and reference definitions are never read. An annotation is an
/// archive snapshot link that follows a link on the same line, separated
/// only by spaces or tabs, as Wayback Archiver writes them; a run of them
/// all belongs to the link before.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn find_archive_candidates(source: &str, profile: &ArchiveProfile) -> ArchiveScan {
    let options = parser_options();
    let parser = Parser::new_ext(source, options);
    let mut protected: Vec<Range<usize>> = parser
        .reference_definitions()
        .iter()
        .map(|(_, definition)| definition.span.clone())
        .collect();
    let comments = scan_comment_regions(source, options);
    protected.extend(comments.iter().cloned());
    let in_comment = |at: usize| comments.iter().any(|range| range.contains(&at));
    let line_index = LineIndex::new(source);
    let mut links: Vec<BodyLink> = Vec::new();
    let mut open_links: Vec<(LinkType, String, Range<usize>)> = Vec::new();
    let mut html: Vec<Range<usize>> = Vec::new();
    let mut in_metadata = false;
    let mut metadata = String::new();

    for (event, range) in parser.into_offset_iter() {
        match event {
            Event::Start(Tag::MetadataBlock(MetadataBlockKind::YamlStyle)) => {
                protected.push(range);
                in_metadata = true;
            }
            Event::End(TagEnd::MetadataBlock(_)) => in_metadata = false,
            Event::Text(text) if in_metadata => metadata.push_str(&text),
            Event::Start(Tag::MetadataBlock(_) | Tag::CodeBlock(_))
            | Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_) => protected.push(range),
            Event::Html(_) | Event::InlineHtml(_) => {
                protected.push(range.clone());
                if !in_comment(range.start) {
                    html.push(range);
                }
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                protected.push(range.clone());
                if open_links.is_empty() && profile.images && !in_comment(range.start) {
                    let url_span = inline_destination(source, &range, &dest_url);
                    links.push(BodyLink {
                        kind: ArchiveLinkKind::Image,
                        url: dest_url.to_string(),
                        span: range,
                        url_span,
                    });
                }
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                ..
            }) => {
                protected.push(range.clone());
                open_links.push((link_type, dest_url.to_string(), range));
            }
            Event::End(TagEnd::Link) => {
                if let Some((link_type, url, range)) = open_links.pop() {
                    if !open_links.is_empty() || in_comment(range.start) {
                        continue;
                    }
                    let (kind, url_span) = match link_type {
                        LinkType::Inline => (
                            ArchiveLinkKind::Link,
                            inline_destination(source, &range, &url),
                        ),
                        LinkType::Autolink => (
                            ArchiveLinkKind::Autolink,
                            Some(range.start + 1..range.end - 1),
                        ),
                        LinkType::Reference | LinkType::Collapsed | LinkType::Shortcut => {
                            (ArchiveLinkKind::ReferenceLink, None)
                        }
                        _ => continue,
                    };
                    links.push(BodyLink {
                        kind,
                        url,
                        span: range,
                        url_span,
                    });
                }
            }
            _ => {}
        }
    }

    // HTML elements, from the raw HTML the parser left alone.
    for range in &html {
        let text = &source[range.clone()];
        for captures in HTML_TAG.captures_iter(text) {
            let tag = captures.get(0).expect("whole match");
            let value = captures.get(2).or_else(|| captures.get(3)).expect("value");
            let start = range.start + tag.start();
            let tag_end = range.start + tag.end();
            let url_span = range.start + value.start()..range.start + value.end();
            let url = decode_attribute(value.as_str());
            let is_link = captures[1].eq_ignore_ascii_case("a");
            if !is_link && !profile.images {
                continue;
            }
            let span = if is_link {
                let Some(close) = closing_anchor(source, tag_end) else {
                    continue;
                };
                start..close
            } else {
                start..tag_end
            };
            protected.push(span.clone());
            links.push(BodyLink {
                kind: if is_link {
                    ArchiveLinkKind::HtmlLink
                } else {
                    ArchiveLinkKind::HtmlImage
                },
                url,
                // The attribute holds escaped text; replace mode swaps it
                // only when it is the URL verbatim.
                url_span: (source[url_span.clone()] == *value.as_str()
                    && !value.as_str().contains('&'))
                .then_some(url_span),
                span,
            });
        }
    }

    let mut skipped = Vec::new();
    if profile.bare_urls {
        for span in bare_urls(source) {
            if protected
                .iter()
                .any(|range| range.start < span.end && span.start < range.end)
            {
                continue;
            }
            let url = source[span.clone()].to_string();
            if is_inline_field_value(source, span.start) {
                skipped.push(ArchiveSkip {
                    url,
                    line: line_index.line(span.start),
                    reason: ArchiveSkipReason::InlineField,
                    rule: None,
                });
                continue;
            }
            links.push(BodyLink {
                kind: ArchiveLinkKind::BareUrl,
                url,
                url_span: Some(span.clone()),
                span,
            });
        }
    }

    links.retain(|link| is_web_url(&link.url));
    links.sort_by_key(|link| link.span.start);
    let mut candidates = Vec::new();
    let mut consumed = vec![false; links.len()];
    for index in 0..links.len() {
        if consumed[index] {
            continue;
        }
        let link = &links[index];
        let mut annotations = Vec::new();
        let mut cursor = link.span.end;
        loop {
            let next = cursor
                + source[cursor..]
                    .find(|c: char| c != ' ' && c != '\t')
                    .unwrap_or(source.len() - cursor);
            let Some(follower) = links.iter().enumerate().skip(index + 1).find(|(_, other)| {
                other.span.start == next
                    && matches!(
                        other.kind,
                        ArchiveLinkKind::Link | ArchiveLinkKind::HtmlLink
                    )
            }) else {
                break;
            };
            let Some(snapshot) = parse_snapshot_url(&follower.1.url) else {
                break;
            };
            consumed[follower.0] = true;
            annotations.push(ExistingAnnotation {
                span: follower.1.span.clone(),
                snapshot,
            });
            cursor = follower.1.span.end;
        }
        let line_number = line_index.line(link.span.start);
        if is_archive_url(&link.url) {
            skipped.push(ArchiveSkip {
                url: link.url.clone(),
                line: line_number,
                reason: ArchiveSkipReason::ArchiveUrl,
                rule: None,
            });
            continue;
        }
        if let Some(rule) = profile.rejects(&link.url) {
            skipped.push(ArchiveSkip {
                url: link.url.clone(),
                line: line_number,
                reason: ArchiveSkipReason::Excluded,
                rule: Some(rule.to_string()),
            });
            continue;
        }
        candidates.push(ArchiveCandidate {
            kind: link.kind,
            url: link.url.clone(),
            line: line_number,
            span: link.span.clone(),
            url_span: link.url_span.clone(),
            property: None,
            property_list: false,
            annotations,
        });
    }

    let frontmatter = (!metadata.is_empty())
        .then(|| yaml_serde::from_str::<yaml_serde::Mapping>(&metadata).ok())
        .flatten();
    let mut property_candidates = Vec::new();
    if profile.properties {
        if let Some(mapping) = &frontmatter {
            for (key, value) in mapping {
                let Some(key) = key.as_str() else { continue };
                if key.to_ascii_lowercase().starts_with("archive_")
                    || key == profile.frontmatter_key
                {
                    continue;
                }
                let urls = property_urls(value);
                if urls.is_empty() {
                    continue;
                }
                let line = property_line(source, key);
                let annotations = mapping_strings(mapping, &format!("archive_{key}"))
                    .into_iter()
                    .filter_map(|value| parse_snapshot_url(&value))
                    .map(|snapshot| ExistingAnnotation {
                        span: 0..0,
                        snapshot,
                    })
                    .collect::<Vec<_>>();
                let list = value.is_sequence() || urls.len() > 1;
                for url in urls {
                    let skip = |reason, rule: Option<&str>| ArchiveSkip {
                        url: url.clone(),
                        line,
                        reason,
                        rule: rule.map(str::to_string),
                    };
                    if is_archive_url(&url) {
                        skipped.push(skip(ArchiveSkipReason::ArchiveUrl, None));
                    } else if let Some(rule) = profile.rejects(&url) {
                        skipped.push(skip(ArchiveSkipReason::Excluded, Some(rule)));
                    } else {
                        property_candidates.push(ArchiveCandidate {
                            kind: ArchiveLinkKind::Property,
                            url,
                            line,
                            span: 0..0,
                            url_span: None,
                            property: Some(key.to_string()),
                            property_list: list,
                            annotations: annotations.clone(),
                        });
                    }
                }
            }
        }
    }
    property_candidates.extend(candidates);
    skipped.sort_by_key(|skip| skip.line);
    ArchiveScan {
        candidates: property_candidates,
        skipped,
        frontmatter,
    }
}

/// The bytes of an inline link's destination, when the source spells it
/// exactly as parsed.
fn inline_destination(source: &str, range: &Range<usize>, url: &str) -> Option<Range<usize>> {
    let text = &source[range.clone()];
    let open = text.rfind("](")? + 2;
    let rest = &text[open..];
    let skipped = rest.len() - rest.trim_start().len();
    let mut start = open + skipped;
    if text[start..].starts_with('<') {
        start += 1;
    }
    text[start..]
        .starts_with(url)
        .then(|| range.start + start..range.start + start + url.len())
}

fn closing_anchor(source: &str, from: usize) -> Option<usize> {
    let window_end = (from + 2000).min(source.len());
    let window_end = (0..=window_end)
        .rev()
        .find(|at| source.is_char_boundary(*at))
        .unwrap_or(from);
    let window = &source[from..window_end];
    let lower = window.to_ascii_lowercase();
    let close = lower.find("</a>")?;
    (!window[..close].contains("\n\n")).then_some(from + close + 4)
}

fn decode_attribute(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn property_urls(value: &yaml_serde::Value) -> Vec<String> {
    let strings: Vec<&str> = match value {
        yaml_serde::Value::String(text) => vec![text.as_str()],
        yaml_serde::Value::Sequence(items) => {
            items.iter().filter_map(yaml_serde::Value::as_str).collect()
        }
        _ => Vec::new(),
    };
    let mut urls = Vec::new();
    for text in strings {
        let trimmed = text.trim();
        if is_web_url(trimmed) && !trimmed.contains(char::is_whitespace) {
            urls.push(trimmed.to_string());
        } else {
            urls.extend(
                MARKDOWN_DESTINATION
                    .captures_iter(text)
                    .map(|captures| captures[1].to_string()),
            );
        }
    }
    urls
}

fn mapping_strings(mapping: &yaml_serde::Mapping, key: &str) -> Vec<String> {
    match mapping.get(key) {
        Some(yaml_serde::Value::String(text)) => vec![text.clone()],
        Some(yaml_serde::Value::Sequence(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

fn property_line(source: &str, key: &str) -> usize {
    source
        .lines()
        .position(|line| {
            line.strip_prefix(key)
                .or_else(|| {
                    line.strip_prefix('"')
                        .and_then(|rest| rest.strip_prefix(key))
                        .and_then(|rest| rest.strip_prefix('"'))
                })
                .is_some_and(|rest| rest.trim_start().starts_with(':'))
        })
        .map_or(1, |index| index + 1)
}

/// The string values of frontmatter key `key` (one string or a list).
#[must_use]
pub fn frontmatter_snapshots(frontmatter: Option<&yaml_serde::Mapping>, key: &str) -> Vec<String> {
    frontmatter.map_or_else(Vec::new, |mapping| mapping_strings(mapping, key))
}

/// The annotation that records `snapshot_url` after a link of `kind`, with
/// the leading space it is inserted with: an `<a>` element after HTML, else
/// a Markdown link.
#[must_use]
pub fn annotation_text(kind: ArchiveLinkKind, snapshot_url: &str, text: &str) -> String {
    if kind.is_html() {
        let href = snapshot_url.replace('&', "&amp;").replace('"', "&quot;");
        let text = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        format!(" <a href=\"{href}\">{text}</a>")
    } else {
        let mut label = String::with_capacity(text.len());
        for character in text.chars() {
            if matches!(character, '[' | ']' | '\\') {
                label.push('\\');
            }
            label.push(character);
        }
        format!(" [{label}]({})", link_destination(snapshot_url))
    }
}

/// `url` as a Markdown link destination: as written when it can be, else in
/// angle brackets.
#[must_use]
pub fn markdown_destination(url: &str) -> String {
    link_destination(url)
}

/// Apply replacements to `source`; each is `(span, expected, replacement)`
/// and an empty span inserts. Spans must not overlap.
///
/// # Errors
///
/// Fails when a span no longer holds the expected text.
pub fn apply_archive_edits(
    source: &str,
    edits: &[(Range<usize>, &str, String)],
) -> Result<String, String> {
    crate::link_titles::apply_link_title_edits(source, edits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(source: &str) -> ArchiveScan {
        find_archive_candidates(
            source,
            &ArchiveProfile {
                images: true,
                properties: true,
                ..ArchiveProfile::default()
            },
        )
    }

    fn urls(scan: &ArchiveScan) -> Vec<(ArchiveLinkKind, &str)> {
        scan.candidates
            .iter()
            .map(|candidate| (candidate.kind, candidate.url.as_str()))
            .collect()
    }

    #[test]
    fn finds_every_link_form_in_order() {
        let source = "---\nsource: https://prop.example/a\ntags: [x]\n---\n\
            See [one](https://a.example/1) and <https://b.example/2>.\n\
            Bare https://c.example/3, then ![img](https://d.example/i.png).\n\
            <a href=\"https://e.example/5?a=1&amp;b=2\">five</a> and <img src='https://f.example/6.png'>\n\
            [ref][r] and `https://code.example` and mailto:x@y.z\n\n\
            [r]: https://g.example/7\n";
        let scan = scan(source);
        assert_eq!(
            urls(&scan),
            vec![
                (ArchiveLinkKind::Property, "https://prop.example/a"),
                (ArchiveLinkKind::Link, "https://a.example/1"),
                (ArchiveLinkKind::Autolink, "https://b.example/2"),
                (ArchiveLinkKind::BareUrl, "https://c.example/3"),
                (ArchiveLinkKind::Image, "https://d.example/i.png"),
                (ArchiveLinkKind::HtmlLink, "https://e.example/5?a=1&b=2"),
                (ArchiveLinkKind::HtmlImage, "https://f.example/6.png"),
                (ArchiveLinkKind::ReferenceLink, "https://g.example/7"),
            ]
        );
        let link = &scan.candidates[1];
        assert_eq!(&source[link.span.clone()], "[one](https://a.example/1)");
        assert_eq!(
            &source[link.url_span.clone().unwrap()],
            "https://a.example/1"
        );
        let html = &scan.candidates[5];
        assert!(source[html.span.clone()].ends_with("five</a>"));
        assert_eq!(html.url_span, None, "escaped attribute is not swapped");
        assert_eq!(scan.candidates[7].url_span, None);
        assert_eq!(scan.candidates[0].property.as_deref(), Some("source"));
        assert_eq!(scan.candidates[0].line, 2);
    }

    #[test]
    fn detects_adjacent_annotations() {
        let source = "A [x](https://a.example/p) [(Archived on 2024-01-02)](https://web.archive.org/web/20240102030405/https://a.example/p) <a href=\"https://archive.ph/20240101000000/https://a.example/p\">a</a>\n\
            B https://b.example [(Archived)](https://web.archive.org/web/20240102030405/https://other.example)\n\
            C [y](https://c.example)\n[(Archived)](https://web.archive.org/web/2024/https://c.example)\n";
        let scan = scan(source);
        assert_eq!(scan.candidates.len(), 3);
        assert_eq!(scan.candidates[0].annotations.len(), 2);
        assert_eq!(
            scan.candidates[0].annotations[1].snapshot.provider,
            Some(super::super::ArchiveProviderId::ArchiveToday)
        );
        assert_eq!(scan.candidates[1].annotations.len(), 1);
        assert!(
            scan.candidates[2].annotations.is_empty(),
            "next line is not adjacent"
        );
        // The archive link on its own line is reported, not archived.
        assert_eq!(scan.skipped.len(), 1);
        assert_eq!(scan.skipped[0].reason, ArchiveSkipReason::ArchiveUrl);
    }

    #[test]
    fn skips_code_comments_fields_and_excluded() {
        let source = "```\nhttps://code.example\n```\n%% https://comment.example %%\n\
            source:: https://field.example\n$https://math.example$\n[x](https://skip.example/a)\n\
            [y](https://web.archive.org/web/2024/https://z.example)\n";
        let profile = ArchiveProfile {
            exclude_domains: vec!["skip.example".into()],
            ..ArchiveProfile::default()
        };
        let scan = find_archive_candidates(source, &profile);
        assert!(scan.candidates.is_empty(), "{:?}", scan.candidates);
        let reasons = scan
            .skipped
            .iter()
            .map(|skip| skip.reason)
            .collect::<Vec<_>>();
        assert_eq!(
            reasons,
            vec![
                ArchiveSkipReason::InlineField,
                ArchiveSkipReason::Excluded,
                ArchiveSkipReason::ArchiveUrl
            ]
        );
        assert_eq!(scan.skipped[1].rule.as_deref(), Some("exclude_domains"));
    }

    #[test]
    fn respects_bare_url_and_image_switches() {
        let source =
            "https://a.example ![i](https://b.example/i.png) <img src=\"https://c.example\">\n";
        let scan = find_archive_candidates(
            source,
            &ArchiveProfile {
                bare_urls: false,
                ..ArchiveProfile::default()
            },
        );
        assert!(scan.candidates.is_empty());
    }

    #[test]
    fn property_lists_and_existing_archives() {
        let source = "---\nlinks:\n  - https://a.example\n  - \"[b](https://b.example)\"\narchive_links:\n  - https://web.archive.org/web/20240102030405/https://a.example\nnote: plain text\n---\nbody\n";
        let scan = scan(source);
        assert_eq!(scan.candidates.len(), 2);
        assert!(scan
            .candidates
            .iter()
            .all(|candidate| candidate.property_list));
        assert_eq!(scan.candidates[0].annotations.len(), 1);
        assert_eq!(scan.candidates[1].url, "https://b.example");
    }

    #[test]
    fn renders_annotations() {
        assert_eq!(
            annotation_text(
                ArchiveLinkKind::Link,
                "https://web.archive.org/web/1/https://a.example/x_(y)",
                "(Archived [x])"
            ),
            " [(Archived \\[x\\])](https://web.archive.org/web/1/https://a.example/x_(y))"
        );
        assert_eq!(
            annotation_text(ArchiveLinkKind::HtmlLink, "https://a/?x=1&y=\"2\"", "a<b"),
            " <a href=\"https://a/?x=1&amp;y=&quot;2&quot;\">a&lt;b</a>"
        );
    }
}
