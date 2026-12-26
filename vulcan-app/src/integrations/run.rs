//! Live Outline pull, publish, and integration-route runs: the workflows
//! `pull outline`, `publish outline`, `integration run`, and the daemon's
//! scheduled route runs share. Front ends supply [`OutlineRunHooks`] for
//! progress, warnings, and interactive review; the default hooks review
//! nothing, so a run stops at conflicts instead of resolving them.

use super::publication::{
    doubly_owned_outline_refusal, prepare_outline_profile_publication,
    route_pulled_outline_documents, OutlineProfileGate, OutlineProfilePublication,
};
use super::{ensure_publish_profile_owner, ensure_route_owner, validate_routes};
use crate::commit::AutoCommitPolicy;
use crate::gitwiki::{GitWikiClone, GitWikiFinish};
use crate::hedgedoc::HedgeDocRouteReport;
use crate::publish::outline::{
    provision_outline_profile_collection, publish_outline_with_cancellation, HttpOutlineClient,
    OutlineCollectionCreate, OutlineCollectionProvisionReport, OutlineConflictPolicy,
    OutlinePublishOptions, OutlinePublishProgress, OutlinePublishReport,
};
use crate::pull::outline::{
    load_outline_pulled_bindings, parse_outline_adoption_map,
    pull_outline_with_options_progress_and_write_authorizer, remap_outline_pulled_bindings,
    render_pull_properties, OutlinePullAction, OutlinePullActionKind, OutlinePullConflictPolicy,
    OutlinePullConflictResolution, OutlinePullMissingPolicy, OutlinePullMissingResolution,
    OutlinePullOptions, OutlinePullProgress, OutlinePullReport, OutlinePullScope,
    OutlinePullStaleAttachmentPolicy,
};
use crate::rpgengine::{
    pull_rpgengine, pulled_note_paths, push_rpgengine, HttpRpgEngineClient, RpgEngineApi,
    RpgEngineClientOptions, RpgMissingPolicy, RpgPullAuthority, RpgPullReport, RpgPullRequest,
    RpgPushReport, RpgPushRequest,
};
use crate::silverbullet::{
    collect_push_sources, pull_space, push_space, HttpSpaceClient, PushSelection, SpaceApi,
    SpaceClientOptions, SpaceKind, SpaceLinks, SpaceMissingPolicy, SpacePullAuthority,
    SpacePullReport, SpacePullRequest, SpacePushReport, SpacePushRequest,
};
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};
use vulcan_core::config::{
    IntegrationConnectorConfig, IntegrationMissingPolicyConfig, IntegrationRouteAuthorityConfig,
    IntegrationRouteConfig, IntegrationRouteDirectionConfig, OutlinePublishProfileConfig,
};
use vulcan_core::{PermissionGuard, ProfilePermissionGuard, VaultConfig, VaultPaths, Verbosity};

/// What a front end adds to a run. Every method has a default that does
/// nothing or declines, which is what an unattended run wants.
pub trait OutlineRunHooks {
    /// A route starts a step.
    /// A route step begins; `remote` names the connector's system, such as
    /// `Outline` or `SilverBullet`.
    fn route_step(&mut self, _route: &str, _remote: &str, _step: RouteStep, _dry_run: bool) {}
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

pub(crate) fn permission_guard(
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
    /// Refuse a live pull that would write more than this many notes and
    /// attachments; see [`work_budget_error`].
    pub max_changes: Option<usize>,
    /// Refuse a live pull that would archive or delete more than this many
    /// notes and attachments; see [`check_removals`].
    pub max_removals: Option<usize>,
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
        max_changes,
        max_removals,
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
        let plan = pull(
            true,
            &conflict_policy,
            &options,
            &|_| Ok(()),
            &mut |event| {
                hooks.pull_progress(event);
            },
        )?;
        if !review {
            check_removals("pull", pull_removals(&plan), max_removals, true, hooks)?;
        }
        return Ok(plan);
    }
    let plan = pull(true, &conflict_policy, &options, &|_| Ok(()), &mut |_| {})?;
    if !review {
        // A reviewed run asks a person about every removal instead.
        check_removals("pull", pull_removals(&plan), max_removals, false, hooks)?;
    }
    if let Some(error) = work_budget_error(
        "pull",
        plan.actions
            .iter()
            .filter(|action| writes(action.kind))
            .count(),
        max_changes,
    ) {
        return Err(error);
    }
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

/// The refusal of a live step that would make more changes than the
/// route's `max_changes` allows.
#[must_use]
pub fn work_budget_error(step: &str, changes: usize, max: Option<usize>) -> Option<AppError> {
    let max = max?;
    (changes > max).then(|| {
        AppError::operation_with_code(
            "work_budget_exceeded",
            format!(
                "the {step} would make {changes} changes, more than the route's `max_changes = {max}`; review them with `vulcan integration plan`, then raise `max_changes` or run the step by hand"
            ),
        )
    })
}

/// How many removals a route allows when it sets no `max_removals`.
pub const DEFAULT_MAX_REMOVALS: usize = 25;

/// The route's removal limit.
#[must_use]
pub fn route_removal_limit(route: &IntegrationRouteConfig) -> usize {
    route.max_removals.unwrap_or(DEFAULT_MAX_REMOVALS)
}

/// The mass-removal guard: a live step that would archive or delete more
/// than `max` objects is refused before it applies anything; a dry run only
/// warns. `None` (a focused command outside any route) checks nothing.
///
/// # Errors
///
/// `removal_limit_exceeded` for a live step over the limit.
pub fn check_removals(
    step: &str,
    removals: usize,
    max: Option<usize>,
    dry_run: bool,
    hooks: &mut dyn OutlineRunHooks,
) -> Result<(), AppError> {
    let Some(max) = max else {
        return Ok(());
    };
    if removals <= max {
        return Ok(());
    }
    let message = format!(
        "the {step} would archive or delete {removals} items, more than the route's `max_removals = {max}`; check the selection and remote scope with `vulcan integration plan`, then raise `max_removals` if the removals are intended"
    );
    if dry_run {
        hooks.warning(&format!("{message} (a live run would stop here)"));
        Ok(())
    } else {
        Err(AppError::operation_with_code(
            "removal_limit_exceeded",
            message,
        ))
    }
}

/// How many local notes and attachments a pull plan archives or deletes.
#[must_use]
pub fn pull_removals(report: &OutlinePullReport) -> usize {
    use crate::pull::outline::OutlinePullActionKind as Kind;
    report
        .actions
        .iter()
        .filter(|action| {
            matches!(
                action.kind,
                Kind::ArchiveMissing
                    | Kind::DeleteMissing
                    | Kind::ArchiveStaleAttachment
                    | Kind::DeleteStaleAttachment
            )
        })
        .count()
}

/// How many remote documents a publish plan archives.
#[must_use]
pub fn publish_removals(report: &OutlinePublishReport) -> usize {
    use crate::publish::outline::OutlinePublishActionKind as Kind;
    report
        .plan
        .actions
        .iter()
        .filter(|action| action.kind == Kind::Archive)
        .count()
}

/// How many remote changes a publish plan makes.
#[must_use]
pub fn publish_changes(report: &OutlinePublishReport) -> usize {
    use crate::publish::outline::OutlinePublishActionKind as Kind;
    report
        .plan
        .actions
        .iter()
        .filter(|action| {
            matches!(
                action.kind,
                Kind::Create
                    | Kind::Update
                    | Kind::Move
                    | Kind::UpdateAndMove
                    | Kind::UploadAttachment
                    | Kind::Archive
            )
        })
        .count()
}

/// How many local writes a pull plan or report makes.
#[must_use]
pub fn pull_changes(report: &OutlinePullReport) -> usize {
    report
        .actions
        .iter()
        .filter(|action| writes(action.kind))
        .count()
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
    /// Refuse a live publish that would make more remote changes than this.
    pub max_changes: Option<usize>,
    /// Refuse a live publish that would archive more remote documents than
    /// this; see [`check_removals`].
    pub max_removals: Option<usize>,
}

/// Runs an Outline publish. A publish that meets conflicts nobody chose to
/// overwrite returns its report with `conflicts` set.
#[allow(clippy::too_many_lines)]
pub fn run_outline_publish(
    paths: &VaultPaths,
    config: &VaultConfig,
    request: &OutlinePublishRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
    is_cancelled: &dyn Fn() -> bool,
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
    // Select from the vault as it is on disk, including what a preceding
    // route just pulled, and from a cache that was deleted or never built.
    vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
        .map_err(AppError::operation)?;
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
            publish_outline_with_cancellation(
                paths,
                &client,
                profile,
                &collection_id,
                &publication,
                dry_run,
                policy,
                &publish_options,
                |event| hooks.publish_progress(event),
                is_cancelled,
            )
        };
    if !request.dry_run && (request.max_changes.is_some() || request.max_removals.is_some()) {
        let planned = publish(true, &conflict_policy, &mut UnattendedRun)?;
        check_removals(
            "publication",
            publish_removals(&planned),
            request.max_removals,
            false,
            hooks,
        )?;
        if let Some(error) = work_budget_error(
            "publication",
            publish_changes(&planned),
            request.max_changes,
        ) {
            return Err(error);
        }
    }
    let mut report = publish(request.dry_run, &conflict_policy, hooks)?;
    if request.dry_run {
        check_removals(
            "publication",
            publish_removals(&report),
            request.max_removals,
            true,
            hooks,
        )?;
    }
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
#[allow(clippy::struct_excessive_bools)] // one flag per run option
#[derive(Debug, Clone, Copy, Default)]
pub struct RouteRunRequest<'a> {
    pub dry_run: bool,
    /// Ask the hooks to decide conflicts, for `authority = "review"` routes.
    pub review: bool,
    /// Under `authority = "review"`, write diff3 markers for overlapping
    /// edits instead of stopping; `integration conflicts` resolves them.
    pub conflict_markers: bool,
    pub no_commit: bool,
    /// The permission profile the caller selected.
    pub permissions: Option<&'a str>,
    pub verbosity: Verbosity,
    /// What started the run, recorded in the route's history.
    pub origin: Option<&'a str>,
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
    /// A folder route's pull (SilverBullet or Git wiki).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_pull: Option<SpacePullReport>,
    /// A folder route's push (SilverBullet or Git wiki).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_push: Option<SpacePushReport>,
    /// What a Git wiki route committed and pushed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gitwiki: Option<GitWikiFinish>,
    /// A HedgeDoc route's per-note sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hedgedoc: Option<HedgeDocRouteReport>,
    /// An rpg-engine route's pull.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpgengine: Option<RpgPullReport>,
    /// An rpg-engine route's push.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpgengine_push: Option<RpgPushReport>,
    /// Why the route stopped early, such as conflicts nobody decided.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    /// The steps that started, in order.
    pub steps: Vec<RouteStep>,
}

impl RouteRunReport {
    /// What the run changed, for the route's history.
    #[must_use]
    pub fn counts(&self) -> super::RouteRunCounts {
        super::RouteRunCounts {
            pull_changes: self.pull.as_ref().map_or(0, pull_changes)
                + self
                    .folder_pull
                    .as_ref()
                    .map_or(0, SpacePullReport::changes)
                + self
                    .hedgedoc
                    .as_ref()
                    .map_or(0, HedgeDocRouteReport::local_changes)
                + self.rpgengine.as_ref().map_or(0, RpgPullReport::changes),
            publish_changes: self.publish.as_ref().map_or(0, publish_changes)
                + self
                    .folder_push
                    .as_ref()
                    .map_or(0, SpacePushReport::changes)
                + self
                    .hedgedoc
                    .as_ref()
                    .map_or(0, HedgeDocRouteReport::remote_changes)
                + self
                    .rpgengine_push
                    .as_ref()
                    .map_or(0, RpgPushReport::changes),
            conflicts: self.pull.as_ref().map_or(0, |pull| pull.conflicts)
                + self.publish.as_ref().map_or(0, |publish| publish.conflicts)
                + self.folder_pull.as_ref().map_or(0, |pull| pull.conflicts)
                + self.folder_push.as_ref().map_or(0, |push| push.conflicts)
                + self
                    .hedgedoc
                    .as_ref()
                    .map_or(0, |hedgedoc| hedgedoc.conflicts)
                + self.rpgengine.as_ref().map_or(0, |pull| pull.conflicts)
                + self
                    .rpgengine_push
                    .as_ref()
                    .map_or(0, |push| push.conflicts),
        }
    }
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
    let (route, destination) = match config.integrations.routes.get(name) {
        Some(route)
            if super::space_kind(route.connector).is_some()
                || route.connector == IntegrationConnectorConfig::HedgeDoc =>
        {
            (route, route.local_root.as_deref().and_then(Path::to_str))
        }
        _ => {
            let ConfiguredOutlineRoute {
                route, destination, ..
            } = configured_outline_route(config, name)?;
            (route, destination)
        }
    };
    if !route.enabled {
        return Err(AppError::operation(format!(
            "integration route `{name}` is disabled"
        )));
    }
    if !request.dry_run {
        ensure_route_owner(name, route)?;
        if let Some(reason) = super::route_blocked_by_dependencies(paths, route)? {
            return Err(AppError::operation_with_code(
                "blocked_by_dependency",
                reason,
            ));
        }
    }
    let run_lock = (!request.dry_run)
        .then(|| super::begin_route_run_from(paths, name, false, request.origin))
        .transpose()?;
    let mut report = RouteRunReport {
        route: name.to_string(),
        dry_run: request.dry_run,
        pull: None,
        publish: None,
        folder_pull: None,
        folder_push: None,
        gitwiki: None,
        hedgedoc: None,
        rpgengine: None,
        rpgengine_push: None,
        stopped: None,
        steps: Vec::new(),
    };
    let deadline = route
        .max_runtime_seconds
        .map(|seconds| Instant::now() + Duration::from_secs(seconds));
    let past_deadline = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
    let stop = || is_cancelled() || past_deadline();
    let mut result = run_route_steps(
        paths,
        config,
        name,
        route,
        destination,
        request,
        hooks,
        &stop,
        &mut report,
    );
    if past_deadline() {
        let limit = route.max_runtime_seconds.unwrap_or_default();
        let message = format!(
            "the run exceeded the route's `max_runtime_seconds = {limit}` and stopped; finished changes are recorded and the next run continues"
        );
        match &mut result {
            Err(_) => result = Err(AppError::operation_with_code("timed_out", message)),
            Ok(()) if report.stopped.is_some() => report.stopped = Some(message),
            Ok(()) => {}
        }
    }
    if let Some(run_lock) = run_lock {
        let secrets = route_secrets(config, route);
        let (outcome, message) = match (&result, &report.stopped) {
            (Err(error), _) => ("failed", Some(error.message().to_string())),
            (Ok(()), Some(stopped)) => ("failed", Some(stopped.clone())),
            (Ok(()), None) => ("completed", None),
        };
        run_lock.finish_with_counts(
            outcome,
            message.map(|message| sanitize_route_message(&message, &secrets)),
            Some(report.counts()),
        )?;
    }
    result.map(|()| report)
}

/// The secret values a route's messages must never contain: the token its
/// Outline or SilverBullet profile reads from the environment.
#[must_use]
pub fn route_secrets(config: &VaultConfig, route: &IntegrationRouteConfig) -> Vec<String> {
    let token_env = match route.connector {
        IntegrationConnectorConfig::Outline => config
            .publish
            .outline
            .profiles
            .get(&route.profile)
            .and_then(|profile| profile.token_env.as_deref()),
        IntegrationConnectorConfig::SilverBullet => config
            .integrations
            .silverbullet
            .profiles
            .get(&route.profile)
            .and_then(|profile| profile.token_env.as_deref()),
        IntegrationConnectorConfig::Webcal
        | IntegrationConnectorConfig::Caldav
        | IntegrationConnectorConfig::Carddav => config
            .integrations
            .profiles
            .get(&route.profile)
            .and_then(|profile| profile.token_env.as_deref()),
        // Git keeps a wiki's credentials; Vulcan never sees them.
        IntegrationConnectorConfig::GitWiki => None,
        IntegrationConnectorConfig::HedgeDoc => config
            .integrations
            .hedgedoc
            .profiles
            .get(&route.profile)
            .and_then(|profile| profile.cookie_env.as_deref()),
        IntegrationConnectorConfig::RpgEngine => config
            .integrations
            .rpgengine
            .profiles
            .get(&route.profile)
            .and_then(|profile| profile.token_env.as_deref()),
    };
    token_env
        .and_then(|name| std::env::var(name).ok())
        .filter(|token| !token.trim().is_empty())
        .into_iter()
        .collect()
}

const MAX_ROUTE_MESSAGE_CHARS: usize = 600;

/// A route message safe to keep in run history and schedule ledgers: known
/// secrets and bearer credentials are redacted, query strings (which carry
/// signed attachment URLs) are dropped, and the text is cut to a bounded
/// length so a remote body quoted in an error cannot fill the history.
#[must_use]
pub fn sanitize_route_message(message: &str, secrets: &[String]) -> String {
    let mut text = message.to_string();
    for secret in secrets.iter().filter(|secret| secret.len() >= 4) {
        text = text.replace(secret.as_str(), "[redacted]");
    }
    let mut sanitized = String::with_capacity(text.len());
    let mut words = text.split_inclusive(char::is_whitespace).peekable();
    while let Some(word) = words.next() {
        let bare = word.trim_end();
        if bare.eq_ignore_ascii_case("bearer") {
            sanitized.push_str(word);
            if let Some(next) = words.next() {
                sanitized.push_str("[redacted]");
                sanitized.push_str(&next[next.trim_end().len()..]);
            }
            continue;
        }
        match (bare.contains("://"), bare.find('?')) {
            (true, Some(query)) => {
                sanitized.push_str(&bare[..query]);
                sanitized.push_str("?[redacted]");
                sanitized.push_str(&word[bare.len()..]);
            }
            _ => sanitized.push_str(word),
        }
    }
    if sanitized.chars().count() > MAX_ROUTE_MESSAGE_CHARS {
        let cut = sanitized
            .char_indices()
            .nth(MAX_ROUTE_MESSAGE_CHARS)
            .map_or(sanitized.len(), |(index, _)| index);
        sanitized.truncate(cut);
        sanitized.push('…');
    }
    sanitized
}

/// A route's steps, around which a Git wiki's clone is fetched first and
/// committed and pushed after, unless a step failed or it is a dry run.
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
    if route.connector.is_reference_source() {
        return Err(AppError::operation(format!(
            "integration route `{name}` is a read-only `{}` reference source; refresh it instead of running it",
            route.connector.as_str()
        )));
    }
    if route.connector == IntegrationConnectorConfig::HedgeDoc {
        return run_hedgedoc_route(paths, config, name, route, request, hooks, report);
    }
    if route.connector == IntegrationConnectorConfig::RpgEngine {
        return run_rpgengine_route(paths, config, name, route, request, hooks, report);
    }
    let folder = FolderClient::open(paths, config, name, route)?;
    run_route_step_list(
        paths,
        config,
        name,
        route,
        destination,
        folder.as_ref(),
        request,
        hooks,
        is_cancelled,
        report,
    )?;
    if let Some(FolderClient::GitWiki {
        clone,
        push,
        message,
        ..
    }) = &folder
    {
        if !request.dry_run {
            report.gitwiki = Some(clone.finish(message, *push)?);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn run_route_step_list(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    destination: Option<&str>,
    folder: Option<&FolderClient>,
    request: RouteRunRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
    is_cancelled: &dyn Fn() -> bool,
    report: &mut RouteRunReport,
) -> Result<(), AppError> {
    let remote = folder.map(|folder| folder.remote(config, route));
    let label = remote
        .as_ref()
        .map_or("Outline", |remote| remote.space.kind().label());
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
        hooks.route_step(name, label, step, request.dry_run);
        report.steps.push(step);
        match (step, &remote) {
            (RouteStep::Pull, Some(remote)) => {
                let pull = run_folder_pull(paths, remote, name, route, request, hooks)?;
                let conflicts = pull.conflicts;
                let marked = pull.conflict_markers;
                report.folder_pull = Some(pull);
                if conflicts > 0 {
                    report.stopped = Some(format!(
                        "{label} pull stopped with {conflicts} local/remote conflict(s)"
                    ));
                    return Ok(());
                }
                if marked > 0 {
                    // Never push a page that still holds conflict markers.
                    report.stopped = Some(format!(
                        "{label} pull marked {marked} conflict(s) for review; resolve them, then run `vulcan integration conflicts {name} continue`"
                    ));
                    return Ok(());
                }
            }
            (RouteStep::Publish, Some(remote)) => {
                let push = run_folder_push(paths, remote, name, route, request, hooks)?;
                let conflicts = push.conflicts;
                report.folder_push = Some(push);
                if conflicts > 0 {
                    report.stopped = Some(format!(
                        "{label} push left {conflicts} page(s) unwritten because they changed remotely"
                    ));
                    return Ok(());
                }
            }
            (RouteStep::Pull, None) => {
                let (mut conflict_policy, options) = route_pull_options(route)?;
                if request.conflict_markers
                    && route.authority == IntegrationRouteAuthorityConfig::Review
                {
                    conflict_policy = OutlinePullConflictPolicy::markers_all();
                }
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
                        max_changes: route.max_changes,
                        max_removals: Some(route_removal_limit(route)),
                    },
                    hooks,
                    is_cancelled,
                )?;
                let conflicts = pull.conflicts;
                let marked = pull.conflict_markers_written;
                report.pull = Some(pull);
                if conflicts > 0 {
                    report.stopped = Some(format!(
                        "Outline pull stopped with {conflicts} local/remote conflict(s)"
                    ));
                    return Ok(());
                }
                if marked > 0 {
                    report.stopped = Some(format!(
                        "Outline pull marked {marked} conflict(s) for review; resolve them, then run `vulcan integration conflicts {name} continue`"
                    ));
                    return Ok(());
                }
            }
            (RouteStep::Publish, None) => {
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
                        max_changes: route.max_changes,
                        max_removals: Some(route_removal_limit(route)),
                        ..OutlinePublishRequest::default()
                    },
                    hooks,
                    is_cancelled,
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

/// The client and wiki an rpg-engine profile configures, with the token
/// from the environment.
///
/// # Errors
///
/// When the profile is missing or incomplete, or its token is not set.
pub fn rpgengine_profile_client(
    config: &VaultConfig,
    profile: &str,
) -> Result<(HttpRpgEngineClient, String), AppError> {
    let profile_config = config
        .integrations
        .rpgengine
        .profiles
        .get(profile)
        .ok_or_else(|| AppError::operation(format!("unknown rpg-engine profile `{profile}`")))?;
    let base_url = profile_config
        .base_url
        .as_deref()
        .filter(|url| !url.trim().is_empty())
        .ok_or_else(|| AppError::operation("rpg-engine route profile requires `base_url`"))?;
    let wiki = profile_config
        .wiki
        .clone()
        .filter(|wiki| !wiki.trim().is_empty())
        .ok_or_else(|| AppError::operation("rpg-engine route profile requires `wiki`"))?;
    let token_env = profile_config
        .token_env
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| AppError::operation("rpg-engine route profile requires `token_env`"))?;
    let token = std::env::var(token_env)
        .ok()
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| {
            AppError::operation(format!(
                "rpg-engine token environment variable `{token_env}` is not set"
            ))
        })?;
    let defaults = RpgEngineClientOptions::default();
    let client = HttpRpgEngineClient::new(
        base_url,
        token,
        RpgEngineClientOptions {
            timeout: profile_config
                .timeout_seconds
                .map_or(defaults.timeout, Duration::from_secs),
            max_retries: profile_config.max_retries.unwrap_or(defaults.max_retries),
            api_version: profile_config.api_version.unwrap_or(defaults.api_version),
            ..defaults
        },
    )?;
    Ok((client, wiki))
}

/// An rpg-engine route: its pull, planned first, then, unless it is a dry
/// run, over its change or removal budget, or stopped at conflicts under
/// review, applied under the selected permission profile and auto-committed.
fn run_rpgengine_route(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    request: RouteRunRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
    report: &mut RouteRunReport,
) -> Result<(), AppError> {
    let (mut client, wiki) = rpgengine_profile_client(config, &route.profile)?;
    let limits = client.capabilities()?.limits;
    if let Some(reads) = limits.read_budget() {
        client.set_reads_per_minute(reads);
    }
    if let Some(writes) = limits.write_budget() {
        client.set_writes_per_minute(writes);
    }
    if let Some(burst) = limits.write_burst {
        client.set_write_burst(burst);
    }
    match route.direction {
        IntegrationRouteDirectionConfig::Pull => {}
        IntegrationRouteDirectionConfig::Push => {
            report.steps.push(RouteStep::Publish);
            hooks.route_step(name, "rpg-engine", RouteStep::Publish, request.dry_run);
            let base_url = client.base_url().to_string();
            let push = run_rpgengine_push(
                paths, config, &client, &base_url, &wiki, name, route, request, hooks,
            )?;
            if push.applied && (push.conflicts > 0 || push.refused > 0) {
                report.stopped = Some(format!(
                    "rpg-engine push left {} conflict(s) to settle in rpg-engine and {} refused page(s); the rest was pushed",
                    push.conflicts, push.refused
                ));
            }
            report.rpgengine_push = Some(push);
            return Ok(());
        }
        IntegrationRouteDirectionConfig::Mirror => {
            return Err(AppError::operation(
                "rpg-engine mirror routes are not built yet; use a pull route and a push route over different folders",
            ));
        }
    }
    report.steps.push(RouteStep::Pull);
    hooks.route_step(name, "rpg-engine", RouteStep::Pull, request.dry_run);
    let base_url = client.base_url().to_string();
    let pull = run_rpgengine_pull(
        paths, &client, &base_url, &wiki, name, route, request, hooks,
    )?;
    if pull.conflicts > 0 && !pull.applied && !request.dry_run {
        report.stopped = Some(format!(
            "rpg-engine pull stopped with {} conflict(s); nothing was written",
            pull.conflicts
        ));
    }
    report.rpgengine = Some(pull);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// The pull of an rpg-engine route against `api`: a dry run first, then the
/// live run when the plan passes the route's budgets and has no conflicts
/// under review.
///
/// # Errors
///
/// On rpg-engine failures, budgets exceeded, or refused writes.
pub fn run_rpgengine_pull(
    paths: &VaultPaths,
    api: &dyn RpgEngineApi,
    base_url: &str,
    wiki: &str,
    name: &str,
    route: &IntegrationRouteConfig,
    request: RouteRunRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
) -> Result<RpgPullReport, AppError> {
    let local_root = route
        .local_root
        .as_deref()
        .and_then(Path::to_str)
        .ok_or_else(|| AppError::operation("an rpg-engine pull route requires `local_root`"))?
        .replace('\\', "/");
    let missing = match (route.missing_policy, route.missing_archive.as_deref()) {
        (IntegrationMissingPolicyConfig::Archive, Some(directory)) => {
            RpgMissingPolicy::Archive(directory.to_string_lossy().replace('\\', "/"))
        }
        _ => RpgMissingPolicy::Retain,
    };
    let pull_request = RpgPullRequest {
        route: name,
        base_url,
        wiki,
        local_root: &local_root,
        excluded: &route.excluded_documents,
        authority: if route.authority == IntegrationRouteAuthorityConfig::Remote {
            RpgPullAuthority::Remote
        } else {
            RpgPullAuthority::Review
        },
        missing,
        max_pages: route.max_documents.unwrap_or(10_000),
        max_content_bytes: route
            .max_content_bytes
            .map_or(268_435_456, |bytes| bytes as u64),
        dry_run: true,
    };
    let plan = pull_rpgengine(paths, api, &pull_request, &|_| Ok(()))?;
    check_removals(
        "pull",
        plan.archived,
        Some(route_removal_limit(route)),
        request.dry_run,
        hooks,
    )?;
    if request.dry_run {
        return Ok(plan);
    }
    if let Some(error) = work_budget_error("pull", plan.changes(), route.max_changes) {
        return Err(error);
    }
    if plan.conflicts > 0 && pull_request.authority == RpgPullAuthority::Review {
        return Ok(plan);
    }
    let guard = permission_guard(paths, request.permissions)?;
    let auto_commit = AutoCommitPolicy::for_mutation(paths, request.no_commit);
    if let Some(message) = auto_commit.warning() {
        hooks.warning(&message);
    }
    let report = pull_rpgengine(
        paths,
        api,
        &RpgPullRequest {
            dry_run: false,
            ..pull_request
        },
        &|path| guard.check_write_path(path).map_err(AppError::operation),
    )?;
    let changed = report.changed_paths();
    if report.applied && !changed.is_empty() {
        auto_commit
            .commit(
                paths,
                "pull-rpgengine",
                &changed,
                request.permissions,
                request.verbosity,
            )
            .map_err(AppError::operation)?;
    }
    Ok(report)
}

/// The notes every rpg-engine pull route of the vault maps: a push route
/// never pushes them.
fn rpgengine_pulled_notes(
    paths: &VaultPaths,
    config: &VaultConfig,
) -> Result<BTreeSet<String>, AppError> {
    let mut pulled = BTreeSet::new();
    for (name, route) in &config.integrations.routes {
        if route.connector == IntegrationConnectorConfig::RpgEngine
            && route.direction == IntegrationRouteDirectionConfig::Pull
        {
            pulled.extend(pulled_note_paths(paths, name)?);
        }
    }
    Ok(pulled)
}

#[allow(clippy::too_many_arguments)]
/// The push of an rpg-engine route against `api`: a dry run first, then
/// the live run when the plan passes the route's budgets. Pushes write no
/// vault files, so nothing is committed.
///
/// # Errors
///
/// On rpg-engine failures, a refused selection, or budgets exceeded.
pub fn run_rpgengine_push(
    paths: &VaultPaths,
    config: &VaultConfig,
    api: &dyn RpgEngineApi,
    base_url: &str,
    wiki: &str,
    name: &str,
    route: &IntegrationRouteConfig,
    request: RouteRunRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
) -> Result<RpgPushReport, AppError> {
    let local_root = route
        .local_root
        .as_deref()
        .and_then(Path::to_str)
        .ok_or_else(|| AppError::operation("an rpg-engine push route requires `local_root`"))?
        .replace('\\', "/");
    let profile = config.integrations.rpgengine.profiles.get(&route.profile);
    let shelf = route
        .remote_roots
        .first()
        .cloned()
        .or_else(|| profile.and_then(|profile| profile.shelf.clone()))
        .ok_or_else(|| AppError::operation("an rpg-engine push route needs a shelf"))?;
    let bound = route
        .permissions
        .as_deref()
        .or_else(|| profile.and_then(|profile| profile.permissions.as_deref()));
    let pulled = rpgengine_pulled_notes(paths, config)?;
    let push_request = RpgPushRequest {
        route: name,
        base_url,
        wiki,
        local_root: &local_root,
        shelf: &shelf,
        query: profile.and_then(|profile| profile.query.as_deref()),
        bound_permissions: bound,
        selected_permissions: request.permissions,
        pulled: &pulled,
        delete_missing: route.missing_policy == IntegrationMissingPolicyConfig::Archive,
        max_pages: route.max_documents.unwrap_or(10_000),
        max_content_bytes: route
            .max_content_bytes
            .map_or(268_435_456, |bytes| bytes as u64),
        dry_run: true,
    };
    let plan = push_rpgengine(paths, api, &push_request)?;
    check_removals(
        "publication",
        plan.deleted,
        Some(route_removal_limit(route)),
        request.dry_run,
        hooks,
    )?;
    if request.dry_run {
        return Ok(plan);
    }
    if let Some(error) = work_budget_error("publication", plan.changes(), route.max_changes) {
        return Err(error);
    }
    push_rpgengine(
        paths,
        api,
        &RpgPushRequest {
            dry_run: false,
            ..push_request
        },
    )
}

/// A HedgeDoc route: one pass over its bound notes, pulling, pushing, or
/// both, then an auto-commit of the notes it wrote.
#[allow(clippy::too_many_lines)]
fn run_hedgedoc_route(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    request: RouteRunRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
    report: &mut RouteRunReport,
) -> Result<(), AppError> {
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
            crate::hedgedoc::profile_server_url(server).map_err(|error| {
                AppError::operation(format!("invalid HedgeDoc `server_url`: {error}"))
            })
        })?;
    let property = profile
        .property
        .as_deref()
        .unwrap_or(crate::hedgedoc::DEFAULT_PROPERTY);
    let permissions = request
        .permissions
        .or(route.permissions.as_deref())
        .or(profile.permissions.as_deref());
    let guard = permission_guard(paths, permissions)?;
    let creates = profile.create_unbound == Some(true) && route.direction.pushes();
    let candidates = hedgedoc_candidates(
        paths,
        name,
        route,
        profile.query.as_deref(),
        (!creates).then_some(property),
        &guard,
    )?;
    // Validation requires a local_root and a pulling direction for imports.
    let import_root = (profile.import_history == Some(true) && route.direction.pulls())
        .then(|| {
            route
                .local_root
                .as_ref()
                .map(|root| root.to_string_lossy().replace('\\', "/"))
        })
        .flatten();
    let max_content_bytes = route.max_content_bytes.unwrap_or(16_777_216);
    let read_filter = guard.read_filter();
    let links = (profile.links == Some(vulcan_core::config::HedgeDocLinksConfig::Translate))
        .then_some(crate::hedgedoc::HedgeDocLinks {
            config,
            filter: Some(&read_filter),
            attachments: profile
                .attachments
                .unwrap_or(vulcan_core::config::HedgeDocAttachmentsConfig::Pull),
        });
    let client = crate::hedgedoc::HedgeDocClient::for_profile(
        &server_url,
        profile,
        Some(max_content_bytes),
    )?;
    for step in [
        (route.direction.pulls(), RouteStep::Pull),
        (route.direction.pushes(), RouteStep::Publish),
    ]
    .into_iter()
    .filter_map(|(runs, step)| runs.then_some(step))
    {
        hooks.route_step(name, "HedgeDoc", step, request.dry_run);
        report.steps.push(step);
    }
    let auto_commit =
        (!request.dry_run).then(|| AutoCommitPolicy::for_mutation(paths, request.no_commit));
    if let Some(message) = auto_commit.as_ref().and_then(AutoCommitPolicy::warning) {
        hooks.warning(&message);
    }
    let hedgedoc = crate::hedgedoc::run_route(
        paths,
        &client,
        &crate::hedgedoc::HedgeDocRouteRequest {
            route: name,
            server_url: &server_url,
            property,
            direction: match route.direction {
                IntegrationRouteDirectionConfig::Pull => crate::hedgedoc::HedgeDocDirection::Pull,
                IntegrationRouteDirectionConfig::Push => crate::hedgedoc::HedgeDocDirection::Push,
                IntegrationRouteDirectionConfig::Mirror => {
                    crate::hedgedoc::HedgeDocDirection::Mirror
                }
            },
            authority: match route.authority {
                IntegrationRouteAuthorityConfig::Local => crate::hedgedoc::HedgeDocAuthority::Local,
                IntegrationRouteAuthorityConfig::Remote => {
                    crate::hedgedoc::HedgeDocAuthority::Remote
                }
                IntegrationRouteAuthorityConfig::Review => {
                    crate::hedgedoc::HedgeDocAuthority::Review
                }
            },
            candidates: &candidates,
            max_notes: route.max_documents.unwrap_or(10_000),
            max_content_bytes: max_content_bytes as u64,
            max_changes: route.max_changes,
            import: import_root
                .as_deref()
                .map(|local_root| crate::hedgedoc::HedgeDocImport {
                    local_root,
                    tags: &profile.import_tags,
                }),
            links,
            create: creates.then(|| crate::hedgedoc::HedgeDocCreate {
                permission: Some(profile.create_permission.as_deref().unwrap_or("private")),
            }),
            managed_metadata: profile.remote_metadata
                == Some(vulcan_core::config::HedgeDocRemoteMetadataConfig::Managed),
            dry_run: request.dry_run,
        },
        &|path| guard.check_write_path(path).map_err(AppError::operation),
    )?;
    let changed = hedgedoc.changed_paths();
    if let Some(auto_commit) = auto_commit.filter(|_| !changed.is_empty()) {
        auto_commit
            .commit(
                paths,
                "pull-hedgedoc",
                &changed,
                request.permissions,
                request.verbosity,
            )
            .map_err(AppError::operation)?;
    }
    if hedgedoc.conflicts > 0 {
        report.stopped = Some(if hedgedoc.counterparts_written {
            format!(
                "HedgeDoc route stopped with {} conflict(s); new notes were imported or created, no bound note was written",
                hedgedoc.conflicts
            )
        } else {
            format!(
                "HedgeDoc route stopped with {} conflict(s); nothing was written",
                hedgedoc.conflicts
            )
        });
    } else if hedgedoc.unavailable > 0 {
        report.stopped = Some(format!(
            "{} bound HedgeDoc note(s) could not be read; the others were synced",
            hedgedoc.unavailable
        ));
    }
    report.hedgedoc = Some(hedgedoc);
    Ok(())
}

/// The vault notes a HedgeDoc route considers: the profile's query, or the
/// notes under `local_root` (the whole vault without one), as the
/// permission profile may read them; only those that set the binding
/// `property` when one is given.
fn hedgedoc_candidates(
    paths: &VaultPaths,
    name: &str,
    route: &IntegrationRouteConfig,
    query: Option<&str>,
    property: Option<&str>,
    guard: &ProfilePermissionGuard,
) -> Result<Vec<String>, AppError> {
    vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
        .map_err(AppError::operation)?;
    let root = route
        .local_root
        .as_deref()
        .and_then(Path::to_str)
        .map(|root| root.replace('\\', "/").trim_matches('/').to_string())
        .filter(|root| !root.is_empty() && root != ".");
    let default_query = {
        let mut predicates = Vec::new();
        if let Some(property) = property.filter(|property| {
            property
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        }) {
            predicates.push(format!("{property} != null"));
        }
        if let Some(root) = &root {
            predicates.push(format!(
                "file.path starts_with \"{}/\"",
                root.replace('"', "\\\"")
            ));
        }
        if predicates.is_empty() {
            "from notes".to_string()
        } else {
            format!("from notes where {}", predicates.join(" and "))
        }
    };
    let filter = guard.read_filter();
    let report = crate::export::execute_export_selection(
        paths,
        Some(query.unwrap_or(&default_query)),
        None,
        None,
        Some(&filter),
    )?;
    // Notes naming this route in `vulcan.bindings` are candidates whatever
    // the property query selects.
    let generic = vulcan_core::bindings::load_vault_bindings(paths, Some(&filter))
        .map_err(AppError::operation)?
        .into_iter()
        .filter(|note| note.bindings.iter().any(|binding| binding.route == name))
        .map(|note| note.path);
    Ok(report
        .notes
        .into_iter()
        .map(|note| note.document_path)
        .chain(generic)
        .filter(|path| {
            root.as_ref()
                .is_none_or(|root| path.starts_with(&format!("{root}/")))
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect())
}

/// The client a SilverBullet profile configures, with the token from the
/// environment variable it names.
pub fn silverbullet_profile_client(
    config: &VaultConfig,
    profile: &str,
) -> Result<HttpSpaceClient, AppError> {
    let noun = "SilverBullet profile";
    let profile_config = config
        .integrations
        .silverbullet
        .profiles
        .get(profile)
        .ok_or_else(|| AppError::operation(format!("unknown SilverBullet profile `{profile}`")))?;
    let space_url = required_profile_field(profile, noun, &profile_config.space_url, "space_url")?;
    let token_env = required_profile_field(profile, noun, &profile_config.token_env, "token_env")?;
    let token = std::env::var(&token_env)
        .ok()
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| {
            AppError::operation(format!(
                "SilverBullet token environment variable `{token_env}` is not set"
            ))
        })?;
    Ok(HttpSpaceClient::new(
        &space_url,
        token,
        SpaceClientOptions {
            timeout: Duration::from_secs(
                profile_config.timeout_seconds.unwrap_or(30).clamp(1, 300),
            ),
            max_retries: profile_config.max_retries.unwrap_or(3),
            ..SpaceClientOptions::default()
        },
    )?)
}

/// A folder route's pull (SilverBullet or Git wiki): planned first, then,
/// unless it is a dry run, over its change budget, or stopped at conflicts
/// under review, applied under the selected permission profile and
/// auto-committed.
fn run_folder_pull(
    paths: &VaultPaths,
    remote: &FolderRemote<'_>,
    name: &str,
    route: &IntegrationRouteConfig,
    request: RouteRunRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
) -> Result<SpacePullReport, AppError> {
    let local_root = route
        .local_root
        .as_deref()
        .and_then(Path::to_str)
        .ok_or_else(|| AppError::operation("a folder pull route requires `local_root`"))?
        .replace('\\', "/");
    let missing = match (route.missing_policy, route.missing_archive.as_deref()) {
        (IntegrationMissingPolicyConfig::Archive, Some(directory)) => {
            SpaceMissingPolicy::Archive(directory.to_string_lossy().replace('\\', "/"))
        }
        _ => SpaceMissingPolicy::Retain,
    };
    // A route that also pushes never pulls back its own archive.
    let mut excluded = route.excluded_documents.clone();
    if route.direction.pushes() {
        excluded.extend(remote.remote_archive.clone());
    }
    let pull_request = SpacePullRequest {
        route: name,
        space_url: remote.binding,
        remote_root: remote.remote_root,
        local_root: &local_root,
        excluded: &excluded,
        authority: if route.authority == IntegrationRouteAuthorityConfig::Remote {
            SpacePullAuthority::Remote
        } else {
            SpacePullAuthority::Review
        },
        missing,
        apply_remote_moves: route.apply_remote_moves,
        conflict_markers: request.conflict_markers,
        link_transforms: !route.direction.pushes(),
        max_files: route.max_documents.unwrap_or(10_000),
        max_content_bytes: route.max_content_bytes.unwrap_or(268_435_456) as u64,
        dry_run: true,
    };
    let plan = pull_space(paths, remote.space, &pull_request, &|_| Ok(()))?;
    check_removals(
        "pull",
        plan.archived,
        Some(route_removal_limit(route)),
        request.dry_run,
        hooks,
    )?;
    if request.dry_run {
        return Ok(plan);
    }
    if let Some(error) = work_budget_error("pull", plan.changes(), route.max_changes) {
        return Err(error);
    }
    if plan.conflicts > 0 && pull_request.authority == SpacePullAuthority::Review {
        return Ok(plan);
    }
    let guard = permission_guard(paths, request.permissions)?;
    let auto_commit = AutoCommitPolicy::for_mutation(paths, request.no_commit);
    if let Some(message) = auto_commit.warning() {
        hooks.warning(&message);
    }
    let report = pull_space(
        paths,
        remote.space,
        &SpacePullRequest {
            dry_run: false,
            ..pull_request
        },
        &|path| guard.check_write_path(path).map_err(AppError::operation),
    )?;
    let changed = report.changed_paths();
    if report.applied && !changed.is_empty() {
        auto_commit
            .commit(
                paths,
                match remote.space.kind() {
                    SpaceKind::SilverBullet => "pull-silverbullet",
                    SpaceKind::GitWiki => "pull-gitwiki",
                },
                &changed,
                request.permissions,
                request.verbosity,
            )
            .map_err(AppError::operation)?;
    }
    Ok(report)
}

/// The folder a profile's push routes archive into:
/// `<remote_root>/_archive` unless `remote_archive` names another, or is
/// empty to leave removed pages in place.
fn folder_remote_archive(remote_root: Option<&str>, configured: Option<&str>) -> Option<String> {
    match configured.map(|archive| archive.trim_matches('/')) {
        Some("") => None,
        Some(archive) => Some(archive.to_string()),
        None => Some(
            remote_root
                .map(|root| root.trim_matches('/'))
                .filter(|root| !root.is_empty())
                .map_or_else(|| "_archive".to_string(), |root| format!("{root}/_archive")),
        ),
    }
}

/// A folder route's remote and what its profile chooses.
struct FolderRemote<'a> {
    space: &'a dyn SpaceApi,
    /// The identity route state is bound to.
    binding: &'a str,
    remote_root: Option<&'a str>,
    query: Option<&'a str>,
    permissions: Option<&'a str>,
    remote_archive: Option<String>,
}

/// The client behind a folder route, opened once per run.
enum FolderClient {
    SilverBullet(HttpSpaceClient),
    GitWiki {
        clone: GitWikiClone,
        push: bool,
        message: String,
        /// Held from before the fetch until the run is done, dry runs
        /// included, so two runs never fetch, rebase, or commit in the same
        /// clone at once.
        _lock: crate::state_lock::StateLock,
    },
}

impl FolderClient {
    /// The client for a SilverBullet or Git wiki route; a Git wiki's clone is
    /// fetched and rebased first. `None` for Outline routes.
    fn open(
        paths: &VaultPaths,
        config: &VaultConfig,
        name: &str,
        route: &IntegrationRouteConfig,
    ) -> Result<Option<Self>, AppError> {
        Ok(match route.connector {
            IntegrationConnectorConfig::Outline
            | IntegrationConnectorConfig::Webcal
            | IntegrationConnectorConfig::Caldav
            | IntegrationConnectorConfig::Carddav
            | IntegrationConnectorConfig::HedgeDoc
            | IntegrationConnectorConfig::RpgEngine => None,
            IntegrationConnectorConfig::SilverBullet => Some(Self::SilverBullet(
                silverbullet_profile_client(config, &route.profile)?,
            )),
            IntegrationConnectorConfig::GitWiki => {
                let profile = config
                    .integrations
                    .gitwiki
                    .profiles
                    .get(&route.profile)
                    .ok_or_else(|| {
                        AppError::operation(format!(
                            "Git wiki profile `{}` does not exist",
                            route.profile
                        ))
                    })?;
                let repository = profile.repository.as_deref().ok_or_else(|| {
                    AppError::operation("Git wiki route profile requires `repository`")
                })?;
                let clone =
                    GitWikiClone::for_route(paths, name, repository, profile.branch.as_deref())?
                        .with_page_names(profile.page_names.unwrap_or_default());
                let lock = clone.lock()?;
                clone.prepare()?;
                Some(Self::GitWiki {
                    _lock: lock,
                    clone,
                    push: profile.push.unwrap_or(true),
                    message: profile
                        .commit_message
                        .clone()
                        .unwrap_or_else(|| format!("Update from Vulcan route {name}")),
                })
            }
        })
    }

    fn remote<'a>(
        &'a self,
        config: &'a VaultConfig,
        route: &'a IntegrationRouteConfig,
    ) -> FolderRemote<'a> {
        match self {
            Self::SilverBullet(client) => {
                let profile = &config.integrations.silverbullet.profiles[&route.profile];
                folder_remote(
                    client,
                    client.space_url(),
                    profile.remote_root.as_deref(),
                    profile.query.as_deref(),
                    profile.permissions.as_deref(),
                    profile.remote_archive.as_deref(),
                )
            }
            Self::GitWiki { clone, .. } => {
                let profile = &config.integrations.gitwiki.profiles[&route.profile];
                folder_remote(
                    clone,
                    clone.binding(),
                    profile.remote_root.as_deref(),
                    profile.query.as_deref(),
                    profile.permissions.as_deref(),
                    profile.remote_archive.as_deref(),
                )
            }
        }
    }
}

fn folder_remote<'a>(
    space: &'a dyn SpaceApi,
    binding: &'a str,
    remote_root: Option<&'a str>,
    query: Option<&'a str>,
    permissions: Option<&'a str>,
    remote_archive: Option<&'a str>,
) -> FolderRemote<'a> {
    let remote_root = remote_root
        .map(|root| root.trim_matches('/'))
        .filter(|root| !root.is_empty());
    FolderRemote {
        space,
        binding,
        remote_root,
        query,
        permissions,
        remote_archive: folder_remote_archive(remote_root, remote_archive),
    }
}

/// A folder route's push: notes selected and gated as the route's
/// audience, planned first, then, unless it is a dry run or over its change
/// budget, written under preconditions. Pages edited remotely are reported
/// as conflicts and left alone.
fn run_folder_push(
    paths: &VaultPaths,
    remote: &FolderRemote<'_>,
    name: &str,
    route: &IntegrationRouteConfig,
    request: RouteRunRequest<'_>,
    hooks: &mut dyn OutlineRunHooks,
) -> Result<SpacePushReport, AppError> {
    let local_root = route
        .local_root
        .as_deref()
        .and_then(Path::to_str)
        .ok_or_else(|| AppError::operation("a folder push route requires `local_root`"))?
        .replace('\\', "/");
    let mirror = route.direction == IntegrationRouteDirectionConfig::Mirror;
    let collect = |dry_run: bool| {
        collect_push_sources(
            paths,
            &PushSelection {
                route: name,
                space_url: remote.binding,
                local_root: &local_root,
                query: remote.query,
                bound_permissions: route.permissions.as_deref().or(remote.permissions),
                selected_permissions: request.permissions,
                all_files: mirror,
                // Mirror pages must come back as written, and Git wikis
                // resolve links by title, so only SilverBullet push routes
                // pin links to space paths.
                space_links: (!mirror && remote.space.kind() == SpaceKind::SilverBullet).then_some(
                    SpaceLinks {
                        remote_root: remote.remote_root,
                    },
                ),
                dry_run,
            },
        )
    };
    let push_request = SpacePushRequest {
        route: name,
        space_url: remote.binding,
        remote_root: remote.remote_root,
        local_root: &local_root,
        remote_archive: remote.remote_archive.as_deref(),
        overwrite_conflicts: false,
        max_files: route.max_documents.unwrap_or(10_000),
        max_content_bytes: route.max_content_bytes.unwrap_or(268_435_456) as u64,
        require_round_trip: mirror,
        dry_run: true,
    };
    let plan = push_space(paths, remote.space, &push_request, collect(true)?)?;
    check_removals(
        "publication",
        plan.archived,
        Some(route_removal_limit(route)),
        request.dry_run,
        hooks,
    )?;
    if request.dry_run {
        return Ok(plan);
    }
    if let Some(error) = work_budget_error("publication", plan.changes(), route.max_changes) {
        return Err(error);
    }
    push_space(
        paths,
        remote.space,
        &SpacePushRequest {
            dry_run: false,
            ..push_request
        },
        collect(false)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_removal_guard_warns_on_dry_runs_and_refuses_live_ones() {
        #[derive(Default)]
        struct Warnings(Vec<String>);
        impl OutlineRunHooks for Warnings {
            fn warning(&mut self, message: &str) {
                self.0.push(message.to_string());
            }
        }
        let mut hooks = Warnings::default();
        check_removals("pull", 3, Some(3), false, &mut hooks).unwrap();
        check_removals("pull", 99, None, false, &mut hooks).unwrap();
        check_removals("pull", 4, Some(3), true, &mut hooks).unwrap();
        assert_eq!(hooks.0.len(), 1);
        assert!(hooks.0[0].contains("a live run would stop here"));
        let refused = check_removals("pull", 1, Some(0), false, &mut hooks).unwrap_err();
        assert_eq!(refused.code(), Some("removal_limit_exceeded"));
        assert!(refused.message().contains("`max_removals = 0`"));

        let mut route = IntegrationRouteConfig::default();
        assert_eq!(route_removal_limit(&route), DEFAULT_MAX_REMOVALS);
        route.max_removals = Some(0);
        assert_eq!(route_removal_limit(&route), 0);
    }

    #[test]
    fn route_messages_lose_secrets_signed_urls_and_length() {
        let secrets = vec!["ol_api_SECRET123".to_string()];
        let message = sanitize_route_message(
            "Outline API returned 401 for token ol_api_SECRET123 with Authorization: Bearer abc.def at https://outline.example/api/attachments.redirect?id=1&signature=xyz now",
            &secrets,
        );
        assert!(!message.contains("SECRET123"), "{message}");
        assert!(!message.contains("abc.def"), "{message}");
        assert!(!message.contains("signature=xyz"), "{message}");
        assert!(message.contains("Bearer [redacted] at"), "{message}");
        assert!(
            message.contains("https://outline.example/api/attachments.redirect?[redacted] now"),
            "{message}"
        );

        let long = sanitize_route_message(&"remote body ".repeat(200), &[]);
        assert_eq!(long.chars().count(), MAX_ROUTE_MESSAGE_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn work_budgets_refuse_only_runs_over_the_limit() {
        assert!(work_budget_error("pull", 50, None).is_none());
        assert!(work_budget_error("pull", 5, Some(5)).is_none());
        let error = work_budget_error("publication", 6, Some(5)).expect("over budget");
        assert_eq!(error.code(), Some("work_budget_exceeded"));
        assert!(error.message().contains("would make 6 changes"));
    }
}
