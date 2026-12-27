//! Link-title enrichment: the links in a note that lack a title, and the
//! titled links that replace them.
//!
//! This module only reads and rewrites Markdown; fetching titles is the
//! caller's (`vulcan-app` over [`crate::web::fetch_page_title`]). Planning
//! is deterministic: candidates come in source order with the byte span
//! they replace, and only that span changes, so URL spelling, link
//! destinations and titles, reference definitions, and everything around a
//! link stay as written.
//!
//! The persisted output matches what Auto Link Title writes, `[Title](url)`
//! with Markdown punctuation in the title escaped, so the policy is shared
//! with that plugin rather than imitated from its editor behavior.

use crate::parser::comment_scanner::scan_comment_regions;
use crate::parser::parser_options;
use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// `[link_titles]`: which links `vulcan refactor link-titles` fills in and
/// how it fetches their titles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkTitlesConfig {
    /// URLs never fetched or rewritten: a host (which also covers its
    /// subdomains) or, for an entry containing `://`, a URL prefix.
    pub exclude: Vec<String>,
    /// Titles longer than this many characters are cut and end in `...`;
    /// 0 keeps them whole.
    pub max_length: usize,
    /// Turn bare `https://` URLs in text into titled links.
    pub bare_urls: bool,
    /// Turn `<https://...>` autolinks into titled links too. Off by
    /// default: an autolink is usually written that way on purpose.
    pub autolinks: bool,
    /// Title requests in flight at once.
    pub concurrency: usize,
    /// Seconds one request may take.
    pub timeout_seconds: u64,
    /// Further attempts after a timeout, connection error, HTTP 429, or
    /// server error.
    pub retries: usize,
}

impl Default for LinkTitlesConfig {
    fn default() -> Self {
        Self {
            exclude: Vec::new(),
            max_length: 0,
            bare_urls: true,
            autolinks: false,
            concurrency: 4,
            timeout_seconds: 10,
            retries: 1,
        }
    }
}

impl LinkTitlesConfig {
    /// # Errors
    ///
    /// Returns a message naming the first out-of-range setting.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=32).contains(&self.concurrency) {
            return Err("link_titles.concurrency must be between 1 and 32".to_string());
        }
        if !(1..=300).contains(&self.timeout_seconds) {
            return Err("link_titles.timeout_seconds must be between 1 and 300".to_string());
        }
        if self.retries > 5 {
            return Err("link_titles.retries must be at most 5".to_string());
        }
        if let Some(entry) = self.exclude.iter().find(|entry| entry.trim().is_empty()) {
            return Err(format!(
                "link_titles.exclude entries must not be empty (found `{entry}`)"
            ));
        }
        Ok(())
    }

    /// Whether `url` is excluded by [`LinkTitlesConfig::exclude`].
    #[must_use]
    pub fn excludes(&self, url: &str) -> bool {
        let host = url_host(url);
        self.exclude.iter().any(|entry| {
            let entry = entry.trim();
            if entry.contains("://") {
                url.len() >= entry.len()
                    && url.is_char_boundary(entry.len())
                    && url[..entry.len()].eq_ignore_ascii_case(entry)
            } else {
                let entry = entry
                    .trim_start_matches("*.")
                    .trim_start_matches('.')
                    .to_ascii_lowercase();
                host.as_deref().is_some_and(|host| {
                    host == entry
                        || host
                            .strip_suffix(entry.as_str())
                            .is_some_and(|prefix| prefix.ends_with('.'))
                })
            }
        })
    }
}

/// The lowercased host of an `http(s)` URL, without user info or port.
fn url_host(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next()?
    } else {
        host_port.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// What kind of link a candidate is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTitleKind {
    /// A bare URL in text: `https://example.com`.
    BareUrl,
    /// An autolink: `<https://example.com>`.
    Autolink,
    /// A link with an empty label: `[](https://example.com)` or `[][ref]`.
    EmptyLabel,
    /// A link whose label is its own URL:
    /// `[https://example.com](https://example.com)`.
    UrlLabel,
    /// A link whose label is still the placeholder Auto Link Title writes
    /// while it fetches (`[Fetching Title#a1b2](url)`), left behind when
    /// Obsidian closed mid-fetch.
    Placeholder,
    /// A link with authored text, replaced only with `overwrite`.
    Labeled,
}

/// One link to give a title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkTitleCandidate {
    pub kind: LinkTitleKind,
    /// The destination as written.
    pub url: String,
    /// 1-based line of the link.
    pub line: usize,
    /// The bytes the titled text replaces: the whole URL or autolink, or a
    /// link's bracketed label.
    pub span: Range<usize>,
    /// The source text of `span`.
    pub text: String,
}

/// Why a link that looks like a candidate was left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTitleSkipReason {
    /// The URL matches `[link_titles].exclude`.
    Excluded,
    /// A collapsed or shortcut reference (`[label][]`, `[label]`): its
    /// label names the reference definition, so replacing it would break
    /// the link.
    ReferenceLabel,
    /// A label holding an image: replacing it would drop the image.
    ImageLabel,
    /// A bare URL that is the value of a Dataview inline field (`key::`),
    /// which would change the field's value.
    InlineField,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkTitleSkip {
    pub url: String,
    pub line: usize,
    pub reason: LinkTitleSkipReason,
}

/// Which links [`find_link_title_candidates`] selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinkTitleSelection {
    pub bare_urls: bool,
    pub autolinks: bool,
    /// Also select links with authored labels.
    pub overwrite: bool,
}

impl LinkTitleSelection {
    #[must_use]
    pub fn from_config(config: &LinkTitlesConfig) -> Self {
        Self {
            bare_urls: config.bare_urls,
            autolinks: config.autolinks,
            overwrite: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkTitleScan {
    pub candidates: Vec<LinkTitleCandidate>,
    pub skipped: Vec<LinkTitleSkip>,
}

/// The links in `source` that `selection` asks to title, in source order.
///
/// Only `http` and `https` destinations count. Code spans and blocks, math,
/// HTML, frontmatter, `%%` comments, images, wikilinks, reference
/// definitions, and text inside other links are never touched. A bare URL
/// ends at whitespace or `<`, minus trailing punctuation and an unbalanced
/// closing parenthesis or bracket, as GitHub's extended autolinks do; `www.` hosts
/// without a scheme are not URLs here.
#[must_use]
pub fn find_link_title_candidates(
    source: &str,
    selection: LinkTitleSelection,
    config: &LinkTitlesConfig,
) -> LinkTitleScan {
    let options = parser_options();
    let parser = Parser::new_ext(source, options);
    let mut protected: Vec<Range<usize>> = parser
        .reference_definitions()
        .iter()
        .map(|(_, definition)| definition.span.clone())
        .collect();
    protected.extend(scan_comment_regions(source, options));
    let line_index = LineIndex::new(source);
    let mut scan = LinkTitleScan::default();
    let mut links: Vec<OpenLink> = Vec::new();
    let mut found: Vec<LinkTitleCandidate> = Vec::new();

    for (event, range) in parser.into_offset_iter() {
        if !matches!(event, Event::End(TagEnd::Link)) {
            if let Some(link) = links.last_mut() {
                link.label_end = Some(link.label_end.unwrap_or(range.end).max(range.end));
            }
        }
        match event {
            Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Html(_)
            | Event::InlineHtml(_) => protected.push(range),
            Event::Start(
                Tag::CodeBlock(_) | Tag::MetadataBlock(_) | Tag::HtmlBlock | Tag::Image { .. },
            ) => {
                protected.push(range);
                if let Some(link) = links.last_mut() {
                    link.has_image = true;
                }
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                ..
            }) => {
                protected.push(range.clone());
                links.push(OpenLink {
                    link_type,
                    url: dest_url.to_string(),
                    range,
                    label_end: None,
                    has_image: false,
                });
            }
            Event::End(TagEnd::Link) => {
                if let Some(link) = links.pop() {
                    if links.is_empty() {
                        if let Some(candidate) =
                            link_candidate(source, &link, selection, &line_index, &mut scan)
                        {
                            found.push(candidate);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if selection.bare_urls {
        found.extend(bare_url_candidates(
            source,
            &protected,
            &line_index,
            &mut scan,
        ));
    }

    found.sort_by_key(|candidate| candidate.span.start);
    for candidate in found {
        if config.excludes(&candidate.url) {
            scan.skipped.push(LinkTitleSkip {
                url: candidate.url,
                line: candidate.line,
                reason: LinkTitleSkipReason::Excluded,
            });
        } else {
            scan.candidates.push(candidate);
        }
    }
    scan.skipped.sort_by_key(|skip| skip.line);
    scan
}

/// The bare URLs outside `protected` ranges; inline field values go to
/// `scan.skipped`.
fn bare_url_candidates(
    source: &str,
    protected: &[Range<usize>],
    line_index: &LineIndex,
    scan: &mut LinkTitleScan,
) -> Vec<LinkTitleCandidate> {
    let mut found = Vec::new();
    for span in bare_urls(source) {
        if protected
            .iter()
            .any(|range| range.start < span.end && span.start < range.end)
        {
            continue;
        }
        let line = line_index.line(span.start);
        let url = source[span.clone()].to_string();
        if is_inline_field_value(source, span.start) {
            scan.skipped.push(LinkTitleSkip {
                url,
                line,
                reason: LinkTitleSkipReason::InlineField,
            });
            continue;
        }
        found.push(LinkTitleCandidate {
            kind: LinkTitleKind::BareUrl,
            text: url.clone(),
            url,
            line,
            span,
        });
    }
    found
}

struct OpenLink {
    link_type: LinkType,
    url: String,
    range: Range<usize>,
    /// Where the last event inside the label ended.
    label_end: Option<usize>,
    has_image: bool,
}

fn is_web_url(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn link_candidate(
    source: &str,
    link: &OpenLink,
    selection: LinkTitleSelection,
    line_index: &LineIndex,
    scan: &mut LinkTitleScan,
) -> Option<LinkTitleCandidate> {
    if !is_web_url(&link.url) {
        return None;
    }
    let line_number = line_index.line(link.range.start);
    let candidate = |kind, span: Range<usize>| LinkTitleCandidate {
        kind,
        url: link.url.clone(),
        line: line_number,
        text: source[span.clone()].to_string(),
        span,
    };
    match link.link_type {
        LinkType::Autolink => selection
            .autolinks
            .then(|| candidate(LinkTitleKind::Autolink, link.range.clone())),
        LinkType::Inline | LinkType::Reference => {
            let label_start = link.range.start;
            let label_end = link.label_end.unwrap_or(label_start + 1);
            if !source[label_start..].starts_with('[')
                || source.as_bytes().get(label_end) != Some(&b']')
            {
                return None;
            }
            let label_span = label_start..label_end + 1;
            let label = &source[label_start + 1..label_end];
            let kind = if label.trim().is_empty() {
                LinkTitleKind::EmptyLabel
            } else if label.trim() == link.url {
                LinkTitleKind::UrlLabel
            } else if crate::doctor::is_link_title_placeholder(label) {
                LinkTitleKind::Placeholder
            } else {
                LinkTitleKind::Labeled
            };
            if kind == LinkTitleKind::Labeled && !selection.overwrite {
                return None;
            }
            if link.has_image {
                scan.skipped.push(LinkTitleSkip {
                    url: link.url.clone(),
                    line: line_number,
                    reason: LinkTitleSkipReason::ImageLabel,
                });
                return None;
            }
            Some(candidate(kind, label_span))
        }
        LinkType::Collapsed | LinkType::Shortcut if selection.overwrite => {
            scan.skipped.push(LinkTitleSkip {
                url: link.url.clone(),
                line: line_number,
                reason: LinkTitleSkipReason::ReferenceLabel,
            });
            None
        }
        _ => None,
    }
}

/// Bare `http(s)://` URLs, trimmed as GitHub trims extended autolinks.
pub(crate) fn bare_urls(source: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let mut from = 0;
    while let Some(found) = source[from..].find("://") {
        let colon = from + found;
        from = colon + 3;
        let scheme_start = source[..colon]
            .rfind(|c: char| !c.is_ascii_alphabetic())
            .map_or(0, |at| at + 1);
        let scheme = &source[scheme_start..colon];
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            continue;
        }
        // A scheme glued to a preceding word (`xhttps://`) is not a URL
        // start; GitHub requires a boundary.
        if source[..scheme_start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let mut end = source[colon..]
            .find(|c: char| c.is_whitespace() || c == '<')
            .map_or(source.len(), |at| colon + at);
        loop {
            let tail = &source[colon + 3..end];
            let Some(last) = tail.chars().next_back() else {
                break;
            };
            let trim = match last {
                '?' | '!' | '.' | ',' | ':' | '*' | '_' | '~' | '\'' | '"' | ';' => true,
                ')' => tail.matches(')').count() > tail.matches('(').count(),
                ']' => tail.matches(']').count() > tail.matches('[').count(),
                _ => false,
            };
            if !trim {
                break;
            }
            end -= last.len_utf8();
        }
        // A host is required.
        if end > colon + 3 {
            spans.push(scheme_start..end);
        }
        from = from.max(end);
    }
    spans
}

/// Whether the text before `at` on its line makes the URL a Dataview inline
/// field value: `key:: url` at the line start (after a list marker or task
/// box) or inside `[key:: url]` / `(key:: url)`.
pub(crate) fn is_inline_field_value(source: &str, at: usize) -> bool {
    let line_start = source[..at].rfind('\n').map_or(0, |index| index + 1);
    let before = &source[line_start..at];
    let Some(separator) = before.rfind("::") else {
        return false;
    };
    let key = &before[..separator];
    let key = key
        .rfind(['[', '('])
        .map_or(key, |open| &key[open + 1..])
        .trim();
    let key = key
        .trim_start_matches(['-', '*', '+', '>', ' '])
        .trim_start_matches("[ ]")
        .trim_start_matches("[x]")
        .trim();
    !key.is_empty() && !key.contains("](") && before[separator + 2..].trim().is_empty()
}

pub(crate) struct LineIndex(Vec<usize>);

impl LineIndex {
    pub(crate) fn new(source: &str) -> Self {
        Self(
            std::iter::once(0)
                .chain(source.match_indices('\n').map(|(index, _)| index + 1))
                .collect(),
        )
    }

    pub(crate) fn line(&self, offset: usize) -> usize {
        self.0.partition_point(|start| *start <= offset)
    }
}

/// Cut a title longer than `max_length` characters to that many and add
/// `...`, as Auto Link Title does (a title at most two characters over the
/// limit stays whole, since cutting it would not shorten it). The cut
/// happens before escaping, so it never splits an escape. 0 means no limit.
#[must_use]
pub fn shorten_title(title: &str, max_length: usize) -> String {
    if max_length == 0 || title.chars().count() < max_length + 3 {
        return title.to_string();
    }
    let cut: String = title.chars().take(max_length).collect();
    format!("{}...", cut.trim_end())
}

/// Escape a title for use as link text: the characters Auto Link Title
/// escapes (backslash, brackets, `*`, `_`, backtick, `~`, `<`, `>`, and
/// `|`, so a title in a table cell keeps the table intact) plus `$`, which
/// would open inline math, and a `#` that would start a tag.
#[must_use]
pub fn escape_link_text(title: &str) -> String {
    let mut escaped = String::with_capacity(title.len());
    let mut previous: Option<char> = None;
    for character in title.chars() {
        let escape = match character {
            '\\' | '[' | ']' | '*' | '_' | '`' | '~' | '<' | '>' | '|' | '$' => true,
            '#' => previous.is_none_or(char::is_whitespace),
            _ => false,
        };
        if escape {
            escaped.push('\\');
        }
        escaped.push(character);
        previous = Some(character);
    }
    escaped
}

/// The text replacing `candidate.span` once its title is known.
#[must_use]
pub fn titled_link_text(candidate: &LinkTitleCandidate, title: &str, max_length: usize) -> String {
    let label = escape_link_text(&shorten_title(title, max_length));
    match candidate.kind {
        LinkTitleKind::BareUrl | LinkTitleKind::Autolink => {
            format!("[{label}]({})", link_destination(&candidate.url))
        }
        LinkTitleKind::EmptyLabel
        | LinkTitleKind::UrlLabel
        | LinkTitleKind::Placeholder
        | LinkTitleKind::Labeled => {
            format!("[{label}]")
        }
    }
}

/// A URL as an inline link destination: as written, or in angle brackets
/// when it holds characters a bare destination cannot (unbalanced
/// parentheses, spaces, control characters).
pub(crate) fn link_destination(url: &str) -> String {
    let mut depth = 0_i32;
    let mut balanced = true;
    for character in url.chars() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    balanced = false;
                }
            }
            _ => {}
        }
    }
    if balanced && depth == 0 && !url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        url.to_string()
    } else {
        format!("<{}>", url.replace('<', "%3C").replace('>', "%3E"))
    }
}

/// Apply replacements to `source`. Each is `(span, expected, replacement)`;
/// spans must not overlap.
///
/// # Errors
///
/// Fails without changing anything when a span is out of range or its text
/// no longer reads `expected`, so a note edited since planning is never
/// patched at stale offsets.
pub fn apply_link_title_edits(
    source: &str,
    edits: &[(Range<usize>, &str, String)],
) -> Result<String, String> {
    let mut ordered: Vec<&(Range<usize>, &str, String)> = edits.iter().collect();
    ordered.sort_by_key(|(span, ..)| span.start);
    let mut output = String::with_capacity(source.len());
    let mut cursor = 0;
    for (span, expected, replacement) in ordered {
        if span.start < cursor || source.get(span.clone()) != Some(*expected) {
            return Err(format!(
                "the text at bytes {}..{} is no longer `{expected}`",
                span.start, span.end
            ));
        }
        output.push_str(&source[cursor..span.start]);
        output.push_str(replacement);
        cursor = span.end;
    }
    output.push_str(&source[cursor..]);
    Ok(output)
}

/// A URL reduced for request deduplication: scheme and host lowercased,
/// the default port and the fragment dropped. The path and query stay as
/// written, since servers may treat their case and order as meaningful.
#[must_use]
pub fn normalize_url_for_fetch(url: &str) -> String {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let Some((scheme, rest)) = without_fragment.split_once("://") else {
        return without_fragment.to_string();
    };
    let scheme = scheme.to_ascii_lowercase();
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let mut authority = authority.to_ascii_lowercase();
    let default_port = if scheme == "https" { ":443" } else { ":80" };
    if let Some(stripped) = authority.strip_suffix(default_port) {
        authority = stripped.to_string();
    }
    let tail = if tail.is_empty() { "/" } else { tail };
    format!("{scheme}://{authority}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(source: &str, selection: LinkTitleSelection) -> LinkTitleScan {
        find_link_title_candidates(source, selection, &LinkTitlesConfig::default())
    }

    fn default_selection() -> LinkTitleSelection {
        LinkTitleSelection::from_config(&LinkTitlesConfig::default())
    }

    fn kinds_and_texts(scan: &LinkTitleScan) -> Vec<(LinkTitleKind, &str)> {
        scan.candidates
            .iter()
            .map(|candidate| (candidate.kind, candidate.text.as_str()))
            .collect()
    }

    #[test]
    fn finds_bare_urls_empty_labels_and_url_labels_in_order() {
        let source = "See https://a.example/x. Also [](https://b.example \"t\") and\n[https://c.example](https://c.example), [kept](https://d.example).\n";
        let found = scan(source, default_selection());
        assert_eq!(
            kinds_and_texts(&found),
            vec![
                (LinkTitleKind::BareUrl, "https://a.example/x"),
                (LinkTitleKind::EmptyLabel, "[]"),
                (LinkTitleKind::UrlLabel, "[https://c.example]"),
            ]
        );
        assert_eq!(found.candidates[2].line, 2);
    }

    #[test]
    fn auto_link_title_placeholders_count_as_missing_titles() {
        let source =
            "[Fetching Title#a1b2](https://a.example) [Fetching Title#](https://b.example)\n";
        let found = scan(source, default_selection());
        assert_eq!(
            kinds_and_texts(&found),
            vec![(LinkTitleKind::Placeholder, "[Fetching Title#a1b2]")]
        );
    }

    #[test]
    fn skips_code_math_html_comments_images_wikilinks_frontmatter_and_definitions() {
        let source = "---\nsource: https://front.example\n---\n`https://code.example` $https://math.example$\n\n```\nhttps://block.example\n```\n\n<a href=\"https://html.example\">x</a> %% https://comment.example %%\n![](https://image.example) [[https://wiki.example]]\n\n[ref]: https://definition.example\n\n[see https://inner.example](https://outer.example)\n";
        let found = scan(source, default_selection());
        assert!(found.candidates.is_empty(), "{:?}", found.candidates);
    }

    #[test]
    fn autolinks_only_when_selected_and_unsupported_schemes_never() {
        let source = "<https://auto.example> [](mailto:a@example.com) [](ftp://x.example) <ftp://y.example>\n";
        assert!(scan(source, default_selection()).candidates.is_empty());
        let found = scan(
            source,
            LinkTitleSelection {
                autolinks: true,
                ..default_selection()
            },
        );
        assert_eq!(
            kinds_and_texts(&found),
            vec![(LinkTitleKind::Autolink, "<https://auto.example>")]
        );
    }

    #[test]
    fn overwrite_selects_labels_but_not_reference_names_or_images() {
        let source = "[Old](https://a.example) [Ref text][r] [r][] [r] [![img](i.png)](https://b.example)\n\n[r]: https://ref.example\n";
        assert!(scan(source, default_selection()).candidates.is_empty());
        let found = scan(
            source,
            LinkTitleSelection {
                overwrite: true,
                ..default_selection()
            },
        );
        assert_eq!(
            kinds_and_texts(&found),
            vec![
                (LinkTitleKind::Labeled, "[Old]"),
                (LinkTitleKind::Labeled, "[Ref text]"),
            ]
        );
        assert_eq!(found.candidates[1].url, "https://ref.example");
        let reasons: Vec<_> = found.skipped.iter().map(|skip| skip.reason).collect();
        assert_eq!(
            reasons,
            vec![
                LinkTitleSkipReason::ReferenceLabel,
                LinkTitleSkipReason::ReferenceLabel,
                LinkTitleSkipReason::ImageLabel,
            ]
        );
    }

    #[test]
    fn bare_urls_trim_trailing_punctuation_and_unbalanced_parentheses() {
        let source = "(https://a.example/x) https://b.example/wiki/Foo_(bar), \"https://c.example/?q=1\". xhttps://d.example https://\n";
        let found = scan(source, default_selection());
        let urls: Vec<_> = found.candidates.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://a.example/x",
                "https://b.example/wiki/Foo_(bar)",
                "https://c.example/?q=1",
            ]
        );
    }

    #[test]
    fn inline_field_values_and_excluded_hosts_are_reported_as_skipped() {
        let source = "source:: https://field.example\n- [x] task [link:: https://bracket.example]\nhttps://www.tiktok.com/x https://tiktok.com.evil.example https://kept.example\nhttps://docs.example/private/a\n";
        let config = LinkTitlesConfig {
            exclude: vec![
                "tiktok.com".to_string(),
                "https://docs.example/private/".to_string(),
            ],
            ..LinkTitlesConfig::default()
        };
        let found = find_link_title_candidates(source, default_selection(), &config);
        let urls: Vec<_> = found.candidates.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(
            urls,
            vec!["https://tiktok.com.evil.example", "https://kept.example"]
        );
        let skipped: Vec<_> = found
            .skipped
            .iter()
            .map(|skip| (skip.url.as_str(), skip.reason))
            .collect();
        assert_eq!(
            skipped,
            vec![
                ("https://field.example", LinkTitleSkipReason::InlineField),
                ("https://bracket.example", LinkTitleSkipReason::InlineField),
                ("https://www.tiktok.com/x", LinkTitleSkipReason::Excluded),
                (
                    "https://docs.example/private/a",
                    LinkTitleSkipReason::Excluded
                ),
            ]
        );
    }

    #[test]
    fn bare_urls_can_be_turned_off() {
        let found = scan(
            "https://a.example [](https://b.example)",
            LinkTitleSelection {
                bare_urls: false,
                ..default_selection()
            },
        );
        assert_eq!(
            kinds_and_texts(&found),
            vec![(LinkTitleKind::EmptyLabel, "[]")]
        );
    }

    #[test]
    fn titles_are_escaped_and_shortened_like_auto_link_title() {
        assert_eq!(
            escape_link_text(r"a*b_c [d] `e` ~f <g> h|i \j $5 #tag C#"),
            r"a\*b\_c \[d\] \`e\` \~f \<g\> h\|i \\j \$5 \#tag C#"
        );
        assert_eq!(shorten_title("abcdefghij", 0), "abcdefghij");
        assert_eq!(shorten_title("abcdefghij", 8), "abcdefghij");
        assert_eq!(shorten_title("abcdefghijk", 8), "abcdefgh...");
        assert_eq!(shorten_title("Grüße aus Köln", 5), "Grüße...");
        assert_eq!(shorten_title("ab cdefghijk", 3), "ab...");
    }

    #[test]
    fn titled_text_keeps_destinations_and_labels_in_place() {
        let source = "x https://a.example/p_(q y [](https://b.example \"T\") [][r]\n\n[r]: https://r.example\n";
        let found = scan(source, default_selection());
        let edits: Vec<_> = found
            .candidates
            .iter()
            .map(|candidate| {
                (
                    candidate.span.clone(),
                    candidate.text.as_str(),
                    titled_link_text(candidate, "Tï*tle", 0),
                )
            })
            .collect();
        let updated = apply_link_title_edits(source, &edits).expect("edits apply");
        assert_eq!(
            updated,
            "x [Tï\\*tle](<https://a.example/p_(q>) y [Tï\\*tle](https://b.example \"T\") [Tï\\*tle][r]\n\n[r]: https://r.example\n"
        );
    }

    #[test]
    fn labels_with_code_or_emphasis_are_found_whole() {
        let source =
            "[`code` and *em*](https://a.example) [https://b.example](https://b.example)\n";
        let found = scan(
            source,
            LinkTitleSelection {
                overwrite: true,
                ..default_selection()
            },
        );
        assert_eq!(
            kinds_and_texts(&found),
            vec![
                (LinkTitleKind::Labeled, "[`code` and *em*]"),
                (LinkTitleKind::UrlLabel, "[https://b.example]"),
            ]
        );
    }

    #[test]
    fn duplicate_urls_are_separate_candidates() {
        let source = "https://a.example and https://a.example\n";
        let found = scan(source, default_selection());
        assert_eq!(found.candidates.len(), 2);
        assert_ne!(found.candidates[0].span, found.candidates[1].span);
    }

    #[test]
    fn edits_refuse_changed_text() {
        let error =
            apply_link_title_edits("abc", &[(0..1, "x", "y".to_string())]).expect_err("stale edit");
        assert!(error.contains("no longer"));
    }

    #[test]
    fn urls_normalize_for_deduplication() {
        assert_eq!(
            normalize_url_for_fetch("HTTPS://Example.COM:443/Path?Q=1#frag"),
            "https://example.com/Path?Q=1"
        );
        assert_eq!(
            normalize_url_for_fetch("http://example.com"),
            "http://example.com/"
        );
        assert_eq!(
            normalize_url_for_fetch("http://example.com:8080/x"),
            "http://example.com:8080/x"
        );
    }

    #[test]
    fn config_validation_rejects_out_of_range_values() {
        assert!(LinkTitlesConfig::default().validate().is_ok());
        for config in [
            LinkTitlesConfig {
                concurrency: 0,
                ..LinkTitlesConfig::default()
            },
            LinkTitlesConfig {
                timeout_seconds: 0,
                ..LinkTitlesConfig::default()
            },
            LinkTitlesConfig {
                retries: 9,
                ..LinkTitlesConfig::default()
            },
            LinkTitlesConfig {
                exclude: vec![" ".to_string()],
                ..LinkTitlesConfig::default()
            },
        ] {
            assert!(config.validate().is_err(), "{config:?}");
        }
    }
}
