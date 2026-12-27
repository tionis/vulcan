//! `@type` annotations in wikilink aliases.
//!
//! The grammar follows Wikilink Types 1.0.1 (`src/parser.ts`): an
//! annotation is `@` at the start of the alias or after whitespace, followed
//! by a key of ASCII letters, digits, `_`, and `-`. So `ops@example.com` and
//! `\@supersedes` hold none, and one alias may hold several. Only keys in the
//! registry are relationships; other `@words` stay alias text. Links in code
//! and comments never reach this parser: the indexer does not record them.

use super::{is_key_byte, RelationshipsConfig};
use std::ops::Range;

/// One `@word` in an alias, with its byte range in the alias (`@` included).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasAnnotation {
    pub key: String,
    pub range: Range<usize>,
}

/// What an alias's `@words` mean against the registry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AliasAnnotations {
    /// Annotations naming a registry type, in order, repeats included.
    pub types: Vec<AliasAnnotation>,
    /// Annotation-shaped words naming no registry type. Ordinary text
    /// (`meet @noon`) unless the alias is made of annotations only.
    pub unknown: Vec<AliasAnnotation>,
    /// A lone `@` where an annotation could start, with no key after it.
    pub empty: Vec<Range<usize>>,
    /// Whether the alias holds nothing but `@words` and whitespace.
    pub annotations_only: bool,
}

impl AliasAnnotations {
    /// The distinct registry keys, in first-seen order.
    #[must_use]
    pub fn keys(&self) -> Vec<&str> {
        let mut keys = Vec::<&str>::new();
        for annotation in &self.types {
            if !keys.contains(&annotation.key.as_str()) {
                keys.push(&annotation.key);
            }
        }
        keys
    }
}

/// The `@words` of `alias`, sorted into registry types, unknown words, and
/// empty markers.
#[must_use]
pub fn parse_alias_annotations(alias: &str, config: &RelationshipsConfig) -> AliasAnnotations {
    let registry = config.usable_types();
    let mut result = AliasAnnotations::default();
    let mut only = true;
    let mut saw_word = false;
    let bytes = alias.as_bytes();
    let mut previous: Option<char> = None;
    let mut index = 0;
    while index < alias.len() {
        let ch = alias[index..].chars().next().expect("char boundary");
        let at_token_start = previous.is_none_or(char::is_whitespace);
        if ch == '@' && at_token_start {
            let key_start = index + 1;
            let key_end = key_start
                + bytes[key_start..]
                    .iter()
                    .take_while(|byte| is_key_byte(**byte))
                    .count();
            if key_end == key_start {
                result.empty.push(index..key_start);
                only = false;
                previous = Some(ch);
                index = key_start;
                continue;
            }
            let annotation = AliasAnnotation {
                key: alias[key_start..key_end].to_string(),
                range: index..key_end,
            };
            // The key must end the word for the alias to count as made of
            // annotations; `@supersedes,` still annotates, as in the plugin.
            if alias[key_end..]
                .chars()
                .next()
                .is_some_and(|next| !next.is_whitespace())
            {
                only = false;
            }
            saw_word = true;
            if registry.iter().any(|entry| entry.key == annotation.key) {
                result.types.push(annotation);
            } else {
                result.unknown.push(annotation);
            }
            previous = alias[..key_end].chars().next_back();
            index = key_end;
            continue;
        }
        if !ch.is_whitespace() {
            only = false;
        }
        previous = Some(ch);
        index += ch.len_utf8();
    }
    result.annotations_only = only && saw_word;
    result
}

/// The alias of a wikilink or wikilink embed as written (`[[Target|alias]]`),
/// or `None` for other links and links without one. Like Wikilink Types, the
/// target may hold neither `]` nor `|` and the alias no `]`.
#[must_use]
pub fn wikilink_alias(raw_text: &str) -> Option<&str> {
    let inner = raw_text
        .strip_prefix("![[")
        .or_else(|| raw_text.strip_prefix("[["))?
        .strip_suffix("]]")?;
    let (target, alias) = inner.split_once('|')?;
    (!target.is_empty() && !target.contains(']') && !alias.is_empty() && !alias.contains(']'))
        .then_some(alias)
}

/// The target of a wikilink as written, before any `|`: what Wikilink Types
/// writes into the frontmatter list (`[[Target#Heading]]`), trimmed.
#[must_use]
pub fn wikilink_target(raw_text: &str) -> Option<&str> {
    let inner = raw_text
        .strip_prefix("![[")
        .or_else(|| raw_text.strip_prefix("[["))?
        .strip_suffix("]]")?;
    let target = inner.split_once('|').map_or(inner, |(target, _)| target);
    let target = target.trim();
    (!target.is_empty()).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relationships::RelationshipType;

    fn registry(keys: &[&str]) -> RelationshipsConfig {
        RelationshipsConfig {
            types: keys
                .iter()
                .map(|key| RelationshipType {
                    key: (*key).to_string(),
                    label: String::new(),
                    description: String::new(),
                })
                .collect(),
            ..RelationshipsConfig::default()
        }
    }

    fn keys(alias: &str, config: &RelationshipsConfig) -> Vec<String> {
        parse_alias_annotations(alias, config)
            .keys()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect()
    }

    #[test]
    fn finds_configured_types_anywhere_in_the_alias() {
        let config = registry(&["supersedes", "depends_on", "references"]);
        assert_eq!(
            keys("@supersedes the first decision", &config),
            ["supersedes"]
        );
        assert_eq!(
            keys("@depends_on @references", &config),
            ["depends_on", "references"]
        );
        assert_eq!(
            keys("This @supersedes and @references the old one", &config),
            ["supersedes", "references"]
        );
        let parsed = parse_alias_annotations("x\t@supersedes", &config);
        assert_eq!(parsed.types[0].range, 2..13);
        assert!(!parsed.annotations_only);
        assert!(parse_alias_annotations("@depends_on @references", &config).annotations_only);
    }

    #[test]
    fn leaves_natural_at_text_alone() {
        let config = registry(&["supersedes", "example"]);
        assert!(keys("mail ops@example.com", &config).is_empty());
        assert!(keys(r"escaped \@supersedes", &config).is_empty());
        assert!(keys("(@supersedes)", &config).is_empty());
        let natural = parse_alias_annotations("meet @noon", &config);
        assert!(natural.types.is_empty());
        assert_eq!(natural.unknown[0].key, "noon");
        assert!(!natural.annotations_only);
        // Keys match exactly, case included, as in the plugin.
        let cased = parse_alias_annotations("@Supersedes", &config);
        assert!(cased.types.is_empty());
        assert!(cased.annotations_only);
    }

    #[test]
    fn unconfigured_types_and_empty_markers_are_kept_apart() {
        let config = registry(&["supersedes"]);
        let parsed = parse_alias_annotations("@ @supersedes @cites", &config);
        assert_eq!(parsed.empty, vec![0..1]);
        assert_eq!(parsed.unknown[0].key, "cites");
        assert_eq!(parsed.keys(), ["supersedes"]);
        assert!(!parsed.annotations_only);
        // Punctuation after a key still annotates, as in the plugin.
        assert_eq!(keys("@supersedes, then more", &config), ["supersedes"]);
        assert_eq!(keys("@supersedes @supersedes", &config), ["supersedes"]);
        // An empty or invalid registry entry is never matched.
        assert!(keys("@supersedes", &registry(&["tags", "supersedes "])).is_empty());
        assert!(keys("@supersedes", &RelationshipsConfig::default()).is_empty());
    }

    #[test]
    fn non_ascii_text_is_walked_by_character() {
        let config = registry(&["references"]);
        let parsed = parse_alias_annotations("Café @references über", &config);
        assert_eq!(parsed.keys(), ["references"]);
        assert_eq!(
            &"Café @references über"[parsed.types[0].range.clone()],
            "@references"
        );
        assert!(keys("é@references", &config).is_empty());
        assert_eq!(keys("\u{a0}@references", &config), ["references"]);
    }

    #[test]
    fn reads_aliases_and_targets_of_wikilinks_only() {
        assert_eq!(wikilink_alias("[[ADR 1|@supersedes]]"), Some("@supersedes"));
        assert_eq!(wikilink_alias("![[img.png|@depicts]]"), Some("@depicts"));
        assert_eq!(wikilink_alias("[[ADR 1]]"), None);
        assert_eq!(wikilink_alias("[[ADR 1|]]"), None);
        assert_eq!(wikilink_alias("[text @supersedes](ADR.md)"), None);
        assert_eq!(
            wikilink_target("[[ ADR 1#Context |x]]"),
            Some("ADR 1#Context")
        );
        assert_eq!(wikilink_target("[[ADR 1]]"), Some("ADR 1"));
        assert_eq!(wikilink_target("[x](y.md)"), None);
    }
}
