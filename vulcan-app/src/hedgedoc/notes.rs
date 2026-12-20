//! Single-note HedgeDoc workflows: create a HedgeDoc note from an unbound
//! vault note and bind it, and find the HedgeDoc note a vault note is bound
//! to.

use super::state::{load_state, save_state, RouteState};
use super::{HedgeDocApi, HedgeDocClient, DEFAULT_PROPERTY};
use crate::AppError;
use hedgesync_core::note_ref::{split_frontmatter, NoteRef};
use serde::Serialize;
use std::path::Path;
use vulcan_core::config::{
    HedgeDocAttachmentsConfig, HedgeDocLinksConfig, HedgeDocProfileConfig,
    HedgeDocRemoteMetadataConfig, IntegrationConnectorConfig, VaultConfig,
};
use vulcan_core::paths::secure_read;
use vulcan_core::permissions::PermissionGuard;
use vulcan_core::VaultPaths;

/// The HedgeDoc profile (and route, when one was named) a single-note
/// command works with.
#[derive(Debug)]
pub struct HedgeDocTarget<'a> {
    /// The vault's configuration, for link translation.
    pub config: &'a VaultConfig,
    pub route: Option<&'a str>,
    pub profile_name: &'a str,
    pub profile: &'a HedgeDocProfileConfig,
    /// Normalized.
    pub server_url: String,
    pub property: &'a str,
    pub permissions: Option<&'a str>,
}

/// Picks the profile: the named route's, the named profile, or the only
/// HedgeDoc profile.
///
/// # Errors
///
/// When the route is missing or not a HedgeDoc route, the profile is
/// missing, several profiles exist and none was named, or the profile's
/// `server_url` is unset or invalid.
pub fn resolve_target<'a>(
    config: &'a VaultConfig,
    route: Option<&'a str>,
    profile: Option<&'a str>,
) -> Result<HedgeDocTarget<'a>, AppError> {
    let profiles = &config.integrations.hedgedoc.profiles;
    let (route, route_config) = match route {
        Some(name) => {
            let route = config
                .integrations
                .routes
                .get(name)
                .filter(|route| route.connector == IntegrationConnectorConfig::HedgeDoc)
                .ok_or_else(|| {
                    AppError::operation(format!("`{name}` is not a HedgeDoc integration route"))
                })?;
            (Some(name), Some(route))
        }
        None => (None, None),
    };
    let profile_name = match (route_config, profile) {
        (Some(route), _) => route.profile.as_str(),
        (None, Some(profile)) => profile,
        (None, None) => {
            let mut names = profiles.keys();
            match (names.next(), names.next()) {
                (Some(only), None) => only.as_str(),
                (None, _) => {
                    return Err(AppError::operation(
                        "no HedgeDoc profile is configured under [integrations.hedgedoc.profiles]",
                    ))
                }
                _ => {
                    return Err(AppError::operation(
                        "several HedgeDoc profiles are configured; name one with --profile or a route with --route",
                    ))
                }
            }
        }
    };
    let profile = profiles.get(profile_name).ok_or_else(|| {
        AppError::operation(format!("HedgeDoc profile `{profile_name}` does not exist"))
    })?;
    let server_url = profile
        .server_url
        .as_deref()
        .ok_or_else(|| {
            AppError::operation(format!(
                "HedgeDoc profile `{profile_name}` has no `server_url`"
            ))
        })
        .and_then(|server| {
            super::profile_server_url(server).map_err(|error| {
                AppError::operation(format!("invalid HedgeDoc `server_url`: {error}"))
            })
        })?;
    Ok(HedgeDocTarget {
        config,
        route,
        profile_name,
        profile,
        server_url,
        property: profile.property.as_deref().unwrap_or(DEFAULT_PROPERTY),
        permissions: route_config
            .and_then(|route| route.permissions.as_deref())
            .or(profile.permissions.as_deref()),
    })
}

/// A vault note and the HedgeDoc note it is bound to.
#[derive(Debug, Clone, Serialize)]
pub struct HedgeDocNoteLink {
    pub path: String,
    pub property: String,
    pub server_url: String,
    pub note_id: String,
    pub note_url: String,
}

/// The vault path of the note `identifier` names (a path, file name, or
/// alias) among the notes `guard` may read, refreshing the index first so a
/// vault never scanned, or a note added since, resolves.
pub(crate) fn resolve_note(
    paths: &VaultPaths,
    guard: &dyn PermissionGuard,
    identifier: &str,
) -> Result<String, AppError> {
    vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
        .map_err(AppError::operation)?;
    vulcan_core::graph::resolve_note_reference_with_guard(paths, identifier, guard)
        .map(|note| note.path)
        .map_err(AppError::operation)
}

fn read_note(
    paths: &VaultPaths,
    guard: &dyn PermissionGuard,
    note: &str,
) -> Result<String, AppError> {
    guard.check_read_path(note).map_err(AppError::operation)?;
    let bytes = secure_read(paths.vault_root(), Path::new(note))
        .map_err(|error| AppError::operation(format!("cannot read `{note}`: {error}")))?;
    String::from_utf8(bytes).map_err(|_| AppError::operation(format!("`{note}` is not UTF-8")))
}

/// The HedgeDoc note `note` is bound to, read with the target's property and
/// default server.
///
/// # Errors
///
/// When the note cannot be read, is not readable under the permissions, or
/// has no (or a malformed) binding.
pub fn note_link(
    paths: &VaultPaths,
    target: &HedgeDocTarget<'_>,
    permissions: Option<&str>,
    note: &str,
) -> Result<HedgeDocNoteLink, AppError> {
    let guard =
        crate::integrations::run::permission_guard(paths, permissions.or(target.permissions))?;
    let path = resolve_note(paths, &guard, note)?;
    let note = path.as_str();
    let markdown = read_note(paths, &guard, note)?;
    let bound =
        super::read_route_binding(&markdown, target.property, target.route, &target.server_url)
            .map_err(|problem| {
                AppError::operation(format!(
                    "`{note}` has a malformed HedgeDoc binding: {problem}"
                ))
            })?
            .ok_or_else(|| {
                AppError::operation_with_code(
                    "not_bound",
                    format!("`{note}` has no `{}` binding", target.property),
                )
            })?;
    Ok(HedgeDocNoteLink {
        path: note.to_string(),
        property: target.property.to_string(),
        note_url: bound.url(),
        server_url: bound.server_url,
        note_id: bound.note_id,
    })
}

/// What `hedgedoc create` should make.
pub struct CreateNoteRequest<'a> {
    pub note: &'a str,
    /// HedgeDoc's FreeURL: a name of the caller's choosing.
    pub alias: Option<&'a str>,
    /// A HedgeDoc permission, such as `limited` (needs a signed-in session).
    pub permission: Option<&'a str>,
    /// Vulcan permission profile, overriding the route's and profile's.
    pub permissions: Option<&'a str>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateNoteReport {
    pub path: String,
    pub server_url: String,
    pub property: String,
    /// The new HedgeDoc note; `None` on a dry run.
    pub note_url: Option<String>,
    /// The route whose state now records the note as in sync.
    pub route: Option<String>,
    pub dry_run: bool,
    /// The files written (the bound note), for auto-commit.
    pub changed_paths: Vec<String>,
    /// Links HedgeDoc cannot follow, shown there as their labels (with
    /// `links = "translate"`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Images uploaded for the note (or, in a dry run, to be), under
    /// `attachments = "both"`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transfers: Vec<super::HedgeDocTransfer>,
}

/// Resolves and reads the note `create` publishes, refusing a bound one;
/// returns its vault path and contents.
fn unbound_note(
    paths: &VaultPaths,
    target: &HedgeDocTarget<'_>,
    request: &CreateNoteRequest<'_>,
    permissions: Option<&str>,
) -> Result<(String, String), AppError> {
    if let Some(permission) = request.permission {
        if !hedgesync_core::session::PERMISSIONS.contains(&permission) {
            return Err(AppError::operation(format!(
                "`{permission}` is not a HedgeDoc permission (one of {})",
                hedgesync_core::session::PERMISSIONS.join(", ")
            )));
        }
    }
    let guard = crate::integrations::run::permission_guard(paths, permissions)?;
    let note = resolve_note(paths, &guard, request.note)?;
    let markdown = read_note(paths, &guard, &note)?;
    guard.check_write_path(&note).map_err(AppError::operation)?;
    if let Some(bound) =
        super::read_route_binding(&markdown, target.property, target.route, &target.server_url)
            .map_err(|problem| {
                AppError::operation(format!(
                    "`{note}` has a malformed HedgeDoc binding: {problem}"
                ))
            })?
    {
        return Err(AppError::operation_with_code(
            "already_bound",
            format!("`{note}` is already bound to {}", bound.url()),
        ));
    }
    Ok((note, markdown))
}

/// The route's state, which must belong to the target's server.
fn route_state(
    paths: &VaultPaths,
    target: &HedgeDocTarget<'_>,
) -> Result<Option<RouteState>, AppError> {
    let Some(route) = target.route else {
        return Ok(None);
    };
    let state = load_state(paths, route)?.unwrap_or_else(|| RouteState::new(&target.server_url));
    if state.server_url != target.server_url {
        return Err(AppError::operation_with_code(
            "route_state_invalid",
            format!(
                "route `{route}`'s state belongs to {}, not {}; nothing was changed",
                state.server_url, target.server_url
            ),
        ));
    }
    Ok(Some(state))
}

/// A note's body as the profile's routes write it to HedgeDoc.
struct RemoteForm {
    /// With `links = "translate"`: both forms and their spans.
    rendering: Option<hedgesync_core::translate::Rendering>,
    /// Links HedgeDoc cannot follow.
    warnings: Vec<String>,
    /// With `remote_metadata = "managed"`: the generated block's contents.
    managed: Option<super::metadata::ManagedMetadata>,
    /// The whole text for HedgeDoc.
    text: String,
    /// With `attachments`: the uploads the route knows, this note's
    /// included.
    attachments: std::collections::BTreeMap<String, super::attachments::AttachmentRecord>,
    transfers: Vec<super::HedgeDocTransfer>,
}

/// Renders `body` (of the note `note`, whose file begins with `head`) as
/// the target profile's routes would write it, uploading its images first
/// under `attachments = "both"` unless this is a `dry_run`.
#[allow(clippy::too_many_arguments)]
fn remote_form(
    paths: &VaultPaths,
    target: &HedgeDocTarget<'_>,
    client: &HedgeDocClient,
    permissions: Option<&str>,
    note: &str,
    head: &str,
    body: &str,
    dry_run: bool,
) -> Result<RemoteForm, AppError> {
    let mut warnings = Vec::new();
    let mut attachments = std::collections::BTreeMap::new();
    let mut transfers = Vec::new();
    let rendering = if target.profile.links == Some(HedgeDocLinksConfig::Translate) {
        let guard = crate::integrations::run::permission_guard(paths, permissions)?;
        let mut links = super::links::LinkContext::new(
            paths,
            target.config,
            Some(&guard.read_filter()),
            target.property,
            target.route.unwrap_or_default(),
            &target.server_url,
            client.header_style()?,
        )?;
        if target.profile.attachments == Some(HedgeDocAttachmentsConfig::Both) {
            let records = match target.route {
                Some(route) => super::state::load_state(paths, route)?
                    .map_or_default(|state| state.attachments),
                None => std::collections::BTreeMap::new(),
            };
            links.set_attachments(super::attachments::Attachments::new(
                super::attachments::Mode::Both,
                &target.server_url,
                &target.config.attachment_folder,
                paths,
                records,
            ));
            links.upload_embeds(client, note, head, body, dry_run);
        }
        let (rendering, found) = links.render(note, head, body);
        warnings = found;
        if let Some(known) = links.attachments() {
            attachments = known.records();
            transfers = known.transfers();
        }
        Some(rendering)
    } else {
        None
    };
    let remote_body = rendering
        .as_ref()
        .map_or(body, |rendering| rendering.remote());
    let managed = (target.profile.remote_metadata == Some(HedgeDocRemoteMetadataConfig::Managed))
        .then(|| super::metadata::ManagedMetadata {
            tags: super::metadata::vault_tags(head),
            title: super::metadata::title_for(note, body),
            keys: serde_json::Map::new(),
        });
    let block = managed.as_ref().map_or_else(String::new, |managed| {
        super::metadata::render(managed.title.as_deref(), &managed.tags, &managed.keys)
    });
    let text = format!("{block}{remote_body}");
    Ok(RemoteForm {
        rendering,
        warnings,
        managed,
        text,
        attachments,
        transfers,
    })
}

/// Creates a HedgeDoc note holding `note`'s body and binds the vault note
/// to it with the full-URL form. The body goes to HedgeDoc as the profile's
/// routes would write it: links rendered under `links = "translate"`, a
/// generated metadata block first under `remote_metadata = "managed"`, and
/// the profile's `create_permission` unless `permission` is given. With a
/// route, the route's state records the pair as in sync, so the route's
/// next run has nothing to do for it.
///
/// # Errors
///
/// When the note is already bound, cannot be read or written under the
/// permissions, the route is running, or HedgeDoc refuses. When the binding
/// cannot be written after HedgeDoc created the note, the error names the
/// new note's URL.
pub fn create_note(
    paths: &VaultPaths,
    target: &HedgeDocTarget<'_>,
    request: &CreateNoteRequest<'_>,
) -> Result<CreateNoteReport, AppError> {
    let permissions = request.permissions.or(target.permissions);
    let (path, markdown) = unbound_note(paths, target, request, permissions)?;
    let note = path.as_str();
    let (_, body) = split_frontmatter(&markdown);
    let head = &markdown[..markdown.len() - body.len()];
    let mut report = CreateNoteReport {
        path: note.to_string(),
        server_url: target.server_url.clone(),
        property: target.property.to_string(),
        note_url: None,
        route: target.route.map(str::to_string),
        dry_run: request.dry_run,
        changed_paths: Vec::new(),
        warnings: Vec::new(),
        transfers: Vec::new(),
    };
    // Plan the binding before HedgeDoc has the note, so a note the property
    // write cannot handle fails here and leaves no orphaned HedgeDoc note.
    let placeholder = serde_json::Value::String(format!("{}/", target.server_url));
    crate::refactor::update_note_property(
        paths,
        note,
        target.property,
        &move |_| Some(placeholder.clone()),
        true,
        permissions,
    )?;
    let client = HedgeDocClient::for_profile(&target.server_url, target.profile, None)?;
    let mut form = remote_form(
        paths,
        target,
        &client,
        permissions,
        note,
        head,
        body,
        request.dry_run,
    )?;
    report.warnings = std::mem::take(&mut form.warnings);
    report.transfers = std::mem::take(&mut form.transfers);
    let permission = request
        .permission
        .or(target.profile.create_permission.as_deref());
    if request.dry_run {
        return Ok(report);
    }
    // Hold the route's lock from before HedgeDoc has the note until its
    // state records it, so a run never sees half of the pair.
    let _lock = target
        .route
        .map(|route| crate::integrations::lock_route(paths, route))
        .transpose()?;
    let state = route_state(paths, target)?;
    let note_id = client
        .create(&form.text, request.alias, permission)
        .map_err(|error| match (request.alias, error.code()) {
            (Some(alias), Some("remote_forbidden")) => crate::remote_error::RemoteErrorKind::Forbidden.error(format!(
                "{} (creating a note named `{alias}` needs a server with FreeURL enabled, and signing in unless it allows anonymous notes)",
                error.message()
            )),
            _ => error,
        })?;
    let url = NoteRef {
        server_url: target.server_url.clone(),
        note_id: note_id.clone(),
    }
    .url();
    let orphaned = |error: AppError| {
        AppError::operation(format!(
            "HedgeDoc created {url}, but binding `{}` to it failed: {}; bind it by hand with `{}: {url}`",
            note,
            error.message(),
            target.property
        ))
    };
    let identity = client.identity(&note_id).map_err(orphaned)?;
    let value = serde_json::Value::String(url.clone());
    let written = crate::refactor::update_note_property(
        paths,
        note,
        target.property,
        &move |_| Some(value.clone()),
        false,
        permissions,
    )
    .map_err(orphaned)?;
    report.changed_paths = written.files.iter().map(|file| file.path.clone()).collect();
    if let (Some(route), Some(state)) = (target.route, state) {
        record_created(paths, route, state, note, body, &url, identity, form).map_err(orphaned)?;
    }
    report.note_url = Some(url);
    Ok(report)
}

/// Records a note `create_note` published as in sync in its route's state.
#[allow(clippy::too_many_arguments)]
fn record_created(
    paths: &VaultPaths,
    route: &str,
    mut state: RouteState,
    note: &str,
    body: &str,
    url: &str,
    identity: super::RemoteIdentity,
    form: RemoteForm,
) -> Result<(), AppError> {
    let (remote, spans) = match &form.rendering {
        Some(rendering) => (rendering.remote().to_string(), rendering.spans().to_vec()),
        None => (body.to_string(), Vec::new()),
    };
    let agreed = super::Agreed {
        base: body.to_string(),
        remote,
        spans,
        metadata: form.managed,
    };
    let mapping = super::record_mapping(paths, route, note.to_string(), identity, agreed)?;
    state.notes.insert(url.to_string(), mapping);
    state.attachments.extend(form.attachments);
    save_state(paths, route, &state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hedgesync_testserver::TestServer;

    fn config(url: &str, routes: bool) -> VaultConfig {
        let mut config = VaultConfig::default();
        config.integrations.hedgedoc.profiles.insert(
            "pad".into(),
            HedgeDocProfileConfig {
                server_url: Some(url.to_string()),
                cookie_store: Some(false),
                ..Default::default()
            },
        );
        if routes {
            let route: vulcan_core::config::IntegrationRouteConfig = toml::from_str(
                "connector = \"hedgedoc\"\nprofile = \"pad\"\ndirection = \"mirror\"\nauthority = \"review\"\n",
            )
            .unwrap();
            config.integrations.routes.insert("pad".into(), route);
        }
        config
    }

    #[test]
    fn created_notes_are_bound_and_recorded_in_sync() {
        let server = TestServer::start_with(hedgesync_testserver::Config {
            free_url: true,
            allow_anonymous: true,
        });
        let url = super::super::profile_server_url(server.url()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(
            dir.path().join("Plan.md"),
            "---\ntitle: Plan\n---\n# Plan\n",
        )
        .unwrap();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let config = config(&url, true);
        let target = resolve_target(&config, Some("pad"), None).unwrap();
        let request = |dry_run| CreateNoteRequest {
            note: "Plan.md",
            alias: Some("plan"),
            permission: None,
            permissions: None,
            dry_run,
        };

        // A binding that cannot be written (frontmatter that is no mapping)
        // fails before HedgeDoc has a note.
        std::fs::write(dir.path().join("List.md"), "---\n- a\n---\nbody\n").unwrap();
        let error = create_note(
            &paths,
            &target,
            &CreateNoteRequest {
                note: "List.md",
                ..request(false)
            },
        )
        .unwrap_err();
        assert_eq!(server.note_count(), 0, "{error}");
        // A vault never scanned resolves its notes.
        std::fs::remove_file(paths.cache_db()).unwrap();

        let planned = create_note(&paths, &target, &request(true)).unwrap();
        assert_eq!(planned.note_url, None);
        assert_eq!(server.note_count(), 0);

        let created = create_note(&paths, &target, &request(false)).unwrap();
        assert_eq!(
            created.note_url.as_deref(),
            Some(format!("{url}/plan").as_str())
        );
        assert_eq!(server.text("plan").unwrap(), "# Plan\n", "only the body");
        let text = std::fs::read_to_string(dir.path().join("Plan.md")).unwrap();
        assert_eq!(
            text,
            format!("---\ntitle: Plan\nhedgedoc: {url}/plan\n---\n# Plan\n")
        );
        assert_eq!(created.changed_paths, ["Plan.md"]);
        assert_eq!(super::super::bound_note_count(&paths, "pad").unwrap(), 1);

        let link = note_link(&paths, &target, None, "Plan").unwrap();
        assert_eq!(link.path, "Plan.md");
        assert_eq!(link.note_url, format!("{url}/plan"));

        // A bound note is not created twice.
        let again = create_note(&paths, &target, &request(false)).unwrap_err();
        assert_eq!(again.code(), Some("already_bound"));
        assert_eq!(server.note_count(), 1);

        // The route's next run finds the pair in sync.
        let client = HedgeDocClient::for_profile(&url, target.profile, None).unwrap();
        let report = super::super::run_route(
            &paths,
            &client,
            &super::super::HedgeDocRouteRequest {
                route: "pad",
                server_url: &url,
                property: "hedgedoc",
                direction: super::super::HedgeDocDirection::Mirror,
                authority: super::super::HedgeDocAuthority::Review,
                candidates: &["Plan.md".to_string()],
                max_notes: 10,
                max_content_bytes: 1_000_000,
                max_changes: None,
                import: None,
                links: None,
                create: None,
                managed_metadata: false,
                dry_run: false,
            },
            &|_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            report.actions[0].kind,
            super::super::HedgeDocActionKind::Unchanged
        );
    }

    #[test]
    fn targets_need_an_unambiguous_profile_and_unbound_notes_have_no_link() {
        let mut config = config("https://md.example", false);
        assert_eq!(
            resolve_target(&config, None, None).unwrap().profile_name,
            "pad"
        );
        assert!(resolve_target(&config, Some("pad"), None).is_err());
        config
            .integrations
            .hedgedoc
            .profiles
            .insert("other".into(), HedgeDocProfileConfig::default());
        assert!(resolve_target(&config, None, None)
            .unwrap_err()
            .to_string()
            .contains("several"));
        assert!(resolve_target(&config, None, Some("other"))
            .unwrap_err()
            .to_string()
            .contains("server_url"));

        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(dir.path().join("Loose.md"), "loose\n").unwrap();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let target = resolve_target(&config, None, Some("pad")).unwrap();
        assert_eq!(
            note_link(&paths, &target, None, "Loose.md")
                .unwrap_err()
                .code(),
            Some("not_bound")
        );
        // Without FreeURL a named note is refused, with the reason.
        let server = TestServer::start();
        let config = super::tests::config(
            &super::super::profile_server_url(server.url()).unwrap(),
            false,
        );
        let target = resolve_target(&config, None, None).unwrap();
        let refused = create_note(
            &paths,
            &target,
            &CreateNoteRequest {
                note: "Loose.md",
                alias: Some("loose"),
                permission: None,
                permissions: None,
                dry_run: false,
            },
        )
        .unwrap_err();
        assert_eq!(refused.code(), Some("remote_forbidden"));
        assert!(refused.to_string().contains("FreeURL"), "{refused}");
        assert_eq!(server.note_count(), 0);
        let bad = create_note(
            &paths,
            &target,
            &CreateNoteRequest {
                note: "Loose.md",
                alias: None,
                permission: Some("everyone"),
                permissions: None,
                dry_run: true,
            },
        )
        .unwrap_err();
        assert!(bad.to_string().contains("not a HedgeDoc permission"));
    }

    #[test]
    fn created_notes_follow_the_profiles_translation_and_metadata() {
        let server = TestServer::start_with(hedgesync_testserver::Config {
            free_url: false,
            allow_anonymous: true,
        });
        server.add_note("notes", "# Notes\n");
        let url = super::super::profile_server_url(server.url()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(
            dir.path().join("Notes.md"),
            format!("---\nhedgedoc: {url}/notes\n---\n# Notes\n"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("Plan.md"),
            "---\ntags: [x]\n---\nSee [[Notes]] and [[Missing]].\n",
        )
        .unwrap();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let mut config = config(&url, true);
        let profile = config
            .integrations
            .hedgedoc
            .profiles
            .get_mut("pad")
            .unwrap();
        profile.links = Some(HedgeDocLinksConfig::Translate);
        profile.remote_metadata = Some(HedgeDocRemoteMetadataConfig::Managed);
        let target = resolve_target(&config, Some("pad"), None).unwrap();
        let report = create_note(
            &paths,
            &target,
            &CreateNoteRequest {
                note: "Plan.md",
                alias: None,
                permission: None,
                permissions: None,
                dry_run: false,
            },
        )
        .unwrap();
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("[[Missing]]")),
            "{:?}",
            report.warnings
        );
        let note_url = report.note_url.unwrap();
        let client = HedgeDocClient::for_profile(&url, target.profile, None).unwrap();
        assert_eq!(
            client
                .download(note_url.rsplit('/').next().unwrap())
                .unwrap(),
            format!("---\ntitle: Plan\ntags:\n  - x\n---\nSee [Notes]({url}/notes) and Missing.\n")
        );

        // The route's next run finds the pair in sync.
        let candidates = ["Notes.md".to_string(), "Plan.md".to_string()];
        let report = super::super::run_route(
            &paths,
            &client,
            &super::super::HedgeDocRouteRequest {
                route: "pad",
                server_url: &url,
                property: "hedgedoc",
                direction: super::super::HedgeDocDirection::Mirror,
                authority: super::super::HedgeDocAuthority::Review,
                candidates: &candidates,
                max_notes: 10,
                max_content_bytes: 1_000_000,
                max_changes: None,
                import: None,
                links: Some(super::super::HedgeDocLinks {
                    config: &config,
                    filter: None,
                    attachments: vulcan_core::config::HedgeDocAttachmentsConfig::Pull,
                }),
                create: None,
                managed_metadata: true,
                dry_run: false,
            },
            &|_| Ok(()),
        )
        .unwrap();
        let plan = report
            .actions
            .iter()
            .find(|action| action.path == "Plan.md")
            .unwrap();
        assert_eq!(
            plan.kind,
            super::super::HedgeDocActionKind::Unchanged,
            "{:?}",
            report.actions
        );
    }
}
