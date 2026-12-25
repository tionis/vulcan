//! The SilverBullet constructs of a page beyond links and anchors, read the
//! way SilverBullet 3.0 reads them, so Vulcan can index, check, and report
//! them without running anything:
//!
//! - `${…}` Lua directives, including `${name = expr}` and
//!   `${local name = expr}` page variables (`client/space_lua/directive_scan.ts`,
//!   `assignment_directive.ts`);
//! - baked sections, `<!--#lua EXPR-->` body `<!--/lua-->`
//!   (`client/baked_sections/regions.ts`);
//! - `@name` mentions and `-- @name` signatures (`AtMention`,
//!   `AtMentionSignature` in `client/markdown_parser/parser.ts`);
//! - inline attributes, `[name: value]` and `[name:: value]` (`Attribute`);
//! - task states other than `[ ]` and `[x]` (`extended_task.ts`);
//! - admonitions, `> **note**` and `> [!note]`
//!   (`client/codemirror/syntax/admonition.ts`);
//! - fenced `space-lua` and `space-style` blocks, and ```` ```data ```` and
//!   ```` ```#tag ```` data blocks, whose tag may shadow a built-in one
//!   (`plug-api/lib/library_pages.ts`, `plugs/index/data_block.ts`).
//!
//! Everything here is inert: directives and scripts are recorded as source,
//! never evaluated.

use super::refs::is_js_whitespace;
use pulldown_cmark::{CodeBlockKind, Event, MetadataBlockKind, Options, Parser, Tag};
use serde::Serialize;
use std::ops::Range;

/// What a `${…}` directive is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum DirectiveKind {
    /// `${expr}`: SilverBullet shows the expression's value.
    Expression,
    /// `${name = expr}`, or `${local name = expr}` whose value is not shown.
    Assignment { name: String, local: bool },
}

/// One `${…}` directive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Directive {
    /// From `$` to just past the closing `}`.
    pub range: Range<usize>,
    /// The Lua source between the braces.
    pub body: String,
    #[serde(flatten)]
    pub kind: DirectiveKind,
}

/// One baked section: generated Markdown under the expression that made it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BakedSection {
    /// The Lua expression of the opening marker, trimmed.
    pub expression: String,
    /// From `<!--#lua` to just past `<!--/lua-->`.
    pub range: Range<usize>,
    /// The generated body between the markers.
    pub body: Range<usize>,
}

/// One `@name` mention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mention {
    /// The name without `@`.
    pub name: String,
    pub byte_offset: usize,
    /// Part of a line-ending `-- @name` signature: written by, not to.
    pub signature: bool,
}

/// One inline `[name: value]` attribute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attribute {
    pub name: String,
    pub value: String,
    pub range: Range<usize>,
}

/// A task whose state is neither `[ ]` nor `[x]`, such as `[TODO]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskState {
    pub state: String,
    pub byte_offset: usize,
}

/// One admonition block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Admonition {
    /// The type, lowercased (`note`, `warning`, …).
    pub kind: String,
    pub byte_offset: usize,
}

/// What a fenced block is to SilverBullet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FenceKind {
    /// A script, loaded only from pages under `Library/`.
    SpaceLua,
    /// A stylesheet, loaded only from pages under `Library/`.
    SpaceStyle,
    /// ```` ```data ```` or ```` ```#tag ````: YAML objects tagged `tag`.
    /// A tag naming a built-in one other than `data` shadows it, and
    /// SilverBullet 3.0 does not index such a block.
    DataBlock { tag: String, shadows_builtin: bool },
}

/// One fenced block SilverBullet gives a meaning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fence {
    pub range: Range<usize>,
    #[serde(flatten)]
    pub kind: FenceKind,
}

/// A construct SilverBullet would not read as intended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConstructProblem {
    pub range: Range<usize>,
    pub message: String,
}

/// The SilverBullet constructs of one page, in document order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PageConstructs {
    pub directives: Vec<Directive>,
    pub baked_sections: Vec<BakedSection>,
    pub mentions: Vec<Mention>,
    pub attributes: Vec<Attribute>,
    pub task_states: Vec<TaskState>,
    pub admonitions: Vec<Admonition>,
    pub fences: Vec<Fence>,
    /// Unclosed directives and baked sections, and data blocks that
    /// shadow a built-in tag.
    pub problems: Vec<ConstructProblem>,
}

impl PageConstructs {
    /// Whether `offset` lies inside a `${…}` directive, where SilverBullet
    /// reads Lua rather than Markdown (so `${query[[…]]}` holds no link).
    #[must_use]
    pub fn in_directive(&self, offset: usize) -> bool {
        self.directives
            .iter()
            .any(|directive| directive.range.contains(&offset))
    }
}

/// Tags SilverBullet 3.0 defines itself (`BUILTIN_TAG_KINDS` plus the
/// deprecated `link` view, `plug-api/lib/tags.ts`).
const BUILTIN_TAGS: &[&str] = &[
    "page",
    "document",
    "item",
    "task",
    "paragraph",
    "header",
    "table",
    "data",
    "space-lua",
    "space-style",
    "relation",
    "tag",
    "anchor",
    "aspiring-page",
    "ambiguous-link",
    "identity",
    "link",
];

/// Reads the SilverBullet constructs of a page.
#[must_use]
pub fn page_constructs(source: &str) -> PageConstructs {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_YAML_STYLE_METADATA_BLOCKS);

    let mut constructs = PageConstructs::default();
    // Code, frontmatter, and fenced blocks: no inline constructs there.
    let mut literal = Vec::<Range<usize>>::new();
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                if let CodeBlockKind::Fenced(info) = &kind {
                    let fence = info.split(is_js_whitespace).next().unwrap_or_default();
                    if let Some(kind) = fence_kind(fence) {
                        if let FenceKind::DataBlock {
                            tag,
                            shadows_builtin: true,
                        } = &kind
                        {
                            constructs.problems.push(ConstructProblem {
                                range: range.clone(),
                                message: format!(
                                    "Data block `#{tag}` shadows the built-in `{tag}` tag; SilverBullet does not index it"
                                ),
                            });
                        }
                        constructs.fences.push(Fence {
                            range: range.clone(),
                            kind,
                        });
                    }
                }
                literal.push(range);
            }
            Event::Code(_) | Event::Start(Tag::MetadataBlock(MetadataBlockKind::YamlStyle)) => {
                literal.push(range);
            }
            Event::Start(Tag::BlockQuote(_)) => {
                if let Some(kind) = admonition_kind(&source[range.clone()]) {
                    constructs.admonitions.push(Admonition {
                        kind,
                        byte_offset: range.start,
                    });
                }
            }
            Event::Start(Tag::Item) => {
                if let Some((state, at)) = task_state(source, range.start) {
                    constructs.task_states.push(TaskState {
                        state,
                        byte_offset: at,
                    });
                }
            }
            _ => {}
        }
    }
    literal.sort_by_key(|range| range.start);
    let outside = |offset: usize| !literal.iter().any(|range| range.contains(&offset));

    scan_baked_sections(source, &outside, &mut constructs);
    scan_directives(source, &outside, &mut constructs);
    let inline = |offset: usize| outside(offset) && !constructs.in_directive(offset);
    let mentions = scan_mentions(source, &inline);
    let attributes = scan_attributes(source, &inline);
    constructs.mentions = mentions;
    constructs.attributes = attributes;
    constructs
}

fn fence_kind(fence: &str) -> Option<FenceKind> {
    match fence {
        "space-lua" => Some(FenceKind::SpaceLua),
        "space-style" => Some(FenceKind::SpaceStyle),
        "data" => Some(FenceKind::DataBlock {
            tag: "data".to_string(),
            shadows_builtin: false,
        }),
        _ => {
            let tag = fence.strip_prefix('#').filter(|tag| !tag.is_empty())?;
            Some(FenceKind::DataBlock {
                tag: tag.to_string(),
                shadows_builtin: tag != "data" && BUILTIN_TAGS.contains(&tag),
            })
        }
    }
}

/// The type of a blockquote that is an admonition: `> **type** title` or
/// `> [!type] title` on its first line.
fn admonition_kind(quote: &str) -> Option<String> {
    let rest = quote.strip_prefix('>')?.trim_start_matches(' ');
    let (open, close) = if rest.starts_with("**") {
        ("**", "**")
    } else if rest.starts_with("[!") {
        ("[!", "]")
    } else {
        return None;
    };
    let rest = &rest[open.len()..];
    let line = rest.split('\n').next().unwrap_or_default();
    let end = line.find(close)?;
    Some(line[..end].to_lowercase())
}

/// A task state such as `[TODO]` at the start of the item at `start`:
/// `^\[([^\]:[\\]+)\](?:[ \t]|$)` after the list marker. `[ ]` and `[x]`
/// are ordinary tasks and not reported.
fn task_state(source: &str, start: usize) -> Option<(String, usize)> {
    let line = source[start..].split('\n').next().unwrap_or_default();
    let marker = line
        .strip_prefix(['-', '*', '+'])
        .map(|rest| line.len() - rest.len())
        .or_else(|| {
            let digits = line.bytes().take_while(u8::is_ascii_digit).count();
            (digits > 0 && matches!(line.as_bytes().get(digits), Some(b'.' | b')')))
                .then_some(digits + 1)
        })?;
    let after = &line[marker..];
    let content = after.trim_start_matches([' ', '\t']);
    if content.len() == after.len() {
        return None;
    }
    let at = start + marker + (after.len() - content.len());
    let inner = content.strip_prefix('[')?;
    let end = inner.find(']')?;
    let state = &inner[..end];
    if state.is_empty() || state.contains([':', '[', '\\']) {
        return None;
    }
    if !matches!(
        inner.as_bytes().get(end + 1),
        None | Some(b' ' | b'\t' | b'\r')
    ) {
        return None;
    }
    if matches!(state, " " | "x" | "X") {
        return None;
    }
    Some((state.to_string(), at))
}

fn line_of(source: &str, offset: usize) -> usize {
    source[..offset]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1
}

const BAKED_OPEN: &str = "<!--#lua";
const BAKED_CLOSE: &str = "<!--/lua-->";

/// `findBakedSections`: an opener `<!--#lua EXPR-->` then the first
/// `<!--/lua-->` after it. An opener without a closer is a problem.
fn scan_baked_sections(
    source: &str,
    outside: &dyn Fn(usize) -> bool,
    constructs: &mut PageConstructs,
) {
    let mut from = 0;
    while let Some(found) = source[from..].find(BAKED_OPEN) {
        let start = from + found;
        from = start + BAKED_OPEN.len();
        let after = &source[from..];
        if !after.starts_with(|character: char| character.is_whitespace()) || !outside(start) {
            continue;
        }
        let Some(marker_end) = after.find("-->") else {
            break;
        };
        let body_from = from + marker_end + 3;
        let expression = after[..marker_end].trim().to_string();
        let Some(close) = source[body_from..].find(BAKED_CLOSE) else {
            constructs.problems.push(ConstructProblem {
                range: start..body_from,
                message: format!(
                    "Baked section `{expression}` has no closing `{BAKED_CLOSE}`; SilverBullet leaves it alone"
                ),
            });
            from = body_from;
            continue;
        };
        let body_to = body_from + close;
        let end = body_to + BAKED_CLOSE.len();
        constructs.baked_sections.push(BakedSection {
            expression,
            range: start..end,
            body: body_from..body_to,
        });
        from = end;
    }
}

/// `${…}` directives outside code, closed as `scanLuaDirectiveEnd` closes
/// them. An unclosed one is a problem.
fn scan_directives(source: &str, outside: &dyn Fn(usize) -> bool, constructs: &mut PageConstructs) {
    let bytes = source.as_bytes();
    let mut index = 0;
    while let Some(found) = source[index..].find("${") {
        let start = index + found;
        index = start + 2;
        if !outside(start) || (start > 0 && bytes[start - 1] == b'\\') {
            continue;
        }
        if constructs
            .baked_sections
            .iter()
            .any(|section| section.range.start <= start && start < section.body.start)
        {
            continue;
        }
        // A directive cannot run past its paragraph.
        let paragraph_end = source[start..]
            .find("\n\n")
            .map_or(source.len(), |at| start + at);
        let text = &source[start..paragraph_end];
        let Some(end) = directive_end(text) else {
            constructs.problems.push(ConstructProblem {
                range: start..start + 2,
                message: "Unclosed `${` directive; SilverBullet shows it as text".to_string(),
            });
            continue;
        };
        let body = text[2..end - 1].to_string();
        let kind = assignment(&body).map_or(DirectiveKind::Expression, |(name, local)| {
            DirectiveKind::Assignment { name, local }
        });
        constructs.directives.push(Directive {
            range: start..start + end,
            body,
            kind,
        });
        index = start + end;
    }
}

/// `scanLuaDirectiveEnd`: just past the `}` closing the directive at the
/// start of `text`; braces in Lua strings, long brackets, and comments do
/// not count, and `query[[…]]` holds tokens. Falls back to plain brace
/// counting when the body does not scan as Lua.
#[must_use]
pub fn directive_end(text: &str) -> Option<usize> {
    if !text.starts_with("${") {
        return None;
    }
    lua_tokens_end(text).or_else(|| braces_end(text))
}

fn braces_end(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    for (at, byte) in text.bytes().enumerate().skip(1) {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn lua_tokens_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0_usize;
    let mut index = 1;
    while index < bytes.len() {
        match bytes[index] {
            b'{' => {
                depth += 1;
                index += 1;
            }
            b'}' => {
                depth = depth.checked_sub(1)?;
                index += 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            quote @ (b'"' | b'\'') => index = skip_quoted(bytes, index, quote)?,
            b'[' => {
                if bytes.get(index + 1) == Some(&b'[') && after_query(&text[..index]) {
                    index += 2;
                    continue;
                }
                match long_bracket_end(text, index) {
                    LongBracket::Not => index += 1,
                    LongBracket::Unclosed => return None,
                    LongBracket::End(end) => index = end,
                }
            }
            b'-' if bytes.get(index + 1) == Some(&b'-') => {
                match long_bracket_end(text, index + 2) {
                    LongBracket::Unclosed => return None,
                    LongBracket::End(end) => index = end,
                    LongBracket::Not => {
                        index = text[index..].find('\n').map_or(text.len(), |at| index + at);
                    }
                }
            }
            _ => index += 1,
        }
    }
    None
}

/// `(^|[^\w.:])query\s*$` over at most the last 64 bytes.
fn after_query(before: &str) -> bool {
    let trimmed = before.trim_end_matches(is_js_whitespace);
    let Some(head) = trimmed.strip_suffix("query") else {
        return false;
    };
    head.chars().next_back().is_none_or(|character| {
        !(character.is_alphanumeric() || matches!(character, '_' | '.' | ':'))
    })
}

fn skip_quoted(bytes: &[u8], start: usize, quote: u8) -> Option<usize> {
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'\n' => return None,
            byte if byte == quote => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

enum LongBracket {
    Not,
    Unclosed,
    End(usize),
}

/// A Lua long bracket `[==[ … ]==]` starting at `start`.
fn long_bracket_end(text: &str, start: usize) -> LongBracket {
    let rest = &text[start..];
    let Some(after) = rest.strip_prefix('[') else {
        return LongBracket::Not;
    };
    let level = after.bytes().take_while(|byte| *byte == b'=').count();
    if after.as_bytes().get(level) != Some(&b'[') {
        return LongBracket::Not;
    }
    let close = format!("]{}]", "=".repeat(level));
    let open_len = level + 2;
    match rest[open_len..].find(&close) {
        Some(at) => LongBracket::End(start + open_len + at + close.len()),
        None => LongBracket::Unclosed,
    }
}

/// `^\s*(?:(local)\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=(?!=)`: the name of a
/// `${name = expr}` or `${local name = expr}`. As in the regular
/// expression, `${local = 1}` assigns a variable named `local`.
fn assignment(body: &str) -> Option<(String, bool)> {
    let rest = body.trim_start_matches(is_js_whitespace);
    if let Some(after) = rest.strip_prefix("local") {
        let trimmed = after.trim_start_matches(is_js_whitespace);
        if trimmed.len() < after.len() {
            if let Some(name) = assigned_name(trimmed) {
                return Some((name, true));
            }
        }
    }
    assigned_name(rest).map(|name| (name, false))
}

/// `([A-Za-z_][A-Za-z0-9_]*)\s*=(?!=)` at the start of `text`.
fn assigned_name(text: &str) -> Option<String> {
    let name_len = text
        .char_indices()
        .take_while(|(at, character)| {
            character.is_ascii_alphabetic()
                || *character == '_'
                || (*at > 0 && character.is_ascii_digit())
        })
        .count();
    if name_len == 0 {
        return None;
    }
    let after = text[name_len..].trim_start_matches(is_js_whitespace);
    let value = after.strip_prefix('=')?;
    (!value.starts_with('=')).then(|| text[..name_len].to_string())
}

/// Characters a mention name never holds (`atMentionRegex`).
fn mention_excluded(character: char) -> bool {
    character.is_whitespace() || "!@#$%^&*(),.?\":{}|<>\\/'\u{2019}".contains(character)
}

/// The length of the mention name at the start of `text` (after `@`).
fn mention_name_len(text: &str) -> Option<usize> {
    let mut chars = text.char_indices().peekable();
    // `\d*` then one non-digit name character.
    while chars
        .peek()
        .is_some_and(|(_, character)| character.is_ascii_digit())
    {
        chars.next();
    }
    let (_, first) = chars.next()?;
    if first.is_ascii_digit() || mention_excluded(first) {
        return None;
    }
    let name_char = |character: char| !mention_excluded(character);
    // The digits and first character are name characters too.
    let mut end = text
        .char_indices()
        .find(|(_, character)| !name_char(*character))
        .map_or(text.len(), |(at, _)| at);
    loop {
        let rest = &text[end..];
        let Some(joiner) = rest.chars().next() else {
            break;
        };
        let after = &rest[joiner.len_utf8()..];
        let tail = after.chars().take_while(|character| name_char(*character));
        let tail_len = tail.map(char::len_utf8).sum::<usize>();
        match joiner {
            '.' if tail_len > 0 => end += 1 + tail_len,
            '\'' | '\u{2019}' if tail_len > 0 => {
                // A possessive `'s` never joins.
                let mut tail_chars = after.chars();
                let possessive = matches!(tail_chars.next(), Some('s' | 'S'))
                    && tail_chars.next().is_none_or(|next| !name_char(next));
                if possessive {
                    break;
                }
                end += joiner.len_utf8() + tail_len;
            }
            _ => break,
        }
    }
    Some(end)
}

fn scan_mentions(source: &str, inline: &dyn Fn(usize) -> bool) -> Vec<Mention> {
    let mut mentions = Vec::new();
    for (at, _) in source.match_indices('@') {
        if !inline(at) {
            continue;
        }
        if let Some(previous) = source[..at].chars().next_back() {
            if previous.is_alphanumeric() || matches!(previous, '_' | '.' | '@' | '+' | '-') {
                continue;
            }
        }
        let Some(len) = mention_name_len(&source[at + 1..]) else {
            continue;
        };
        mentions.push(Mention {
            name: source[at + 1..at + 1 + len].to_string(),
            byte_offset: at,
            signature: false,
        });
    }
    mark_signatures(source, &mut mentions);
    mentions
}

/// Marks the mentions of a line-ending `-- @a @b` (also `—` or `–`).
fn mark_signatures(source: &str, mentions: &mut [Mention]) {
    let mut index = 0;
    while index < mentions.len() {
        let offset = mentions[index].byte_offset;
        let line_start = source[..offset].rfind('\n').map_or(0, |at| at + 1);
        let line_end = source[offset..]
            .find('\n')
            .map_or(source.len(), |at| offset + at);
        let on_line = mentions[index..]
            .iter()
            .take_while(|mention| mention.byte_offset < line_end)
            .count();
        let group = index..index + on_line;
        if let Some(first) = group
            .clone()
            .find(|&at| is_signature(source, line_start, line_end, &mentions[at..group.end]))
        {
            for mention in &mut mentions[first..group.end] {
                mention.signature = true;
            }
        }
        index = group.end;
    }
}

/// Whether `mentions`, the last ones on their line, follow a `--`, `—`, or
/// `–` marker that starts its block or follows a blank, with nothing but
/// blanks between them and after them.
fn is_signature(source: &str, line_start: usize, line_end: usize, mentions: &[Mention]) -> bool {
    let line = &source[line_start..line_end];
    let first = mentions[0].byte_offset - line_start;
    let before = line[..first].trim_end_matches([' ', '\t']);
    let Some(marker) = ["--", "\u{2014}", "\u{2013}"]
        .into_iter()
        .find(|marker| before.ends_with(marker))
    else {
        return false;
    };
    let head = &before[..before.len() - marker.len()];
    if !(head.trim().is_empty() || head.ends_with(char::is_whitespace)) {
        return false;
    }
    let mut rest = &line[first..];
    for (number, mention) in mentions.iter().enumerate() {
        let text = &source[mention.byte_offset..mention.byte_offset + 1 + mention.name.len()];
        let trimmed = rest.trim_start_matches([' ', '\t']);
        // Names after the first must be separated.
        if number > 0 && trimmed.len() == rest.len() {
            return false;
        }
        let Some(after) = trimmed.strip_prefix(text) else {
            return false;
        };
        rest = after;
    }
    rest.trim().is_empty()
}

/// `[name: value]` and `[name:: value]` with `name` of `[\w$]+`, brackets
/// nesting inside the value, and not followed by `(` (a Markdown link).
fn scan_attributes(source: &str, inline: &dyn Fn(usize) -> bool) -> Vec<Attribute> {
    let bytes = source.as_bytes();
    let mut attributes = Vec::new();
    let mut index = 0;
    while let Some(found) = source[index..].find('[') {
        let start = index + found;
        index = start + 1;
        if !inline(start) || bytes.get(start + 1) == Some(&b'[') {
            continue;
        }
        let name_len = source[start + 1..]
            .char_indices()
            .take_while(|(_, character)| {
                character.is_alphanumeric() || matches!(character, '_' | '$')
            })
            .map(|(_, character)| character.len_utf8())
            .sum::<usize>();
        if name_len == 0 {
            continue;
        }
        let colon = start + 1 + name_len;
        if bytes.get(colon) != Some(&b':') {
            continue;
        }
        let mut value_start = colon + 1;
        if bytes.get(value_start) == Some(&b':') {
            value_start += 1;
        }
        while matches!(bytes.get(value_start), Some(b' ' | b'\t')) {
            value_start += 1;
        }
        let mut depth = 1_usize;
        let mut end = None;
        for (at, byte) in bytes.iter().enumerate().skip(value_start) {
            match byte {
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(at);
                        break;
                    }
                }
                b'\n' => break,
                _ => {}
            }
        }
        let Some(end) = end else {
            continue;
        };
        if bytes.get(end + 1) == Some(&b'(') {
            continue;
        }
        attributes.push(Attribute {
            name: source[start + 1..colon].to_string(),
            value: source[value_start..end].trim().to_string(),
            range: start..end + 1,
        });
        index = end + 1;
    }
    attributes
}

/// The 1-based line of a byte offset, for reports.
#[must_use]
pub fn construct_line(source: &str, offset: usize) -> usize {
    line_of(source, offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_directives_and_page_variables() {
        let source = "Total ${count + 1} and ${x = 3} ${local y = {a = 1}}\n\
             ${query[[from p = index.tag \"page\" where p.name == \"}\"]]}\n\
             `${code}` ${eq == 2} \\${escaped}\n\n${open\n";
        let constructs = page_constructs(source);
        let kinds = constructs
            .directives
            .iter()
            .map(|directive| (&source[directive.range.clone()], directive.kind.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                ("${count + 1}", DirectiveKind::Expression),
                (
                    "${x = 3}",
                    DirectiveKind::Assignment {
                        name: "x".into(),
                        local: false
                    }
                ),
                (
                    "${local y = {a = 1}}",
                    DirectiveKind::Assignment {
                        name: "y".into(),
                        local: true
                    }
                ),
                (
                    "${query[[from p = index.tag \"page\" where p.name == \"}\"]]}",
                    DirectiveKind::Expression
                ),
                ("${eq == 2}", DirectiveKind::Expression),
            ]
        );
        assert_eq!(constructs.problems.len(), 1);
        assert!(constructs.problems[0].message.contains("Unclosed"));
        assert!(constructs.in_directive(source.find("query").unwrap()));
    }

    #[test]
    fn reads_baked_sections() {
        let source = "<!--#lua query[[from index.tag \"task\"]] -->\n* a\n<!--/lua-->\n\
             <!--#lua open -->\nrest\n";
        let constructs = page_constructs(source);
        assert_eq!(constructs.baked_sections.len(), 1);
        let section = &constructs.baked_sections[0];
        assert_eq!(section.expression, "query[[from index.tag \"task\"]]");
        assert_eq!(&source[section.body.clone()], "\n* a\n");
        // The opener's expression is not a `${…}` directive.
        assert!(constructs.directives.is_empty());
        assert_eq!(constructs.problems.len(), 1);
    }

    #[test]
    fn reads_mentions_and_signatures() {
        let source = "Ask @pete and @Chris's team, not pete@example.com or @1.\n\
             Thanks -- @zef @ada\nre--@nope\n`@code`\nAsk @bo -- @cy\n";
        let mentions = page_constructs(source)
            .mentions
            .into_iter()
            .map(|mention| (mention.name, mention.signature))
            .collect::<Vec<_>>();
        assert_eq!(
            mentions,
            [
                ("pete".to_string(), false),
                ("Chris".to_string(), false),
                ("zef".to_string(), true),
                ("ada".to_string(), true),
                ("bo".to_string(), false),
                ("cy".to_string(), true),
            ]
        );
    }

    #[test]
    fn reads_attributes_task_states_admonitions_and_fences() {
        let source = "- [TODO] call [due: 2026-01-02] [owner:: [[Pete]]]\n- [x] done\n\
             - [ ] open [not](link)\n\n> **Warning** careful\n> more\n\n> [!note] gh\n\n\
             > plain quote\n\n```space-lua\nx = 1\n```\n\n```#task\nname: a\n```\n\n\
             ```#contact\nname: b\n```\n\n```data\nv: 1\n```\n";
        let constructs = page_constructs(source);
        assert_eq!(
            constructs
                .attributes
                .iter()
                .map(|attribute| (attribute.name.as_str(), attribute.value.as_str()))
                .collect::<Vec<_>>(),
            [("due", "2026-01-02"), ("owner", "[[Pete]]")]
        );
        assert_eq!(
            constructs
                .task_states
                .iter()
                .map(|task| (
                    task.state.as_str(),
                    &source[task.byte_offset..task.byte_offset + 6]
                ))
                .collect::<Vec<_>>(),
            [("TODO", "[TODO]")]
        );
        assert_eq!(
            constructs
                .admonitions
                .iter()
                .map(|admonition| admonition.kind.as_str())
                .collect::<Vec<_>>(),
            ["warning", "note"]
        );
        assert_eq!(
            constructs
                .fences
                .iter()
                .map(|fence| fence.kind.clone())
                .collect::<Vec<_>>(),
            [
                FenceKind::SpaceLua,
                FenceKind::DataBlock {
                    tag: "task".into(),
                    shadows_builtin: true
                },
                FenceKind::DataBlock {
                    tag: "contact".into(),
                    shadows_builtin: false
                },
                FenceKind::DataBlock {
                    tag: "data".into(),
                    shadows_builtin: false
                },
            ]
        );
        assert_eq!(constructs.problems.len(), 1);
        assert!(constructs.problems[0].message.contains("#task"));
    }
}
