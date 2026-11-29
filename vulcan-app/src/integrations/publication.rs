//! Preparing an Outline publish profile's publication: selection, the
//! publication gate, audience redaction, and the planned documents. Shared by
//! `publish outline`, profile ZIP exports, integration routes, and scheduled
//! route runs.

use crate::export::outline::{
    load_outline_link_transform, plan_outline_publication_with_options, OutlinePublicationOptions,
    OutlinePublicationPlan,
};
use crate::export::{
    execute_export_selection, prepare_audience_outline_export_data, prepare_outline_export_data,
    ExportAudience,
};
use crate::outline_markdown::OutlineMarkdownOptions;
use crate::publication::{
    gate_publication_selection, GateOptions, PublicationAudience, PublicationGateReport,
    PublicationSource,
};
use crate::AppError;
use std::collections::{BTreeMap, BTreeSet};
use vulcan_core::config::{
    ContentTransformRuleConfig, IntegrationRouteDirectionConfig, OutlineExcludedTargetPolicyConfig,
    OutlinePublishProfileConfig,
};
use vulcan_core::{PermissionFilter, SelectionPlan, VaultConfig, VaultPaths};

/// How an Outline profile's publication is gated; see
/// [`prepare_outline_profile_publication`].
#[derive(Clone, Default)]
pub struct OutlineProfileGate<'a> {
    /// The integration route's own `permissions`, which must agree with the
    /// profile's.
    pub route_permissions: Option<&'a str>,
    pub remote_base_url: Option<&'a str>,
    pub skip_violations: bool,
    pub dry_run: bool,
    /// Notes other routes pulled into the vault from the same collection,
    /// by path, with their `/doc/<id>` link targets.
    pub external_documents: BTreeMap<String, String>,
}

pub struct OutlineProfilePublication {
    pub publication: OutlinePublicationPlan,
    pub audience: Option<PublicationAudience>,
    pub gate: Option<PublicationGateReport>,
}

/// The notes an Outline profile selects and how it transforms them.
#[derive(Debug, Clone, Copy)]
pub struct OutlineExportRequest<'a> {
    pub query: Option<&'a str>,
    pub query_json: Option<&'a str>,
    pub selection: Option<&'a SelectionPlan>,
    pub read_filter: Option<&'a PermissionFilter>,
    pub transforms: Option<&'a [ContentTransformRuleConfig]>,
}

/// The export request an Outline profile describes. A profile selects its
/// notes with exactly one of `query`, `query_json`, or `selection`.
pub fn outline_export_request<'a>(
    profile_name: &str,
    profile: &'a OutlinePublishProfileConfig,
    read_filter: Option<&'a PermissionFilter>,
) -> Result<OutlineExportRequest<'a>, AppError> {
    let request = OutlineExportRequest {
        query: profile.query.as_deref(),
        query_json: profile.query_json.as_deref(),
        selection: profile.selection.as_ref(),
        read_filter,
        transforms: profile.content_transform_rules.as_deref(),
    };
    let source_count = usize::from(request.query.is_some())
        + usize::from(request.query_json.is_some())
        + usize::from(request.selection.is_some());
    if source_count != 1 {
        return Err(AppError::operation(format!(
            "Outline profile `{profile_name}` must set exactly one of `query`, `query_json`, or `selection`"
        )));
    }
    Ok(request)
}

/// The publication options an Outline profile configures.
pub fn outline_publication_options(
    paths: &VaultPaths,
    profile: &OutlinePublishProfileConfig,
) -> Result<OutlinePublicationOptions, AppError> {
    Ok(OutlinePublicationOptions {
        block_reference_policy: profile.block_reference_policy.unwrap_or_default(),
        excluded_target_policy: profile.excluded_target_policy.unwrap_or_default(),
        redaction: crate::export::LinkRedaction::new(
            profile.excluded_target_placeholder.as_deref(),
            profile.excluded_target_keep_alias,
        ),
        link_transform: profile
            .link_transform
            .as_deref()
            .map(|path| load_outline_link_transform(paths, path))
            .transpose()?,
        local_roots: profile.local_roots.clone().unwrap_or_default(),
        external_documents: BTreeMap::new(),
    })
}

/// Select, gate, prepare, and plan an Outline profile's publication. With a
/// bound (or selected) permission profile the run goes through
/// [`gate_publication_selection`], links to notes the audience cannot read
/// are redacted, and excluded targets default to the `redact` policy.
/// `caller_permissions` is the profile the caller selected, such as
/// `--permissions` or a schedule's authority.
pub fn prepare_outline_profile_publication(
    paths: &VaultPaths,
    profile: &str,
    profile_config: &OutlinePublishProfileConfig,
    caller_permissions: Option<&str>,
    read_filter: Option<&PermissionFilter>,
    gate_options: OutlineProfileGate<'_>,
) -> Result<OutlineProfilePublication, AppError> {
    let bound_permissions = match (
        gate_options.route_permissions,
        profile_config.permissions.as_deref(),
    ) {
        (Some(route), Some(bound)) if route.trim() != bound.trim() => {
            return Err(AppError::operation(format!(
                "integration route permissions `{route}` disagree with Outline profile `{profile}` permissions `{bound}`"
            )));
        }
        (route, bound) => route.or(bound),
    };
    let audience = PublicationAudience::resolve(paths, bound_permissions, caller_permissions)?;
    let read_filter = audience
        .as_ref()
        .map_or(read_filter, |audience| Some(audience.filter()));
    let request = outline_export_request(profile, profile_config, read_filter)?;
    let collection_title = profile_config
        .collection_title
        .as_deref()
        .unwrap_or(profile);
    let markdown_options = OutlineMarkdownOptions {
        remove_toc: profile_config.remove_toc.unwrap_or(false),
    };
    let mut publication_options = outline_publication_options(paths, profile_config)?;
    publication_options.external_documents = gate_options.external_documents;
    let (prepared, gate) = if let Some(audience) = audience.as_ref() {
        let gated = gate_publication_selection(
            paths,
            audience,
            PublicationSource {
                query: request.query,
                query_json: request.query_json,
                selection: request.selection,
            },
            GateOptions {
                target: "outline",
                profile,
                remote_base_url: gate_options.remote_base_url,
                skip_violations: gate_options.skip_violations,
                dry_run: gate_options.dry_run,
            },
        )?;
        if profile_config.excluded_target_policy.is_none() {
            publication_options.excluded_target_policy = OutlineExcludedTargetPolicyConfig::Redact;
        }
        let redaction = publication_options.redaction.clone();
        let prepared = prepare_audience_outline_export_data(
            paths,
            &gated.report,
            ExportAudience {
                audience,
                redaction: &redaction,
            },
            request.transforms,
            markdown_options,
        )?;
        (prepared, Some(gated.gate))
    } else {
        let query_report = execute_export_selection(
            paths,
            request.query,
            request.query_json,
            request.selection,
            request.read_filter,
        )?;
        let prepared = prepare_outline_export_data(
            paths,
            &query_report,
            request.read_filter,
            request.transforms,
            markdown_options,
        )?;
        (prepared, None)
    };
    let publication = plan_outline_publication_with_options(
        paths,
        collection_title,
        &prepared.notes,
        &prepared.links,
        publication_options,
    )?;
    Ok(OutlineProfilePublication {
        publication,
        audience,
        gate,
    })
}

/// A note both pushed by this profile and pulled by a route of the same
/// collection would have two owners overwriting each other; name them.
#[must_use]
pub fn doubly_owned_outline_refusal(
    profile: &str,
    publication: &OutlinePublicationPlan,
    route_pulled: &BTreeMap<String, (String, String)>,
) -> Option<String> {
    let doubly_owned = publication
        .documents
        .iter()
        .filter_map(|document| {
            route_pulled.get(&document.source_path).map(|(route, _)| {
                format!("\n  {} (pulled by route `{route}`)", document.source_path)
            })
        })
        .collect::<String>();
    (!doubly_owned.is_empty()).then(|| {
        format!(
            "Outline profile `{profile}` selects notes that an integration route of the same collection pulls; leave them out of one of the two:{doubly_owned}"
        )
    })
}

/// Notes that pull or mirror routes for other Outline profiles of the same
/// collection have materialized, by vault path, with the route's name and
/// the remote document ID, so a publication links to them instead of
/// redacting the links, and refuses to push them itself. Without readable
/// pull state (another device, a CI clone) a route still contributes its
/// shared bindings and `document_bindings`; notes it pulled without either
/// are then treated as excluded, which only removes links.
#[must_use]
pub fn route_pulled_outline_documents(
    paths: &VaultPaths,
    config: &VaultConfig,
    profile: &str,
    collection_id: &str,
) -> BTreeMap<String, (String, String)> {
    let mut documents = BTreeMap::new();
    for (name, route) in &config.integrations.routes {
        if route.profile == profile || route.direction == IntegrationRouteDirectionConfig::Push {
            continue;
        }
        let same_collection = config
            .publish
            .outline
            .profiles
            .get(&route.profile)
            .and_then(|outline| outline.collection_id.as_deref())
            == Some(collection_id);
        if !same_collection {
            continue;
        }
        let pulled = crate::pull::outline::load_outline_pulled_paths(paths, name, collection_id)
            .unwrap_or_default();
        let pulled_ids = pulled.values().cloned().collect::<BTreeSet<_>>();
        // The route's committed `document_bindings` stand in for pull state
        // this device or CI clone does not have, so links to those notes
        // render the same everywhere. Pull state wins where both exist.
        let bound = route
            .document_bindings
            .iter()
            .filter(|(remote_id, _)| !pulled_ids.contains(remote_id.as_str()))
            .map(|(remote_id, path)| (path.to_string_lossy().into_owned(), remote_id.clone()))
            .collect::<Vec<_>>();
        for (path, remote_id) in bound.into_iter().chain(pulled) {
            documents.insert(path, (name.clone(), remote_id));
        }
    }
    documents
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn outline_profile_selection_requires_exactly_one_source() {
        let missing = vulcan_core::config::OutlinePublishProfileConfig::default();
        assert!(outline_export_request("missing", &missing, None)
            .unwrap_err()
            .to_string()
            .contains("exactly one"));
        let conflicting = vulcan_core::config::OutlinePublishProfileConfig {
            query: Some("from notes".to_string()),
            query_json: Some(r#"{"source":"notes"}"#.to_string()),
            ..vulcan_core::config::OutlinePublishProfileConfig::default()
        };
        assert!(outline_export_request("conflicting", &conflicting, None)
            .unwrap_err()
            .to_string()
            .contains("exactly one"));
    }

    #[test]
    fn a_profile_refuses_to_push_notes_a_route_pulls() {
        use crate::export::outline::{OutlinePlannedDocument, OutlinePublicationPlan};
        let document = |path: &str| OutlinePlannedDocument {
            source_path: path.to_string(),
            source_document_id: path.to_string(),
            title: path.to_string(),
            archive_path: path.to_string(),
            parent_source_path: None,
            content_hash: String::new(),
            content: String::new(),
        };
        let publication = OutlinePublicationPlan {
            collection_title: "Saga".to_string(),
            collection_directory: "Saga".to_string(),
            outline_version: "1".to_string(),
            documents: vec![document("Briefing.md"), document("Logs/Session 1.md")],
            attachments: Vec::new(),
            diagnostics: Vec::new(),
            link_transform: None,
        };
        let mut route_pulled = BTreeMap::new();
        assert_eq!(
            doubly_owned_outline_refusal("players", &publication, &route_pulled),
            None
        );
        route_pulled.insert(
            "Logs/Session 1.md".to_string(),
            ("logs".to_string(), "s1".to_string()),
        );
        let message =
            doubly_owned_outline_refusal("players", &publication, &route_pulled).expect("refused");
        assert!(
            message.contains("Logs/Session 1.md (pulled by route `logs`)"),
            "{message}"
        );
        assert!(!message.contains("Briefing.md"), "{message}");
    }

    #[test]
    fn route_document_bindings_stand_in_for_missing_pull_state() {
        use vulcan_core::config::{
            IntegrationRouteConfig, IntegrationRouteDirectionConfig, OutlinePublishProfileConfig,
        };
        // A fresh clone or CI runner has the shared config but no pull state.
        let temp_dir = tempfile::TempDir::new().expect("temp dir should be created");
        let paths = VaultPaths::new(temp_dir.path());
        let mut config = vulcan_core::VaultConfig::default();
        for (name, collection) in [("players", "c1"), ("logs", "c1"), ("elsewhere", "c2")] {
            config.publish.outline.profiles.insert(
                name.to_string(),
                OutlinePublishProfileConfig {
                    collection_id: Some(collection.to_string()),
                    ..OutlinePublishProfileConfig::default()
                },
            );
        }
        let route = |profile: &str, direction, remote: &str, path: &str| IntegrationRouteConfig {
            profile: profile.to_string(),
            direction,
            local_root: Some(PathBuf::from("Logs")),
            document_bindings: BTreeMap::from([(remote.to_string(), PathBuf::from(path))]),
            ..IntegrationRouteConfig::default()
        };
        config.integrations.routes.insert(
            "logs".to_string(),
            route(
                "logs",
                IntegrationRouteDirectionConfig::Pull,
                "s1",
                "Logs/Session 1.md",
            ),
        );
        // Other collections, push routes, and the profile's own routes do not link.
        config.integrations.routes.insert(
            "other".to_string(),
            route(
                "elsewhere",
                IntegrationRouteDirectionConfig::Pull,
                "x1",
                "Logs/Other.md",
            ),
        );
        config.integrations.routes.insert(
            "push".to_string(),
            route(
                "logs",
                IntegrationRouteDirectionConfig::Push,
                "p1",
                "Logs/Pushed.md",
            ),
        );
        config.integrations.routes.insert(
            "own".to_string(),
            route(
                "players",
                IntegrationRouteDirectionConfig::Mirror,
                "o1",
                "Logs/Own.md",
            ),
        );

        let documents = route_pulled_outline_documents(&paths, &config, "players", "c1");

        assert_eq!(
            documents,
            BTreeMap::from([(
                "Logs/Session 1.md".to_string(),
                ("logs".to_string(), "s1".to_string())
            )])
        );
    }
}
