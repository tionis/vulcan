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
            self.entities.push(Entity {
                kind,
                offset: self.units,
                length,
            });
        }
        self.units += length;
        self.text.push_str(&text);
        self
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

/// Agent text made inert: a `/` that starts a word is followed by a zero
/// width joiner, so tapping `/undo` in an agent's post runs nothing.
#[must_use]
pub fn neutralize_commands(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at_word_start = true;
    for character in text.chars() {
        out.push(character);
        if character == '/' && at_word_start {
            out.push('\u{200D}');
        }
        at_word_start = character.is_whitespace();
    }
    out
}

/// A single display line: control and bidirectional formatting characters
/// removed, whitespace runs collapsed to one space.
#[must_use]
pub fn single_line(text: &str) -> String {
    vulcan_app::hub::sanitize_title(text)
}

/// Agent body text for a quote: bidirectional overrides removed (they
/// could reorder the bot's own lines around the quote) and commands made
/// inert. Newlines stay.
#[must_use]
pub fn agent_text(text: &str) -> String {
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            line.chars()
                .filter(|character| {
                    !matches!(
                        character,
                        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                    )
                })
                .collect()
        })
        .collect();
    neutralize_commands(&lines.join("\n"))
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
                Entity {
                    kind: "bold",
                    offset: 0,
                    length: 6
                },
                Entity {
                    kind: "expandable_blockquote",
                    offset: 7,
                    length: 11
                },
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
    fn commands_in_agent_text_are_inert() {
        assert_eq!(
            neutralize_commands("/undo or a/b, then /done"),
            "/\u{200D}undo or a/b, then /\u{200D}done"
        );
        assert_eq!(clip_units("héllo", 3), "hé…");
        assert_eq!(clip_units("🙂🙂", 3), "🙂…");
    }
}
