//! Builds the binding projection (roadmap 15.2, `docs/specs/binding-graph.md`)
//! from the cached frontmatter and every connector's durable route state,
//! stores it in the cache, and reports it with filters: `vulcan graph
//! bindings`, the REST and MCP graph surfaces, and `file.bindings` read it.

pub mod doctor;

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;
use vulcan_core::binding_graph::{
    annotate, cross_check, frontmatter_edges, sort_edges, store_binding_edges, BindingEdge,
    BindingEdgeKind, BindingOrigin,
};
use vulcan_core::bindings::{parse_note_bindings, BindingIssue, BindingRelation, NoteBindings};
use vulcan_core::config::{
    IntegrationConnectorConfig, IntegrationRouteConfig, IntegrationRouteDirectionConfig,
    VaultConfig,
};
use vulcan_core::permissions::PermissionFilter;
use vulcan_core::VaultPaths;

use crate::AppError;

/// One mapping a connector's route state keeps between a vault path and a
/// remote object.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RouteBinding {
    pub local_path: String,
    pub remote_id: String,
    pub remote_type: &'static str,
    pub relation: BindingRelation,
    /// What the route last agreed (revision, title), never identity.
    pub resolved: Value,
    pub issues: Vec<BindingIssue>,
}

/// A route whose state could not be read; the rest of the projection
/// stands without it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BindingRouteError {
    pub route: String,
    pub message: String,
}

/// A freshly built projection.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BindingProjection {
    pub edges: Vec<BindingEdge>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub route_errors: Vec<BindingRouteError>,
}

/// The relation a route's mappings carry, from its direction.
fn route_relation(route: &IntegrationRouteConfig) -> BindingRelation {
    match route.direction {
        IntegrationRouteDirectionConfig::Pull => BindingRelation::Import,
        IntegrationRouteDirectionConfig::Push => BindingRelation::Publication,
        IntegrationRouteDirectionConfig::Mirror => BindingRelation::Mirror,
    }
}

/// The route-state mappings of route `name`.
fn route_state_bindings(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
) -> Result<Vec<RouteBinding>, AppError> {
    if let Some(kind) = crate::integrations::space_kind(route.connector) {
        return crate::silverbullet::route_bindings(paths, kind, name, route_relation(route));
    }
    match route.connector {
        IntegrationConnectorConfig::HedgeDoc => {
            crate::hedgedoc::route_bindings(paths, name, route_relation(route))
        }
        IntegrationConnectorConfig::RpgEngine => crate::rpgengine::route_bindings(paths, name),
        IntegrationConnectorConfig::Outline if route.direction.pulls() => {
            let Some(collection_id) = config
                .publish
                .outline
                .profiles
                .get(&route.profile)
                .and_then(|profile| profile.collection_id.as_deref())
                .filter(|value| !value.trim().is_empty())
            else {
                return Ok(Vec::new());
            };
            Ok(
                crate::pull::outline::load_outline_pulled_bindings(paths, name, collection_id)?
                    .into_iter()
                    .map(|binding| RouteBinding {
                        local_path: binding.local_path,
                        remote_id: binding.remote_document_id,
                        remote_type: "document",
                        relation: BindingRelation::Import,
                        resolved: serde_json::json!({ "title": binding.last_remote_title }),
                        issues: Vec::new(),
                    })
                    .collect(),
            )
        }
        _ => Ok(Vec::new()),
    }
}

/// The documents Outline publish profile `profile` maps, as publications.
fn outline_publication_bindings(
    paths: &VaultPaths,
    profile: &str,
) -> Result<Vec<RouteBinding>, AppError> {
    let Some(collection_id) = crate::publish::outline::outline_state_collection_id(paths, profile)?
    else {
        return Ok(Vec::new());
    };
    let state = crate::publish::outline::load_outline_state(paths, profile, &collection_id)?;
    Ok(state
        .documents
        .values()
        .map(|mapping| {
            let mut issues = Vec::new();
            if mapping.pending_archive {
                issues.push(BindingIssue::StaleBinding);
            }
            RouteBinding {
                local_path: mapping.source_path.clone(),
                remote_id: mapping.remote_document_id.clone(),
                remote_type: "document",
                relation: BindingRelation::Publication,
                resolved: serde_json::json!({
                    "title": mapping.last_published_title,
                    "pending_create": mapping.pending_create,
                }),
                issues,
            }
        })
        .collect())
}

/// The name Outline publish profile `profile`'s edges carry: the one
/// pushing Outline route that uses it, so its edges meet authored bindings
/// to that route, or else the profile's own name.
fn outline_publication_route(config: &VaultConfig, profile: &str) -> String {
    let routes: Vec<&String> = config
        .integrations
        .routes
        .iter()
        .filter(|(_, route)| {
            route.connector == IntegrationConnectorConfig::Outline
                && route.profile == profile
                && route.direction.pushes()
        })
        .map(|(name, _)| name)
        .collect();
    match routes.as_slice() {
        [only] => (*only).clone(),
        _ => profile.to_string(),
    }
}

fn route_edge(
    route_name: &str,
    connector: IntegrationConnectorConfig,
    binding: RouteBinding,
    notes: &BTreeSet<String>,
) -> BindingEdge {
    let known = notes.contains(&binding.local_path);
    let mut resolved = binding.resolved;
    if !known {
        if let Value::Object(map) = &mut resolved {
            map.insert(
                "local_path".to_string(),
                Value::String(binding.local_path.clone()),
            );
        }
    }
    BindingEdge {
        path: known.then_some(binding.local_path),
        edge: BindingEdgeKind::from_relation(binding.relation),
        relation: binding.relation,
        route: route_name.to_string(),
        connector: Some(connector.as_str().to_string()),
        remote_key: connector.remote_id_key(&binding.remote_id).into_owned(),
        remote_id: binding.remote_id,
        remote_type: Some(binding.remote_type.to_string()),
        recurrence_id: None,
        origin: BindingOrigin::RouteState,
        source: None,
        authored: None,
        resolved: Some(resolved),
        issues: binding.issues,
    }
}

/// Edges for the HedgeSync properties of one note: one per HedgeDoc route
/// that serves the note's server. Values that name no note, or that no
/// route serves, are left to `vulcan doctor`'s HedgeDoc checks.
fn hedgedoc_property_edges(
    paths: &VaultPaths,
    config: &VaultConfig,
    path: &str,
    frontmatter: &Value,
) -> Vec<BindingEdge> {
    let mut edges = Vec::new();
    for view in crate::hedgedoc::bindings::note_hedgedoc_bindings(paths, config, frontmatter) {
        let Some(url) = view.note_url.clone() else {
            continue;
        };
        for tracking in &view.routes {
            let Some(route) = config.integrations.routes.get(&tracking.route) else {
                continue;
            };
            let relation = route_relation(route);
            edges.push(BindingEdge {
                path: Some(path.to_string()),
                edge: BindingEdgeKind::from_relation(relation),
                relation,
                route: tracking.route.clone(),
                connector: Some(route.connector.as_str().to_string()),
                remote_key: route.connector.remote_id_key(&url).into_owned(),
                remote_id: url.clone(),
                remote_type: Some("note".to_string()),
                recurrence_id: None,
                origin: BindingOrigin::Property,
                source: Some(view.property.clone()),
                authored: Some(view.value.clone()),
                resolved: Some(serde_json::json!({
                    "server_url": view.server_url,
                    "note_id": view.note_id,
                    "note_url": view.note_url,
                })),
                issues: Vec::new(),
            });
        }
    }
    edges
}

/// Builds the whole projection: every note's authored bindings (with what
/// `integration binding validate` finds), HedgeSync properties, and every
/// route's and Outline publish profile's state. Unfiltered: callers filter
/// what they show.
///
/// # Errors
///
/// When the index cannot be read. A route whose state cannot be read is
/// reported in `route_errors` instead.
pub fn build_binding_projection(
    paths: &VaultPaths,
    config: &VaultConfig,
) -> Result<BindingProjection, AppError> {
    let index =
        vulcan_core::properties::load_note_index_with_filter_deferring_hydration(paths, None)
            .map_err(AppError::operation)?;
    let mut frontmatter: BTreeMap<&str, &Value> = BTreeMap::new();
    for note in index.values() {
        frontmatter.insert(note.document_path.as_str(), &note.frontmatter);
    }
    let notes: BTreeSet<String> = frontmatter.keys().map(|path| (*path).to_string()).collect();

    let bound: Vec<NoteBindings> = frontmatter
        .iter()
        .map(|(path, value)| parse_note_bindings(path, value))
        .filter(|note| !note.bindings.is_empty() || !note.diagnostics.is_empty())
        .collect();
    let mut edges = frontmatter_edges(config, &bound, |path| {
        frontmatter.get(path).map(|value| (*value).clone())
    });
    // Validation's own checks are already on the edges; add the items
    // reference sources no longer have.
    annotate(
        &mut edges,
        &crate::bindings::vanished_item_diagnostics(paths, config, &bound),
    );

    for (path, value) in &frontmatter {
        edges.extend(hedgedoc_property_edges(paths, config, path, value));
    }

    let mut route_errors = Vec::new();
    for (name, route) in &config.integrations.routes {
        match route_state_bindings(paths, config, name, route) {
            Ok(bindings) => edges.extend(
                bindings
                    .into_iter()
                    .map(|binding| route_edge(name, route.connector, binding, &notes)),
            ),
            Err(error) => route_errors.push(BindingRouteError {
                route: name.clone(),
                message: error.to_string(),
            }),
        }
    }
    for profile in config.publish.outline.profiles.keys() {
        let route_name = outline_publication_route(config, profile);
        match outline_publication_bindings(paths, profile) {
            Ok(bindings) => edges.extend(bindings.into_iter().map(|binding| {
                route_edge(
                    &route_name,
                    IntegrationConnectorConfig::Outline,
                    binding,
                    &notes,
                )
            })),
            Err(error) => route_errors.push(BindingRouteError {
                route: route_name,
                message: error.to_string(),
            }),
        }
    }

    let mut edges = cross_check(edges);
    sort_edges(&mut edges);
    Ok(BindingProjection {
        edges,
        route_errors,
    })
}

/// Builds the projection and stores it in the cache, where `file.bindings`
/// reads it.
///
/// # Errors
///
/// As [`build_binding_projection`], or when the cache cannot be written.
pub fn refresh_binding_projection(
    paths: &VaultPaths,
    config: &VaultConfig,
) -> Result<BindingProjection, AppError> {
    let projection = build_binding_projection(paths, config)?;
    store_binding_edges(paths, &projection.edges).map_err(AppError::operation)?;
    Ok(projection)
}

/// Which edges a binding report shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BindingGraphQuery {
    /// Only edges of this note (a vault-relative path).
    pub note: Option<String>,
    pub route: Option<String>,
    pub edge: Option<BindingEdgeKind>,
    pub origin: Option<BindingOrigin>,
    /// Only edges with this issue.
    pub issue: Option<BindingIssue>,
    /// Only edges with any issue.
    pub issues_only: bool,
}

impl BindingGraphQuery {
    fn matches(&self, edge: &BindingEdge) -> bool {
        self.note
            .as_deref()
            .is_none_or(|note| edge.path.as_deref() == Some(note))
            && self
                .route
                .as_deref()
                .is_none_or(|route| edge.route == route)
            && self.edge.is_none_or(|kind| edge.edge == kind)
            && self.origin.is_none_or(|origin| edge.origin == origin)
            && self.issue.is_none_or(|issue| edge.issues.contains(&issue))
            && (!self.issues_only || !edge.issues.is_empty())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BindingGraphSummary {
    pub edges: usize,
    pub notes: usize,
    /// Remote objects whose note is gone.
    pub unbound: usize,
    pub by_edge: BTreeMap<String, usize>,
    pub by_issue: BTreeMap<String, usize>,
}

/// What `vulcan graph bindings` prints.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BindingGraphReport {
    pub summary: BindingGraphSummary,
    pub edges: Vec<BindingEdge>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub route_errors: Vec<BindingRouteError>,
}

/// Refreshes the stored projection and reports the edges `query` selects
/// among those `filter` lets the caller read. Under a filter, remote
/// objects whose note is gone belong to no readable note and are left out.
///
/// # Errors
///
/// As [`refresh_binding_projection`].
pub fn binding_graph_report(
    paths: &VaultPaths,
    config: &VaultConfig,
    filter: Option<&PermissionFilter>,
    query: &BindingGraphQuery,
) -> Result<BindingGraphReport, AppError> {
    let projection = refresh_binding_projection(paths, config)?;
    Ok(select_binding_edges(projection, filter, query))
}

/// The report of `projection` that `query` selects among the edges
/// `filter` lets the caller read. Read-only surfaces (REST, MCP) build a
/// projection with [`build_binding_projection`] and report it without
/// storing it.
#[must_use]
pub fn select_binding_edges(
    projection: BindingProjection,
    filter: Option<&PermissionFilter>,
    query: &BindingGraphQuery,
) -> BindingGraphReport {
    let edges: Vec<BindingEdge> = projection
        .edges
        .into_iter()
        .filter(|edge| {
            filter.is_none_or(|filter| {
                edge.path
                    .as_deref()
                    .is_some_and(|path| filter.is_allowed(path))
            })
        })
        .filter(|edge| query.matches(edge))
        .collect();
    let mut summary = BindingGraphSummary {
        edges: edges.len(),
        notes: edges
            .iter()
            .filter_map(|edge| edge.path.as_deref())
            .collect::<BTreeSet<_>>()
            .len(),
        unbound: edges.iter().filter(|edge| edge.path.is_none()).count(),
        ..BindingGraphSummary::default()
    };
    for edge in &edges {
        *summary
            .by_edge
            .entry(edge.edge.as_str().to_string())
            .or_default() += 1;
        for issue in &edge.issues {
            *summary
                .by_issue
                .entry(issue.as_str().to_string())
                .or_default() += 1;
        }
    }
    // Under a filter, say which routes failed but not why: messages can
    // name state files and paths the caller may not read.
    let mut route_errors = projection.route_errors;
    if filter.is_some() {
        for error in &mut route_errors {
            error.message = "route state could not be read".to_string();
        }
    }
    BindingGraphReport {
        summary,
        edges,
        route_errors,
    }
}

#[cfg(test)]
mod tests;
