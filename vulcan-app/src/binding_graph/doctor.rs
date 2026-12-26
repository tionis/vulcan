//! What `vulcan doctor` reports about bindings (roadmap 15.2): everything
//! `integration binding validate` finds, plus what only the projection
//! sees, where route state takes part: remote objects whose note is gone,
//! notes whose frontmatter and route state disagree, objects several notes
//! hold across frontmatter and route state, unresolved route conflicts,
//! and objects gone remotely.

use std::collections::BTreeSet;

use vulcan_core::binding_graph::{BindingEdge, BindingOrigin};
use vulcan_core::bindings::{BindingDiagnostic, BindingIssue};
use vulcan_core::config::VaultConfig;
use vulcan_core::permissions::PermissionFilter;
use vulcan_core::{DoctorDiagnosticIssue, VaultPaths};

use crate::AppError;

fn issue(path: Option<&str>, code: BindingIssue, message: String) -> DoctorDiagnosticIssue {
    DoctorDiagnosticIssue {
        document_path: path.map(str::to_string),
        message,
        byte_range: None,
        line: None,
        code: Some(code.as_str().to_string()),
        suggestions: Vec::new(),
    }
}

fn from_validation(diagnostic: &BindingDiagnostic) -> DoctorDiagnosticIssue {
    let message = match diagnostic.index {
        Some(index) => format!("vulcan.bindings[{index}]: {}", diagnostic.message),
        None => diagnostic.message.clone(),
    };
    issue(Some(&diagnostic.path), diagnostic.code, message)
}

/// The doctor findings for the edges route state or a connector property
/// contributes. Frontmatter edges are covered by validation.
fn projection_issues(edges: &[BindingEdge]) -> Vec<DoctorDiagnosticIssue> {
    let mut issues = Vec::new();
    for edge in edges
        .iter()
        .filter(|edge| edge.origin != BindingOrigin::Frontmatter)
    {
        let object = format!("`{}` on route `{}`", edge.remote_id, edge.route);
        for code in &edge.issues {
            let message = match code {
                BindingIssue::UnboundRemote => {
                    let recorded = edge
                        .resolved
                        .as_ref()
                        .and_then(|resolved| resolved.get("local_path"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("a note");
                    format!(
                        "{object} is still mapped to {recorded}, which is not in the vault"
                    )
                }
                BindingIssue::ConflictingBinding => {
                    let others: BTreeSet<&str> = edges
                        .iter()
                        .filter(|other| {
                            other.path == edge.path
                                && other.route == edge.route
                                && other.origin != edge.origin
                                && other.remote_key != edge.remote_key
                        })
                        .map(|other| other.remote_id.as_str())
                        .collect();
                    format!(
                        "route `{}` maps this note to `{}`, but its frontmatter binds it to {}",
                        edge.route,
                        edge.remote_id,
                        others
                            .iter()
                            .map(|id| format!("`{id}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
                BindingIssue::MultiplyBound => {
                    let holders: BTreeSet<&str> = edges
                        .iter()
                        .filter(|other| other.same_object(edge) && other.relation.is_exclusive())
                        .filter_map(|other| other.path.as_deref())
                        .collect();
                    // Under a filter only the readable holders are named.
                    let named = if holders.len() > 1 {
                        format!(": {}", holders.into_iter().collect::<Vec<_>>().join(", "))
                    } else {
                        String::new()
                    };
                    format!("{object} is held by more than one note{named}")
                }
                BindingIssue::PendingConflict => format!(
                    "{object} has a conflict the route has not resolved; see `vulcan integration conflicts {}`",
                    edge.route
                ),
                BindingIssue::StaleBinding => {
                    format!("{object} is gone remotely (trashed or archived)")
                }
                // The rest come from parsing and validation, which the
                // frontmatter edges report.
                _ => continue,
            };
            let path = edge.path.as_deref().or_else(|| {
                edge.resolved
                    .as_ref()
                    .and_then(|resolved| resolved.get("local_path"))
                    .and_then(serde_json::Value::as_str)
            });
            issues.push(issue(path, *code, message));
        }
    }
    issues
}

/// Binding findings for the notes `filter` lets the caller read, from a
/// freshly stored projection. Remote objects whose note is gone are
/// reported only without a filter.
///
/// # Errors
///
/// When the index cannot be read or the projection cannot be stored.
pub fn binding_doctor_issues(
    paths: &VaultPaths,
    config: &VaultConfig,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<DoctorDiagnosticIssue>, AppError> {
    let validation = crate::bindings::validate_bindings(paths, config, filter)?;
    let projection = super::refresh_binding_projection(paths, config)?;
    let readable: Vec<BindingEdge> = projection
        .edges
        .into_iter()
        .filter(|edge| {
            filter.is_none_or(|filter| {
                edge.path
                    .as_deref()
                    .is_some_and(|path| filter.is_allowed(path))
            })
        })
        .collect();
    let mut issues: Vec<DoctorDiagnosticIssue> =
        validation.diagnostics.iter().map(from_validation).collect();
    issues.extend(projection_issues(&readable));
    if filter.is_none() {
        for error in projection.route_errors {
            issues.push(DoctorDiagnosticIssue {
                document_path: None,
                message: format!("route `{}`: state not read: {}", error.route, error.message),
                byte_range: None,
                line: None,
                code: Some("route-state-unreadable".to_string()),
                suggestions: Vec::new(),
            });
        }
    }
    Ok(issues)
}
