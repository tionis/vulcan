//! Typed-relationship reports over the index (`vulcan graph relationships`).
//!
//! The edges come from [`vulcan_core::relationships`]; this module selects,
//! permission-filters, and groups them.

use std::collections::BTreeMap;

use serde::Serialize;
use vulcan_core::config::VaultConfig;
use vulcan_core::permissions::PermissionFilter;
use vulcan_core::relationships::{load_relationship_edges, RelationshipEdge, RelationshipOrigin};
use vulcan_core::{PermissionGuard, VaultPaths};

use crate::AppError;

/// How `vulcan graph relationships --group-by` groups edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipGroupBy {
    Type,
    Source,
    Target,
}

impl RelationshipGroupBy {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "type" => Some(Self::Type),
            "source" => Some(Self::Source),
            "target" => Some(Self::Target),
            _ => None,
        }
    }
}

/// Which edges a report keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelationshipGraphQuery {
    /// A registry key.
    pub relationship: Option<String>,
    /// A source note path.
    pub note: Option<String>,
    /// A resolved target path.
    pub target: Option<String>,
    pub origin: Option<RelationshipOrigin>,
    pub group_by: Option<RelationshipGroupBy>,
}

/// A registry entry and how many selected edges have it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelationshipTypeCount {
    pub key: String,
    pub label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub count: usize,
}

/// Edges sharing a type, source, or target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelationshipGroup {
    pub key: String,
    pub count: usize,
    pub edges: Vec<RelationshipEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelationshipGraphReport {
    /// The registry in order, with edge counts.
    pub types: Vec<RelationshipTypeCount>,
    pub edges: Vec<RelationshipEdge>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_by: Option<RelationshipGroupBy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<RelationshipGroup>,
}

/// The typed relationships `query` selects among the notes `filter` lets
/// the caller read. An edge to a note the caller may not read is left out,
/// as the link graph leaves out such links.
pub fn relationship_graph_report(
    paths: &VaultPaths,
    config: &VaultConfig,
    filter: Option<&PermissionFilter>,
    query: &RelationshipGraphQuery,
) -> Result<RelationshipGraphReport, AppError> {
    let registry = &config.relationships;
    if let Some(key) = query.relationship.as_deref() {
        if registry.usable_type(key).is_none() {
            let known = registry
                .usable_types()
                .iter()
                .map(|entry| entry.key.as_str())
                .collect::<Vec<_>>();
            return Err(AppError::operation(if known.is_empty() {
                format!(
                    "unknown relationship type `{key}`: no relationship types are configured in [relationships]"
                )
            } else {
                format!(
                    "unknown relationship type `{key}` (configured: {})",
                    known.join(", ")
                )
            }));
        }
    }
    let edges = if paths.cache_db().exists() {
        let connection = vulcan_core::open_cache_connection(paths).map_err(AppError::operation)?;
        load_relationship_edges(&connection, registry, None).map_err(AppError::operation)?
    } else {
        Vec::new()
    };
    Ok(select_relationship_edges(config, edges, filter, query))
}

/// The report of `edges` that `query` and `filter` keep.
#[must_use]
pub fn select_relationship_edges(
    config: &VaultConfig,
    edges: Vec<RelationshipEdge>,
    filter: Option<&PermissionFilter>,
    query: &RelationshipGraphQuery,
) -> RelationshipGraphReport {
    let edges = edges
        .into_iter()
        .filter(|edge| {
            filter.is_none_or(|filter| {
                filter.is_allowed(&edge.source_path)
                    && edge
                        .target_path
                        .as_deref()
                        .is_none_or(|target| filter.is_allowed(target))
            })
        })
        .filter(|edge| {
            query
                .relationship
                .as_deref()
                .is_none_or(|key| edge.relationship == key)
                && query
                    .note
                    .as_deref()
                    .is_none_or(|note| edge.source_path == note)
                && query
                    .target
                    .as_deref()
                    .is_none_or(|target| edge.target_path.as_deref() == Some(target))
                && query.origin.is_none_or(|origin| edge.origin == origin)
        })
        .collect::<Vec<_>>();
    let types = config
        .relationships
        .usable_types()
        .into_iter()
        .map(|entry| RelationshipTypeCount {
            key: entry.key.clone(),
            label: entry.display_label().to_string(),
            description: entry.description.clone(),
            count: edges
                .iter()
                .filter(|edge| edge.relationship == entry.key)
                .count(),
        })
        .collect();
    let registry_order = config
        .relationships
        .usable_types()
        .into_iter()
        .map(|entry| entry.key.as_str())
        .collect::<Vec<_>>();
    let groups = query.group_by.map_or_else(Vec::new, |group_by| {
        group_edges(&edges, group_by, &registry_order)
    });
    RelationshipGraphReport {
        types,
        edges,
        group_by: query.group_by,
        groups,
    }
}

fn group_edges(
    edges: &[RelationshipEdge],
    group_by: RelationshipGroupBy,
    registry_order: &[&str],
) -> Vec<RelationshipGroup> {
    let mut groups = BTreeMap::<String, Vec<RelationshipEdge>>::new();
    for edge in edges {
        let key = match group_by {
            RelationshipGroupBy::Type => edge.relationship.clone(),
            RelationshipGroupBy::Source => edge.source_path.clone(),
            RelationshipGroupBy::Target => edge
                .target_path
                .clone()
                .unwrap_or_else(|| edge.target.clone()),
        };
        groups.entry(key).or_default().push(edge.clone());
    }
    let mut groups = groups
        .into_iter()
        .map(|(key, edges)| RelationshipGroup {
            key,
            count: edges.len(),
            edges,
        })
        .collect::<Vec<_>>();
    // Types keep registry order; sources and targets sort by key.
    if group_by == RelationshipGroupBy::Type {
        groups.sort_by_key(|group| {
            registry_order
                .iter()
                .position(|key| *key == group.key)
                .unwrap_or(usize::MAX)
        });
    }
    groups
}

/// Which form reconciliation writes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelationshipReconcileDirection {
    /// Add annotated targets to the frontmatter properties.
    AliasToFrontmatter,
    /// Annotate existing body links to the targets the properties list.
    FrontmatterToAlias,
}

impl RelationshipReconcileDirection {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "alias-to-frontmatter" => Some(Self::AliasToFrontmatter),
            "frontmatter-to-alias" => Some(Self::FrontmatterToAlias),
            _ => None,
        }
    }
}

/// How written frontmatter properties are laid out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelationshipFormat {
    /// A new property with one link is a single value; lists stay lists.
    #[default]
    Native,
    /// Always a list of `"[[Target]]"`, as Wikilink Types writes it.
    WikilinkTypes,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelationshipReconcileRequest {
    pub query: Option<String>,
    pub query_json: Option<String>,
    /// `None` reports the disagreements and writes nothing.
    pub direction: Option<RelationshipReconcileDirection>,
    pub format: RelationshipFormat,
    pub dry_run: bool,
    pub permission_profile: Option<String>,
}

/// One relationship reconciliation adds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelationshipAddition {
    #[serde(rename = "type")]
    pub relationship: String,
    pub target: String,
    /// `frontmatter` or `alias`: where it is written.
    pub form: &'static str,
    /// The property entry or the rewritten link.
    pub text: String,
}

/// A disagreement reconciliation reports instead of resolving.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelationshipConflict {
    #[serde(rename = "type")]
    pub relationship: String,
    pub target: String,
    /// `missing-in-frontmatter`, `missing-in-alias`, `property-not-links`,
    /// `no-link-to-annotate`, or `stale-index`.
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteRelationshipReconcile {
    pub path: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub additions: Vec<RelationshipAddition>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<RelationshipConflict>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RelationshipReconcileSummary {
    pub notes: usize,
    pub additions: usize,
    pub conflicts: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelationshipReconcileReport {
    pub direction: Option<RelationshipReconcileDirection>,
    pub format: RelationshipFormat,
    pub dry_run: bool,
    pub summary: RelationshipReconcileSummary,
    pub notes: Vec<NoteRelationshipReconcile>,
    /// The notes written, or that would be written on a dry run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub updated: Vec<String>,
}

/// One note's edges of one type, split by form.
#[derive(Default)]
struct TypeSides {
    alias: Vec<RelationshipEdge>,
    frontmatter: Vec<RelationshipEdge>,
}

/// Compare alias annotations with frontmatter properties in the selected
/// notes and, with a direction, add what one form lacks to the other. Only
/// additions are made: an entry or annotation the other form lacks is
/// reported, never removed, and no YAML outside the written property and
/// no text outside the annotated links changes.
pub fn reconcile_relationships(
    paths: &VaultPaths,
    config: &VaultConfig,
    request: &RelationshipReconcileRequest,
    filter: Option<&PermissionFilter>,
) -> Result<RelationshipReconcileReport, AppError> {
    let registry = &config.relationships;
    if registry.usable_types().is_empty() {
        return Err(AppError::operation(
            "no relationship types are configured in [relationships]; `vulcan config import wikilink-types` imports them from Obsidian",
        ));
    }
    let selected = reconcile_selection(paths, request, filter)?;
    let connection = vulcan_core::open_cache_connection(paths).map_err(AppError::operation)?;
    let scan = vulcan_core::relationships::scan_relationships(&connection, registry, None)
        .map_err(AppError::operation)?;
    let keep = |path: &str| {
        selected
            .as_ref()
            .is_none_or(|selected| selected.contains(path))
    };

    let mut by_note = BTreeMap::<String, BTreeMap<String, TypeSides>>::new();
    for edge in scan
        .edges
        .into_iter()
        .filter(|edge| keep(&edge.source_path))
    {
        let sides = by_note
            .entry(edge.source_path.clone())
            .or_default()
            .entry(edge.relationship.clone())
            .or_default();
        match edge.origin {
            RelationshipOrigin::Alias => sides.alias.push(edge),
            RelationshipOrigin::Frontmatter => sides.frontmatter.push(edge),
        }
    }
    let mut non_links = BTreeMap::<(String, String), usize>::new();
    for value in &scan.non_link_values {
        *non_links
            .entry((value.source_path.clone(), value.key.clone()))
            .or_default() += 1;
    }
    let note_paths = by_note.keys().cloned().collect::<Vec<_>>();
    let body_links =
        if request.direction == Some(RelationshipReconcileDirection::FrontmatterToAlias) {
            vulcan_core::relationships::load_body_wikilinks(&connection, &note_paths)
                .map_err(AppError::operation)?
        } else {
            Vec::new()
        };
    drop(connection);

    let mut notes = Vec::new();
    let mut changes = Vec::new();
    for (path, types) in by_note {
        let source =
            std::fs::read_to_string(paths.vault_root().join(&path)).map_err(AppError::operation)?;
        let links = body_links
            .iter()
            .filter(|link| link.source_path == path)
            .collect::<Vec<_>>();
        let mut plan = NotePlan {
            path: path.clone(),
            text: source.clone(),
            additions: Vec::new(),
            conflicts: Vec::new(),
            link_edits: BTreeMap::new(),
        };
        for (key, sides) in &types {
            let non_link = non_links.contains_key(&(path.clone(), key.clone()));
            plan.reconcile_type(key, sides, non_link, request, &links)?;
        }
        plan.apply_link_edits();
        if plan.text != source {
            changes.push(vulcan_core::ordinary_write::OrdinaryWriteChange {
                path: path.clone(),
                before: Some(source),
                after: Some(plan.text.clone()),
            });
        }
        if !plan.additions.is_empty() || !plan.conflicts.is_empty() {
            notes.push(NoteRelationshipReconcile {
                path,
                additions: plan.additions,
                conflicts: plan.conflicts,
            });
        }
    }

    write_reconciled(paths, request, &changes)?;
    let summary = RelationshipReconcileSummary {
        notes: notes.len(),
        additions: notes.iter().map(|note| note.additions.len()).sum(),
        conflicts: notes.iter().map(|note| note.conflicts.len()).sum(),
    };
    Ok(RelationshipReconcileReport {
        direction: request.direction,
        format: request.format,
        dry_run: request.dry_run || request.direction.is_none(),
        summary,
        notes,
        updated: changes.into_iter().map(|change| change.path).collect(),
    })
}

/// The notes a request selects, or `None` for every note.
fn reconcile_selection(
    paths: &VaultPaths,
    request: &RelationshipReconcileRequest,
    filter: Option<&PermissionFilter>,
) -> Result<Option<std::collections::BTreeSet<String>>, AppError> {
    Ok(
        if request.query.is_none() && request.query_json.is_none() && filter.is_none() {
            None
        } else {
            Some(
                crate::export::execute_export_query(
                    paths,
                    request.query.as_deref(),
                    request.query_json.as_deref(),
                    filter,
                )?
                .notes
                .into_iter()
                .map(|note| note.document_path)
                .collect::<std::collections::BTreeSet<_>>(),
            )
        },
    )
}

/// Write the reconciled notes as one batch after checking each path.
fn write_reconciled(
    paths: &VaultPaths,
    request: &RelationshipReconcileRequest,
    changes: &[vulcan_core::ordinary_write::OrdinaryWriteChange],
) -> Result<(), AppError> {
    if !changes.is_empty() {
        let selection =
            vulcan_core::resolve_permission_profile(paths, request.permission_profile.as_deref())
                .map_err(AppError::operation)?;
        let guard = vulcan_core::ProfilePermissionGuard::new(paths, selection);
        for change in changes {
            guard
                .check_write_path(&change.path)
                .map_err(AppError::operation)?;
        }
    }
    crate::note_writes::apply_planned_note_write(
        paths,
        &crate::note_writes::PlannedNoteWrite::new(changes, request.permission_profile.as_deref())
            .dry_run(request.dry_run)
            .rewrite_journal(),
    )?;
    Ok(())
}

/// The planned text of one note and what reconciling it found.
struct NotePlan {
    path: String,
    text: String,
    additions: Vec<RelationshipAddition>,
    conflicts: Vec<RelationshipConflict>,
    /// Annotations to add, by body link offset: the link as indexed and the
    /// types to append with the targets they come from.
    link_edits: BTreeMap<usize, (String, Vec<(String, String)>)>,
}

impl NotePlan {
    fn conflict(&mut self, key: &str, target: &str, code: &'static str, message: String) {
        self.conflicts.push(RelationshipConflict {
            relationship: key.to_string(),
            target: target.to_string(),
            code,
            message,
        });
    }

    fn reconcile_type(
        &mut self,
        key: &str,
        sides: &TypeSides,
        non_link: bool,
        request: &RelationshipReconcileRequest,
        links: &[&vulcan_core::relationships::BodyWikilink],
    ) -> Result<(), AppError> {
        let alias_only = only_in(&sides.alias, &sides.frontmatter);
        let frontmatter_only = only_in(&sides.frontmatter, &sides.alias);
        match request.direction {
            Some(RelationshipReconcileDirection::AliasToFrontmatter) if !alias_only.is_empty() => {
                if non_link {
                    for edge in &alias_only {
                        self.conflict(
                            key,
                            &edge.target,
                            "property-not-links",
                            format!(
                                "frontmatter `{key}` holds values that are not links; fix it by hand before adding `[[{}]]`",
                                edge.target
                            ),
                        );
                    }
                } else {
                    self.add_to_frontmatter(key, &alias_only, request.format)?;
                }
            }
            _ => {
                for edge in &alias_only {
                    self.conflict(
                        key,
                        &edge.target,
                        "missing-in-frontmatter",
                        format!(
                            "`{}` annotates `@{key}`, but frontmatter `{key}` does not list it",
                            edge.raw_text
                        ),
                    );
                }
            }
        }
        if request.direction == Some(RelationshipReconcileDirection::FrontmatterToAlias) {
            for edge in &frontmatter_only {
                self.annotate_link(key, edge, links);
            }
        } else {
            for edge in &frontmatter_only {
                self.conflict(
                    key,
                    &edge.target,
                    "missing-in-alias",
                    format!(
                        "frontmatter `{key}` lists `{}`, but no link to it is annotated `@{key}`",
                        edge.raw_text
                    ),
                );
            }
        }
        Ok(())
    }

    fn add_to_frontmatter(
        &mut self,
        key: &str,
        edges: &[&RelationshipEdge],
        format: RelationshipFormat,
    ) -> Result<(), AppError> {
        use yaml_serde::Value as Yaml;
        let entries = edges
            .iter()
            .map(|edge| format!("[[{}]]", edge.target))
            .collect::<Vec<_>>();
        let current = frontmatter_value(&self.text, key);
        let value = match current {
            Some(Yaml::Sequence(mut items)) => {
                items.extend(entries.iter().cloned().map(Yaml::String));
                Yaml::Sequence(items)
            }
            Some(Yaml::Null) | None
                if format == RelationshipFormat::Native && entries.len() == 1 =>
            {
                Yaml::String(entries[0].clone())
            }
            Some(Yaml::Null) | None => {
                Yaml::Sequence(entries.iter().cloned().map(Yaml::String).collect())
            }
            Some(scalar) => Yaml::Sequence(
                std::iter::once(scalar)
                    .chain(entries.iter().cloned().map(Yaml::String))
                    .collect(),
            ),
        };
        if let Some(updated) = vulcan_core::refactor::set_frontmatter_property_in_source(
            &self.text,
            &self.path,
            key,
            Some(&value),
        )
        .map_err(AppError::operation)?
        {
            self.text = updated;
        }
        for (edge, entry) in edges.iter().zip(entries) {
            self.additions.push(RelationshipAddition {
                relationship: key.to_string(),
                target: edge.target.clone(),
                form: "frontmatter",
                text: entry,
            });
        }
        Ok(())
    }

    fn annotate_link(
        &mut self,
        key: &str,
        edge: &RelationshipEdge,
        links: &[&vulcan_core::relationships::BodyWikilink],
    ) {
        let target = edge.target_key();
        let found = links.iter().find(|link| {
            link.target_path.clone().unwrap_or_else(|| {
                vulcan_core::relationships::wikilink_target(&link.raw_text)
                    .unwrap_or_default()
                    .split('#')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase()
            }) == target
        });
        let Some(link) = found else {
            self.conflict(
                key,
                &edge.target,
                "no-link-to-annotate",
                format!(
                    "frontmatter `{key}` lists `{}`, but the body has no wikilink to it to annotate",
                    edge.raw_text
                ),
            );
            return;
        };
        let end = link.byte_offset + link.raw_text.len();
        if self.text.get(link.byte_offset..end) != Some(link.raw_text.as_str()) {
            self.conflict(
                key,
                &edge.target,
                "stale-index",
                format!(
                    "`{}` is no longer where the index has it; run `vulcan scan` and retry",
                    link.raw_text
                ),
            );
            return;
        }
        self.link_edits
            .entry(link.byte_offset)
            .or_insert_with(|| (link.raw_text.clone(), Vec::new()))
            .1
            .push((key.to_string(), edge.target.clone()));
    }

    /// Rewrite the annotated links, last first so offsets stay valid.
    fn apply_link_edits(&mut self) {
        let mut additions = Vec::new();
        for (offset, (raw, annotations)) in std::mem::take(&mut self.link_edits).into_iter().rev() {
            let keys = annotations
                .iter()
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>();
            let replacement = annotated_link(&raw, &keys);
            self.text
                .replace_range(offset..offset + raw.len(), &replacement);
            for (key, target) in annotations {
                additions.push(RelationshipAddition {
                    relationship: key,
                    target,
                    form: "alias",
                    text: replacement.clone(),
                });
            }
        }
        additions.reverse();
        self.additions.extend(additions);
    }
}

/// The edges of `side` whose target the `other` side lacks, one per target.
fn only_in<'a>(
    side: &'a [RelationshipEdge],
    other: &[RelationshipEdge],
) -> Vec<&'a RelationshipEdge> {
    let other = other
        .iter()
        .map(RelationshipEdge::target_key)
        .collect::<std::collections::BTreeSet<_>>();
    let mut seen = std::collections::BTreeSet::new();
    side.iter()
        .filter(|edge| {
            let target = edge.target_key();
            !other.contains(&target) && seen.insert(target)
        })
        .collect()
}

/// `[[Target|alias]]` with ` @key` appended to the alias for each key; a
/// link without an alias gets its target as the alias first, so it shows
/// the same text.
fn annotated_link(raw: &str, keys: &[String]) -> String {
    let inner = &raw[2..raw.len() - 2];
    let (target, alias) = inner.split_once('|').unwrap_or((inner, inner));
    let annotations = keys
        .iter()
        .map(|key| format!("@{key}"))
        .collect::<Vec<_>>()
        .join(" ");
    format!("[[{target}|{} {annotations}]]", alias.trim_end())
}

/// The YAML value of frontmatter property `key` in `source`, if any.
fn frontmatter_value(source: &str, key: &str) -> Option<yaml_serde::Value> {
    let rest = source
        .strip_prefix("---\n")
        .or_else(|| source.strip_prefix("---\r\n"))?;
    let end = rest
        .find("\n---\n")
        .or_else(|| rest.find("\n---\r\n"))
        .or_else(|| rest.strip_suffix("\n---").map(str::len))?;
    let yaml = yaml_serde::from_str::<yaml_serde::Value>(&rest[..end]).ok()?;
    yaml.get(key).cloned()
}
