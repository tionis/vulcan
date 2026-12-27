//! Typed relationships: a registry of relationship types and the edges notes
//! declare with them (`docs/guide/relationships.md`).
//!
//! A typed relationship is a link with a type from the registry. Notes declare
//! one in two persisted forms, both read as ordinary Markdown otherwise:
//! a `@type` annotation in a wikilink's alias (`[[ADR 1|@supersedes ADR 1]]`)
//! and a frontmatter property named after the type holding links
//! (`supersedes: ["[[ADR 1]]"]`). Both forms come from the Wikilink Types
//! plugin, the compatibility adapter here; the model and its names are
//! Vulcan's. Edges are derived when read, from the indexed links and
//! properties and the configured registry, so changing the registry needs no
//! rescan and nothing about relationships is stored in the cache.

pub mod annotations;
pub mod doctor;
pub mod edges;

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub use annotations::{
    parse_alias_annotations, wikilink_alias, wikilink_target, AliasAnnotation, AliasAnnotations,
};
pub use edges::{
    load_body_wikilinks, load_relationship_edges, note_relationship_values, scan_relationships,
    BodyWikilink, FrontmatterRelationshipValue, RelationshipEdge, RelationshipEdgeError,
    RelationshipOrigin, RelationshipScan, StrayAnnotation,
};

/// Frontmatter keys a relationship type may not take: Obsidian reserves them
/// or Vulcan gives them their own meaning.
pub const RESERVED_RELATIONSHIP_KEYS: [&str; 8] = [
    "aliases",
    "alias",
    "tags",
    "tag",
    "cssclasses",
    "cssclass",
    "position",
    "vulcan",
];

/// One entry of the relationship registry, in authored order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationshipType {
    /// The annotation word (`@key`) and the frontmatter property name.
    pub key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl RelationshipType {
    /// The label, or the key when none was given.
    #[must_use]
    pub fn display_label(&self) -> &str {
        if self.label.is_empty() {
            &self.key
        } else {
            &self.label
        }
    }
}

/// How alias annotations and frontmatter properties relate in a vault.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipFrontmatter {
    /// Both forms declare relationships on their own; neither is expected to
    /// repeat the other.
    #[default]
    Independent,
    /// Frontmatter properties are expected to list exactly the annotated
    /// targets, as the Wikilink Types plugin keeps them; doctor reports
    /// drift between the two.
    Mirror,
}

/// The `[relationships]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationshipsConfig {
    #[serde(default)]
    pub types: Vec<RelationshipType>,
    #[serde(default)]
    pub frontmatter: RelationshipFrontmatter,
}

/// A registry entry that cannot be used, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryProblem {
    pub index: usize,
    pub key: String,
    pub code: &'static str,
    pub message: String,
}

impl RelationshipsConfig {
    /// Fail on the first unusable registry entry.
    pub fn validate(&self) -> Result<(), String> {
        match self.registry_problems().into_iter().next() {
            Some(problem) => Err(problem.message),
            None => Ok(()),
        }
    }

    /// Every unusable registry entry: unsafe keys and keys defined twice
    /// (compared without case, as Obsidian compares property names).
    #[must_use]
    pub fn registry_problems(&self) -> Vec<RegistryProblem> {
        let mut seen = BTreeSet::new();
        let mut problems = Vec::new();
        for (index, entry) in self.types.iter().enumerate() {
            if let Err(reason) = validate_relationship_key(&entry.key) {
                problems.push(RegistryProblem {
                    index,
                    key: entry.key.clone(),
                    code: "unsafe-relationship-key",
                    message: format!("relationships.types[{index}]: {reason}"),
                });
            } else if !seen.insert(entry.key.to_lowercase()) {
                problems.push(RegistryProblem {
                    index,
                    key: entry.key.clone(),
                    code: "duplicate-relationship-type",
                    message: format!(
                        "relationships.types[{index}]: relationship type `{}` is defined more than once",
                        entry.key
                    ),
                });
            }
        }
        problems
    }

    /// The usable registry entries in order: the first definition of each
    /// key with a safe key.
    #[must_use]
    pub fn usable_types(&self) -> Vec<&RelationshipType> {
        let rejected = self
            .registry_problems()
            .into_iter()
            .map(|problem| problem.index)
            .collect::<BTreeSet<_>>();
        self.types
            .iter()
            .enumerate()
            .filter(|(index, _)| !rejected.contains(index))
            .map(|(_, entry)| entry)
            .collect()
    }

    /// The usable entry with exactly this key.
    #[must_use]
    pub fn usable_type(&self, key: &str) -> Option<&RelationshipType> {
        self.usable_types()
            .into_iter()
            .find(|entry| entry.key == key)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }
}

/// Whether `key` can name a relationship type: an annotation word
/// (ASCII letters, digits, `_`, `-`) that is not a reserved frontmatter key.
pub fn validate_relationship_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("a relationship type needs a key".to_string());
    }
    if !key.bytes().all(is_key_byte) {
        return Err(format!(
            "relationship type key `{key}` may hold only ASCII letters, digits, `_`, and `-`"
        ));
    }
    if RESERVED_RELATIONSHIP_KEYS
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(key))
    {
        return Err(format!(
            "relationship type key `{key}` is a reserved frontmatter key"
        ));
    }
    Ok(())
}

/// A byte an annotation key may hold: JavaScript's `[\w-]` without the
/// Unicode flag, as Wikilink Types matches it.
pub(crate) fn is_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// The keys of the registry Wikilink Types 1.0.1 uses when its settings hold
/// none or a malformed one (`src/config.ts`, `DEFAULT_RELATIONSHIP_TYPES`).
/// Only the keys are kept: they are the persisted format. Labels are derived
/// from them as the plugin's are written; descriptions are left empty.
pub const WIKILINK_TYPES_DEFAULT_KEYS: [&str; 24] = [
    "supersedes",
    "contradicts",
    "supports",
    "causes",
    "influenced_by",
    "parent_of",
    "child_of",
    "sibling_of",
    "updates",
    "evolution_of",
    "prerequisite_for",
    "implements",
    "documents",
    "example_of",
    "tests",
    "responds_to",
    "references",
    "inspired_by",
    "follows",
    "precedes",
    "depends_on",
    "composed_of",
    "part_of",
    "disputes",
];

/// The registry Wikilink Types falls back to, as far as Vulcan keeps it.
#[must_use]
pub fn wikilink_types_default_registry() -> Vec<RelationshipType> {
    WIKILINK_TYPES_DEFAULT_KEYS
        .iter()
        .map(|key| RelationshipType {
            key: (*key).to_string(),
            label: label_from_key(key),
            description: String::new(),
        })
        .collect()
}

/// A label in the style of Wikilink Types' defaults: `influenced_by` reads
/// `Influenced By`.
#[must_use]
pub fn label_from_key(key: &str) -> String {
    key.split(['_', '-'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect::<String>()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str) -> RelationshipType {
        RelationshipType {
            key: key.to_string(),
            label: String::new(),
            description: String::new(),
        }
    }

    #[test]
    fn keys_must_be_annotation_words_and_not_reserved() {
        assert!(validate_relationship_key("depends_on").is_ok());
        assert!(validate_relationship_key("part-of").is_ok());
        assert!(validate_relationship_key("").is_err());
        assert!(validate_relationship_key("depends on").is_err());
        assert!(validate_relationship_key("café").is_err());
        assert!(validate_relationship_key("a.b").is_err());
        assert!(validate_relationship_key("Tags").is_err());
        assert!(validate_relationship_key("aliases").is_err());
    }

    #[test]
    fn duplicates_and_unsafe_keys_are_problems_and_unusable() {
        let config = RelationshipsConfig {
            types: vec![
                entry("supersedes"),
                entry("tags"),
                entry("Supersedes"),
                entry("references"),
            ],
            frontmatter: RelationshipFrontmatter::Independent,
        };
        let problems = config.registry_problems();
        assert_eq!(
            problems
                .iter()
                .map(|problem| (problem.index, problem.code))
                .collect::<Vec<_>>(),
            [
                (1, "unsafe-relationship-key"),
                (2, "duplicate-relationship-type")
            ]
        );
        assert!(config.validate().is_err());
        assert_eq!(
            config
                .usable_types()
                .iter()
                .map(|entry| entry.key.as_str())
                .collect::<Vec<_>>(),
            ["supersedes", "references"]
        );
        assert!(config.usable_type("Supersedes").is_none());
    }

    #[test]
    fn labels_follow_the_plugin_default_style() {
        assert_eq!(label_from_key("influenced_by"), "Influenced By");
        assert_eq!(label_from_key("prerequisite_for"), "Prerequisite For");
        assert_eq!(label_from_key("supersedes"), "Supersedes");
        assert_eq!(entry("tests").display_label(), "tests");
    }
}
