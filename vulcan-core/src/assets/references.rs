//! Finds remote and `data:` asset references in a note and rewrites them.

use super::config::AssetLocalizeConfig;
use super::naming::has_image_extension;
use crate::parser::{parser_options, scan_comment_regions};
use pulldown_cmark::{Event, LinkType, Parser, Tag};
use regex::Regex;
use serde::Serialize;
use std::ops::Range;
use std::sync::LazyLock;

/// Where in the note a reference was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetReferenceKind {
    /// `![alt](url)`
    MarkdownImage,
    /// `![[url]]`
    WikiEmbed,
    /// `<img src="url">`
    HtmlSrc,
    /// One candidate of `<img srcset="...">` or `<source srcset="...">`.
    HtmlSrcset,
    /// A configured frontmatter field.
    Frontmatter,
}

impl AssetReferenceKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MarkdownImage => "markdown_image",
            Self::WikiEmbed => "wiki_embed",
            Self::HtmlSrc => "html_src",
            Self::HtmlSrcset => "html_srcset",
            Self::Frontmatter => "frontmatter",
        }
    }
}

/// How a frontmatter value holds its URL, which decides the replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontmatterForm {
    /// A bare value, unquoted.
    Bare,
    /// A bare value inside quotes.
    Quoted,
    /// Inside `![[...]]`, quoted or not.
    Embed,
}

/// One remote or `data:` reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetReference {
    pub kind: AssetReferenceKind,
    /// The URL to fetch or decode (unescaped).
    pub url: String,
    /// The bytes of the note to replace with the local reference.
    pub span: Range<usize>,
    /// 1-based line of the reference.
    pub line: usize,
    /// For frontmatter references.
    pub frontmatter: Option<FrontmatterForm>,
}

impl AssetReference {
    #[must_use]
    pub fn is_data(&self) -> bool {
        is_data_url(&self.url)
    }
}

#[must_use]
pub fn is_remote_url(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

#[must_use]
pub fn is_data_url(url: &str) -> bool {
    url.get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
}

/// Every remote (`http`/`https`) and, when enabled, `data:` image reference
/// in `source`, in document order. Code, math, and comments are skipped.
#[must_use]
pub fn discover_asset_references(
    source: &str,
    config: &AssetLocalizeConfig,
) -> Vec<AssetReference> {
    let wanted = |url: &str| is_remote_url(url) || (config.data_images && is_data_url(url));
    let comments = scan_comment_regions(source, parser_options());
    let in_comment = |offset: usize| comments.iter().any(|range| range.contains(&offset));
    let line_starts = line_starts(source);
    let line_of = |offset: usize| line_starts.partition_point(|start| *start <= offset);
    let mut references = Vec::new();
    let mut html = Vec::<Range<usize>>::new();
    for (event, range) in Parser::new_ext(source, parser_options()).into_offset_iter() {
        match event {
            Event::Start(Tag::MetadataBlock(_)) => {
                for mut reference in frontmatter_references(source, range.clone(), config) {
                    if wanted(&reference.url) {
                        reference.line = line_of(reference.span.start);
                        references.push(reference);
                    }
                }
            }
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                ..
            }) => {
                if in_comment(range.start) || !wanted(&dest_url) {
                    continue;
                }
                let span = match link_type {
                    LinkType::Inline => inline_destination_span(source, range.clone()),
                    LinkType::WikiLink { .. } => wiki_target_span(source, range.clone()),
                    _ => None,
                };
                if let Some(span) = span {
                    references.push(AssetReference {
                        kind: if matches!(link_type, LinkType::WikiLink { .. }) {
                            AssetReferenceKind::WikiEmbed
                        } else {
                            AssetReferenceKind::MarkdownImage
                        },
                        url: dest_url.to_string(),
                        line: line_of(span.start),
                        span,
                        frontmatter: None,
                    });
                }
            }
            Event::Html(_) | Event::InlineHtml(_) => {
                if in_comment(range.start) {
                    continue;
                }
                match html.last_mut() {
                    Some(last) if last.end == range.start => last.end = range.end,
                    _ => html.push(range),
                }
            }
            _ => {}
        }
    }
    for range in html {
        for mut reference in html_references(source, range) {
            if wanted(&reference.url) {
                reference.line = line_of(reference.span.start);
                references.push(reference);
            }
        }
    }
    references.sort_by_key(|reference| reference.span.start);
    references
}

fn line_starts(source: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(source.match_indices('\n').map(|(index, _)| index + 1))
        .collect()
}

/// The destination of `![alt](dest "title")`, angle brackets included.
fn inline_destination_span(source: &str, range: Range<usize>) -> Option<Range<usize>> {
    let text = source.get(range.clone())?;
    if !text.ends_with(')') {
        return None;
    }
    // The link text ends at the `](` that balances the opening `![`.
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut index = 1;
    let mut open = None;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 1,
            b'[' => depth += 1,
            b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && bytes.get(index + 1) == Some(&b'(') {
                    open = Some(index + 2);
                    break;
                }
            }
            _ => {}
        }
        index += 1;
    }
    let mut start = open?;
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    let end = if bytes.get(start) == Some(&b'<') {
        start + text[start..].find('>')? + 1
    } else {
        let mut parens = 0usize;
        let mut end = start;
        while end < bytes.len() {
            match bytes[end] {
                b'\\' => end += 1,
                b'(' => parens += 1,
                b')' if parens == 0 => break,
                b')' => parens -= 1,
                byte if byte.is_ascii_whitespace() => break,
                _ => {}
            }
            end += 1;
        }
        end.min(bytes.len())
    };
    (end > start).then(|| range.start + start..range.start + end)
}

/// The target of `![[target|size]]`.
fn wiki_target_span(source: &str, range: Range<usize>) -> Option<Range<usize>> {
    let text = source.get(range.clone())?;
    let inner = text.strip_prefix("![[")?;
    let end = inner.find(['|', ']'])?;
    Some(range.start + 3..range.start + 3 + end)
}

static IMG_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<(?:img|source)\b[^>]*>").expect("img tag pattern"));
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)\s(src|srcset)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("attribute pattern")
});

fn html_references(source: &str, range: Range<usize>) -> Vec<AssetReference> {
    let Some(text) = source.get(range.clone()) else {
        return Vec::new();
    };
    let mut references = Vec::new();
    let mut comments = Vec::new();
    let mut search = 0;
    while let Some(start) = text[search..].find("<!--") {
        let start = search + start;
        let end = text[start..]
            .find("-->")
            .map_or(text.len(), |end| start + end + 3);
        comments.push(start..end);
        search = end;
    }
    for tag in IMG_TAG.find_iter(text) {
        if comments
            .iter()
            .any(|comment| comment.contains(&tag.start()))
        {
            continue;
        }
        for attribute in ATTRIBUTE.captures_iter(tag.as_str()) {
            let Some(value) = attribute.get(2).or_else(|| attribute.get(3)) else {
                continue;
            };
            let base = range.start + tag.start() + value.start();
            if attribute[1].eq_ignore_ascii_case("src") {
                references.push(AssetReference {
                    kind: AssetReferenceKind::HtmlSrc,
                    url: decode_html_attribute(value.as_str().trim()),
                    span: trimmed_span(value.as_str(), base),
                    line: 0,
                    frontmatter: None,
                });
            } else {
                for candidate in srcset_candidates(value.as_str()) {
                    references.push(AssetReference {
                        kind: AssetReferenceKind::HtmlSrcset,
                        url: decode_html_attribute(&value.as_str()[candidate.clone()]),
                        span: base + candidate.start..base + candidate.end,
                        line: 0,
                        frontmatter: None,
                    });
                }
            }
        }
    }
    references
}

fn trimmed_span(value: &str, base: usize) -> Range<usize> {
    let start = value.len() - value.trim_start().len();
    let end = value.trim_end().len();
    base + start..base + end.max(start)
}

/// The URL ranges of a `srcset` value: each candidate's URL is its first
/// run of non-whitespace characters, without trailing commas, so `data:`
/// URLs keep their commas.
fn srcset_candidates(value: &str) -> Vec<Range<usize>> {
    let bytes = value.as_bytes();
    let mut candidates = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b',') {
            index += 1;
        }
        let start = index;
        while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let mut end = index;
        while end > start && bytes[end - 1] == b',' {
            end -= 1;
        }
        if end > start {
            candidates.push(start..end);
        }
        if end < index {
            // The URL ended in a comma: the next candidate starts here.
            continue;
        }
        while index < bytes.len() && bytes[index] != b',' {
            index += 1;
        }
    }
    candidates
}

fn decode_html_attribute(value: &str) -> String {
    value
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

static FM_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^([ \t]*)([^\s:#'"-][^:\r\n]*?)[ \t]*:(?:[ \t]+(.*))?$"#).expect("key pattern")
});
static FM_ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([ \t]*)-[ \t]+(.*)$").expect("item pattern"));

fn frontmatter_references(
    source: &str,
    range: Range<usize>,
    config: &AssetLocalizeConfig,
) -> Vec<AssetReference> {
    if config.frontmatter_fields.is_empty() {
        return Vec::new();
    }
    let wildcard = config.frontmatter_fields.iter().any(|field| field == "*");
    let wants_key = |key: &str| {
        let key = key.trim().trim_matches(['"', '\'']);
        if wildcard {
            !matches!(key.to_ascii_lowercase().as_str(), "source" | "url")
        } else {
            config.frontmatter_fields.iter().any(|field| field == key)
        }
    };
    let Some(block) = source.get(range.clone()) else {
        return Vec::new();
    };
    let mut references = Vec::new();
    let mut current_key: Option<(usize, bool)> = None;
    let mut offset = range.start;
    for line in block.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let value = if let Some(item) = FM_ITEM.captures(content) {
            let indent = item[1].len();
            match current_key {
                Some((key_indent, true)) if indent >= key_indent => item.get(2),
                _ => None,
            }
        } else if let Some(key) = FM_KEY.captures(content) {
            let wanted = wants_key(&key[2]);
            current_key = Some((key[1].len(), wanted));
            key.get(3).filter(|_| wanted)
        } else {
            None
        };
        if let Some(value) = value {
            if let Some(reference) = frontmatter_value(value.as_str(), offset + value.start()) {
                if !wildcard || reference.is_data() || has_image_extension(&reference.url) {
                    references.push(reference);
                }
            }
        }
        offset += line.len();
    }
    references
}

fn frontmatter_value(value: &str, base: usize) -> Option<AssetReference> {
    let trimmed = value.trim_end();
    let (inner, quoted, inner_start) = match trimmed.chars().next() {
        Some(quote @ ('"' | '\'')) if trimmed.len() >= 2 && trimmed.ends_with(quote) => {
            (&trimmed[1..trimmed.len() - 1], true, 1)
        }
        _ => (trimmed, false, 0),
    };
    if let Some(target) = inner
        .strip_prefix("![[")
        .and_then(|rest| rest.strip_suffix("]]"))
    {
        let end = target.find('|').unwrap_or(target.len());
        let start = base + inner_start + 3;
        return Some(AssetReference {
            kind: AssetReferenceKind::Frontmatter,
            url: target[..end].to_string(),
            span: start..start + end,
            line: 0,
            frontmatter: Some(FrontmatterForm::Embed),
        });
    }
    if inner.contains(char::is_whitespace) || !(is_remote_url(inner) || is_data_url(inner)) {
        return None;
    }
    // A bare value is replaced quotes and all, so the result can be quoted.
    Some(AssetReference {
        kind: AssetReferenceKind::Frontmatter,
        url: inner.to_string(),
        span: base..base + trimmed.len(),
        line: 0,
        frontmatter: Some(if quoted {
            FrontmatterForm::Quoted
        } else {
            FrontmatterForm::Bare
        }),
    })
}

/// The local files HTML `<img>` and `<source>` elements in `source` name
/// (not remote or `data:` URLs), as written but HTML-decoded and without
/// query or fragment. Vulcan does not track HTML links in the graph, so
/// maintenance that removes files checks these separately.
#[must_use]
pub fn html_local_references(source: &str) -> Vec<String> {
    if !source.contains("<img") && !source.contains("<source") && !source.contains("<IMG") {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut html = Vec::<Range<usize>>::new();
    for (event, range) in Parser::new_ext(source, parser_options()).into_offset_iter() {
        if matches!(event, Event::Html(_) | Event::InlineHtml(_)) {
            match html.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => html.push(range),
            }
        }
    }
    for range in html {
        for reference in html_references(source, range) {
            let url = reference.url;
            if url.is_empty() || is_remote_url(&url) || is_data_url(&url) || url.contains("://") {
                continue;
            }
            let path = url.split(['?', '#']).next().unwrap_or_default();
            if !path.is_empty() {
                found.push(path.to_string());
            }
        }
    }
    found
}

/// The text that replaces a reference's span once its asset is the vault
/// file `asset_path`, for the note `note_path`.
#[must_use]
pub fn local_reference_text(
    reference: &AssetReference,
    note_path: &str,
    asset_path: &str,
) -> String {
    let relative = crate::move_rewrite::relative_path_from_source(note_path, asset_path);
    match reference.kind {
        AssetReferenceKind::MarkdownImage => {
            if relative.contains([' ', '(', ')', '<', '>']) {
                format!("<{relative}>")
            } else {
                relative
            }
        }
        AssetReferenceKind::WikiEmbed => asset_path.to_string(),
        AssetReferenceKind::HtmlSrc | AssetReferenceKind::HtmlSrcset => encode_html_path(&relative),
        AssetReferenceKind::Frontmatter => match reference.frontmatter {
            Some(FrontmatterForm::Embed) => asset_path.to_string(),
            _ => format!("\"[[{}]]\"", asset_path.replace('"', "\\\"")),
        },
    }
}

fn encode_html_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for character in path.chars() {
        match character {
            ' ' => out.push_str("%20"),
            '"' => out.push_str("%22"),
            '\'' => out.push_str("%27"),
            ',' => out.push_str("%2C"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            character => out.push(character),
        }
    }
    out
}

/// Applies `(span, replacement)` edits to `source`. Overlapping edits keep
/// the first.
#[must_use]
pub fn apply_reference_rewrites(source: &str, edits: &[(Range<usize>, String)]) -> String {
    let mut edits = edits.to_vec();
    edits.sort_by_key(|(span, _)| span.start);
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0;
    for (span, replacement) in edits {
        if span.start < cursor || span.end > source.len() {
            continue;
        }
        out.push_str(&source[cursor..span.start]);
        out.push_str(&replacement);
        cursor = span.end;
    }
    out.push_str(&source[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(source: &str) -> Vec<(AssetReferenceKind, String, String)> {
        discover_asset_references(source, &AssetLocalizeConfig::default())
            .into_iter()
            .map(|reference| {
                (
                    reference.kind,
                    reference.url.clone(),
                    source[reference.span].to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn markdown_and_wiki_images_are_found_with_their_spans() {
        let source = "![a](https://h/a.png?x=1#f \"t\") ![[https://h/b.png|300]] ![l](local.png)\n![s](<https://h/c d.png>)\n";
        let references = found(source);
        assert_eq!(
            references,
            vec![
                (
                    AssetReferenceKind::MarkdownImage,
                    "https://h/a.png?x=1#f".into(),
                    "https://h/a.png?x=1#f".into()
                ),
                (
                    AssetReferenceKind::WikiEmbed,
                    "https://h/b.png".into(),
                    "https://h/b.png".into()
                ),
                (
                    AssetReferenceKind::MarkdownImage,
                    "https://h/c d.png".into(),
                    "<https://h/c d.png>".into()
                ),
            ]
        );
    }

    #[test]
    fn nested_brackets_and_parentheses_keep_the_destination() {
        let references = found("![a [b] c](https://h/x_(1).png)\n");
        assert_eq!(references[0].2, "https://h/x_(1).png");
    }

    #[test]
    fn code_comments_and_links_are_skipped() {
        let source = "`![a](https://h/a.png)`\n\n```\n![b](https://h/b.png)\n```\n%% ![c](https://h/c.png) %%\n<!-- <img src=\"https://h/d.png\"> -->\n[link](https://h/e.png)\n$![m](https://h/m.png)$\n";
        assert!(found(source).is_empty(), "{:?}", found(source));
    }

    #[test]
    fn html_src_and_srcset_candidates_are_found() {
        let source = "<img alt=\"x\" src=\"https://h/a.png?a=1&amp;b=2\" srcset=\"https://h/a1.png 1x, https://h/a2.png 2x\">\n\nInline <img src='https://h/i.png'> text\n\n<picture><source srcset=\"https://h/w.webp\"></picture>\n";
        let references = found(source);
        let urls = references
            .iter()
            .map(|(kind, url, _)| (*kind, url.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            urls,
            vec![
                (AssetReferenceKind::HtmlSrc, "https://h/a.png?a=1&b=2"),
                (AssetReferenceKind::HtmlSrcset, "https://h/a1.png"),
                (AssetReferenceKind::HtmlSrcset, "https://h/a2.png"),
                (AssetReferenceKind::HtmlSrc, "https://h/i.png"),
                (AssetReferenceKind::HtmlSrcset, "https://h/w.webp"),
            ]
        );
        assert_eq!(references[0].2, "https://h/a.png?a=1&amp;b=2");
    }

    #[test]
    fn html_local_references_skip_remote_and_data_urls() {
        let source = "<img src=\"img/a%20b.png?x=1\" srcset=\"img/c.png 2x, https://h/d.png 3x\">\n\n<img src=\"data:image/png;base64,AA\">\n";
        assert_eq!(
            html_local_references(source),
            vec!["img/a%20b.png".to_string(), "img/c.png".to_string()]
        );
    }

    #[test]
    fn srcset_keeps_commas_inside_data_urls() {
        let value = "data:image/png;base64,AAAA 1x,https://h/b.png 2x";
        let candidates = srcset_candidates(value)
            .into_iter()
            .map(|range| &value[range])
            .collect::<Vec<_>>();
        assert_eq!(
            candidates,
            vec!["data:image/png;base64,AAAA", "https://h/b.png"]
        );
    }

    #[test]
    fn data_images_follow_the_setting() {
        let source = "![d](data:image/png;base64,iVBORw0KGgo=)\n";
        assert_eq!(found(source).len(), 1);
        let config = AssetLocalizeConfig {
            data_images: false,
            ..AssetLocalizeConfig::default()
        };
        assert!(discover_asset_references(source, &config).is_empty());
    }

    #[test]
    fn frontmatter_fields_are_found_in_every_form() {
        let source = "---\ncover: https://h/c.jpg\nbanner: \"![[https://h/b.png|200]]\"\nimage:\n  - 'https://h/i1.png'\n  - https://h/i2.png\nsource: https://h/s.png\nother: https://h/o.png\n---\nbody\n";
        let references = found(source);
        assert_eq!(
            references
                .iter()
                .map(|(_, url, span)| (url.as_str(), span.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("https://h/c.jpg", "https://h/c.jpg"),
                ("https://h/b.png", "https://h/b.png"),
                ("https://h/i1.png", "'https://h/i1.png'"),
                ("https://h/i2.png", "https://h/i2.png"),
            ]
        );
        let config = AssetLocalizeConfig {
            frontmatter_fields: vec!["*".into()],
            ..AssetLocalizeConfig::default()
        };
        let all = discover_asset_references(source, &config)
            .into_iter()
            .map(|reference| reference.url)
            .collect::<Vec<_>>();
        assert!(all.contains(&"https://h/o.png".to_string()));
        assert!(!all.contains(&"https://h/s.png".to_string()));
    }

    #[test]
    fn rewrites_replace_only_the_spans() {
        let source = "---\ncover: https://h/c.jpg\n---\n![a](https://h/a b.png) <img src=\"https://h/a.png\">\n";
        let references = discover_asset_references(source, &AssetLocalizeConfig::default());
        let edits = references
            .iter()
            .map(|reference| {
                (
                    reference.span.clone(),
                    local_reference_text(reference, "Notes/Trip.md", "Notes/img/a b.png"),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            apply_reference_rewrites(source, &edits),
            "---\ncover: \"[[Notes/img/a b.png]]\"\n---\n![a](https://h/a b.png) <img src=\"img/a%20b.png\">\n"
        );
    }

    #[test]
    fn markdown_rewrites_use_angle_brackets_for_spaces() {
        let source = "![a](https://h/a.png)\n";
        let reference = &discover_asset_references(source, &AssetLocalizeConfig::default())[0];
        assert_eq!(
            local_reference_text(reference, "Trip.md", "_resources/Trip/a.png"),
            "_resources/Trip/a.png"
        );
        assert_eq!(
            local_reference_text(reference, "x/Trip.md", "x/My Trip/a.png"),
            "<My Trip/a.png>"
        );
    }
}
