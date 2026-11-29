//! Live Outline pull, publish, and integration-route runs: the workflows
//! `pull outline`, `publish outline`, `integration run`, and the daemon's
//! scheduled route runs share. Front ends supply [`OutlineRunHooks`] for
//! progress, warnings, and interactive review; the default hooks review
//! nothing, so a run stops at conflicts instead of resolving them.

use super::publication::{
    doubly_owned_outline_refusal, prepare_outline_profile_publication,
    route_pulled_outline_documents, OutlineProfileGate, OutlineProfilePublication,
};
use super::{begin_route_run, ensure_publish_profile_owner, ensure_route_owner, validate_routes};
use crate::commit::AutoCommitPolicy;
use crate::publish::outline::{
    provision_outline_profile_collection, publish_outline_with_options_and_progress,
    HttpOutlineClient, OutlineCollectionCreate, OutlineCollectionProvisionReport,
    OutlineConflictPolicy, OutlinePublishOptions, OutlinePublishProgress, OutlinePublishReport,
};
use crate::pull::outline::{
    load_outline_pulled_bindings, parse_outline_adoption_map,
    pull_outline_with_options_progress_and_write_authorizer, remap_outline_pulled_bindings,
    render_pull_properties, OutlinePullAction, OutlinePullActionKind, OutlinePullConflictPolicy,
    OutlinePullConflictResolution, OutlinePullMissingPolicy, OutlinePullMissingResolution,
    OutlinePullOptions, OutlinePullProgress, OutlinePullReport, OutlinePullScope,
    OutlinePullStaleAttachmentPolicy,
};
use crate::AppError;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use vulcan_core::config::{
    IntegrationMissingPolicyConfig, IntegrationRouteAuthorityConfig, IntegrationRouteConfig,
    IntegrationRouteDirectionConfig, OutlinePublishProfileConfig,
};
use vulcan_core::{PermissionGuard, ProfilePermissionGuard, VaultConfig, VaultPaths, Verbosity};

/// What a front end adds to a run. Every method has a default that does
/// nothing or declines, which is what an unattended run wants.
pub trait OutlineRunHooks {
    /// A route starts a step.
    fn route_step(&mut self, _route: &str, _step: RouteStep, _dry_run: bool) {}
    fn pull_progress(&mut self, _event: &OutlinePullProgress) {}
    /// A publish starts selecting its notes.
    fn publish_selecting(&mut self) {}
    /// A publish starts preparing the selected notes.
    fn publish_preparing(&mut self) {}
    fn publish_progress(&mut self, _event: &OutlinePublishProgress) {}
    fn collection_created(&mut self, _title: &str, _report: &OutlineCollectionProvisionReport) {}
    fn warning(&mut self, _message: &str) {}
    /// Decide a live pull's conflicts; `None` stops the pull at its plan.
    fn review_pull_conflicts(
        &mut self,
        _actions: &[OutlinePullAction],
    ) -> Result<Option<Vec<(String, OutlinePullConflictResolution)>>, AppError> {
        Ok(None)
    }
    /// Decide what happens to notes whose remote documents are gone;
    /// `None` stops the pull at its plan.
    fn review_pull_missing(
        &mut self,
        _actions: &[OutlinePullAction],
        _archive_directory: &str,
    ) -> Result<Option<Vec<(String, OutlinePullMissingResolution)>>, AppError> {
        Ok(None)
    }
    /// Pick the conflicting notes a publish overwrites; `None` overwrites
    /// none.
    fn review_publish_conflicts(
        &mut self,
        _report: &OutlinePublishReport,
    ) -> Result<Option<Vec<String>>, AppError> {
        Ok(None)
    }
}

/// Hooks that do nothing: an unattended run.
pub struct UnattendedRun;

impl OutlineRunHooks for UnattendedRun {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteStep {
    Pull,
    Publish,
}

/// The Outline client an Outline profile configures, with the token from
/// the environment variable it names.
pub fn outline_profile_client(
    profile: &str,
    profile_config: &OutlinePublishProfileConfig,
    noun: &str,
) -> Result<HttpOutlineClient, AppError> {
    let base_url = required_profile_field(profile, noun, &profile_config.base_url, "base_url")?;
    let token_env = required_profile_field(profile, noun, &profile_config.token_env, "token_env")?;
    let token = std::env::var(&token_env).map_err(|_| {
        AppError::operation(format!(
            "Outline token environment variable `{token_env}` is not set"
        ))
    })?;
    HttpOutlineClient::new(
        &base_url,
        token,
        Duration::from_secs(profile_config.timeout_seconds.unwrap_or(30).clamp(1, 300)),
        profile_config.max_retries.unwrap_or(3),
        profile_config.page_size.unwrap_or(100),
    )
}

/// A required, non-blank profile setting.
pub fn required_profile_field(
    profile: &str,
    noun: &str,
    value: &Option<String>,
    name: &str,
) -> Result<String, AppError> {
    value
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| AppError::operation(format!("{noun} `{profile}` requires `{name}`")))
}

fn outline_profile<'a>(
    config: &'a VaultConfig,
    profile: &str,
) -> Result<&'a OutlinePublishProfileConfig, AppError> {
    config
        .publish
        .outline
        .profiles
        .get(profile)
        .ok_or_else(|| AppError::operation(format!("unknown Outline profile `{profile}`")))
}

fn permission_guard(
    paths: &VaultPaths,
    permissions: Option<&str>,
) -> Result<ProfilePermissionGuard, AppError> {
    vulcan_core::resolve_selected_permission_profile(paths, permissions)
        .map(|selection| ProfilePermissionGuard::new(paths, selection))
        .map_err(AppError::operation)
}

/// A live or dry-run Outline pull.
pub struct OutlinePullRequest<'a> {
    pub profile: &'a str,
    /// Whose pull state to use: the profile, or the integration route.
    pub state_profile: &'a str,
    pub destination: &'a str,
    pub dry_run: bool,
    pub conflict_policy: OutlinePullConflictPolicy,
    /// Everything but `connector_identity`, which the run fills in.
    pub options: OutlinePullOptions,
    /// Ask the hooks to decide conflicts and missing documents.
    pub review: bool,
    pub no_commit: bool,
    /// The permission profile the caller selected.
    pub permissions: Option<&'a str>,
    pub verbosity: Verbosity,
}

/// Runs an Outline pull. A live pull that meets conflicts nobody decided
/// returns its plan unapplied, with `conflicts` set.
#[allow(clippy::too_many_lines)]
pub fn run_outline_pull(
    paths: &VaultPaths,
    config: &VaultConfig,
    request: OutlinePullRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<OutlinePullReport, AppError> {
    let OutlinePullRequest {
        profile,
        state_profile,
        destination,
        dry_run,
        mut conflict_policy,
        mut options,
        review,
        no_commit,
        permissions,
        verbosity,
    } = request;
    let profile_config = outline_profile(config, profile)?;
    let collection_id = required_profile_field(
        profile,
        "Outline profile",
        &profile_config.collection_id,
        "collection_id",
    )?;
    let client = outline_profile_client(profile, profile_config, "Outline profile")?;
    options.connector_identity = Some(client.connector_identity());
    let pull = |dry_run: bool,
                policy: &OutlinePullConflictPolicy,
                options: &OutlinePullOptions,
                authorize: &dyn Fn(&str) -> Result<(), AppError>,
                on_progress: &mut dyn FnMut(&OutlinePullProgress)| {
        pull_outline_with_options_progress_and_write_authorizer(
            paths,
            &client,
            state_profile,
            &collection_id,
            destination,
            dry_run,
            policy,
            options,
            authorize,
            on_progress,
            is_cancelled,
        )
    };
    if dry_run {
        return pull(
            true,
            &conflict_policy,
            &options,
            &|_| Ok(()),
            &mut |event| {
                hooks.pull_progress(event);
            },
        );
    }
    let plan = pull(true, &conflict_policy, &options, &|_| Ok(()), &mut |_| {})?;
    if plan.conflicts > 0 {
        if !review {
            return Ok(plan);
        }
        let Some(decisions) = hooks.review_pull_conflicts(&plan.actions)? else {
            return Ok(plan);
        };
        conflict_policy = OutlinePullConflictPolicy::selected(decisions);
    }
    if review && plan.remote_missing > 0 {
        let archive = format!("{}/_removed", destination.trim_end_matches(['/', '\\']));
        let Some(decisions) = hooks.review_pull_missing(&plan.actions, &archive)? else {
            return Ok(plan);
        };
        options.confirmed_delete_count = Some(
            decisions
                .iter()
                .filter(|(_, resolution)| {
                    matches!(resolution, OutlinePullMissingResolution::Delete)
                })
                .count(),
        );
        options.missing_policy = OutlinePullMissingPolicy::selected(decisions);
    }
    let guard = permission_guard(paths, permissions)?;
    authorize_planned_writes(&guard, &plan)?;
    let auto_commit = AutoCommitPolicy::for_mutation(paths, no_commit);
    if let Some(message) = auto_commit.warning() {
        hooks.warning(&message);
    }
    let authorize_write = |path: &str| guard.check_write_path(path).map_err(AppError::operation);
    let report = pull(
        false,
        &conflict_policy,
        &options,
        &authorize_write,
        &mut |event| hooks.pull_progress(event),
    )?;
    if report.applied {
        auto_commit
            .commit(
                paths,
                "pull-outline",
                &pull_changed_paths(&report),
                permissions,
                verbosity,
            )
            .map_err(AppError::operation)?;
    }
    Ok(report)
}

/// Refuses the pull before it writes anything the permission profile may
/// not write.
fn authorize_planned_writes(
    guard: &ProfilePermissionGuard,
    plan: &OutlinePullReport,
) -> Result<(), AppError> {
    for action in plan.actions.iter().filter(|action| writes(action.kind)) {
        let targets = action
            .source_local_path
            .iter()
            .chain(std::iter::once(&action.local_path))
            .chain(&action.rewritten_local_paths)
            .chain(&action.attachment_paths);
        for path in targets {
            guard.check_write_path(path).map_err(AppError::operation)?;
        }
    }
    Ok(())
}

fn writes(kind: OutlinePullActionKind) -> bool {
    matches!(
        kind,
        OutlinePullActionKind::Create
            | OutlinePullActionKind::Update
            | OutlinePullActionKind::Move
            | OutlinePullActionKind::WriteConflictMarkers
            | OutlinePullActionKind::AutoMerge
            | OutlinePullActionKind::ArchiveMissing
            | OutlinePullActionKind::DeleteMissing
            | OutlinePullActionKind::ArchiveStaleAttachment
            | OutlinePullActionKind::DeleteStaleAttachment
    )
}

/// Every vault path an applied pull wrote, moved, or removed.
#[must_use]
pub fn pull_changed_paths(report: &OutlinePullReport) -> Vec<String> {
    let actions = &report.actions;
    actions
        .iter()
        .filter(|action| writes(action.kind))
        .map(|action| action.local_path.clone())
        .chain(
            actions
                .iter()
                .filter_map(|action| action.source_local_path.clone()),
        )
        .chain(
            actions
                .iter()
                .flat_map(|action| action.rewritten_local_paths.iter().cloned()),
        )
        .chain(
            actions
                .iter()
                .flat_map(|action| action.downloaded_attachment_paths.iter().cloned()),
        )
        .chain(
            actions
                .iter()
                .filter(|action| action.kind == OutlinePullActionKind::DeleteMissing)
                .flat_map(|action| action.attachment_paths.iter().cloned()),
        )
        .collect()
}

/// A live or dry-run Outline publish; the flags mirror `publish outline`'s.
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct OutlinePublishRequest<'a> {
    pub profile: &'a str,
    pub dry_run: bool,
    pub overwrite_conflicts: bool,
    pub overwrite_conflict: &'a [String],
    pub adopt_pulled: bool,
    pub adopt_pulled_from: Option<&'a str>,
    pub adopt_map: Option<&'a Path>,
    pub adopt_unmanaged: bool,
    /// Ask the hooks which conflicts to overwrite.
    pub review: bool,
    pub create_collection: bool,
    pub skip_violations: bool,
    /// The permission profile the caller selected.
    pub permissions: Option<&'a str>,
    /// The integration route whose pull state `adopt_pulled` reads, when
    /// `adopt_pulled_from` names none.
    pub adoption_profile: Option<&'a str>,
    /// The integration route's own `permissions`.
    pub route_permissions: Option<&'a str>,
}

/// Runs an Outline publish. A publish that meets conflicts nobody chose to
/// overwrite returns its report with `conflicts` set.
#[allow(clippy::too_many_lines)]
pub fn run_outline_publish(
    paths: &VaultPaths,
    config: &VaultConfig,
    request: &OutlinePublishRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
) -> Result<OutlinePublishReport, AppError> {
    let profile = request.profile;
    let profile_config = outline_profile(config, profile)?;
    if !request.dry_run {
        ensure_publish_profile_owner(profile, profile_config)?;
    }
    let noun = "Outline publish profile";
    let base_url = required_profile_field(profile, noun, &profile_config.base_url, "base_url")?;
    let client = outline_profile_client(profile, profile_config, noun)?;
    let collection_title = profile_config
        .collection_title
        .as_deref()
        .unwrap_or(profile);
    hooks.publish_selecting();
    let route_pulled = profile_config
        .collection_id
        .as_deref()
        .map_or_else(BTreeMap::new, |collection_id| {
            route_pulled_outline_documents(paths, config, profile, collection_id)
        });
    let guard = permission_guard(paths, request.permissions)?;
    let read_filter = guard.read_filter();
    let read_filter = (!read_filter.path_permission().is_unrestricted()).then_some(read_filter);
    let OutlineProfilePublication {
        publication,
        audience,
        gate,
    } = prepare_outline_profile_publication(
        paths,
        profile,
        profile_config,
        request.permissions,
        read_filter.as_ref(),
        OutlineProfileGate {
            route_permissions: request.route_permissions,
            remote_base_url: Some(&base_url),
            skip_violations: request.skip_violations,
            dry_run: request.dry_run,
            external_documents: route_pulled
                .iter()
                .map(|(path, (_, remote_id))| (path.clone(), format!("/doc/{remote_id}")))
                .collect(),
        },
    )?;
    if let Some(message) = doubly_owned_outline_refusal(profile, &publication, &route_pulled) {
        return Err(AppError::operation(message));
    }
    hooks.publish_preparing();
    let retained_paths = gate
        .as_ref()
        .map_or_else(Vec::new, |gate| gate.skipped.clone());
    let (collection_id, provision) = match profile_config
        .collection_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(collection_id) => (collection_id.to_string(), None),
        None if request.create_collection
            || profile_config.auto_create_collection.unwrap_or(false) =>
        {
            if request.dry_run {
                return Err(AppError::operation(format!(
                    "Outline profile `{profile}` has no collection_id; dry-run cannot create or inspect the collection. Run `vulcan outline collections create {profile} {collection_title:?} --dry-run`, then run a live publish or collection create."
                )));
            }
            let provision = provision_outline_profile_collection(
                paths,
                &client,
                profile,
                &OutlineCollectionCreate {
                    name: collection_title.to_string(),
                    ..OutlineCollectionCreate::default()
                },
                false,
                false,
            )?;
            let collection_id = provision
                .collection
                .as_ref()
                .map(|collection| collection.id.clone())
                .ok_or_else(|| AppError::operation("Outline collection creation returned no UUID"))?;
            hooks.collection_created(collection_title, &provision);
            (collection_id, Some(provision))
        }
        None => {
            return Err(AppError::operation(format!(
                "Outline publish profile `{profile}` requires `collection_id`; set `auto_create_collection = true` or pass --create-collection"
            )))
        }
    };
    let conflict_policy = if request.overwrite_conflicts {
        OutlineConflictPolicy::overwrite_all()
    } else if request.overwrite_conflict.is_empty() {
        OutlineConflictPolicy::abort()
    } else {
        OutlineConflictPolicy::overwrite_paths(request.overwrite_conflict.iter().cloned())
    }
    .retaining_paths(retained_paths.iter().cloned());
    let publish_options = OutlinePublishOptions {
        adopt_pull_bindings: if request.adopt_pulled {
            let pull_profile = request
                .adopt_pulled_from
                .or(request.adoption_profile)
                .unwrap_or(profile);
            let bindings = load_outline_pulled_bindings(paths, pull_profile, &collection_id)?;
            match request.adopt_map {
                Some(map_path) => {
                    let source = std::fs::read_to_string(map_path).map_err(|error| {
                        AppError::operation(format!(
                            "failed to read adoption map {}: {error}",
                            map_path.display()
                        ))
                    })?;
                    let map = parse_outline_adoption_map(&source)?;
                    remap_outline_pulled_bindings(bindings, &map)?
                }
                None => bindings,
            }
        } else {
            Vec::new()
        },
        adopt_unmanaged: request.adopt_unmanaged,
        shared_bindings: profile_config.shared_bindings.unwrap_or(false),
    };
    let publish =
        |dry_run: bool, policy: &OutlineConflictPolicy, hooks: &mut dyn OutlineRunHooks| {
            publish_outline_with_options_and_progress(
                paths,
                &client,
                profile,
                &collection_id,
                &publication,
                dry_run,
                policy,
                &publish_options,
                |event| hooks.publish_progress(event),
            )
        };
    let mut report = publish(request.dry_run, &conflict_policy, hooks)?;
    if request.review && report.conflicts > 0 {
        if let Some(paths_to_overwrite) = hooks.review_publish_conflicts(&report)? {
            let reviewed = OutlineConflictPolicy::overwrite_paths(paths_to_overwrite)
                .retaining_paths(retained_paths.iter().cloned());
            report = publish(false, &reviewed, hooks)?;
        }
    }
    report.collection_provision = provision;
    report.permissions = audience
        .as_ref()
        .map(crate::publication::PublicationAudience::summary);
    report.gate = gate;
    Ok(report)
}

/// The pull an integration route runs, before the caller adds review.
pub fn route_pull_options(
    route: &IntegrationRouteConfig,
) -> Result<(OutlinePullConflictPolicy, OutlinePullOptions), AppError> {
    let archive = |policy: IntegrationMissingPolicyConfig, directory: Option<&Path>| {
        (policy == IntegrationMissingPolicyConfig::Archive)
            .then(|| directory.map(|path| path.to_string_lossy().replace('\\', "/")))
            .flatten()
    };
    let policy = if route.authority == IntegrationRouteAuthorityConfig::Remote {
        OutlinePullConflictPolicy::overwrite_all()
    } else {
        OutlinePullConflictPolicy::abort()
    };
    let options = OutlinePullOptions {
        apply_remote_moves: route.apply_remote_moves,
        missing_policy: archive(route.missing_policy, route.missing_archive.as_deref())
            .map_or_else(
                OutlinePullMissingPolicy::retain,
                OutlinePullMissingPolicy::archive_all,
            ),
        confirmed_delete_count: None,
        scope: OutlinePullScope {
            root_document_ids: route.remote_roots.iter().cloned().collect(),
            excluded_document_ids: route.excluded_documents.iter().cloned().collect(),
            max_depth: route.max_depth,
        },
        stale_attachment_policy: archive(
            route.stale_attachment_policy,
            route.stale_attachment_archive.as_deref(),
        )
        .map_or(OutlinePullStaleAttachmentPolicy::Retain, |directory| {
            OutlinePullStaleAttachmentPolicy::Archive { directory }
        }),
        confirmed_stale_attachment_delete_count: None,
        connector_identity: None,
        path_overrides: route
            .document_bindings
            .iter()
            .map(|(remote_id, path)| (remote_id.clone(), path.to_string_lossy().replace('\\', "/")))
            .collect(),
        new_note_frontmatter: render_pull_properties(&route.pull_properties)?,
        paths_from_scope_roots: true,
        shared_bindings: route.shared_bindings,
        max_remote_documents: route.max_documents.unwrap_or(10_000),
        max_remote_content_bytes: route.max_content_bytes.unwrap_or(268_435_456),
        max_attachments: route.max_attachments.unwrap_or(10_000),
        max_attachment_bytes: route.max_attachment_bytes.unwrap_or(26_214_400),
        max_total_attachment_bytes: route.max_total_attachment_bytes.unwrap_or(1_073_741_824),
    };
    Ok((policy, options))
}

/// One integration route run.
#[derive(Debug, Clone, Copy, Default)]
pub struct RouteRunRequest<'a> {
    pub dry_run: bool,
    /// Ask the hooks to decide conflicts, for `authority = "review"` routes.
    pub review: bool,
    pub no_commit: bool,
    /// The permission profile the caller selected.
    pub permissions: Option<&'a str>,
    pub verbosity: Verbosity,
}

/// What a route run did, step by step.
#[derive(Debug, Clone, Serialize)]
pub struct RouteRunReport {
    pub route: String,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull: Option<OutlinePullReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publish: Option<OutlinePublishReport>,
    /// Why the route stopped early, such as conflicts nobody decided.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    /// The steps that started, in order.
    pub steps: Vec<RouteStep>,
}

/// The route and the pieces of its configuration a run needs.
pub struct ConfiguredOutlineRoute<'a> {
    pub route: &'a IntegrationRouteConfig,
    pub collection_id: &'a str,
    pub destination: Option<&'a str>,
}

/// Looks up an Outline route and its profile's collection.
pub fn configured_outline_route<'a>(
    config: &'a VaultConfig,
    name: &str,
) -> Result<ConfiguredOutlineRoute<'a>, AppError> {
    let route = config
        .integrations
        .routes
        .get(name)
        .ok_or_else(|| AppError::operation(format!("unknown integration route `{name}`")))?;
    let profile = outline_profile(config, &route.profile)?;
    let collection_id = profile
        .collection_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| AppError::operation("Outline route profile requires `collection_id`"))?;
    let destination = route.local_root.as_deref().and_then(Path::to_str);
    Ok(ConfiguredOutlineRoute {
        route,
        collection_id,
        destination,
    })
}

/// Runs a named integration route: its pull, its publish, or both in the
/// order its authority implies, under the route's run lock with its outcome
/// recorded in the route's history. A step that stops at conflicts stops
/// the route, and the run is recorded as failed.
pub fn run_outline_route(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    request: RouteRunRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<RouteRunReport, AppError> {
    if !validate_routes(config).valid {
        return Err(AppError::operation_with_code(
            "invalid_route_config",
            "integration route configuration is invalid; run `vulcan integration validate`",
        ));
    }
    let ConfiguredOutlineRoute {
        route, destination, ..
    } = configured_outline_route(config, name)?;
    if !route.enabled {
        return Err(AppError::operation(format!(
            "integration route `{name}` is disabled"
        )));
    }
    if !request.dry_run {
        ensure_route_owner(name, route)?;
    }
    let run_lock = (!request.dry_run)
        .then(|| begin_route_run(paths, name, false))
        .transpose()?;
    let mut report = RouteRunReport {
        route: name.to_string(),
        dry_run: request.dry_run,
        pull: None,
        publish: None,
        stopped: None,
        steps: Vec::new(),
    };
    let result = run_route_steps(
        paths,
        config,
        name,
        route,
        destination,
        request,
        hooks,
        is_cancelled,
        &mut report,
    );
    if let Some(run_lock) = run_lock {
        let (outcome, message) = match (&result, &report.stopped) {
            (Err(error), _) => ("failed", Some(error.message().to_string())),
            (Ok(()), Some(stopped)) => ("failed", Some(stopped.clone())),
            (Ok(()), None) => ("completed", None),
        };
        run_lock.finish(outcome, message)?;
    }
    result.map(|()| report)
}

#[allow(clippy::too_many_arguments)]
fn run_route_steps(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    destination: Option<&str>,
    request: RouteRunRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
    is_cancelled: &dyn Fn() -> bool,
    report: &mut RouteRunReport,
) -> Result<(), AppError> {
    let review = request.review && route.authority == IntegrationRouteAuthorityConfig::Review;
    let steps = match (route.direction, route.authority) {
        (IntegrationRouteDirectionConfig::Mirror, IntegrationRouteAuthorityConfig::Local) => {
            vec![RouteStep::Publish, RouteStep::Pull]
        }
        (IntegrationRouteDirectionConfig::Pull, _) => vec![RouteStep::Pull],
        (IntegrationRouteDirectionConfig::Push, _) => vec![RouteStep::Publish],
        (IntegrationRouteDirectionConfig::Mirror, _) => vec![RouteStep::Pull, RouteStep::Publish],
    };
    for step in steps {
        if is_cancelled() {
            report.stopped = Some("cancelled".to_string());
            return Ok(());
        }
        hooks.route_step(name, step, request.dry_run);
        report.steps.push(step);
        match step {
            RouteStep::Pull => {
                let (conflict_policy, options) = route_pull_options(route)?;
                let pull = run_outline_pull(
                    paths,
                    config,
                    OutlinePullRequest {
                        profile: &route.profile,
                        state_profile: name,
                        destination: destination.unwrap_or("."),
                        dry_run: request.dry_run,
                        conflict_policy,
                        options,
                        review,
                        no_commit: request.no_commit,
                        permissions: request.permissions,
                        verbosity: request.verbosity,
                    },
                    hooks,
                    is_cancelled,
                )?;
                let conflicts = pull.conflicts;
                report.pull = Some(pull);
                if conflicts > 0 {
                    report.stopped = Some(format!(
                        "Outline pull stopped with {conflicts} local/remote conflict(s)"
                    ));
                    return Ok(());
                }
            }
            RouteStep::Publish => {
                let publish = run_outline_publish(
                    paths,
                    config,
                    &OutlinePublishRequest {
                        profile: &route.profile,
                        dry_run: request.dry_run,
                        overwrite_conflicts: route.authority
                            == IntegrationRouteAuthorityConfig::Local,
                        adopt_pulled: true,
                        review,
                        permissions: request.permissions,
                        adoption_profile: Some(name),
                        route_permissions: route.permissions.as_deref(),
                        ..OutlinePublishRequest::default()
                    },
                    hooks,
                )?;
                let conflicts = publish.conflicts;
                report.publish = Some(publish);
                if conflicts > 0 {
                    report.stopped = Some(format!(
                        "Outline publication stopped with {conflicts} remote conflict(s)"
                    ));
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}
