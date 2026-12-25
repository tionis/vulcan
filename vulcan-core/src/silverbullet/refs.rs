//! SilverBullet's reference grammar: what `[[…]]` and Markdown link targets
//! mean in a space. A port of `plug-api/lib/ref.ts` and
//! `plug-api/lib/resolve.ts` at the reviewed release (see the module docs).

use std::fmt::Write as _;

/// What a reference points at inside its page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefDetail {
    /// `Page@123`: an offset in the page text, counted in UTF-16 code units
    /// as SilverBullet's client counts them.
    Position(u64),
    /// `Page@L4C2` (`@l4c2` too): a 1-based line, and a 1-based column that
    /// defaults to 1.
    LineColumn { line: u64, column: u64 },
    /// `Page#Header`: an ATX header's text, leading whitespace dropped.
    Header(String),
    /// `Page$name` or `$name`: a named anchor.
    Anchor(String),
}

/// A parsed reference, the `Ref` type upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SilverBulletRef {
    /// The space path with its extension (`Folder/Page.md`, `diagram.png`),
    /// or empty for the page the link is on (or, for a bare `$name`, any
    /// page holding that anchor).
    pub path: String,
    /// `[[^Library/Std]]`: a caret link to a meta page.
    pub meta: bool,
    pub detail: Option<RefDetail>,
}

impl SilverBulletRef {
    /// The link text upstream's `encodeLinkText` writes for this reference,
    /// caret included.
    #[must_use]
    pub fn encode_link_text(&self) -> String {
        let mut text = if self.meta {
            "^".to_string()
        } else {
            String::new()
        };
        text.push_str(&encode_ref(self));
        text
    }
}

/// Parses a reference string, `parseToRef` upstream. `None` when
/// SilverBullet rejects it, which leaves a wiki link as literal text.
///
/// Upstream matches one regular expression whose lookaheads range over the
/// rest of the input; this follows it check by check. Targets holding a line
/// break are refused outright: wiki links cannot span lines.
#[must_use]
pub fn parse_ref(input: &str) -> Option<SilverBulletRef> {
    if input.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    let (meta, rest) = match input.strip_prefix('^') {
        Some(rest) => (true, rest),
        None => (false, input),
    };
    if !path_lookaheads_pass(rest) {
        return None;
    }
    let path_end = rest
        .find(['@', '#', '|', '<', '>', '$'])
        .unwrap_or(rest.len());
    let (path, suffix) = rest.split_at(path_end);
    let detail = match parse_suffix(suffix) {
        Suffix::None => None,
        Suffix::Detail(detail) => Some(detail),
        Suffix::Invalid => return None,
    };
    Some(SilverBulletRef {
        path: normalize_path(path),
        meta,
        detail,
    })
}

/// The negative lookaheads `refRegex` applies where the path starts.
fn path_lookaheads_pass(rest: &str) -> bool {
    // (?!.*\.[a-zA-Z0-9]+\.md$): no double extension ending in `.md`.
    if let Some(stem) = rest.strip_suffix(".md") {
        if let Some(dot) = stem.rfind('.') {
            let extension = &stem[dot + 1..];
            if !extension.is_empty() && extension.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
                return false;
            }
        }
    }
    // (?!\/?(\.|\^)): no leading `.` or `^`, with or without a `/`.
    let unrooted = rest.strip_prefix('/').unwrap_or(rest);
    if unrooted.starts_with(['.', '^']) {
        return false;
    }
    // (?!.*(?:\/|^)\.{1,2}(?:\/|$)|.*\/{2}): no `.` or `..` segment, no `//`.
    // Segments run to a `/` or the end of the input, suffix included. A
    // first segment of dots is refused above already.
    if rest.contains("//")
        || rest
            .split('/')
            .any(|segment| segment == "." || segment == "..")
    {
        return false;
    }
    // (?!.*(?:\]\]|\[\[)): no `]]` or `[[`.
    !(rest.contains("]]") || rest.contains("[["))
}

/// What follows a reference's path.
enum Suffix {
    None,
    Detail(RefDetail),
    /// Fits none of the alternatives, so the whole reference is refused.
    Invalid,
}

/// The alternatives after the path: nothing, `@pos`, `@L<line>[C<col>]`,
/// `#header`, or `$anchor`.
fn parse_suffix(suffix: &str) -> Suffix {
    if suffix.is_empty() {
        return Suffix::None;
    }
    detail_suffix(suffix).map_or(Suffix::Invalid, Suffix::Detail)
}

fn detail_suffix(suffix: &str) -> Option<RefDetail> {
    if let Some(position) = suffix.strip_prefix('@') {
        if !position.is_empty() && position.bytes().all(|byte| byte.is_ascii_digit()) {
            return Some(RefDetail::Position(parse_number(position)));
        }
        let line_column = position.strip_prefix(['L', 'l'])?;
        let line_end = line_column
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(line_column.len());
        let (line, column) = line_column.split_at(line_end);
        if line.is_empty() {
            return None;
        }
        let column = if column.is_empty() {
            1
        } else {
            let digits = column.strip_prefix(['C', 'c'])?;
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            parse_number(digits)
        };
        return Some(RefDetail::LineColumn {
            line: parse_number(line),
            column,
        });
    }
    if let Some(header) = suffix.strip_prefix('#') {
        return Some(RefDetail::Header(
            header.trim_start_matches(is_js_whitespace).to_string(),
        ));
    }
    if let Some(anchor) = suffix.strip_prefix('$') {
        if super::anchors::is_valid_anchor_name(anchor) {
            return Some(RefDetail::Anchor(anchor.to_string()));
        }
    }
    None
}

/// `parseInt` on a digit run, saturating where JavaScript would lose
/// precision instead.
fn parse_number(digits: &str) -> u64 {
    digits.parse().unwrap_or(u64::MAX)
}

/// JavaScript's `\s`.
pub(crate) fn is_js_whitespace(character: char) -> bool {
    character.is_whitespace() || character == '\u{feff}'
}

/// `normalizePath` upstream: drops a leading `/`, and adds `.md` unless the
/// path is empty or already ends in an alphanumeric extension.
#[must_use]
pub fn normalize_path(path: &str) -> String {
    let path = path.strip_prefix('/').unwrap_or(path);
    if path.is_empty() || ends_in_extension(path) {
        path.to_string()
    } else {
        format!("{path}.md")
    }
}

/// Whether `path` ends in `.<ascii alphanumerics>` after its first character.
fn ends_in_extension(path: &str) -> bool {
    match path.rfind('.') {
        Some(dot) if dot >= 1 && dot + 1 < path.len() => path[dot + 1..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric()),
        _ => false,
    }
}

/// `encodeRef` upstream: a page path without its `.md`, then the detail.
/// It drops the caret; [`SilverBulletRef::encode_link_text`] keeps it.
#[must_use]
pub fn encode_ref(reference: &SilverBulletRef) -> String {
    let mut text = if is_markdown_path(&reference.path) {
        // The empty path counts as Markdown; upstream's `slice` clamps it.
        reference.path[..reference.path.len().saturating_sub(3)].to_string()
    } else {
        reference.path.clone()
    };
    match &reference.detail {
        Some(RefDetail::LineColumn { line, column }) => {
            let _ = write!(text, "@L{line}");
            if *column != 1 {
                let _ = write!(text, "C{column}");
            }
        }
        Some(RefDetail::Position(position)) => {
            let _ = write!(text, "@{position}");
        }
        Some(RefDetail::Header(header)) => {
            text.push('#');
            text.push_str(header);
        }
        Some(RefDetail::Anchor(name)) => {
            text.push('$');
            text.push_str(name);
        }
        None => {}
    }
    text
}

/// Whether a space path names a Markdown page; the empty path is the current
/// page, which always is one.
#[must_use]
pub fn is_markdown_path(path: &str) -> bool {
    path.is_empty()
        || path
            .rsplit_once('.')
            .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("md"))
}

/// `isLocalURL` upstream: no URL scheme.
#[must_use]
pub fn is_local_url(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once(':') else {
        return true;
    };
    let mut characters = scheme.chars();
    !(characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '.' | '-')
        }))
}

/// `stripMarkdownLinkBrackets` upstream: `<dest>` becomes `dest`.
#[must_use]
pub fn strip_markdown_link_brackets(url: &str) -> &str {
    if url.len() >= 2 && url.starts_with('<') && url.ends_with('>') {
        &url[1..url.len() - 1]
    } else {
        url
    }
}

/// `resolveMarkdownLink` upstream: a Markdown link destination, relative to
/// the space path of the page it is on. A leading `/` means the space root,
/// and only leading `.` and `..` segments are resolved; excess `..` stop at
/// the root.
#[must_use]
pub fn resolve_markdown_link(absolute: &str, relative: &str) -> String {
    let relative = strip_markdown_link_brackets(relative);
    if let Some(rooted) = relative.strip_prefix('/') {
        return rooted.to_string();
    }
    let mut base = absolute.split('/').collect::<Vec<_>>();
    base.pop();
    let mut segments = relative.split('/').collect::<Vec<_>>();
    let mut start = 0;
    while start < segments.len() && matches!(segments[start], "." | "..") {
        if segments[start] == ".." {
            base.pop();
        }
        start += 1;
    }
    base.extend(segments.drain(start..));
    base.join("/")
}

/// JavaScript's `decodeURI`: decodes `%XX` escapes that form UTF-8, except
/// those for the reserved characters `;/?:@&=+$,#`, which stay escaped.
/// `None` where `decodeURI` throws (a malformed escape or invalid UTF-8).
#[must_use]
pub fn decode_uri(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            output.push(bytes[index]);
            index += 1;
            continue;
        }
        let first = escaped_byte(bytes, index)?;
        let width = match first {
            0x00..=0x7f => 1,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return None,
        };
        if width == 1 {
            if b";/?:@&=+$,#".contains(&first) {
                output.extend_from_slice(&bytes[index..index + 3]);
            } else {
                output.push(first);
            }
            index += 3;
            continue;
        }
        let mut sequence = vec![first];
        for continuation in 1..width {
            let byte = escaped_byte(bytes, index + continuation * 3)?;
            sequence.push(byte);
        }
        std::str::from_utf8(&sequence).ok()?;
        output.extend_from_slice(&sequence);
        index += width * 3;
    }
    String::from_utf8(output).ok()
}

fn escaped_byte(bytes: &[u8], at: usize) -> Option<u8> {
    if bytes.get(at) != Some(&b'%') {
        return None;
    }
    let hex = std::str::from_utf8(bytes.get(at + 1..at + 3)?).ok()?;
    u8::from_str_radix(hex, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::unnecessary_wraps)]
    fn path(path: &str) -> Option<SilverBulletRef> {
        Some(SilverBulletRef {
            path: path.to_string(),
            meta: false,
            detail: None,
        })
    }

    #[allow(clippy::unnecessary_wraps)]
    fn detailed(path: &str, detail: RefDetail) -> Option<SilverBulletRef> {
        Some(SilverBulletRef {
            path: path.to_string(),
            meta: false,
            detail: Some(detail),
        })
    }

    // The cases of upstream `ref.test.ts`, "parseToRef() default cases".
    #[test]
    fn parses_paths_like_upstream() {
        for (input, expected) in [
            ("foo", "foo.md"),
            ("/foo", "foo.md"),
            ("foo/bar", "foo/bar.md"),
            ("foo.png", "foo.png"),
            ("foo.md", "foo.md"),
            ("foo.", "foo..md"),
            ("foo.tar.gz", "foo.tar.gz"),
            ("foo.c-d", "foo.c-d.md"),
            ("foo..", "foo...md"),
            (" .foo", " .foo"),
            ("foo[bar", "foo[bar.md"),
            ("foo]bar", "foo]bar.md"),
            ("foo(bar", "foo(bar.md"),
            ("foo)bar", "foo)bar.md"),
            ("/bar/.../foo", "bar/.../foo.md"),
            ("", ""),
            ("/", ""),
        ] {
            assert_eq!(parse_ref(input), path(expected), "{input}");
        }
        for input in [
            "/foo/.bar.md",
            "foo.md.md",
            "/.../foo",
            "^.foo",
            ".foobar",
            "foo[[bar",
            "foo]]bar",
            "foo|bar",
            "foo@bar",
            "/../foo",
            "/./foo",
            "/bar/../foo",
            "/bar/./foo",
            "/.md",
            "/.foo",
        ] {
            assert_eq!(parse_ref(input), None, "{input}");
        }
        assert_eq!(parse_ref("/@132"), detailed("", RefDetail::Position(132)));
    }

    // "parseToRef() link cases".
    #[test]
    fn parses_details_like_upstream() {
        assert_eq!(
            parse_ref("^foo"),
            Some(SilverBulletRef {
                path: "foo.md".to_string(),
                meta: true,
                detail: None
            })
        );
        assert_eq!(
            parse_ref("foo# header"),
            detailed("foo.md", RefDetail::Header("header".to_string()))
        );
        assert_eq!(
            parse_ref("foo# header@123"),
            detailed("foo.md", RefDetail::Header("header@123".to_string()))
        );
        assert_eq!(
            parse_ref("foo@1231"),
            detailed("foo.md", RefDetail::Position(1231))
        );
        for input in ["foo@l42c69", "foo@L42C69"] {
            assert_eq!(
                parse_ref(input),
                detailed(
                    "foo.md",
                    RefDetail::LineColumn {
                        line: 42,
                        column: 69
                    }
                )
            );
        }
        assert_eq!(
            parse_ref("foo@L42"),
            detailed(
                "foo.md",
                RefDetail::LineColumn {
                    line: 42,
                    column: 1
                }
            )
        );
        for input in ["foo@ 123", "foo@c69", "foo@123#header", "foo@123@l29"] {
            assert_eq!(parse_ref(input), None, "{input}");
        }
    }

    // "anchor refs".
    #[test]
    fn parses_anchor_refs_like_upstream() {
        assert_eq!(
            parse_ref("$pete"),
            detailed("", RefDetail::Anchor("pete".to_string()))
        );
        assert_eq!(
            parse_ref("Some Page$pete"),
            detailed("Some Page.md", RefDetail::Anchor("pete".to_string()))
        );
        for name in ["toc1", "tasks/7", "a:b", "a-b", "_foo"] {
            assert_eq!(
                parse_ref(&format!("${name}")).and_then(|reference| reference.detail),
                Some(RefDetail::Anchor(name.to_string()))
            );
        }
        assert_eq!(parse_ref("$100"), None);
        assert_eq!(parse_ref("Page$"), None);
    }

    #[test]
    fn line_breaks_and_angle_brackets_are_refused() {
        assert_eq!(parse_ref("hello<there"), None);
        assert_eq!(parse_ref("hello>there"), None);
        assert_eq!(parse_ref("a\nb"), None);
    }

    // "encodeRef() cases" and the `encodeLinkText` round trips.
    #[test]
    fn encodes_like_upstream() {
        let encode = |input: &str| parse_ref(input).expect(input).encode_link_text();
        for input in [
            "foo",
            "foo@10",
            "foo@L10C69",
            "foo#bar",
            "$pete",
            "Some Page$pete",
            "^Library/Std",
            "^Library/Std/Config#Options",
            "Plain Page",
            "folder/Page#Header",
            "diagram.png",
        ] {
            assert_eq!(encode(input), input);
        }
        assert_eq!(encode("foo@L10C1"), "foo@L10");
        assert_eq!(encode("foo.md"), "foo");
        assert_eq!(
            encode_ref(&parse_ref("^Library/Std/Config").expect("parses")),
            "Library/Std/Config"
        );
    }

    // Upstream `resolve.test.ts` and `resolveMarkdownLink`'s contract.
    #[test]
    fn resolves_markdown_links_like_upstream() {
        assert_eq!(resolve_markdown_link("foo", "bar"), "bar");
        assert_eq!(resolve_markdown_link("/foo", "bar"), "/bar");
        assert_eq!(resolve_markdown_link("foo/bar", "baz"), "foo/baz");
        assert_eq!(resolve_markdown_link("foo/bar", "/baz"), "baz");
        assert_eq!(resolve_markdown_link("foo/bar", "../baz"), "baz");
        assert_eq!(resolve_markdown_link("foo/bar/baz", "../qux"), "foo/qux");
        assert_eq!(resolve_markdown_link("foo/bar", "./baz"), "foo/baz");
        assert_eq!(resolve_markdown_link("foo", "../../bar"), "bar");
        assert_eq!(resolve_markdown_link("a/b.md", "<c d.md>"), "a/c d.md");
        assert_eq!(resolve_markdown_link("a/b.md", "c/../d"), "a/c/../d");
    }

    #[test]
    fn local_urls_have_no_scheme() {
        assert!(is_local_url("Page"));
        assert!(is_local_url("folder/Page.md"));
        assert!(is_local_url("1http:x"));
        assert!(!is_local_url("https://example.com"));
        assert!(!is_local_url("mailto:a@b"));
        assert!(!is_local_url("obsidian:open"));
    }

    #[test]
    fn decodes_uris_like_javascript() {
        assert_eq!(decode_uri("a%20b").as_deref(), Some("a b"));
        assert_eq!(decode_uri("Caf%C3%A9").as_deref(), Some("Café"));
        assert_eq!(
            decode_uri("a%2Fb%23c%24d").as_deref(),
            Some("a%2Fb%23c%24d")
        );
        assert_eq!(decode_uri("a%2fb").as_deref(), Some("a%2fb"));
        assert_eq!(decode_uri("100%"), None);
        assert_eq!(decode_uri("%C3"), None);
        assert_eq!(decode_uri("%FF"), None);
    }
}
