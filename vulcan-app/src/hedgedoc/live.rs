//! Live HedgeDoc sessions: the HedgeDoc side of `integrations::live`.
//!
//! [`HedgeDocDocument`] is a bound note held open over HedgeDoc's realtime
//! connection. A dropped connection reconnects and catches up (inside
//! `hedgesync-core`); a session that cannot (the note deleted, permission
//! revoked) stops with the error. Only the body is synced: frontmatter
//! stays local. [`share_note`] holds a session on the vault file (a
//! terminal or the daemon); [`open_bound`] connects the note an editor
//! opened, for `vulcan lsp` to hold on the buffer.

use super::notes::{resolve_target, HedgeDocNoteLink, HedgeDocTarget};
use super::state::{load_base, load_state, save_state, store_base};
use super::{hedgedoc_error, HedgeDocClient};
use crate::integrations::live::{
    now_unix_ms, run_file_session, BoundSession, LiveDocument, LiveMerge, LiveOpen, LiveStop,
    RemoteEvent, CANCELLED,
};
use crate::integrations::sessions::{claim, SessionRecord};
use crate::AppError;
use hedgesync_core::blocking::{CancelHandle, LiveSession};
use hedgesync_core::note_ref::split_frontmatter;
use hedgesync_core::session::Event;
use hedgesync_core::ErrorKind;
use serde::Serialize;
use std::time::{Duration, Instant};
use vulcan_core::config::{IntegrationConnectorConfig, VaultConfig};
use vulcan_core::{PermissionGuard, VaultPaths};

pub use crate::integrations::live::{ShareEvent, ShareSummary};

/// Ends a session from another thread (see [`LiveStop`]).
pub type ShareStop = LiveStop;

pub struct ShareRequest<'a> {
    /// The bound note (path, file name, or alias).
    pub note: &'a str,
    /// Vulcan permission profile, overriding the route's and profile's.
    pub permissions: Option<&'a str>,
    /// Recorded in the session registry: `cli` or `daemon`.
    pub holder: &'a str,
}

/// A bound HedgeDoc note held open over the realtime connection.
pub struct HedgeDocDocument {
    session: LiveSession,
    url: String,
    server_url: String,
}

impl LiveDocument for HedgeDocDocument {
    fn connector(&self) -> &'static str {
        "hedgedoc"
    }

    fn remote_url(&self) -> &str {
        &self.url
    }

    fn text(&self) -> &str {
        self.session.text()
    }

    fn revision(&self) -> u64 {
        self.session.revision()
    }

    fn split<'a>(&self, markdown: &'a str) -> (&'a str, &'a str) {
        let (_, body) = split_frontmatter(markdown);
        (&markdown[..markdown.len() - body.len()], body)
    }

    fn merge(&mut self, base: &str, local: &str) -> Result<LiveMerge, AppError> {
        self.session
            .merge(base, local)
            .map(|merge| LiveMerge {
                text: merge.text,
                merged_others: merge.merged_others,
            })
            .map_err(|error| stopped(&error))
    }

    fn replace(&mut self, text: &str) -> Result<(), AppError> {
        self.session.set_text(text).map_err(|error| stopped(&error))
    }

    fn next_event(&mut self, deadline: Instant) -> Result<Option<RemoteEvent>, AppError> {
        match self.session.next_event(Some(deadline)) {
            Ok(Some(Event::Remote { .. })) => Ok(Some(RemoteEvent::Changed)),
            Ok(Some(Event::Resynced(_))) => Ok(Some(RemoteEvent::Resynced)),
            Ok(Some(Event::Disconnected { error, .. })) => Ok(Some(RemoteEvent::Disconnected {
                message: error.message.clone(),
            })),
            Ok(Some(Event::Stopped(error))) | Err(error) => Err(stopped(&error)),
            Ok(_) => Ok(None),
        }
    }

    fn flush(&mut self, timeout: Duration) -> Result<(), AppError> {
        self.session.flush(timeout).map_err(|error| stopped(&error))
    }

    fn record_agreed(&self, paths: &VaultPaths, path: &str, text: &str) -> Result<(), AppError> {
        record_agreed(paths, &self.server_url, &self.url, path, text)
    }
}

/// Records `text` as the base of every HedgeDoc route whose state maps the
/// note `url` to `path`, so the route sees later changes on either side
/// against what the session left both holding.
fn record_agreed(
    paths: &VaultPaths,
    server_url: &str,
    url: &str,
    path: &str,
    text: &str,
) -> Result<(), AppError> {
    let config = vulcan_core::load_vault_config(paths).config;
    for (route, _) in config
        .integrations
        .routes
        .iter()
        .filter(|(_, route)| route.connector == IntegrationConnectorConfig::HedgeDoc)
    {
        let Some(state) = load_state(paths, route)? else {
            continue;
        };
        if state.server_url != server_url
            || state
                .notes
                .get(url)
                .is_none_or(|mapping| mapping.local_path != path)
        {
            continue;
        }
        let _lock = crate::integrations::lock_route(paths, route)?;
        // Read again under the lock: a run may have finished meanwhile.
        let Some(mut state) = load_state(paths, route)? else {
            continue;
        };
        let Some(mapping) = state
            .notes
            .get_mut(url)
            .filter(|mapping| mapping.local_path == path)
        else {
            continue;
        };
        let base = store_base(paths, route, text)?;
        if mapping.base != base {
            mapping.base = base;
            save_state(paths, route, &state)?;
        }
    }
    Ok(())
}

/// Connects to the note `link` names over the target's profile. `None` when
/// `stop` was used while connecting.
fn connect(
    target: &HedgeDocTarget<'_>,
    link: &HedgeDocNoteLink,
    stop: &LiveStop,
) -> Result<Option<HedgeDocDocument>, AppError> {
    let client = HedgeDocClient::for_profile(&target.server_url, target.profile, None)?;
    let cancel = CancelHandle::default();
    let hook = cancel.clone();
    stop.on_cancel(move || hook.cancel());
    match client.open_live(&link.note_id, cancel) {
        Ok(session) => {
            stop.started();
            Ok(Some(HedgeDocDocument {
                session,
                url: link.note_url.clone(),
                server_url: link.server_url.clone(),
            }))
        }
        Err(_) if stop.requested() => Ok(None),
        Err(error) => Err(error),
    }
}

/// Holds a live session for one bound note until `stop` is used, a stop
/// request arrives (`vulcan hedgedoc stop`), or the session fails.
///
/// # Errors
///
/// When the note is not bound to the target's server, another session holds
/// it, its body and the HedgeDoc note differ with no base to merge from
/// (`conflict`), the note is moved or deleted, or HedgeDoc ends the session
/// (remote error codes).
pub fn share_note(
    paths: &VaultPaths,
    target: &HedgeDocTarget<'_>,
    request: &ShareRequest<'_>,
    stop: &ShareStop,
    on_event: &mut dyn FnMut(&ShareEvent),
) -> Result<ShareSummary, AppError> {
    refuse_translating(target)?;
    let link = super::notes::note_link(paths, target, request.permissions, request.note)?;
    let guard = crate::integrations::run::permission_guard(
        paths,
        request.permissions.or(target.permissions),
    )?;
    guard
        .check_write_path(&link.path)
        .map_err(AppError::operation)?;
    if link.server_url != target.server_url {
        return Err(AppError::operation(format!(
            "`{}` is bound to {}, not the profile's server {}",
            link.path, link.server_url, target.server_url
        )));
    }
    let claim = claim(paths, &record(&link, request.holder))?;
    let agreed = synced_base(paths, target.route, &link.note_url, &link.path)?;
    let Some(document) = connect(target, &link, stop)? else {
        return Ok(ShareSummary {
            path: link.path,
            note_url: link.note_url,
            pulled: 0,
            pushed: 0,
            ended: "stopped".into(),
        });
    };
    run_file_session(
        paths,
        &link.path,
        LiveOpen {
            document: Box::new(document),
            agreed,
        },
        &claim,
        stop,
        on_event,
    )
}

/// Live sessions copy text verbatim, which would undo a profile's link
/// translation (wikilinks into HedgeDoc, URLs into the vault) or its managed
/// metadata (HedgeDoc's block into the body), so they refuse its notes until
/// sessions translate too.
fn refuse_translating(target: &HedgeDocTarget<'_>) -> Result<(), AppError> {
    if target.profile.remote_metadata
        == Some(vulcan_core::config::HedgeDocRemoteMetadataConfig::Managed)
    {
        return Err(AppError::operation_with_code(
            "translating_route",
            format!(
                "HedgeDoc profile `{}` manages HedgeDoc's metadata block (`remote_metadata = \"managed\"`), and live sessions do not yet; the note syncs through its route instead",
                target.profile_name
            ),
        ));
    }
    if target.profile.links == Some(vulcan_core::config::HedgeDocLinksConfig::Translate) {
        return Err(AppError::operation_with_code(
            "translating_route",
            format!(
                "HedgeDoc profile `{}` translates links (`links = \"translate\"`), and live sessions do not yet; the note syncs through its route instead",
                target.profile_name
            ),
        ));
    }
    Ok(())
}

fn record(link: &HedgeDocNoteLink, holder: &str) -> SessionRecord {
    SessionRecord {
        path: link.path.clone(),
        connector: "hedgedoc".into(),
        remote_url: link.note_url.clone(),
        holder: holder.to_string(),
        pid: std::process::id(),
        started_unix_ms: now_unix_ms(),
    }
}

/// A HedgeDoc profile (and route) that serves a note's binding.
struct Candidate<'a> {
    route: Option<&'a str>,
    profile: &'a str,
    note: hedgesync_core::note_ref::NoteRef,
}

/// The profiles and routes whose binding forms `markdown` uses for a note
/// on their server.
fn candidates<'a>(config: &'a VaultConfig, markdown: &str) -> Result<Vec<Candidate<'a>>, AppError> {
    let mut found = Vec::new();
    for (name, profile) in &config.integrations.hedgedoc.profiles {
        let Some(server) = profile
            .server_url
            .as_deref()
            .and_then(|server| super::profile_server_url(server).ok())
        else {
            continue;
        };
        let property = profile
            .property
            .as_deref()
            .unwrap_or(super::DEFAULT_PROPERTY);
        let routes = config
            .integrations
            .routes
            .iter()
            .filter(|(_, route)| {
                route.connector == IntegrationConnectorConfig::HedgeDoc && &route.profile == name
            })
            .map(|(route, _)| Some(route.as_str()));
        for route in routes.chain([None]) {
            let note = super::read_route_binding(markdown, property, route, &server).map_err(
                |problem| AppError::operation(format!("the note's HedgeDoc binding: {problem}")),
            )?;
            if let Some(note) = note.filter(|note| note.server_url == server) {
                found.push(Candidate {
                    route,
                    profile: name,
                    note,
                });
            }
        }
    }
    Ok(found)
}

/// Connects the HedgeDoc note the vault note `path` (holding `markdown`)
/// is bound to, claiming the note for `holder`. `None` when no HedgeDoc
/// profile serves a binding in it.
///
/// # Errors
///
/// When the binding is malformed or names two notes, the permissions do not
/// allow writing the note, another session holds it, or connecting fails.
pub fn open_bound(
    paths: &VaultPaths,
    path: &str,
    markdown: &str,
    permissions: Option<&str>,
    holder: &str,
    stop: &LiveStop,
) -> Result<Option<BoundSession>, AppError> {
    let config = vulcan_core::load_vault_config(paths).config;
    let candidates = candidates(&config, markdown)?;
    let Some(first) = candidates.first() else {
        return Ok(None);
    };
    if let Some(other) = candidates
        .iter()
        .find(|candidate| candidate.note.url() != first.note.url())
    {
        return Err(AppError::operation(format!(
            "`{path}` binds two HedgeDoc notes, {} and {}",
            first.note.url(),
            other.note.url()
        )));
    }
    let url = first.note.url();
    let mut agreed = None;
    let mut chosen = first;
    for candidate in &candidates {
        if let Some(base) = synced_base(paths, candidate.route, &url, path)? {
            agreed = Some(base);
            chosen = candidate;
            break;
        }
    }
    let target = resolve_target(&config, chosen.route, Some(chosen.profile))?;
    refuse_translating(&target)?;
    let guard =
        crate::integrations::run::permission_guard(paths, permissions.or(target.permissions))?;
    guard
        .check_read_path(path)
        .and_then(|()| guard.check_write_path(path))
        .map_err(|error| AppError::operation_with_code("permission_denied", error))?;
    let link = HedgeDocNoteLink {
        path: path.to_string(),
        property: target.property.to_string(),
        server_url: chosen.note.server_url.clone(),
        note_id: chosen.note.note_id.clone(),
        note_url: url,
    };
    let claim = claim(paths, &record(&link, holder))?;
    let Some(document) = connect(&target, &link, stop)? else {
        return Ok(None);
    };
    Ok(Some(BoundSession {
        open: LiveOpen {
            document: Box::new(document),
            agreed,
        },
        claim,
    }))
}

/// What `vulcan hedgedoc stop` reports.
#[derive(Debug, Clone, Serialize)]
pub struct StopReport {
    pub path: String,
    /// Whether the session let go of the note within the wait.
    pub stopped: bool,
}

/// Asks the live session holding the note `identifier` names to stop, and
/// waits up to `wait` for it to send its last edits and let go.
///
/// # Errors
///
/// When the note cannot be resolved under the permissions, or no session
/// holds it (`not_shared`).
pub fn stop_session(
    paths: &VaultPaths,
    permissions: Option<&str>,
    identifier: &str,
    wait: Duration,
) -> Result<StopReport, AppError> {
    let held = crate::integrations::sessions::active_sessions(paths)?;
    let path = if let Some(record) = held.iter().find(|record| record.path == identifier) {
        record.path.clone()
    } else {
        let guard = crate::integrations::run::permission_guard(paths, permissions)?;
        super::notes::resolve_note(paths, &guard, identifier)?
    };
    let stopped = crate::integrations::sessions::request_stop(paths, &path, wait)?;
    Ok(StopReport { path, stopped })
}

/// The text `route` last agreed on for this note, if its state maps the
/// note to `path`.
fn synced_base(
    paths: &VaultPaths,
    route: Option<&str>,
    url: &str,
    path: &str,
) -> Result<Option<String>, AppError> {
    let Some(route) = route else {
        return Ok(None);
    };
    let Some(mapping) = load_state(paths, route)?.and_then(|state| state.notes.get(url).cloned())
    else {
        return Ok(None);
    };
    if mapping.local_path != path {
        return Ok(None);
    }
    load_base(paths, route, &mapping.base)
}

fn stopped(error: &hedgesync_core::Error) -> AppError {
    if error.kind == ErrorKind::Cancelled {
        return AppError::operation_with_code(CANCELLED, "the live session was cancelled");
    }
    let error = hedgedoc_error(error);
    match error.code() {
        Some(code) => AppError::operation_with_code(
            code,
            format!("the live session stopped: {}", error.message()),
        ),
        None => AppError::operation(format!("the live session stopped: {}", error.message())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hedgedoc::notes::resolve_target;
    use hedgesync_testserver::TestServer;
    use vulcan_core::config::{HedgeDocProfileConfig, VaultConfig};

    struct Fixture {
        _dir: tempfile::TempDir,
        paths: VaultPaths,
        config: VaultConfig,
        server: TestServer,
    }

    fn fixture(local: &str, remote: &str) -> Fixture {
        let server = TestServer::start();
        server.add_note("plan", remote);
        let url = crate::hedgedoc::profile_server_url(server.url()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(
            dir.path().join("Plan.md"),
            format!("---\ntitle: Plan\nhedgedoc: {url}/plan\n---\n{local}"),
        )
        .unwrap();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let mut config = VaultConfig::default();
        config.integrations.hedgedoc.profiles.insert(
            "pad".into(),
            HedgeDocProfileConfig {
                server_url: Some(url),
                cookie_store: Some(false),
                ..Default::default()
            },
        );
        Fixture {
            _dir: dir,
            paths,
            config,
            server,
        }
    }

    fn body(fixture: &Fixture) -> String {
        let text = std::fs::read_to_string(fixture.paths.vault_root().join("Plan.md")).unwrap();
        text.split_once("---\n")
            .and_then(|(_, rest)| rest.split_once("---\n"))
            .map(|(_, body)| body.to_string())
            .unwrap()
    }

    fn wait_for(what: &str, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn edits_flow_both_ways_while_the_session_holds_the_note() {
        let fixture = fixture("", "one\ntwo\n");
        let stop = ShareStop::new();
        std::thread::scope(|scope| {
            let session = scope.spawn(|| {
                let target = resolve_target(&fixture.config, None, None).unwrap();
                let mut events = Vec::new();
                let summary = share_note(
                    &fixture.paths,
                    &target,
                    &ShareRequest {
                        note: "Plan",
                        permissions: None,
                        holder: "cli",
                    },
                    &stop,
                    &mut |event| events.push(event.clone()),
                );
                (summary, events)
            });
            // The empty note takes HedgeDoc's text.
            wait_for("the initial pull", || body(&fixture) == "one\ntwo\n");
            assert!(crate::integrations::sessions::is_held(
                &fixture.paths,
                "Plan.md"
            ));

            // A remote edit reaches the file, the frontmatter kept.
            fixture.server.edit("plan", "one\ntwo\nthree\n");
            wait_for("the remote edit", || body(&fixture) == "one\ntwo\nthree\n");
            let file = std::fs::read_to_string(fixture.paths.vault_root().join("Plan.md")).unwrap();
            assert!(file.starts_with("---\ntitle: Plan\n"), "{file}");

            // A save reaches HedgeDoc.
            let saved = file.replace("one\n", "ONE\n");
            std::fs::write(fixture.paths.vault_root().join("Plan.md"), saved).unwrap();
            wait_for("the local save", || {
                fixture.server.text("plan").as_deref() == Some("ONE\ntwo\nthree\n")
            });

            stop.stop();
            let (summary, events) = session.join().unwrap();
            let summary = summary.unwrap();
            assert_eq!(summary.ended, "stopped");
            assert!(summary.pulled >= 1 && summary.pushed >= 1, "{summary:?}");
            assert!(
                matches!(events[0], ShareEvent::Started { .. }),
                "{events:?}"
            );
        });
        assert!(!crate::integrations::sessions::is_held(
            &fixture.paths,
            "Plan.md"
        ));
    }

    #[test]
    fn sessions_refuse_notes_of_a_translating_profile() {
        let mut fixture = fixture("one\n", "one\n");
        let profile = fixture
            .config
            .integrations
            .hedgedoc
            .profiles
            .get_mut("pad")
            .unwrap();
        profile.links = Some(vulcan_core::config::HedgeDocLinksConfig::Translate);
        let target = resolve_target(&fixture.config, None, None).unwrap();
        let refused = share_note(
            &fixture.paths,
            &target,
            &ShareRequest {
                note: "Plan",
                permissions: None,
                holder: "cli",
            },
            &ShareStop::new(),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(refused.code(), Some("translating_route"));
        let mut managed = fixture.config.clone();
        let profile = managed
            .integrations
            .hedgedoc
            .profiles
            .get_mut("pad")
            .unwrap();
        profile.links = None;
        profile.remote_metadata = Some(vulcan_core::config::HedgeDocRemoteMetadataConfig::Managed);
        let managed_target = resolve_target(&managed, None, None).unwrap();
        let refused = share_note(
            &fixture.paths,
            &managed_target,
            &ShareRequest {
                note: "Plan",
                permissions: None,
                holder: "cli",
            },
            &ShareStop::new(),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(refused.code(), Some("translating_route"));
        assert!(refused.message().contains("remote_metadata"));

        let url = target.server_url.clone();
        std::fs::write(
            fixture.paths.config_file(),
            format!("[integrations.hedgedoc.profiles.pad]\nserver_url = \"{url}\"\ncookie_store = false\nlinks = \"translate\"\n"),
        )
        .unwrap();
        let markdown = std::fs::read_to_string(fixture.paths.vault_root().join("Plan.md")).unwrap();
        let refused = open_bound(
            &fixture.paths,
            "Plan.md",
            &markdown,
            None,
            "editor",
            &LiveStop::new(),
        )
        .err()
        .expect("refused");
        assert_eq!(refused.code(), Some("translating_route"));
        assert!(!crate::integrations::sessions::is_held(
            &fixture.paths,
            "Plan.md"
        ));
    }

    #[test]
    fn a_stop_request_ends_the_session_and_different_texts_without_a_base_refuse() {
        let fixture = fixture("mine\n", "theirs\n");
        let target = resolve_target(&fixture.config, None, None).unwrap();
        let refused = share_note(
            &fixture.paths,
            &target,
            &ShareRequest {
                note: "Plan",
                permissions: None,
                holder: "cli",
            },
            &ShareStop::new(),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(refused.code(), Some("conflict"));
        assert_eq!(fixture.server.text("plan").unwrap(), "theirs\n");
        assert!(!crate::integrations::sessions::is_held(
            &fixture.paths,
            "Plan.md"
        ));

        // Empty HedgeDoc takes the note's text; `hedgedoc stop` ends it.
        fixture.server.edit("plan", "");
        std::thread::scope(|scope| {
            let session = scope.spawn(|| {
                share_note(
                    &fixture.paths,
                    &target,
                    &ShareRequest {
                        note: "Plan",
                        permissions: None,
                        holder: "cli",
                    },
                    &ShareStop::new(),
                    &mut |_| {},
                )
            });
            wait_for("the initial push", || {
                fixture.server.text("plan").as_deref() == Some("mine\n")
            });
            wait_for("the session claim", || {
                crate::integrations::sessions::is_held(&fixture.paths, "Plan.md")
            });
            assert!(crate::integrations::sessions::request_stop(
                &fixture.paths,
                "Plan.md",
                Duration::from_secs(10)
            )
            .unwrap());
            assert_eq!(session.join().unwrap().unwrap().ended, "stopped");
        });

        // A deleted note stops the session with `remote_not_found`.
        std::thread::scope(|scope| {
            let session = scope.spawn(|| {
                share_note(
                    &fixture.paths,
                    &target,
                    &ShareRequest {
                        note: "Plan",
                        permissions: None,
                        holder: "cli",
                    },
                    &ShareStop::new(),
                    &mut |_| {},
                )
            });
            wait_for("the session claim", || {
                crate::integrations::sessions::is_held(&fixture.paths, "Plan.md")
            });
            std::thread::sleep(Duration::from_millis(300));
            fixture.server.delete("plan");
            let error = session.join().unwrap().unwrap_err();
            assert_eq!(error.code(), Some("remote_not_found"), "{error}");
        });
    }

    #[test]
    fn open_bound_merges_from_the_route_base_and_records_what_both_sides_agree_on() {
        use crate::hedgedoc::state::{Mapping, RouteState};
        use crate::integrations::live::LiveText;

        let fixture = fixture("one\nTWO\n", "ONE\ntwo\n");
        let paths = &fixture.paths;
        let url = crate::hedgedoc::profile_server_url(fixture.server.url()).unwrap();
        std::fs::write(
            paths.config_file(),
            format!(
                "[integrations.hedgedoc.profiles.pad]\nserver_url = \"{url}\"\ncookie_store = false\n\n[integrations.routes.pads]\nconnector = \"hedgedoc\"\nprofile = \"pad\"\ndirection = \"mirror\"\nauthority = \"review\"\n"
            ),
        )
        .unwrap();
        let note_url = format!("{url}/plan");
        let mut state = RouteState::new(&url);
        state.notes.insert(
            note_url.clone(),
            Mapping {
                local_path: "Plan.md".into(),
                public_id: "plan".into(),
                created: String::new(),
                base: store_base(paths, "pads", "one\ntwo\n").unwrap(),
                remote_base: None,
                spans: Vec::new(),
                metadata: None,
            },
        );
        save_state(paths, "pads", &state).unwrap();

        let markdown = std::fs::read_to_string(paths.vault_root().join("Plan.md")).unwrap();
        let stop = LiveStop::new();
        let BoundSession { open, claim } =
            open_bound(paths, "Plan.md", &markdown, None, "editor", &stop)
                .unwrap()
                .expect("a bound note");
        assert_eq!(open.agreed.as_deref(), Some("one\ntwo\n"));
        let held = crate::integrations::sessions::active_sessions(paths).unwrap();
        assert_eq!(
            (held[0].holder.as_str(), held[0].remote_url.as_str()),
            ("editor", note_url.as_str())
        );
        assert_eq!(
            open_bound(
                paths,
                "Plan.md",
                &markdown,
                None,
                "editor",
                &LiveStop::new()
            )
            .err()
            .unwrap()
            .code(),
            Some(crate::state_lock::STATE_LOCKED)
        );

        // Both sides changed since the base: the merge keeps both edits.
        let (_, body) = open.document.split(&markdown);
        let body = body.to_string();
        let (mut live, shared) =
            LiveText::start(open.document, &body, open.agreed.as_deref(), "Plan.md").unwrap();
        assert_eq!(shared, "ONE\nTWO\n");
        live.document_mut().flush(Duration::from_secs(5)).unwrap();
        assert_eq!(fixture.server.text("plan").unwrap(), "ONE\nTWO\n");

        // What both hold becomes the route's base.
        live.document()
            .record_agreed(paths, "Plan.md", "ONE\nTWO\n")
            .unwrap();
        let state = load_state(paths, "pads").unwrap().unwrap();
        assert_eq!(
            load_base(paths, "pads", &state.notes[&note_url].base)
                .unwrap()
                .as_deref(),
            Some("ONE\nTWO\n")
        );
        drop(live);
        drop(claim);
        assert!(!crate::integrations::sessions::is_held(paths, "Plan.md"));

        // No binding, or one to a server no profile serves: nothing opens.
        for markdown in [
            "# Other\n",
            "---\nhedgedoc: https://elsewhere.example/x\n---\n",
        ] {
            assert!(
                open_bound(paths, "Other.md", markdown, None, "editor", &stop)
                    .unwrap()
                    .is_none()
            );
        }
        // Two different notes: refused.
        let two = "---\nhedgedoc: plan\nvulcan:\n  bindings:\n    - route: pads\n      remote_id: other\n      relation: mirror\n---\n";
        let refused = open_bound(paths, "Other.md", two, None, "editor", &stop)
            .err()
            .unwrap();
        assert!(
            refused.to_string().contains("two HedgeDoc notes"),
            "{refused}"
        );
    }
}
