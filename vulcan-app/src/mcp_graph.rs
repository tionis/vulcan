//! Permission-aware graph workflows shared by MCP transport adapters.

use serde_json::Value;
use vulcan_core::{
    accept_link_suggestion_with_guard, query_graph_communities_with_filter,
    reject_link_suggestion_with_guard, suggest_links, LinkSuggestionStatus, LinkSuggestionsReport,
    PermissionGuard, ProfilePermissionGuard, VaultPaths,
};

use crate::mcp_protocol::{
    McpGraphBindingsArgs, McpGraphCommunitiesArgs, McpGraphRelationshipsArgs,
    McpLinkSuggestionResolveArgs, McpLinkSuggestionsArgs, McpMethodError,
    McpRelationshipsReconcileArgs,
};
use crate::relationships::{
    RelationshipFormat, RelationshipGraphQuery, RelationshipGraphReport, RelationshipGroupBy,
    RelationshipReconcileDirection, RelationshipReconcileReport, RelationshipReconcileRequest,
};

/// Preserve the MCP graph report's selection fields beside core graph analytics.
pub fn graph_communities(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpGraphCommunitiesArgs,
) -> Result<Value, McpMethodError> {
    let report = query_graph_communities_with_filter(paths, Some(&guard.read_filter()), false)
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let mut value =
        serde_json::to_value(report).map_err(|error| McpMethodError::tool(error.to_string()))?;
    if let Value::Object(object) = &mut value {
        object.insert("selected_community".to_string(), args.community.into());
        object.insert("include_orphans".to_string(), args.orphans.into());
        object.insert("include_bridges".to_string(), args.bridges.into());
    }
    Ok(value)
}

/// The binding projection, built for the call and never stored, limited
/// to the notes the authority reads.
pub fn graph_bindings(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpGraphBindingsArgs,
) -> Result<Value, McpMethodError> {
    use vulcan_core::binding_graph::{BindingEdgeKind, BindingOrigin};
    use vulcan_core::bindings::BindingIssue;
    let invalid = |what: &str, value: &str| {
        McpMethodError::invalid_params(format!("unknown {what} `{value}`"))
    };
    let filter = guard.read_filter();
    let note = args
        .note
        .as_deref()
        .map(|note| {
            vulcan_core::resolve_note_reference_with_filter(paths, note, Some(&filter))
                .map(|reference| reference.path)
                .map_err(|error| McpMethodError::tool(error.to_string()))
        })
        .transpose()?;
    let query = crate::binding_graph::BindingGraphQuery {
        note,
        route: args.route.clone(),
        edge: args
            .edge
            .as_deref()
            .map(|value| BindingEdgeKind::parse(value).ok_or_else(|| invalid("edge", value)))
            .transpose()?,
        origin: args
            .origin
            .as_deref()
            .map(|value| {
                [
                    BindingOrigin::Frontmatter,
                    BindingOrigin::Property,
                    BindingOrigin::RouteState,
                ]
                .into_iter()
                .find(|origin| origin.as_str() == value)
                .ok_or_else(|| invalid("origin", value))
            })
            .transpose()?,
        issue: args
            .issue
            .as_deref()
            .map(|value| BindingIssue::parse(value).ok_or_else(|| invalid("issue", value)))
            .transpose()?,
        issues_only: args.issues,
    };
    let config = vulcan_core::load_vault_config(paths).config;
    let projection = crate::binding_graph::build_binding_projection(paths, &config)
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let report = crate::binding_graph::select_binding_edges(projection, Some(&filter), &query);
    serde_json::to_value(report).map_err(|error| McpMethodError::tool(error.to_string()))
}

/// The typed relationships `vulcan graph relationships` lists, limited to
/// relationships between notes the authority reads.
pub fn graph_relationships(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpGraphRelationshipsArgs,
) -> Result<RelationshipGraphReport, McpMethodError> {
    use vulcan_core::relationships::RelationshipOrigin;
    let filter = guard.read_filter();
    let resolve = |note: &str| {
        vulcan_core::resolve_note_reference_with_filter(paths, note, Some(&filter))
            .map(|reference| reference.path)
            .map_err(|error| McpMethodError::tool(error.to_string()))
    };
    let query = RelationshipGraphQuery {
        relationship: args.relationship.clone(),
        note: args.note.as_deref().map(resolve).transpose()?,
        target: args.target.as_deref().map(resolve).transpose()?,
        origin: args
            .origin
            .as_deref()
            .map(|value| {
                RelationshipOrigin::parse(value).ok_or_else(|| {
                    McpMethodError::invalid_params(format!(
                        "unknown origin `{value}` (alias, frontmatter)"
                    ))
                })
            })
            .transpose()?,
        group_by: args
            .group_by
            .as_deref()
            .map(|value| {
                RelationshipGroupBy::parse(value).ok_or_else(|| {
                    McpMethodError::invalid_params(format!(
                        "unknown grouping `{value}` (type, source, target)"
                    ))
                })
            })
            .transpose()?,
    };
    let config = vulcan_core::load_vault_config(paths).config;
    crate::relationships::relationship_graph_report(paths, &config, Some(&filter), &query)
        .map_err(|error| McpMethodError::tool(error.to_string()))
}

/// `vulcan refactor relationships reconcile` over the notes the authority
/// reads. With a direction it plans the change first and checks refactor
/// and write access to every note it would touch under the guard, which a
/// grant may narrow below the profile, previews included, as a REST move
/// does for the moved note.
pub fn relationships_reconcile(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: &McpRelationshipsReconcileArgs,
) -> Result<RelationshipReconcileReport, McpMethodError> {
    let direction = args
        .direction
        .as_deref()
        .map(|value| {
            RelationshipReconcileDirection::parse(value).ok_or_else(|| {
                McpMethodError::invalid_params(format!(
                    "unknown direction `{value}` (alias-to-frontmatter, frontmatter-to-alias)"
                ))
            })
        })
        .transpose()?;
    let format = match args.format.as_deref() {
        None | Some("native") => RelationshipFormat::Native,
        Some("wikilink-types") => RelationshipFormat::WikilinkTypes,
        Some(other) => {
            return Err(McpMethodError::invalid_params(format!(
                "unknown format `{other}` (native, wikilink-types)"
            )))
        }
    };
    let config = vulcan_core::load_vault_config(paths).config;
    let filter = guard.read_filter();
    let run = |dry_run: bool| {
        crate::relationships::reconcile_relationships(
            paths,
            &config,
            &RelationshipReconcileRequest {
                query: args.query.clone(),
                query_json: None,
                direction,
                format,
                dry_run,
                permission_profile: Some(profile_name.to_string()),
            },
            Some(&filter),
        )
        .map_err(|error| McpMethodError::tool(error.to_string()))
    };
    let plan = run(true)?;
    if direction.is_none() {
        return Ok(plan);
    }
    for path in &plan.updated {
        guard
            .check_refactor_path(path)
            .and_then(|()| guard.check_write_path(path))
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
    }
    if args.dry_run {
        return Ok(plan);
    }
    let report = run(false)?;
    if !report.updated.is_empty() {
        crate::scan::refresh_cache_for_paths(paths, &report.updated)
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        crate::commit::AutoCommitPolicy::for_mutation(paths, args.no_commit)
            .commit(
                paths,
                "relationships-reconcile",
                &report.updated,
                Some(profile_name),
                vulcan_core::Verbosity::Quiet,
            )
            .map_err(|error| McpMethodError::tool(error.clone()))?;
    }
    Ok(report)
}

/// List link suggestions for one MCP authority, read-filtered on both ends.
pub fn link_suggestions(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpLinkSuggestionsArgs,
) -> Result<LinkSuggestionsReport, McpMethodError> {
    let status = args.status.as_deref().map(parse_status).transpose()?;
    let mut report = suggest_links(
        paths,
        args.note.as_deref(),
        args.limit,
        args.min_score,
        status,
    )
    .map_err(|error| McpMethodError::tool(error.to_string()))?;
    report.suggestions.retain(|suggestion| {
        guard.check_read_path(&suggestion.source_path).is_ok()
            && guard.check_read_path(&suggestion.target_path).is_ok()
    });
    Ok(report)
}

/// Accept or reject one link suggestion.
pub fn link_suggestion_resolve(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpLinkSuggestionResolveArgs,
) -> Result<LinkSuggestionsReport, McpMethodError> {
    let resolve = match args.action.as_str() {
        "accept" => accept_link_suggestion_with_guard,
        "reject" => reject_link_suggestion_with_guard,
        other => {
            return Err(McpMethodError::invalid_params(format!(
                "unsupported `link_suggestion_resolve.action`: {other}; use `accept` or `reject`"
            )))
        }
    };
    guard
        .check_write_path(".vulcan/cache.db")
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let suggestion =
        resolve(paths, &args.id, guard).map_err(|error| McpMethodError::tool(error.to_string()))?;
    Ok(LinkSuggestionsReport {
        suggestions: vec![suggestion],
    })
}

fn parse_status(value: &str) -> Result<LinkSuggestionStatus, McpMethodError> {
    match value {
        "pending" => Ok(LinkSuggestionStatus::Pending),
        "accepted" => Ok(LinkSuggestionStatus::Accepted),
        "rejected" => Ok(LinkSuggestionStatus::Rejected),
        other => Err(McpMethodError::invalid_params(format!(
            "unsupported `link_suggestions.status`: {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use vulcan_core::{resolve_permission_profile, scan_vault, ScanMode};

    #[test]
    fn link_suggestion_tools_validate_status_action_and_write_access_before_cache_access() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let guard = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("readonly")).unwrap(),
        );
        let list =
            |value: Value| -> McpLinkSuggestionsArgs { serde_json::from_value(value).unwrap() };
        let resolve = |value: Value| -> McpLinkSuggestionResolveArgs {
            serde_json::from_value(value).unwrap()
        };
        assert!(matches!(
            link_suggestions(&paths, &guard, &list(json!({"status":"unsupported"}))),
            Err(McpMethodError::JsonRpc { code: -32602, .. })
        ));
        assert!(matches!(
            link_suggestion_resolve(&paths, &guard, &resolve(json!({"id":"a","action":"maybe"}))),
            Err(McpMethodError::JsonRpc { code: -32602, .. })
        ));
        assert!(matches!(
            link_suggestion_resolve(
                &paths,
                &guard,
                &resolve(json!({"id":"a","action":"accept"}))
            ),
            Err(McpMethodError::Tool { .. })
        ));
    }

    #[test]
    fn graph_report_respects_read_filter_and_preserves_mcp_selection_fields() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir_all(temporary.path().join(".vulcan")).unwrap();
        fs::write(
            temporary.path().join(".vulcan/config.toml"),
            "[permissions.profiles.blind]\nread = \"none\"\n",
        )
        .unwrap();
        fs::write(temporary.path().join("Home.md"), "# Home\n").unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let readable = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("readonly")).unwrap(),
        );
        let blind = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("blind")).unwrap(),
        );
        let graph_args = || {
            serde_json::from_value(json!({
                "community": 1, "orphans": true, "bridges": true
            }))
            .unwrap()
        };
        let visible = graph_communities(&paths, &readable, &graph_args()).unwrap();
        let hidden = graph_communities(&paths, &blind, &graph_args()).unwrap();
        assert_eq!(visible["selected_community"], 1);
        assert_eq!(visible["include_orphans"], true);
        assert_eq!(visible["include_bridges"], true);
        assert_eq!(visible["persisted"], false);
        assert!(!visible["orphans"].as_array().unwrap().is_empty());
        assert!(hidden["orphans"].as_array().unwrap().is_empty());
    }

    #[test]
    fn graph_bindings_reads_without_storing_and_respects_the_read_filter() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir_all(temporary.path().join(".vulcan")).unwrap();
        fs::write(
            temporary.path().join(".vulcan/config.toml"),
            "[permissions.profiles.blind]\nread = \"none\"\n",
        )
        .unwrap();
        fs::write(
            temporary.path().join("Home.md"),
            "---\nvulcan:\n  bindings:\n    - {route: nowhere, remote_id: doc, relation: import}\n---\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let readable = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("readonly")).unwrap(),
        );
        let blind = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("blind")).unwrap(),
        );
        let args = |value: serde_json::Value| serde_json::from_value(value).unwrap();
        let visible =
            graph_bindings(&paths, &readable, &args(json!({"edge": "imported_from"}))).unwrap();
        assert_eq!(visible["summary"]["edges"], 1);
        assert_eq!(visible["edges"][0]["issues"], json!(["unknown-route"]));
        let hidden = graph_bindings(&paths, &blind, &args(json!({}))).unwrap();
        assert_eq!(hidden["summary"]["edges"], 0);
        assert!(graph_bindings(&paths, &readable, &args(json!({"edge": "sideways"}))).is_err());
        // Nothing was stored: the call is a pure read.
        let database = vulcan_core::CacheDatabase::open(&paths).unwrap();
        assert!(
            vulcan_core::binding_graph::stored_projection_time(database.connection())
                .unwrap()
                .is_none()
        );
    }
}
