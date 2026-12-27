//! `vulcan doctor`'s `relationships` section: registry problems, stray
//! annotations, frontmatter values that are not links, duplicate and
//! unresolved typed targets, drift between alias annotations and their
//! mirrored frontmatter, and a Wikilink Types registry the configuration
//! disagrees with.

use super::edges::{scan_relationships, RelationshipEdge, RelationshipOrigin, RelationshipScan};
use super::{
    is_key_byte, wikilink_alias, RelationshipFrontmatter, RelationshipsConfig,
    WIKILINK_TYPES_DEFAULT_KEYS,
};
use crate::doctor::{DoctorByteRange, DoctorDiagnosticIssue};
use crate::paths::VaultPaths;
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};

/// Where Wikilink Types keeps its settings.
pub const WIKILINK_TYPES_SETTINGS: &str = ".obsidian/plugins/wikilink-types/data.json";

fn issue(
    code: &str,
    document_path: Option<&str>,
    message: String,
    range: Option<(usize, usize)>,
) -> DoctorDiagnosticIssue {
    DoctorDiagnosticIssue {
        document_path: document_path.map(ToOwned::to_owned),
        message,
        byte_range: range.map(|(start, end)| DoctorByteRange { start, end }),
        line: None,
        code: Some(code.to_string()),
        suggestions: Vec::new(),
    }
}

fn edge_range(edge: &RelationshipEdge) -> (usize, usize) {
    (edge.byte_offset, edge.byte_offset + edge.raw_text.len())
}

/// The `relationships` findings for the vault, in a stable order.
pub fn relationship_doctor_issues(
    paths: &VaultPaths,
    connection: &Connection,
    config: &RelationshipsConfig,
) -> Result<Vec<DoctorDiagnosticIssue>, rusqlite::Error> {
    let mut issues = config
        .registry_problems()
        .into_iter()
        .map(|problem| issue(problem.code, None, problem.message, None))
        .collect::<Vec<_>>();
    issues.extend(plugin_registry_issues(paths, config));
    if config.usable_types().is_empty() {
        return Ok(issues);
    }
    let scan = scan_relationships(connection, config, None)?;
    let mut notes = note_issues(config, &scan);
    notes.sort_by_key(|issue| {
        (
            issue.document_path.clone(),
            issue.byte_range.as_ref().map(|range| range.start),
        )
    });
    issues.extend(notes);
    Ok(issues)
}

fn note_issues(
    config: &RelationshipsConfig,
    scan: &RelationshipScan,
) -> Vec<DoctorDiagnosticIssue> {
    let registry = config.usable_types();
    let mut issues = Vec::new();

    for stray in &scan.stray_annotations {
        let range = Some((stray.byte_offset, stray.byte_offset + stray.raw_text.len()));
        if stray.word.is_empty() {
            // A lone `@` is a broken annotation only where the alias is meant
            // as annotations: beside types or alone.
            let alias_is_markers = wikilink_alias(&stray.raw_text)
                .is_some_and(|alias| alias.chars().all(|ch| ch == '@' || ch.is_whitespace()));
            if stray.beside_types || alias_is_markers {
                issues.push(issue(
                    "malformed-relationship-annotation",
                    Some(&stray.source_path),
                    format!(
                        "`{}` has an `@` without a relationship type",
                        stray.raw_text
                    ),
                    range,
                ));
            }
            continue;
        }
        let near = registry
            .iter()
            .find(|entry| entry.key.eq_ignore_ascii_case(&stray.word));
        if let Some(entry) = near {
            issues.push(issue(
                "malformed-relationship-annotation",
                Some(&stray.source_path),
                format!(
                    "`@{}` in `{}` differs from the relationship type `{}` only in case; types match exactly",
                    stray.word, stray.raw_text, entry.key
                ),
                range,
            ));
        } else if stray.annotations_only || stray.beside_types {
            issues.push(issue(
                "unknown-relationship-type",
                Some(&stray.source_path),
                format!(
                    "`@{}` in `{}` is not a relationship type in [relationships]",
                    stray.word, stray.raw_text
                ),
                range,
            ));
        }
    }

    for value in &scan.non_link_values {
        let place = value
            .index
            .map_or_else(String::new, |index| format!(" item {index}"));
        issues.push(issue(
            "relationship-property-mismatch",
            Some(&value.source_path),
            format!(
                "frontmatter `{}`{place} holds {} instead of a link; relationship properties list links",
                value.key, value.value
            ),
            None,
        ));
    }

    let mut seen = BTreeMap::<(&str, &str, String), &RelationshipEdge>::new();
    for edge in &scan.edges {
        if edge.target_path.is_none() {
            issues.push(issue(
                "unresolved-relationship-target",
                Some(&edge.source_path),
                format!(
                    "{} relationship `{}` points at `{}`, which resolves to no note",
                    edge.origin.as_str(),
                    edge.relationship,
                    edge.target
                ),
                Some(edge_range(edge)),
            ));
        }
        if edge.origin == RelationshipOrigin::Frontmatter {
            let key = (
                edge.source_path.as_str(),
                edge.relationship.as_str(),
                edge.target_key(),
            );
            if let Some(first) = seen.get(&key) {
                issues.push(issue(
                    "duplicate-typed-target",
                    Some(&edge.source_path),
                    format!(
                        "frontmatter `{}` lists `{}` again (first as `{}`)",
                        edge.relationship, edge.raw_text, first.raw_text
                    ),
                    Some(edge_range(edge)),
                ));
            } else {
                seen.insert(key, edge);
            }
        }
    }

    if config.frontmatter == RelationshipFrontmatter::Mirror {
        issues.extend(drift_issues(scan));
    }
    issues
}

/// Under `frontmatter = "mirror"`: annotated targets missing from the
/// property, and property entries without an annotated link.
fn drift_issues(scan: &RelationshipScan) -> Vec<DoctorDiagnosticIssue> {
    type Sides<'a> = (Vec<&'a RelationshipEdge>, Vec<&'a RelationshipEdge>);
    let mut by_note = BTreeMap::<(&str, &str), Sides<'_>>::new();
    for edge in &scan.edges {
        let sides = by_note
            .entry((edge.source_path.as_str(), edge.relationship.as_str()))
            .or_default();
        match edge.origin {
            RelationshipOrigin::Alias => sides.0.push(edge),
            RelationshipOrigin::Frontmatter => sides.1.push(edge),
        }
    }
    let mut issues = Vec::new();
    for ((source, key), (alias, frontmatter)) in by_note {
        let alias_targets = alias
            .iter()
            .map(|edge| edge.target_key())
            .collect::<BTreeSet<_>>();
        let frontmatter_targets = frontmatter
            .iter()
            .map(|edge| edge.target_key())
            .collect::<BTreeSet<_>>();
        let mut reported = BTreeSet::new();
        for edge in &alias {
            let target = edge.target_key();
            if !frontmatter_targets.contains(&target) && reported.insert(target) {
                issues.push(issue(
                    "relationship-drift",
                    Some(source),
                    format!(
                        "`{}` annotates `@{key}` but frontmatter `{key}` does not list `{}`",
                        edge.raw_text, edge.target
                    ),
                    Some(edge_range(edge)),
                ));
            }
        }
        for edge in &frontmatter {
            if !alias_targets.contains(&edge.target_key()) {
                issues.push(issue(
                    "relationship-drift",
                    Some(source),
                    format!(
                        "frontmatter `{key}` lists `{}` but no link to it is annotated `@{key}`",
                        edge.raw_text
                    ),
                    Some(edge_range(edge)),
                ));
            }
        }
    }
    issues
}

/// The keys Wikilink Types would use, read as the plugin reads its settings:
/// the first of repeated keys, or its defaults when the list is missing or
/// malformed. `None` when the settings are absent or not a JSON object.
#[must_use]
pub fn wikilink_types_plugin_keys(paths: &VaultPaths) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(paths.vault_root().join(WIKILINK_TYPES_SETTINGS)).ok()?;
    let serde_json::Value::Object(raw) = serde_json::from_str(&text).ok()? else {
        return None;
    };
    let entries = raw
        .get("relationshipTypes")
        .and_then(serde_json::Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .map(|entry| {
                    let text = |field: &str| entry.get(field)?.as_str();
                    text("label")?;
                    text("description")?;
                    text("key").map(ToOwned::to_owned)
                })
                .collect::<Option<Vec<_>>>()
        });
    let keys = entries.unwrap_or_else(|| {
        WIKILINK_TYPES_DEFAULT_KEYS
            .iter()
            .map(|key| (*key).to_string())
            .collect()
    });
    let mut seen = BTreeSet::new();
    Some(
        keys.into_iter()
            .filter(|key| seen.insert(key.clone()))
            .collect(),
    )
}

/// A Wikilink Types registry whose types differ from `[relationships]`: the
/// plugin would sync other frontmatter keys than Vulcan reads.
fn plugin_registry_issues(
    paths: &VaultPaths,
    config: &RelationshipsConfig,
) -> Vec<DoctorDiagnosticIssue> {
    let Some(plugin_keys) = wikilink_types_plugin_keys(paths) else {
        return Vec::new();
    };
    let configured = config
        .usable_types()
        .iter()
        .map(|entry| entry.key.clone())
        .collect::<BTreeSet<_>>();
    let plugin = plugin_keys
        .into_iter()
        .filter(|key| !key.is_empty() && key.bytes().all(is_key_byte))
        .collect::<BTreeSet<_>>();
    if plugin == configured {
        return Vec::new();
    }
    let only_plugin = plugin.difference(&configured).cloned().collect::<Vec<_>>();
    let only_config = configured.difference(&plugin).cloned().collect::<Vec<_>>();
    let mut parts = Vec::new();
    if !only_plugin.is_empty() {
        parts.push(format!(
            "Wikilink Types defines {} that [relationships] lacks",
            only_plugin.join(", ")
        ));
    }
    if !only_config.is_empty() {
        parts.push(format!(
            "[relationships] defines {} that Wikilink Types lacks",
            only_config.join(", ")
        ));
    }
    vec![issue(
        "conflicting-relationship-definition",
        Some(WIKILINK_TYPES_SETTINGS),
        format!(
            "{}; `vulcan config import wikilink-types` makes [relationships] match the plugin",
            parts.join("; ")
        ),
        None,
    )]
}
