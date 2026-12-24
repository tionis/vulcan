//! Reading HedgeSync bindings across the vault without a server: what one
//! note's binding resolves to and which routes track it (`integration
//! binding show`), and the problems `vulcan doctor` reports.

use super::state::load_state;
use super::{BUNDLED_DOCS, DEFAULT_PROPERTY};
use hedgesync_core::note_ref::{resolve_binding, BindingError, NoteRef};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use vulcan_core::config::{IntegrationConnectorConfig, VaultConfig};
use vulcan_core::{DoctorDiagnosticIssue, VaultPaths};

/// One HedgeSync binding property on a note, resolved.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HedgeDocBindingView {
    pub property: String,
    /// The property's value as written.
    pub value: serde_json::Value,
    pub server_url: Option<String>,
    pub note_id: Option<String>,
    pub note_url: Option<String>,
    /// Why the value names no HedgeDoc note, when it does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// HedgeDoc profiles whose server and property match.
    pub profiles: Vec<String>,
    /// HedgeDoc routes of those profiles, and whether each tracks the note.
    pub routes: Vec<HedgeDocRouteTracking>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HedgeDocRouteTracking {
    pub route: String,
    /// Whether the route's state records this HedgeDoc note (synced at
    /// least once).
    pub tracked: bool,
    /// The vault note the route last synced it with, when that differs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracked_path: Option<String>,
}

/// The binding properties to look at: every profile's, plus HedgeSync's
/// default, each with the server a bare note ID refers to (only when one
/// profile, or all profiles using it, agree on a server).
fn properties(config: &VaultConfig) -> BTreeMap<String, Option<String>> {
    let mut servers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    servers.entry(DEFAULT_PROPERTY.to_string()).or_default();
    for profile in config.integrations.hedgedoc.profiles.values() {
        let property = profile
            .property
            .clone()
            .unwrap_or_else(|| DEFAULT_PROPERTY.to_string());
        let entry = servers.entry(property).or_default();
        if let Some(server) = profile
            .server_url
            .as_deref()
            .and_then(|server| super::profile_server_url(server).ok())
        {
            entry.insert(server);
        }
    }
    servers
        .into_iter()
        .map(|(property, servers)| {
            let only = (servers.len() == 1).then(|| servers.into_iter().next().unwrap_or_default());
            (property, only)
        })
        .collect()
}

/// The HedgeSync bindings in a note's frontmatter (as JSON).
#[must_use]
pub fn note_hedgedoc_bindings(
    paths: &VaultPaths,
    config: &VaultConfig,
    frontmatter: &serde_json::Value,
) -> Vec<HedgeDocBindingView> {
    let mut views = Vec::new();
    for (property, default_server) in properties(config) {
        let Some(value) = frontmatter.get(&property) else {
            continue;
        };
        let resolved = resolve_binding(Some(value), default_server.as_deref().unwrap_or(""));
        let (note, problem) = match resolved {
            Ok(note) => (Some(note), None),
            Err(BindingError::Missing) => continue,
            Err(BindingError::Invalid(problem)) => (None, Some(problem)),
        };
        let mut view = HedgeDocBindingView {
            property: property.clone(),
            value: value.clone(),
            server_url: note.as_ref().map(|note| note.server_url.clone()),
            note_id: note.as_ref().map(|note| note.note_id.clone()),
            note_url: note.as_ref().map(NoteRef::url),
            problem,
            profiles: Vec::new(),
            routes: Vec::new(),
        };
        if let Some(note) = &note {
            view.profiles = serving_profiles(config, &property, &note.server_url);
            view.routes = config
                .integrations
                .routes
                .iter()
                .filter(|(_, route)| {
                    route.connector == IntegrationConnectorConfig::HedgeDoc
                        && view.profiles.contains(&route.profile)
                })
                .map(|(name, _)| {
                    let mapping = load_state(paths, name)
                        .ok()
                        .flatten()
                        .and_then(|state| state.notes.get(&note.url()).cloned());
                    HedgeDocRouteTracking {
                        route: name.clone(),
                        tracked: mapping.is_some(),
                        tracked_path: mapping.map(|mapping| mapping.local_path),
                    }
                })
                .collect();
        }
        views.push(view);
    }
    views
}

/// The profiles whose binding property is `property` and whose server is
/// `server_url` (normalized).
fn serving_profiles(config: &VaultConfig, property: &str, server_url: &str) -> Vec<String> {
    config
        .integrations
        .hedgedoc
        .profiles
        .iter()
        .filter(|(_, profile)| {
            profile.property.as_deref().unwrap_or(DEFAULT_PROPERTY) == property
                && profile
                    .server_url
                    .as_deref()
                    .and_then(|server| super::profile_server_url(server).ok())
                    .as_deref()
                    == Some(server_url)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// HedgeSync binding problems across `notes` (path and frontmatter):
/// malformed values, bindings to HedgeDoc's bundled pages (looking those up
/// creates them, so routes skip them), bindings to a server no profile
/// serves (only once a HedgeDoc profile exists), and several notes binding
/// one HedgeDoc note (routes refuse them all).
#[must_use]
pub fn hedgedoc_binding_issues<'a>(
    paths: &VaultPaths,
    config: &VaultConfig,
    notes: impl IntoIterator<Item = (&'a str, &'a serde_json::Value)>,
) -> Vec<DoctorDiagnosticIssue> {
    let profiles_exist = !config.integrations.hedgedoc.profiles.is_empty();
    let issue = |path: &str, message: String| DoctorDiagnosticIssue {
        document_path: Some(path.to_string()),
        message,
        byte_range: None,
        line: None,
        ..Default::default()
    };
    let mut issues = Vec::new();
    let mut bound_by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (path, frontmatter) in notes {
        for view in note_hedgedoc_bindings(paths, config, frontmatter) {
            if let Some(problem) = &view.problem {
                issues.push(issue(
                    path,
                    format!("`{}` is not a HedgeDoc binding: {problem}", view.property),
                ));
                continue;
            }
            let (Some(url), Some(note_id)) = (&view.note_url, &view.note_id) else {
                continue;
            };
            if BUNDLED_DOCS.contains(&note_id.to_ascii_lowercase().as_str()) {
                issues.push(issue(
                    path,
                    format!(
                        "`{}` binds HedgeDoc's bundled page `{note_id}`, which HedgeDoc recreates whenever it is looked up; routes skip it, so bind a note of your own",
                        view.property
                    ),
                ));
                continue;
            }
            if profiles_exist && view.profiles.is_empty() {
                let server = view.server_url.as_deref().unwrap_or("");
                issues.push(issue(
                    path,
                    format!(
                        "`{}` binds {url}, but no HedgeDoc profile with property `{}` serves {server}; routes skip it until one does (add `[integrations.hedgedoc.profiles.<name>]` with `server_url = \"{server}\"`)",
                        view.property,
                        view.property,
                    ),
                ));
            }
            bound_by
                .entry(url.clone())
                .or_default()
                .push(path.to_string());
        }
    }
    for (url, paths) in bound_by {
        if paths.len() > 1 {
            for path in &paths {
                issues.push(issue(
                    path,
                    format!(
                        "{} notes bind {url} ({}); routes sync none of them until only one does",
                        paths.len(),
                        paths.join(", ")
                    ),
                ));
            }
        }
    }
    issues
}

/// [`hedgedoc_binding_issues`] over the indexed notes `filter` lets the
/// caller read.
///
/// # Errors
///
/// When the index cannot be read.
pub fn vault_hedgedoc_binding_issues(
    paths: &VaultPaths,
    config: &VaultConfig,
    filter: Option<&vulcan_core::permissions::PermissionFilter>,
) -> Result<Vec<DoctorDiagnosticIssue>, crate::AppError> {
    let index = vulcan_core::properties::load_note_index_with_filter(paths, filter)
        .map_err(crate::AppError::operation)?;
    let mut notes = index
        .values()
        .map(|note| (note.document_path.as_str(), &note.frontmatter))
        .collect::<Vec<_>>();
    notes.sort_by_key(|(path, _)| *path);
    Ok(hedgedoc_binding_issues(paths, config, notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use vulcan_core::config::HedgeDocProfileConfig;

    fn config() -> VaultConfig {
        let mut config = VaultConfig::default();
        config.integrations.hedgedoc.profiles.insert(
            "pad".into(),
            HedgeDocProfileConfig {
                server_url: Some("https://md.example/".into()),
                ..Default::default()
            },
        );
        let route: vulcan_core::config::IntegrationRouteConfig = toml::from_str(
            "connector = \"hedgedoc\"\nprofile = \"pad\"\ndirection = \"mirror\"\nauthority = \"review\"\n",
        )
        .unwrap();
        config.integrations.routes.insert("wiki".into(), route);
        config
    }

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        (dir, paths)
    }

    #[test]
    fn bindings_resolve_with_the_profile_server_and_name_their_routes() {
        let (_dir, paths) = vault();
        let views = note_hedgedoc_bindings(&paths, &config(), &json!({ "hedgedoc": "plan" }));
        assert_eq!(views.len(), 1);
        let view = &views[0];
        assert_eq!(view.note_url.as_deref(), Some("https://md.example/plan"));
        assert_eq!(view.profiles, ["pad"]);
        assert_eq!(
            view.routes,
            [HedgeDocRouteTracking {
                route: "wiki".into(),
                tracked: false,
                tracked_path: None,
            }]
        );
        assert!(note_hedgedoc_bindings(&paths, &config(), &json!({ "title": "x" })).is_empty());
    }

    #[test]
    fn doctor_reports_malformed_bundled_unserved_and_shared_bindings() {
        let (_dir, paths) = vault();
        let notes = [
            ("Bad.md", json!({ "hedgedoc": 42 })),
            ("Features.md", json!({ "hedgedoc": "features" })),
            (
                "Elsewhere.md",
                json!({ "hedgedoc": "https://other.example/abc" }),
            ),
            ("One.md", json!({ "hedgedoc": "https://md.example/shared" })),
            ("Two.md", json!({ "hedgedoc": { "noteId": "shared" } })),
            ("Fine.md", json!({ "hedgedoc": "mine" })),
        ];
        let issues = hedgedoc_binding_issues(
            &paths,
            &config(),
            notes.iter().map(|(path, value)| (*path, value)),
        );
        let found = issues
            .iter()
            .map(|issue| issue.document_path.clone().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            ["Bad.md", "Features.md", "Elsewhere.md", "One.md", "Two.md"]
        );
        assert!(issues[1].message.contains("bundled page"));
        assert!(issues[2].message.contains("no HedgeDoc profile"));
        assert!(
            issues[2].message.contains("server_url = \""),
            "{}",
            issues[2].message
        );
        assert!(issues[3].message.contains("2 notes bind"));

        // Without profiles, a server nobody configured is not a problem.
        let bare = hedgedoc_binding_issues(
            &paths,
            &VaultConfig::default(),
            [("Elsewhere.md", &notes[2].1)],
        );
        assert!(bare.is_empty(), "{bare:?}");
    }
}
