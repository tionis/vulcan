//! Messages built with explicit Telegram `entities`, never a parse mode:
//! nothing needs escaping and no agent text becomes markup
//! (`docs/specs/chat-interface.md` §5.1). Offsets and lengths count UTF-16
//! code units, as the Bot API does.

use serde::Serialize;

/// Telegram's longest message text.
pub const MAX_MESSAGE_UNITS: usize = 4096;

/// One formatting span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entity {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub offset: usize,
    pub length: usize,
    /// A `text_link`'s address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A `pre` block's language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Formatting of agent text, dropped when Telegram refuses it, as
    /// opposed to the bot's own chrome.
    #[serde(skip)]
    pub formatting: bool,
}

impl Entity {
    /// A chrome span of `kind`.
    #[must_use]
    pub fn new(kind: &'static str, offset: usize, length: usize) -> Self {
        Self {
            kind,
            offset,
            length,
            url: None,
            language: None,
            formatting: false,
        }
    }
}

/// Message text with its entities.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RichText {
    pub text: String,
    pub entities: Vec<Entity>,
    units: usize,
    /// Set once a push was cut: nothing more is added after the `…`.
    full: bool,
}

impl RichText {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends text with no formatting.
    pub fn plain(&mut self, text: &str) -> &mut Self {
        self.push(text, None)
    }

    /// Appends bold text.
    pub fn bold(&mut self, text: &str) -> &mut Self {
        self.push(text, Some("bold"))
    }

    /// Appends a quote collapsed to a few lines until tapped.
    pub fn expandable_quote(&mut self, text: &str) -> &mut Self {
        self.push(text, Some("expandable_blockquote"))
    }

    /// Appends a preformatted block: the bot's own chrome, such as an
    /// ask's scope.
    pub fn pre(&mut self, text: &str) -> &mut Self {
        self.push(text, Some("pre"))
    }

    /// Appends italic text.
    pub fn italic(&mut self, text: &str) -> &mut Self {
        self.push(text, Some("italic"))
    }

    fn push(&mut self, text: &str, kind: Option<&'static str>) -> &mut Self {
        if self.full {
            return self;
        }
        let room = MAX_MESSAGE_UNITS.saturating_sub(self.units);
        self.full = utf16_len(text) > room;
        let text = clip_units(text, room);
        let length = utf16_len(&text);
        if let Some(kind) = kind.filter(|_| length > 0) {
            self.entities.push(Entity::new(kind, self.units, length));
        }
        self.units += length;
        self.text.push_str(&text);
        self
    }

    /// Marks everything appended since `from` (a [`Self::units`] value)
    /// as `kind`, around spans already inside it.
    pub fn mark(&mut self, kind: &'static str, from: usize) -> &mut Self {
        if self.units > from {
            let entity = Entity::new(kind, from, self.units - from);
            let at = self
                .entities
                .iter()
                .position(|existing| existing.offset >= from)
                .unwrap_or(self.entities.len());
            self.entities.insert(at, entity);
        }
        self
    }

    /// Appends formatted agent text in one expandable quote. The caller
    /// fits it first ([`super::markdown::Formatted::clipped`]); what does
    /// not fit is cut.
    pub fn quote_formatted(&mut self, body: &super::markdown::Formatted) -> &mut Self {
        if self.full {
            return self;
        }
        let start = self.units;
        let room = MAX_MESSAGE_UNITS.saturating_sub(start);
        let text = clip_units(&body.text, room);
        let length = utf16_len(&text);
        self.full = length < body.units();
        if length == 0 {
            return self;
        }
        self.entities
            .push(Entity::new("expandable_blockquote", start, length));
        for entity in &body.entities {
            if entity.offset >= length {
                continue;
            }
            self.entities.push(Entity {
                offset: start + entity.offset,
                length: entity.length.min(length - entity.offset),
                ..entity.clone()
            });
        }
        self.units += length;
        self.text.push_str(&text);
        self
    }

    /// The same message without the formatting of agent text: what is
    /// sent when Telegram refuses an entity's nesting or count.
    #[must_use]
    pub fn without_formatting(&self) -> Self {
        Self {
            entities: self
                .entities
                .iter()
                .filter(|entity| !entity.formatting)
                .cloned()
                .collect(),
            ..self.clone()
        }
    }

    /// The text's length in UTF-16 code units.
    #[must_use]
    pub fn units(&self) -> usize {
        self.units
    }
}

/// UTF-16 code units in `text`.
#[must_use]
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// `text` cut to at most `units` UTF-16 code units, ending in `…` when cut,
/// never splitting a character.
#[must_use]
pub fn clip_units(text: &str, units: usize) -> String {
    if utf16_len(text) <= units {
        return text.to_string();
    }
    let budget = units.saturating_sub(1);
    let mut used = 0;
    let mut clipped = String::new();
    for character in text.chars() {
        used += character.len_utf16();
        if used > budget {
            break;
        }
        clipped.push(character);
    }
    if units > 0 {
        clipped.push('…');
    }
    clipped
}

/// A single display line: control and bidirectional formatting characters
/// removed, whitespace runs collapsed to one space.
#[must_use]
pub fn single_line(text: &str) -> String {
    vulcan_app::hub::sanitize_title(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities_count_utf16_units_and_clip_at_the_limit() {
        let mut message = RichText::new();
        message
            .bold("🚨 ana")
            .plain("\n")
            .expandable_quote("Title\n\nBody");
        assert_eq!(message.text, "🚨 ana\nTitle\n\nBody");
        assert_eq!(
            message.entities,
            [
                Entity::new("bold", 0, 6),
                Entity::new("expandable_blockquote", 7, 11),
            ]
        );

        let mut long = RichText::new();
        long.plain(&"a".repeat(4090)).bold("🙂🙂🙂🙂");
        assert!(long.units() <= MAX_MESSAGE_UNITS);
        assert!(long.text.ends_with('…'));
        assert_eq!(long.entities[0].offset, 4090);
        assert_eq!(long.entities[0].length, 5, "two emoji and the ellipsis");
        long.bold("more");
        assert_eq!(long.entities.len(), 1, "nothing fits after the limit");
    }

    #[test]
    fn clipping_never_splits_a_character() {
        assert_eq!(clip_units("héllo", 3), "hé…");
        assert_eq!(clip_units("🙂🙂", 3), "🙂…");
    }

    #[test]
    fn marks_wrap_spans_and_formatted_quotes_shift_their_entities() {
        let mut message = RichText::new();
        let start = message.units();
        message
            .plain("a ")
            .italic("b")
            .mark("bold", start)
            .plain("\n");
        let body = super::super::markdown::markdown_entities(
            "**x** y",
            &vulcan_app::hub::markdown::LinkPolicy::default(),
            &|_| None,
        );
        message.quote_formatted(&body);
        assert_eq!(message.text, "a b\nx y");
        let spans: Vec<_> = message
            .entities
            .iter()
            .map(|entity| (entity.kind, entity.offset, entity.length, entity.formatting))
            .collect();
        assert_eq!(
            spans,
            [
                ("bold", 0, 3, false),
                ("italic", 2, 1, false),
                ("expandable_blockquote", 4, 3, false),
                ("bold", 4, 1, true),
            ]
        );
        assert_eq!(message.without_formatting().entities.len(), 3);
    }
}
