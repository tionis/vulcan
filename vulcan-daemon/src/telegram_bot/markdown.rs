//! Agent Markdown as Telegram text with explicit entities, never a parse
//! mode (`docs/specs/hub-attention.md` §7.2 "Markdown → entities"). Bold,
//! italic, strikethrough, code, pre and links become entities; headings are
//! bold; lists, checkboxes, quotes, rules, tables, images and footnotes
//! become plain text marks; raw HTML stays text. Offsets count UTF-16 code
//! units, as the Bot API does.

use pulldown_cmark::{BlockQuoteKind, CodeBlockKind, Event, LinkType, Parser, Tag, TagEnd};
use vulcan_app::hub::markdown::{image_name, safe_link, wikilink_note, LinkPolicy};

use super::render::{utf16_len, Entity};

/// The most entities a body carries; past them the body stays plain, so a
/// message never exceeds Telegram's entity limit (100) with its chrome.
pub const MAX_BODY_ENTITIES: usize = 90;
/// Ends a body cut at a paragraph boundary.
pub const CONTINUES: &str = "\n\n… continues in the app";
/// Ends a body cut inside a paragraph.
pub const CONTINUES_MID: &str = "…\n\n… continues in the app";

/// Formatted body text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Formatted {
    pub text: String,
    /// Offsets relative to the start of `text`, containers before what
    /// they contain.
    pub entities: Vec<Entity>,
    /// Where top-level blocks end: places a cut leaves whole paragraphs.
    breaks: Vec<usize>,
    /// Ranges a cut may not fall inside: a link and the host shown after it.
    atomic: Vec<(usize, usize)>,
    units: usize,
}

impl Formatted {
    /// The text's length in UTF-16 code units.
    #[must_use]
    pub fn units(&self) -> usize {
        self.units
    }

    /// Appends unformatted text (attachment lines).
    pub fn push_plain(&mut self, text: &str) {
        self.units += utf16_len(text);
        self.text.push_str(text);
    }

    /// The body cut to at most `units`, ending in "… continues in the app"
    /// when cut: at the last paragraph boundary that fits, else at the last
    /// character boundary outside a link. Entities crossing the cut end at
    /// it, except links, which are dropped rather than shown without their
    /// host.
    #[must_use]
    pub fn clipped(&self, units: usize) -> (Self, bool) {
        if self.units <= units {
            return (self.clone(), false);
        }
        let budget = units.saturating_sub(utf16_len(CONTINUES_MID));
        let paragraph = self
            .breaks
            .iter()
            .copied()
            .filter(|&end| end > 0 && end <= budget)
            .max();
        let (cut, tail) = if let Some(end) = paragraph {
            (end, CONTINUES)
        } else {
            let mut cut = floor_boundary(&self.text, budget);
            while let Some(&(start, _)) = self
                .atomic
                .iter()
                .find(|&&(start, end)| start < cut && cut < end)
            {
                cut = start;
            }
            (cut, CONTINUES_MID)
        };
        let byte = byte_index(&self.text, cut);
        let mut text = self.text[..byte].trim_end().to_string();
        let kept = utf16_len(&text);
        text.push_str(tail);
        let entities = self
            .entities
            .iter()
            .filter_map(|entity| {
                if entity.offset >= kept {
                    return None;
                }
                if entity.offset + entity.length <= kept {
                    return Some(entity.clone());
                }
                (entity.kind != "text_link").then(|| Entity {
                    length: kept - entity.offset,
                    ..entity.clone()
                })
            })
            .collect();
        let units = utf16_len(&text);
        (
            Self {
                text,
                entities,
                breaks: Vec::new(),
                atomic: Vec::new(),
                units,
            },
            true,
        )
    }
}

/// The largest UTF-16 offset at most `units` that does not split a
/// character.
fn floor_boundary(text: &str, units: usize) -> usize {
    let mut used = 0;
    for character in text.chars() {
        let next = used + character.len_utf16();
        if next > units {
            break;
        }
        used = next;
    }
    used
}

/// The byte index of UTF-16 offset `units`, which is a character boundary.
fn byte_index(text: &str, units: usize) -> usize {
    let mut used = 0;
    for (index, character) in text.char_indices() {
        if used >= units {
            return index;
        }
        used += character.len_utf16();
    }
    text.len()
}

/// Whether a `/`, `@` or `#` after `previous` may start a word, which
/// Telegram would make a command, mention or hashtag: after anything but a
/// letter, digit or `_` (Telegram accepts punctuation such as `(`, `"`,
/// `-` or `:` before them). Telegram starts no command after `/`, `<` or
/// `>`, so `</b>` stays as written.
fn starts_word(previous: Option<char>, character: char) -> bool {
    let after_word = |previous: char| previous.is_alphanumeric() || previous == '_';
    match character {
        '/' => previous.is_none_or(|previous| !after_word(previous) && !"/<>".contains(previous)),
        '@' | '#' => previous.is_none_or(|previous| !after_word(previous)),
        _ => false,
    }
}

/// Agent text for a single line or quote: bidirectional overrides removed
/// and commands, mentions and hashtags broken with a zero-width joiner, so
/// Telegram links none of them.
#[must_use]
pub fn neutralized(text: &str) -> String {
    inert(text, None)
}

/// `text` with bidirectional overrides removed and every command, mention
/// and hashtag broken, code included: a code entity can be dropped (by the
/// entity cap or a fallback without formatting), and its text must stay
/// inert then too.
fn inert(text: &str, mut previous: Option<char>) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars().filter(|&character| !is_bidi(character)) {
        out.push(character);
        if starts_word(previous, character) {
            out.push('\u{200D}');
        }
        previous = Some(character);
    }
    out
}

fn is_bidi(character: char) -> bool {
    matches!(
        character,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

struct Open {
    kind: &'static str,
    start: usize,
    url: Option<String>,
}

#[derive(Default)]
struct LinkOpen {
    /// Whether a `text_link` entity was opened.
    entity: bool,
    start: usize,
    /// Shown after the link: ` (host)`.
    suffix: Option<String>,
    host: String,
}

#[derive(Default)]
struct Writer {
    out: Formatted,
    open: Vec<Open>,
    links: Vec<LinkOpen>,
    lists: Vec<Option<u64>>,
    quote: usize,
    /// A block separator to write before the next content: `true` for a
    /// blank line.
    pending: Option<bool>,
    /// The list marker to write before an item's first content.
    bullet: Option<String>,
    previous: Option<char>,
    image: Option<(String, String)>,
    table: Option<usize>,
    code: Option<(String, Option<String>)>,
}

impl Writer {
    fn raw(&mut self, text: &str) {
        if let Some(last) = text.chars().last() {
            self.previous = Some(last);
        }
        self.out.push_plain(text);
    }

    fn prefix(&self) -> String {
        let mut prefix = "▎ ".repeat(self.quote);
        prefix.push_str(&"  ".repeat(self.lists.len()));
        prefix
    }

    fn flush(&mut self) {
        if let Some(blank) = self.pending.take() {
            if !self.out.text.is_empty() {
                self.raw(if blank { "\n\n" } else { "\n" });
                let prefix = self.prefix();
                self.raw(&prefix);
            } else if self.quote > 0 {
                let prefix = self.prefix();
                self.raw(&prefix);
            }
        }
        if let Some(bullet) = self.bullet.take() {
            self.raw(&bullet);
        }
    }

    /// Text the reader sees as written: newlines continue the current
    /// quote and list indentation, and commands, mentions and hashtags are
    /// broken.
    fn content(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.flush();
        let mut out = String::with_capacity(text.len());
        let mut previous = self.previous;
        for character in text.chars() {
            if is_bidi(character) {
                continue;
            }
            if character == '\n' {
                out.push('\n');
                out.push_str(&self.prefix());
                previous = Some(' ');
                continue;
            }
            out.push(character);
            if starts_word(previous, character) {
                out.push('\u{200D}');
            }
            previous = Some(character);
        }
        self.raw(&out);
        self.previous = previous;
    }

    fn block(&mut self) {
        if self.lists.is_empty() && self.quote == 0 && !self.out.text.is_empty() {
            self.out.breaks.push(self.out.units);
        }
        self.pending = Some(self.lists.is_empty());
    }

    fn open(&mut self, kind: &'static str, url: Option<String>) {
        self.flush();
        self.open.push(Open {
            kind,
            start: self.out.units,
            url,
        });
    }

    fn close(&mut self, kind: &'static str) {
        let Some(index) = self.open.iter().rposition(|open| open.kind == kind) else {
            return;
        };
        let open = self.open.remove(index);
        self.entity(open.kind, open.start, open.url, None);
    }

    fn entity(
        &mut self,
        kind: &'static str,
        start: usize,
        url: Option<String>,
        language: Option<String>,
    ) {
        let length = self.out.units - start;
        if length > 0 {
            self.out.entities.push(Entity {
                kind,
                offset: start,
                length,
                url,
                language,
                formatting: true,
            });
        }
    }

    /// Code and pre may not sit inside other formatting.
    fn code_allowed(&self) -> bool {
        self.open.is_empty() && self.links.iter().all(|link| !link.entity)
    }

    fn inline_code(&mut self, text: &str) {
        if self.code_allowed() {
            self.flush();
            let start = self.out.units;
            let text = inert(text, self.previous);
            self.raw(&text);
            self.entity("code", start, None, None);
        } else {
            self.content(text);
        }
    }

    fn start_code(&mut self, kind: CodeBlockKind<'_>) {
        self.block();
        let language = match kind {
            CodeBlockKind::Fenced(language) => {
                let language: String = language
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || "+-_#.".contains(*c))
                    .take(32)
                    .collect();
                (!language.is_empty()).then_some(language)
            }
            CodeBlockKind::Indented => None,
        };
        self.code = Some((String::new(), language));
    }

    fn start_link(
        &mut self,
        link_type: LinkType,
        dest_url: &str,
        policy: &LinkPolicy<'_>,
        wikilink: &dyn Fn(&str) -> Option<String>,
    ) {
        self.flush();
        let mut link = LinkOpen {
            start: self.out.units,
            ..LinkOpen::default()
        };
        let url = if matches!(link_type, LinkType::WikiLink { .. }) {
            wikilink_note(dest_url).and_then(wikilink)
        } else {
            safe_link(dest_url, policy).map(|safe| {
                let warning = if safe.punycode { " ⚠" } else { "" };
                link.suffix = Some(format!(" ({}{warning})", safe.host));
                link.host = safe.host;
                safe.href
            })
        };
        if let Some(url) = url {
            link.entity = true;
            self.open.push(Open {
                kind: "text_link",
                start: link.start,
                url: Some(url),
            });
        }
        self.links.push(link);
    }

    fn start(
        &mut self,
        tag: Tag<'_>,
        policy: &LinkPolicy<'_>,
        wikilink: &dyn Fn(&str) -> Option<String>,
    ) {
        match tag {
            Tag::Paragraph => {
                if self.bullet.is_none() {
                    self.block();
                }
            }
            Tag::Heading { .. } => {
                self.block();
                self.open("bold", None);
            }
            Tag::BlockQuote(kind) => {
                self.block();
                self.quote += 1;
                if let Some(kind) = kind {
                    let label = match kind {
                        BlockQuoteKind::Note => "Note",
                        BlockQuoteKind::Tip => "Tip",
                        BlockQuoteKind::Important => "Important",
                        BlockQuoteKind::Warning => "Warning",
                        BlockQuoteKind::Caution => "Caution",
                    };
                    self.open("bold", None);
                    self.content(label);
                    self.close("bold");
                    self.pending = Some(false);
                }
            }
            Tag::CodeBlock(kind) => self.start_code(kind),
            Tag::List(start) => {
                if self.bullet.is_none() {
                    self.block();
                } else {
                    self.flush();
                }
                self.lists.push(start);
            }
            Tag::Item => {
                // An item starts its own line: the quote marks, then its
                // indented marker, written with its first content.
                let blank = self.pending.take() == Some(true);
                if !self.out.text.is_empty() {
                    self.raw(if blank { "\n\n" } else { "\n" });
                    let quote = "▎ ".repeat(self.quote);
                    self.raw(&quote);
                }
                let indent = "  ".repeat(self.lists.len().saturating_sub(1));
                let marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}. ");
                        *number += 1;
                        marker
                    }
                    _ => "• ".to_string(),
                };
                self.bullet = Some(format!("{indent}{marker}"));
            }
            Tag::FootnoteDefinition(label) => {
                self.block();
                self.flush();
                // Written with the definition's first content, like a
                // list marker.
                self.bullet = Some(neutralized(&format!("[{label}]: ")));
            }
            Tag::Table(_) => {
                self.block();
                self.table = Some(0);
            }
            Tag::Emphasis => self.open("italic", None),
            Tag::Strong => self.open("bold", None),
            Tag::Strikethrough => self.open("strikethrough", None),
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => self.start_link(link_type, &dest_url, policy, wikilink),
            Tag::Image { dest_url, .. } => {
                self.image = Some((String::new(), dest_url.to_string()));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Heading(_) | TagEnd::Strong => self.close("bold"),
            TagEnd::BlockQuote(_) => {
                self.quote = self.quote.saturating_sub(1);
                self.pending = Some(self.lists.is_empty());
            }
            TagEnd::CodeBlock => {
                let (code, language) = self.code.take().unwrap_or_default();
                let code = code.strip_suffix('\n').unwrap_or(&code).to_string();
                self.flush();
                let start = self.out.units;
                let code = inert(&code, self.previous);
                self.raw(&code);
                self.entity("pre", start, None, language);
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.bullet = None;
                self.pending = Some(self.lists.is_empty());
            }
            TagEnd::Item => {
                // An empty item still shows its marker.
                if let Some(bullet) = self.bullet.take() {
                    self.raw(&bullet);
                }
            }
            TagEnd::Emphasis => self.close("italic"),
            TagEnd::Strikethrough => self.close("strikethrough"),
            TagEnd::Link => {
                let Some(link) = self.links.pop() else {
                    return;
                };
                if link.entity && self.out.units == link.start {
                    // An empty link text shows its host.
                    let host = link.host.clone();
                    self.content(&host);
                }
                if link.entity {
                    self.close("text_link");
                }
                if let Some(suffix) = link.suffix.filter(|_| link.entity) {
                    self.content(&suffix);
                    self.out.atomic.push((link.start, self.out.units));
                }
            }
            _ => {}
        }
    }

    fn event(
        &mut self,
        event: Event<'_>,
        policy: &LinkPolicy<'_>,
        wikilink: &dyn Fn(&str) -> Option<String>,
    ) {
        if let Some((alt, destination)) = self.image.as_mut() {
            match event {
                Event::End(TagEnd::Image) => {
                    let name = image_name(alt, destination);
                    self.image = None;
                    self.content(&format!("🖼 {name}"));
                }
                Event::Text(text) | Event::Code(text) => alt.push_str(&text),
                _ => {}
            }
            return;
        }
        if let Some(rows) = self.table.as_mut() {
            match event {
                Event::End(TagEnd::TableRow) => *rows += 1,
                Event::End(TagEnd::Table) => {
                    let rows = *rows;
                    self.table = None;
                    self.open("italic", None);
                    let noun = if rows == 1 { "row" } else { "rows" };
                    self.content(&format!("table, {rows} {noun}"));
                    self.close("italic");
                }
                _ => {}
            }
            return;
        }
        if let Some((code, _)) = self.code.as_mut() {
            match event {
                Event::Text(text) => code.push_str(&text),
                Event::End(TagEnd::CodeBlock) => self.end(TagEnd::CodeBlock),
                _ => {}
            }
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag, policy, wikilink),
            Event::End(tag) => self.end(tag),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                self.content(&text);
            }
            Event::Code(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.inline_code(&text);
            }
            Event::FootnoteReference(label) => self.content(&format!("[{label}]")),
            Event::SoftBreak | Event::HardBreak => self.content("\n"),
            Event::Rule => {
                self.block();
                self.content("———");
            }
            Event::TaskListMarker(checked) => {
                let indent = "  ".repeat(self.lists.len().saturating_sub(1));
                self.bullet = Some(format!("{indent}{} ", if checked { "☑" } else { "☐" }));
            }
        }
    }
}

/// `source` as formatted Telegram text. Links follow
/// [`vulcan_app::hub::markdown::safe_link`] and show their host after them;
/// `[[wikilinks]]` become links through `wikilink`, else plain text.
#[must_use]
pub fn markdown_entities(
    source: &str,
    policy: &LinkPolicy<'_>,
    wikilink: &dyn Fn(&str) -> Option<String>,
) -> Formatted {
    let mut writer = Writer::default();
    for event in Parser::new_ext(source, vulcan_core::fragment_parser_options()) {
        writer.event(event, policy, wikilink);
    }
    let mut out = writer.out;
    if out.entities.len() > MAX_BODY_ENTITIES {
        // Code and pre are kept in preference to the rest: their text is
        // inert either way, but they show what is meant literally.
        out.entities
            .sort_by_key(|entity| !matches!(entity.kind, "code" | "pre"));
        out.entities.truncate(MAX_BODY_ENTITIES);
    }
    out.entities.sort_by(|left, right| {
        left.offset
            .cmp(&right.offset)
            .then(right.length.cmp(&left.length))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: LinkPolicy<'static> = LinkPolicy {
        own_origin: Some("https://hub.example"),
        app_path: Some("/mcp/app/"),
    };

    fn convert(source: &str) -> Formatted {
        markdown_entities(source, &POLICY, &|note| {
            Some(format!("https://hub.example/mcp/app/grimoire/n/{note}"))
        })
    }

    /// Each entity as (kind, covered text).
    fn spans(formatted: &Formatted) -> Vec<(&'static str, String)> {
        let units: Vec<u16> = formatted.text.encode_utf16().collect();
        formatted
            .entities
            .iter()
            .map(|entity| {
                (
                    entity.kind,
                    String::from_utf16(&units[entity.offset..entity.offset + entity.length])
                        .unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn inline_formatting_nests_and_headings_are_bold() {
        let formatted = convert("# Plan\n\nThis is **bold *and italic*** and ~~gone~~.");
        assert_eq!(formatted.text, "Plan\n\nThis is bold and italic and gone.");
        assert_eq!(
            spans(&formatted),
            [
                ("bold", "Plan".to_string()),
                ("bold", "bold and italic".to_string()),
                ("italic", "and italic".to_string()),
                ("strikethrough", "gone".to_string()),
            ]
        );
        assert!(formatted.entities.iter().all(|entity| entity.formatting));
    }

    #[test]
    fn code_and_pre_carry_no_nested_formatting() {
        let formatted = convert(
            "Run `cargo test` now.\n\n```rust title\nfn main() {}\n```\n\n**bold `code`** and $x^2$",
        );
        assert_eq!(
            formatted.text,
            "Run cargo test now.\n\nfn main() {}\n\nbold code and x^2"
        );
        assert_eq!(
            spans(&formatted),
            [
                ("code", "cargo test".to_string()),
                ("pre", "fn main() {}".to_string()),
                ("bold", "bold code".to_string()),
                ("code", "x^2".to_string()),
            ]
        );
        let pre = &formatted.entities[1];
        assert_eq!(pre.language.as_deref(), Some("rust"));
        // Code is made inert too: its entity may be dropped.
        let code = convert("`/undo @all #x`");
        assert_eq!(code.text, "/\u{200D}undo @\u{200D}all #\u{200D}x");
    }

    #[test]
    fn links_show_their_ascii_host_and_unsafe_ones_stay_text() {
        let formatted = convert(
            "[docs](https://user:secret@github.com/a) [shop](https://bücher.example/) \
             [x](javascript:alert(1)) [own](https://hub.example/mcp/hub/logout) [[Alpha#Plan]]",
        );
        assert_eq!(
            formatted.text,
            "docs (github.com) shop (xn--bcher-kva.example ⚠) x own Alpha#Plan"
        );
        let links: Vec<_> = formatted
            .entities
            .iter()
            .map(|entity| (entity.kind, entity.url.clone().unwrap_or_default()))
            .collect();
        assert_eq!(
            links,
            [
                ("text_link", "https://github.com/a".to_string()),
                ("text_link", "https://xn--bcher-kva.example/".to_string()),
                (
                    "text_link",
                    "https://hub.example/mcp/app/grimoire/n/Alpha".to_string()
                ),
            ]
        );
        // Without an app, a wikilink is plain text.
        let plain = markdown_entities("[[Alpha]]", &POLICY, &|_| None);
        assert_eq!(plain.text, "Alpha");
        assert!(plain.entities.is_empty());
        // Bidi and zero-width characters cannot disguise a link's host.
        let hidden = convert("[pay](https://ex\u{200B}ample.com\u{202E}/)");
        assert_eq!(hidden.text, "pay (example.com)");
    }

    #[test]
    fn lists_quotes_tables_images_and_rules_become_text_marks() {
        let formatted = convert(
            "- one\n  - nested\n- [x] done\n- [ ] open\n\n1. first\n2. second\n\n\
             > quoted\n> more\n\n| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n\n\
             ![chart](https://x.example/c.png) ![[diagram.png]]\n\n---\n\n<b>raw</b> note[^1]\n\n[^1]: Source",
        );
        assert_eq!(
            formatted.text,
            "• one\n  • nested\n☑ done\n☐ open\n\n1. first\n2. second\n\n\
             ▎ quoted\n▎ more\n\ntable, 2 rows\n\n🖼 chart 🖼 diagram.png\n\n———\n\n\
             <b>raw</b> note[1]\n\n[1]: Source"
        );
        assert!(spans(&formatted).contains(&("italic", "table, 2 rows".to_string())));
    }

    #[test]
    fn commands_mentions_and_tags_are_broken_and_bidi_is_dropped() {
        let formatted = convert("Ask @eric about #release, then /done. a@b.c x/y \u{202E}z");
        assert_eq!(
            formatted.text,
            "Ask @\u{200D}eric about #\u{200D}release, then /\u{200D}done. a@b.c x/y z"
        );
        assert_eq!(neutralized("@ana #x"), "@\u{200D}ana #\u{200D}x");
    }

    #[test]
    fn cuts_keep_paragraphs_and_never_split_characters_or_links() {
        let formatted = convert("**First** paragraph.\n\nSecond 🙂 paragraph is longer.");
        let (cut, was_cut) = formatted.clipped(45);
        assert!(was_cut);
        assert_eq!(cut.text, format!("First paragraph.{CONTINUES}"));
        assert_eq!(spans(&cut), [("bold", "First".to_string())]);
        assert!(cut.units() <= 45);

        // No paragraph fits: cut inside, on a character boundary, with the
        // bold span ending at the cut.
        let long = convert(&format!("**{}🙂🙂{}**", "a".repeat(20), "b".repeat(40)));
        let (cut, _) = long.clipped(22 + utf16_len(CONTINUES_MID));
        assert_eq!(cut.text, format!("{}🙂{CONTINUES_MID}", "a".repeat(20)));
        assert_eq!(cut.entities[0].length, 22);
        assert!(String::from_utf16(&cut.text.encode_utf16().collect::<Vec<_>>()).is_ok());

        // A cut never shows a link without its host.
        let linked =
            convert("see [the docs](https://github.com/a) now, and much more text after it");
        let (cut, _) = linked.clipped(10 + utf16_len(CONTINUES_MID));
        assert_eq!(cut.text, format!("see{CONTINUES_MID}"));
        assert!(cut.entities.is_empty());

        let (whole, was_cut) = linked.clipped(4096);
        assert!(!was_cut);
        assert_eq!(whole, linked);
    }

    #[test]
    fn entities_are_capped() {
        let formatted = convert(&"**b** ".repeat(200));
        assert_eq!(formatted.entities.len(), MAX_BODY_ENTITIES);
    }

    /// Text and code that would make a tappable command once formatting is
    /// gone: never written live.
    fn live_command(text: &str) -> bool {
        text.contains("/undo") || text.contains("@name") || text.contains("#tag")
    }

    #[test]
    fn code_inside_formatting_stays_inert() {
        for source in [
            "**`/undo`**",
            "_`/undo`_",
            "# `/undo`",
            "[`/undo`](https://github.com/a)",
            "`/undo`",
            "```\n/undo\n@name #tag\n```",
        ] {
            let formatted = convert(source);
            assert!(
                !live_command(&formatted.text),
                "{source:?}: {:?}",
                formatted.text
            );
        }
    }

    #[test]
    fn code_past_the_entity_cap_stays_inert_and_code_is_kept_first() {
        let source = format!("{}`/undo`", "**b** ".repeat(MAX_BODY_ENTITIES));
        let formatted = convert(&source);
        assert!(!live_command(&formatted.text), "{:?}", formatted.text);
        assert_eq!(formatted.entities.len(), MAX_BODY_ENTITIES);
        assert!(formatted
            .entities
            .iter()
            .any(|entity| entity.kind == "code"));
        assert!(formatted
            .entities
            .windows(2)
            .all(|pair| pair[0].offset <= pair[1].offset));
    }

    #[test]
    fn commands_after_punctuation_are_broken() {
        for source in [
            "(/undo)",
            "\"/undo\"",
            "-/undo",
            ":@name",
            ".#tag",
            "x(@name)",
        ] {
            let formatted = convert(source);
            assert!(
                !live_command(&formatted.text),
                "{source:?}: {:?}",
                formatted.text
            );
            assert!(!live_command(&neutralized(source)), "{source:?}");
        }
        // Inside words they stay as written.
        assert_eq!(convert("a@b.c x/y snake_#1").text, "a@b.c x/y snake_#1");
    }
}
