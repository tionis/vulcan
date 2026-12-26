//! Live HedgeDoc sessions: the HedgeDoc side of `integrations::live`.
//!
//! [`HedgeDocDocument`] is a bound note held open over HedgeDoc's realtime
//! connection. A dropped connection reconnects and catches up (inside
//! `hedgesync-core`); a session that cannot (the note deleted, permission
//! revoked) stops with the error. Only the body is synced: frontmatter
//! stays local. Under a profile that translates links or manages HedgeDoc's
//! metadata block, the document shows the live loop the vault form of
//! HedgeDoc's text, kept as the routes keep it: both forms and the spans
//! between them, so untouched links come back exactly as written. [`share_note`] holds a session on the vault file (a
//! terminal or the daemon); [`open_bound`] connects the note an editor
//! opened, for `vulcan lsp` to hold on the buffer.

use super::links::LinkContext;
use super::notes::{resolve_target, HedgeDocNoteLink, HedgeDocTarget};
use super::state::{load_base, load_state, save_state, store_base};
use super::HedgeDocApi;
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
use hedgesync_core::translate::{Rendering, Span};
use hedgesync_core::ErrorKind;
use serde::Serialize;
use std::time::{Duration, Instant};
use vulcan_core::config::{
    HedgeDocAttachmentsConfig, HedgeDocLinksConfig, HedgeDocRemoteMetadataConfig,
    IntegrationConnectorConfig, VaultConfig,
};
use vulcan_core::{PermissionFilter, PermissionGuard, VaultPaths};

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
    translation: Option<Translation>,
}

/// What a session of a translating or managing profile keeps to show the
/// vault form of HedgeDoc's text.
struct Translation {
    path: String,
    links: Option<LinkContext>,
    managed: bool,
    /// The vault form (host) and HedgeDoc's body (remote) of the text the
    /// session holds, with the spans between them.
    pair: Rendering,
    vault: VaultPaths,
    /// Downloads HedgeDoc's uploads, under `attachments`.
    client: Option<HedgeDocClient>,
}

impl Translation {
    /// `full` split into HedgeDoc's metadata block, under managed metadata,
    /// and the body.
    fn split<'a>(&self, full: &'a str) -> (&'a str, &'a str) {
        let body = if self.managed {
            super::metadata::strip(full)
        } else {
            full
        };
        (&full[..full.len() - body.len()], body)
    }

    /// A vault body as HedgeDoc should hold it.
    fn render(&self, text: &str) -> String {
        match &self.links {
            Some(links) => links.render(&self.path, "", text).0.remote().to_string(),
            None => text.to_string(),
        }
    }

    /// The pair of a vault body and HedgeDoc's body agreed on now.
    fn agree(&self, host: &str, remote: &str) -> Rendering {
        if let Some(links) = &self.links {
            let (rendering, _) = links.render(&self.path, "", host);
            if rendering.remote() == remote {
                return rendering;
            }
        }
        if host == remote {
            let mut same = Rendering::new();
            same.push_same(host);
            same
        } else {
            super::links::diff_rendering(host, remote)
        }
    }

    /// Follows HedgeDoc's text to `full`: changes since the pair come back
    /// through its spans, and only changed text is unrendered.
    fn refresh(&mut self, full: &str) {
        let (_, body) = self.split(full);
        if body == self.pair.remote() {
            return;
        }
        let host = match &self.links {
            Some(links) => {
                if let Some(client) = &self.client {
                    links.fetch_uploads(client, body);
                }
                self.pair
                    .to_host(body, |text| links.unrender(&self.path, body, text))
            }
            None => body.to_string(),
        };
        self.pair = self.agree(&host, body);
    }

    /// Writes the images downloaded so far into the vault. Not called
    /// while the session writes the note, which holds the write lock.
    fn write_downloads(&self) -> Result<(), AppError> {
        let Some(attachments) = self.links.as_ref().and_then(LinkContext::attachments) else {
            return Ok(());
        };
        if attachments.pending_paths().is_empty() {
            return Ok(());
        }
        let _lock = vulcan_core::write_lock::acquire_write_lock(&self.vault)
            .map_err(AppError::operation)?;
        super::attachments::write_files(&self.vault, attachments.take_writes())?;
        Ok(())
    }
}

impl LiveDocument for HedgeDocDocument {
    fn connector(&self) -> &'static str {
        "hedgedoc"
    }

    fn remote_url(&self) -> &str {
        &self.url
    }

    fn text(&self) -> &str {
        match &self.translation {
            Some(translation) => translation.pair.host(),
            None => self.session.text(),
        }
    }

    fn revision(&self) -> u64 {
        self.session.revision()
    }

    fn split<'a>(&self, markdown: &'a str) -> (&'a str, &'a str) {
        let (_, body) = split_frontmatter(markdown);
        (&markdown[..markdown.len() - body.len()], body)
    }

    fn merge(&mut self, base: &str, local: &str) -> Result<LiveMerge, AppError> {
        if let Some(translation) = &mut self.translation {
            // The edits from `base` to `local`, in HedgeDoc's terms, on top
            // of HedgeDoc's block.
            let full = self.session.text().to_string();
            let (block, _) = translation.split(&full);
            let base_remote = if base == translation.pair.host() {
                translation.pair.remote().to_string()
            } else {
                translation.render(base)
            };
            let local_remote = translation.render(local);
            let merge = self
                .session
                .merge(
                    &format!("{block}{base_remote}"),
                    &format!("{block}{local_remote}"),
                )
                .map_err(|error| stopped(&error))?;
            translation.pair = translation.agree(local, &local_remote);
            translation.refresh(&merge.text);
            return Ok(LiveMerge {
                text: translation.pair.host().to_string(),
                merged_others: merge.merged_others,
            });
        }
        self.session
            .merge(base, local)
            .map(|merge| LiveMerge {
                text: merge.text,
                merged_others: merge.merged_others,
            })
            .map_err(|error| stopped(&error))
    }

    fn replace(&mut self, text: &str) -> Result<(), AppError> {
        let Some(translation) = &mut self.translation else {
            return self.session.set_text(text).map_err(|error| stopped(&error));
        };
        let full = self.session.text().to_string();
        let (block, _) = translation.split(&full);
        let rendered = translation.render(text);
        self.session
            .set_text(&format!("{block}{rendered}"))
            .map_err(|error| stopped(&error))?;
        translation.pair = translation.agree(text, &rendered);
        Ok(())
    }

    fn next_event(&mut self, deadline: Instant) -> Result<Option<RemoteEvent>, AppError> {
        let event = self.session.next_event(Some(deadline));
        if let (Some(translation), Ok(Some(Event::Remote { .. } | Event::Resynced(_)))) =
            (&mut self.translation, &event)
        {
            translation.refresh(self.session.text());
        }
        if let Some(translation) = &self.translation {
            translation.write_downloads()?;
        }
        match event {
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
        let remote = self
            .translation
            .as_ref()
            .filter(|translation| translation.pair.host() == text)
            .map(|translation| (translation.pair.remote(), translation.pair.spans()));
        let attachments = match &self.translation {
            Some(translation) => {
                translation.write_downloads()?;
                translation
                    .links
                    .as_ref()
                    .and_then(LinkContext::attachments)
                    .map(super::attachments::Attachments::records)
            }
            None => None,
        };
        record_agreed(
            paths,
            &self.server_url,
            &self.url,
            path,
            text,
            remote,
            &attachments.unwrap_or_default(),
        )
    }
}

/// Records `text` as the base of every HedgeDoc route whose state maps the
/// note `url` to `path`, so the route sees later changes on either side
/// against what the session left both holding; with `remote`, HedgeDoc's
/// form of it and the spans between the two.
fn record_agreed(
    paths: &VaultPaths,
    server_url: &str,
    url: &str,
    path: &str,
    text: &str,
    remote: Option<(&str, &[Span])>,
    attachments: &std::collections::BTreeMap<String, super::attachments::AttachmentRecord>,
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
        let (remote_base, spans) = match remote.filter(|(remote, _)| *remote != text) {
            Some((remote, spans)) => (Some(store_base(paths, route, remote)?), spans.to_vec()),
            None => (None, Vec::new()),
        };
        let mut changed =
            mapping.base != base || mapping.remote_base != remote_base || mapping.spans != spans;
        mapping.base = base;
        mapping.remote_base = remote_base;
        mapping.spans = spans;
        for (url, record) in attachments {
            if state.attachments.get(url) != Some(record) {
                state.attachments.insert(url.clone(), record.clone());
                changed = true;
            }
        }
        if changed {
            save_state(paths, route, &state)?;
        }
    }
    Ok(())
}

/// Connects to the note `link` names over the target's profile, which
/// translates through the notes `filter` lets the session read. `None` when
/// `stop` was used while connecting.
fn connect(
    paths: &VaultPaths,
    target: &HedgeDocTarget<'_>,
    link: &HedgeDocNoteLink,
    filter: &PermissionFilter,
    stop: &LiveStop,
) -> Result<Option<HedgeDocDocument>, AppError> {
    let client = HedgeDocClient::for_profile(&target.server_url, target.profile, None)?;
    let translation = translation(paths, target, link, filter, &client)?;
    let cancel = CancelHandle::default();
    let hook = cancel.clone();
    stop.on_cancel(move || hook.cancel());
    match client.open_live(&link.note_id, cancel) {
        Ok(session) => {
            stop.started();
            let mut translation = translation;
            if let Some(translation) = &mut translation {
                translation.refresh(session.text());
            }
            Ok(Some(HedgeDocDocument {
                session,
                url: link.note_url.clone(),
                server_url: link.server_url.clone(),
                translation,
            }))
        }
        Err(_) if stop.requested() => Ok(None),
        Err(error) => Err(error),
    }
}

/// What a session of the target's profile translates with, starting from
/// the pair the route last agreed on for the note. `None` when the profile
/// neither translates links nor manages metadata.
fn translation(
    paths: &VaultPaths,
    target: &HedgeDocTarget<'_>,
    link: &HedgeDocNoteLink,
    filter: &PermissionFilter,
    client: &HedgeDocClient,
) -> Result<Option<Translation>, AppError> {
    let translates = target.profile.links == Some(HedgeDocLinksConfig::Translate);
    let managed = target.profile.remote_metadata == Some(HedgeDocRemoteMetadataConfig::Managed);
    if !translates && !managed {
        return Ok(None);
    }
    let mut links = if translates {
        Some(LinkContext::new(
            paths,
            target.config,
            Some(filter),
            target.property,
            target.route.unwrap_or_default(),
            &target.server_url,
            client.header_style()?,
        )?)
    } else {
        None
    };
    let mode = match target.profile.attachments {
        Some(HedgeDocAttachmentsConfig::Off) => None,
        Some(HedgeDocAttachmentsConfig::Both) => Some(super::attachments::Mode::Both),
        Some(HedgeDocAttachmentsConfig::Pull) | None => Some(super::attachments::Mode::Pull),
    };
    let mut fetcher = None;
    if let (Some(links), Some(mode)) = (links.as_mut(), mode) {
        let records = match target.route {
            Some(route) => load_state(paths, route)?.map_or_default(|state| state.attachments),
            None => std::collections::BTreeMap::new(),
        };
        links.set_attachments(super::attachments::Attachments::new(
            mode,
            &target.server_url,
            &target.config.attachment_folder,
            paths,
            records,
        ));
        fetcher = Some(HedgeDocClient::for_profile(
            &target.server_url,
            target.profile,
            None,
        )?);
    }
    let pair = synced_pair(paths, target.route, &link.note_url, &link.path, managed)?
        .and_then(|(base, remote, spans)| Rendering::from_parts(base, remote, spans).ok())
        .unwrap_or_default();
    Ok(Some(Translation {
        path: link.path.clone(),
        links,
        managed,
        pair,
        vault: paths.clone(),
        client: fetcher,
    }))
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
    let agreed = synced_base(
        paths,
        target.route,
        &link.note_url,
        &link.path,
        managed(target),
    )?;
    let Some(document) = connect(paths, target, &link, &guard.read_filter(), stop)? else {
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

/// Whether the target's profile keeps HedgeDoc's block out of the vault.
fn managed(target: &HedgeDocTarget<'_>) -> bool {
    target.profile.remote_metadata == Some(HedgeDocRemoteMetadataConfig::Managed)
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
    let mut chosen = first;
    for candidate in &candidates {
        if synced_base(paths, candidate.route, &url, path, false)?.is_some() {
            chosen = candidate;
            break;
        }
    }
    let target = resolve_target(&config, chosen.route, Some(chosen.profile))?;
    let agreed = synced_base(paths, chosen.route, &url, path, managed(&target))?;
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
    let Some(document) = connect(paths, &target, &link, &guard.read_filter(), stop)? else {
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
/// The vault text the route last agreed on for the note, without a
/// metadata block when `managed`.
fn synced_base(
    paths: &VaultPaths,
    route: Option<&str>,
    url: &str,
    path: &str,
    managed: bool,
) -> Result<Option<String>, AppError> {
    Ok(synced_pair(paths, route, url, path, managed)?.map(|(base, _, _)| base))
}

/// The vault text and HedgeDoc's text the route last agreed on for the
/// note, with the spans between them; without metadata blocks when
/// `managed`.
fn synced_pair(
    paths: &VaultPaths,
    route: Option<&str>,
    url: &str,
    path: &str,
    managed: bool,
) -> Result<Option<(String, String, Vec<Span>)>, AppError> {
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
    let strip = |text: String| {
        if managed {
            super::metadata::strip(&text).to_string()
        } else {
            text
        }
    };
    let Some(base) = load_base(paths, route, &mapping.base)?.map(strip) else {
        return Ok(None);
    };
    let remote = match &mapping.remote_base {
        Some(hash) => load_base(paths, route, hash)?.map(strip),
        None => Some(base.clone()),
    };
    Ok(remote.map(|remote| (base, remote, mapping.spans)))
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
    use vulcan_test_support::patient;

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
        let deadline = Instant::now() + patient(Duration::from_secs(10));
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

    /// One run of the fixture's translating, managing mirror route over
    /// `Plan.md` and `Notes.md`.
    fn route_run(
        fixture: &Fixture,
        client: &HedgeDocClient,
        url: &str,
    ) -> crate::hedgedoc::HedgeDocRouteReport {
        let candidates = ["Plan.md".to_string(), "Notes.md".to_string()];
        crate::hedgedoc::run_route(
            &fixture.paths,
            client,
            &crate::hedgedoc::HedgeDocRouteRequest {
                route: "pad",
                server_url: url,
                property: "hedgedoc",
                direction: crate::hedgedoc::HedgeDocDirection::Mirror,
                authority: crate::hedgedoc::HedgeDocAuthority::Review,
                candidates: &candidates,
                max_notes: 10,
                max_content_bytes: 1_000_000,
                max_changes: None,
                import: None,
                links: Some(crate::hedgedoc::HedgeDocLinks {
                    config: &fixture.config,
                    filter: None,
                    attachments: vulcan_core::config::HedgeDocAttachmentsConfig::Pull,
                }),
                create: None,
                managed_metadata: true,
                dry_run: false,
            },
            &|_| Ok(()),
        )
        .unwrap()
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn sessions_of_a_translating_profile_sync_the_vault_form() {
        let mut fixture = fixture("See [[Notes]].\n", "");
        let url = crate::hedgedoc::profile_server_url(fixture.server.url()).unwrap();
        fixture.server.add_note("notes", "# Notes\n");
        std::fs::write(
            fixture.paths.vault_root().join("Notes.md"),
            format!("---\nhedgedoc: {url}/notes\n---\n# Notes\n"),
        )
        .unwrap();
        vulcan_core::scan_vault(&fixture.paths, vulcan_core::ScanMode::Incremental).unwrap();
        let profile = fixture
            .config
            .integrations
            .hedgedoc
            .profiles
            .get_mut("pad")
            .unwrap();
        profile.links = Some(HedgeDocLinksConfig::Translate);
        profile.remote_metadata = Some(HedgeDocRemoteMetadataConfig::Managed);
        let route: vulcan_core::config::IntegrationRouteConfig = toml::from_str(
            "connector = \"hedgedoc\"\nprofile = \"pad\"\ndirection = \"mirror\"\nauthority = \"review\"\n",
        )
        .unwrap();
        fixture
            .config
            .integrations
            .routes
            .insert("pad".into(), route);
        // Sessions find the routes to record in through the config file.
        std::fs::write(
            fixture.paths.config_file(),
            format!(
                "[integrations.hedgedoc.profiles.pad]\nserver_url = \"{url}\"\ncookie_store = false\nlinks = \"translate\"\nremote_metadata = \"managed\"\n\n[integrations.routes.pad]\nconnector = \"hedgedoc\"\nprofile = \"pad\"\ndirection = \"mirror\"\nauthority = \"review\"\n"
            ),
        )
        .unwrap();

        // The route renders the note once, so the session starts in sync.
        let target = resolve_target(&fixture.config, Some("pad"), None).unwrap();
        let client = HedgeDocClient::for_profile(&url, target.profile, None).unwrap();
        route_run(&fixture, &client, &url);
        let block = "---\ntitle: Plan\n---\n";
        let rendered = format!("{block}See [Notes]({url}/notes).\n");
        assert_eq!(
            fixture.server.text("plan").as_deref(),
            Some(rendered.as_str())
        );

        let stop = ShareStop::new();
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
                    &stop,
                    &mut |_| {},
                )
            });
            wait_for("the session", || {
                crate::integrations::sessions::is_held(&fixture.paths, "Plan.md")
            });

            // A line added in HedgeDoc arrives in vault terms; the line
            // nobody touched keeps its wikilink.
            fixture.server.edit(
                "plan",
                &format!("{rendered}More in [Notes]({url}/notes).\n"),
            );
            wait_for("the remote edit", || body(&fixture).contains("More in"));
            let pulled = body(&fixture);
            assert!(pulled.starts_with("See [[Notes]].\nMore in "), "{pulled}");
            assert!(!pulled.contains("http"), "{pulled}");

            // A save goes to HedgeDoc rendered, below HedgeDoc's block.
            let file = std::fs::read_to_string(fixture.paths.vault_root().join("Plan.md")).unwrap();
            std::fs::write(
                fixture.paths.vault_root().join("Plan.md"),
                format!("{file}Also [[Notes]].\n"),
            )
            .unwrap();
            wait_for("the local save", || {
                fixture
                    .server
                    .text("plan")
                    .is_some_and(|text| text.contains("Also [Notes]("))
            });
            let remote = fixture.server.text("plan").unwrap();
            assert!(remote.starts_with(&rendered), "{remote}");

            // An image pasted in HedgeDoc is downloaded and embedded.
            let upload = fixture.server.add_upload("shot.png", "image/png", b"PNG");
            fixture
                .server
                .edit("plan", &format!("{remote}![]({upload})\n"));
            wait_for("the image", || body(&fixture).contains("![[1-shot.png]]"));
            wait_for("the download", || {
                fixture.paths.vault_root().join("1-shot.png").exists()
            });

            stop.stop();
            session.join().unwrap().unwrap();
        });

        // The route agrees with what the session left.
        let report = route_run(&fixture, &client, &url);
        assert!(
            report
                .actions
                .iter()
                .all(|action| action.kind == crate::hedgedoc::HedgeDocActionKind::Unchanged),
            "{:?}",
            report.actions
        );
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
                patient(Duration::from_secs(10))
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
    fn a_save_just_before_a_stop_is_sent_before_the_session_lets_go() {
        let fixture = fixture("mine\n", "");
        let target = resolve_target(&fixture.config, None, None).unwrap();
        let note = fixture.paths.vault_root().join("Plan.md");
        let stop = ShareStop::new();
        // The save and the stop land together, before the session looks at
        // the file again: the save is the last edit and still goes out.
        let summary = share_note(
            &fixture.paths,
            &target,
            &ShareRequest {
                note: "Plan",
                permissions: None,
                holder: "cli",
            },
            &stop,
            &mut |event| {
                if matches!(event, ShareEvent::Started { .. }) {
                    let text = std::fs::read_to_string(&note).unwrap();
                    std::fs::write(&note, format!("{text}last words\n")).unwrap();
                    stop.stop();
                }
            },
        )
        .unwrap();
        assert_eq!(summary.ended, "stopped");
        assert_eq!(summary.pushed, 1);
        assert_eq!(
            fixture.server.text("plan").as_deref(),
            Some("mine\nlast words\n")
        );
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
