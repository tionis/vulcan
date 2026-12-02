//! `integration binding migrate`: rewrite HedgeSync `hedgedoc` bindings on
//! one HedgeDoc route's notes into `vulcan.bindings` entries for the route.
//!
//! Nothing changes on HedgeDoc or in the route's state, which is keyed by
//! the HedgeDoc note's URL either way. With `keep_property` the HedgeSync
//! property stays too, so the Obsidian plugin keeps working; the route reads
//! both forms and requires them to agree.

use super::{profile_server_url, DEFAULT_PROPERTY};
use crate::AppError;
use hedgesync_core::note_ref::{resolve_binding, BindingError};
use serde::Serialize;
use std::path::Path;
use vulcan_core::bindings::{
    parse_note_bindings, with_binding_added, BindingRelation, ExternalBinding,
};
use vulcan_core::config::{
    IntegrationConnectorConfig, IntegrationRouteDirectionConfig, VaultConfig,
};
use vulcan_core::{PermissionGuard, ProfilePermissionGuard, VaultPaths};

pub struct MigrateRequest<'a> {
    pub route: &'a str,
    /// Keep the HedgeSync property beside the new entry.
    pub keep_property: bool,
    pub dry_run: bool,
    /// Vulcan permission profile, overriding the route's and profile's.
    pub permissions: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigratedNote {
    pub path: String,
    pub note_url: String,
    pub relation: BindingRelation,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrateSkip {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrateReport {
    pub route: String,
    pub property: String,
    pub dry_run: bool,
    pub keep_property: bool,
    pub migrated: Vec<MigratedNote>,
    pub skipped: Vec<MigrateSkip>,
    /// Files written, for auto-commit (empty on a dry run).
    pub changed_paths: Vec<String>,
}

/// The relation a route's direction implies for its notes.
#[must_use]
pub const fn route_relation(direction: IntegrationRouteDirectionConfig) -> BindingRelation {
    match direction {
        IntegrationRouteDirectionConfig::Pull => BindingRelation::Import,
        IntegrationRouteDirectionConfig::Push => BindingRelation::Publication,
        IntegrationRouteDirectionConfig::Mirror => BindingRelation::Mirror,
    }
}

/// What a migration needs to know about its route.
struct RouteContext<'a> {
    server_url: String,
    property: &'a str,
    permissions: Option<&'a str>,
    guard: ProfilePermissionGuard,
    relation: BindingRelation,
    root: Option<String>,
}

fn route_context<'a>(
    paths: &VaultPaths,
    config: &'a VaultConfig,
    request: &MigrateRequest<'a>,
) -> Result<RouteContext<'a>, AppError> {
    let route = config
        .integrations
        .routes
        .get(request.route)
        .filter(|route| route.connector == IntegrationConnectorConfig::HedgeDoc)
        .ok_or_else(|| {
            AppError::operation(format!(
                "`{}` is not a HedgeDoc integration route",
                request.route
            ))
        })?;
    let profile = config
        .integrations
        .hedgedoc
        .profiles
        .get(&route.profile)
        .ok_or_else(|| {
            AppError::operation(format!(
                "HedgeDoc profile `{}` does not exist",
                route.profile
            ))
        })?;
    let server_url = profile
        .server_url
        .as_deref()
        .ok_or_else(|| AppError::operation("HedgeDoc route profile requires `server_url`"))
        .and_then(|server| {
            profile_server_url(server).map_err(|error| {
                AppError::operation(format!("invalid HedgeDoc `server_url`: {error}"))
            })
        })?;
    let property = profile.property.as_deref().unwrap_or(DEFAULT_PROPERTY);
    let permissions = request
        .permissions
        .or(route.permissions.as_deref())
        .or(profile.permissions.as_deref());
    let guard = vulcan_core::resolve_selected_permission_profile(paths, permissions)
        .map(|selection| ProfilePermissionGuard::new(paths, selection))
        .map_err(AppError::operation)?;
    let relation = route_relation(route.direction);
    let root = route
        .local_root
        .as_deref()
        .and_then(Path::to_str)
        .map(|root| root.replace('\\', "/").trim_matches('/').to_string())
        .filter(|root| !root.is_empty() && root != ".");

    Ok(RouteContext {
        server_url,
        property,
        permissions,
        guard,
        relation,
        root,
    })
}

/// Adds `binding` to `path`'s frontmatter and, unless the request keeps it,
/// removes the HedgeSync `property`, in one write.
fn write_binding(
    paths: &VaultPaths,
    path: &str,
    binding: ExternalBinding,
    property: &str,
    request: &MigrateRequest<'_>,
    permissions: Option<&str>,
) -> Result<vulcan_core::refactor::RefactorReport, AppError> {
    let keep = request.keep_property;
    let key = property.to_string();
    let plan =
        vulcan_core::refactor::plan_update_note_properties(paths, path, &move |frontmatter| {
            let mut changes = Vec::new();
            if let Some(vulcan) = with_binding_added(frontmatter, &binding) {
                changes.push(("vulcan".to_string(), vulcan));
            }
            if !keep {
                changes.push((key.clone(), serde_json::Value::Null));
            }
            (!changes.is_empty()).then_some(changes)
        })
        .map_err(AppError::operation)?;
    crate::refactor::apply_refactor_plan(paths, plan, request.dry_run, permissions)
}

/// Migrates the HedgeSync bindings of the readable notes under the route's
/// `local_root` (the whole vault without one) that point at the route's
/// server. Bindings to other servers, malformed ones, and notes the
/// permissions do not let the caller write are reported as skipped.
///
/// # Errors
///
/// When the route is not a HedgeDoc route, its profile is missing or has no
/// valid `server_url`, the index cannot be read, or a write fails.
pub fn migrate_bindings(
    paths: &VaultPaths,
    config: &VaultConfig,
    request: &MigrateRequest<'_>,
) -> Result<MigrateReport, AppError> {
    let RouteContext {
        server_url,
        property,
        permissions,
        guard,
        relation,
        root,
    } = route_context(paths, config, request)?;
    vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
        .map_err(AppError::operation)?;
    let filter = guard.read_filter();
    let index = vulcan_core::properties::load_note_index_with_filter(paths, Some(&filter))
        .map_err(AppError::operation)?;
    let mut notes = index
        .values()
        .filter(|note| {
            root.as_ref()
                .is_none_or(|root| note.document_path.starts_with(&format!("{root}/")))
        })
        .filter_map(|note| {
            note.frontmatter.get(property).map(|value| {
                (
                    note.document_path.clone(),
                    value.clone(),
                    note.frontmatter.clone(),
                )
            })
        })
        .collect::<Vec<_>>();
    notes.sort_by(|left, right| left.0.cmp(&right.0));

    let mut report = MigrateReport {
        route: request.route.to_string(),
        property: property.to_string(),
        dry_run: request.dry_run,
        keep_property: request.keep_property,
        migrated: Vec::new(),
        skipped: Vec::new(),
        changed_paths: Vec::new(),
    };
    for (path, value, frontmatter) in notes {
        let skip = |message: String| MigrateSkip {
            path: path.clone(),
            message,
        };
        let note = match resolve_binding(Some(&value), &server_url) {
            Ok(note) => note,
            Err(BindingError::Missing) => continue,
            Err(BindingError::Invalid(message)) => {
                report
                    .skipped
                    .push(skip(format!("not a HedgeDoc binding: {message}")));
                continue;
            }
        };
        if note.server_url != server_url {
            report.skipped.push(skip(format!(
                "bound to {}, not the route's server {server_url}",
                note.server_url
            )));
            continue;
        }
        if let Err(error) = guard.check_write_path(&path) {
            report.skipped.push(skip(error.to_string()));
            continue;
        }
        let url = note.url();
        let conflicting = parse_note_bindings(&path, &frontmatter)
            .bindings
            .into_iter()
            .find(|binding| binding.route == request.route && binding.remote_id != url);
        if let Some(other) = conflicting {
            report.skipped.push(skip(format!(
                "already has a binding on route `{}` to `{}`",
                request.route, other.remote_id
            )));
            continue;
        }
        let binding = ExternalBinding {
            route: request.route.to_string(),
            remote_id: url.clone(),
            remote_type: Some("document".to_string()),
            relation,
            recurrence_id: None,
        };
        let written = write_binding(paths, &path, binding, property, request, permissions)?;
        if !request.dry_run {
            report
                .changed_paths
                .extend(written.files.iter().map(|file| file.path.clone()));
        }
        report.migrated.push(MigratedNote {
            path,
            note_url: url,
            relation,
        });
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hedgesync_bindings_become_route_bindings_and_the_route_reads_them() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(
            paths.config_file(),
            "[integrations.hedgedoc.profiles.pad]\nserver_url = \"https://md.example\"\n\n[integrations.routes.pad]\nconnector = \"hedgedoc\"\nprofile = \"pad\"\ndirection = \"mirror\"\nauthority = \"review\"\n",
        )
        .unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write("Plan.md", "---\ntitle: Plan\nhedgedoc: plan\n---\nbody\n");
        write(
            "Kept.md",
            "---\nhedgedoc: https://md.example/kept\n---\nkept\n",
        );
        write("Other.md", "---\nhedgedoc: https://other.example/x\n---\n");
        write("Bad.md", "---\nhedgedoc: 7\n---\n");
        let config = vulcan_core::load_vault_config(&paths).config;
        let request = |dry_run, keep_property| MigrateRequest {
            route: "pad",
            keep_property,
            dry_run,
            permissions: None,
        };

        let planned = migrate_bindings(&paths, &config, &request(true, false)).unwrap();
        assert_eq!(planned.migrated.len(), 2);
        assert_eq!(planned.skipped.len(), 2, "{:?}", planned.skipped);
        assert!(planned.changed_paths.is_empty());
        assert!(std::fs::read_to_string(dir.path().join("Plan.md"))
            .unwrap()
            .contains("hedgedoc: plan"));

        let report = migrate_bindings(&paths, &config, &request(false, false)).unwrap();
        assert_eq!(report.changed_paths, ["Kept.md", "Plan.md"]);
        let plan = std::fs::read_to_string(dir.path().join("Plan.md")).unwrap();
        assert!(!plan.contains("hedgedoc: plan"), "{plan}");
        assert!(
            plan.contains("remote_id: https://md.example/plan"),
            "{plan}"
        );
        assert!(plan.contains("relation: mirror"), "{plan}");
        assert!(plan.ends_with("---\nbody\n"), "{plan}");
        // The route reads the new form.
        let bound =
            super::super::read_route_binding(&plan, "hedgedoc", Some("pad"), "https://md.example")
                .unwrap()
                .unwrap();
        assert_eq!(bound.url(), "https://md.example/plan");
        assert!(super::super::read_route_binding(
            &plan,
            "hedgedoc",
            Some("other"),
            "https://md.example"
        )
        .unwrap()
        .is_none());

        // Keeping the property leaves both forms, which agree.
        write("Both.md", "---\nhedgedoc: both\n---\n");
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Incremental).unwrap();
        let kept = migrate_bindings(&paths, &config, &request(false, true)).unwrap();
        assert_eq!(kept.changed_paths, ["Both.md"]);
        let both = std::fs::read_to_string(dir.path().join("Both.md")).unwrap();
        assert!(
            both.contains("hedgedoc: both") && both.contains("remote_id: https://md.example/both"),
            "{both}"
        );
    }

    #[test]
    fn disagreeing_forms_are_an_error_for_the_route() {
        let markdown = "---\nhedgedoc: a\nvulcan:\n  bindings:\n    - route: pad\n      remote_id: https://md.example/b\n      relation: mirror\n---\n";
        let error = super::super::read_route_binding(
            markdown,
            "hedgedoc",
            Some("pad"),
            "https://md.example",
        )
        .unwrap_err();
        assert!(error.contains("two HedgeDoc notes"), "{error}");
    }
}
