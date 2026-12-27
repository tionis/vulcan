//! Typed-relationship reports over the index (`vulcan graph relationships`).
//!
//! The edges come from [`vulcan_core::relationships`]; this module selects,
//! permission-filters, and groups them.

use std::collections::BTreeMap;

use serde::Serialize;
use vulcan_core::config::VaultConfig;
use vulcan_core::permissions::PermissionFilter;
use vulcan_core::relationships::{load_relationship_edges, RelationshipEdge, RelationshipOrigin};
use vulcan_core::VaultPaths;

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
