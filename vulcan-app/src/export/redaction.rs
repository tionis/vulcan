//! Redaction of links whose targets a publication leaves out (9.41).
//!
//! A redacted link publishes neither the target's title nor its path. It is
//! replaced by a configurable placeholder (empty by default), or by its
//! explicit alias when the profile keeps aliases; an embed is dropped.

use super::ExportLinkRecord;

/// How a publication replaces a link to a note it must not reveal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkRedaction {
    /// Text that replaces a redacted link. Empty by default, so a sentence
    /// shows no sign that something was left out.
    pub placeholder: String,
    /// Keep the link's explicit alias (or a Markdown link's text) instead of
    /// the placeholder. Off by default: an alias can name a secret too.
    pub keep_alias: bool,
}

impl LinkRedaction {
    #[must_use]
    pub fn new(placeholder: Option<&str>, keep_alias: Option<bool>) -> Self {
        Self {
            placeholder: placeholder.unwrap_or_default().to_string(),
            keep_alias: keep_alias.unwrap_or(false),
        }
    }

    /// The text that replaces `link`; `escape` makes an alias plain text in
    /// the output format.
    #[must_use]
    pub fn replacement(&self, link: &ExportLinkRecord, escape: impl Fn(&str) -> String) -> String {
        if link.link_kind.eq_ignore_ascii_case("embed") {
            return String::new();
        }
        if self.keep_alias {
            if let Some(alias) = explicit_alias(link) {
                return escape(alias);
            }
        }
        self.placeholder.clone()
    }
}

/// The author-written label of a link: a wikilink's `|alias` or a Markdown
/// link's text, never the target path a bare wikilink shows.
fn explicit_alias(link: &ExportLinkRecord) -> Option<&str> {
    let display = link.display_text.as_deref()?.trim();
    if display.is_empty() {
        return None;
    }
    if link.link_kind.eq_ignore_ascii_case("markdown") {
        return Some(display);
    }
    // A wikilink without `|` reports its target as display text.
    let authored = link.raw_text.trim_start_matches('!');
    authored.contains('|').then_some(display)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(kind: &str, raw: &str, display: Option<&str>) -> ExportLinkRecord {
        ExportLinkRecord {
            source_document_path: "Player.md".to_string(),
            raw_text: raw.to_string(),
            link_kind: kind.to_string(),
            display_text: display.map(str::to_string),
            target_path_candidate: Some("GM Secret".to_string()),
            target_heading: None,
            target_block: None,
            resolved_target_path: Some("GM Secret.md".to_string()),
            origin_context: "body".to_string(),
            byte_offset: 0,
            resolved_target_extension: Some("md".to_string()),
        }
    }

    #[test]
    fn redaction_drops_titles_aliases_and_embeds_by_default() {
        let redaction = LinkRedaction::default();
        let escape = str::to_string;
        assert_eq!(
            redaction.replacement(
                &link("wikilink", "[[GM Secret]]", Some("GM Secret")),
                escape
            ),
            ""
        );
        assert_eq!(
            redaction.replacement(
                &link("wikilink", "[[GM Secret|harmless]]", Some("harmless")),
                escape
            ),
            ""
        );
        assert_eq!(
            redaction.replacement(&link("embed", "![[GM Secret]]", None), escape),
            ""
        );
    }

    #[test]
    fn redaction_uses_the_placeholder_and_keeps_only_explicit_aliases() {
        let redaction = LinkRedaction::new(Some("(elsewhere)"), Some(true));
        let escape = str::to_string;
        assert_eq!(
            redaction.replacement(
                &link("wikilink", "[[GM Secret]]", Some("GM Secret")),
                escape
            ),
            "(elsewhere)"
        );
        assert_eq!(
            redaction.replacement(
                &link("wikilink", "[[GM Secret|harmless]]", Some("harmless")),
                escape
            ),
            "harmless"
        );
        assert_eq!(
            redaction.replacement(
                &link("markdown", "[the tower](GM%20Secret.md)", Some("the tower")),
                escape
            ),
            "the tower"
        );
        assert_eq!(
            redaction.replacement(&link("embed", "![[GM Secret|x]]", Some("x")), escape),
            ""
        );
    }
}
