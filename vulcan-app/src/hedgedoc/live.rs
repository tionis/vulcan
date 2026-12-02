//! Live HedgeDoc sessions: one bound note held open over HedgeDoc's
//! realtime connection, so edits on either side reach the other within a
//! moment.
//!
//! The vault file stays Vulcan's to write: remote edits are written under
//! the vault write lock, and only while the file still holds what the
//! session last wrote; a local change made meanwhile is merged first,
//! keeping both. A save of the file becomes one operation from the last
//! synced text. A dropped connection reconnects and catches up (inside
//! `hedgesync-core`); a session that cannot (the note deleted, permission
//! revoked) stops with the error. Routes skip the note while the session
//! holds it.

use super::notes::HedgeDocTarget;
use super::state::{load_base, load_state, local_hash};
use super::{hedgedoc_error, HedgeDocClient};
use crate::integrations::sessions::{claim, SessionClaim, SessionRecord};
use crate::AppError;
use hedgesync_core::blocking::{CancelHandle, LiveSession};
use hedgesync_core::note_ref::split_frontmatter;
use hedgesync_core::session::Event;
use hedgesync_core::ErrorKind;
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vulcan_core::paths::{secure_read, secure_write_atomic};
use vulcan_core::{PermissionGuard, VaultPaths};

/// How often the session looks at the file and the stop requests.
const TICK: Duration = Duration::from_millis(200);
/// The longest the index may lag behind remote edits the session wrote.
const SCAN_EVERY: Duration = Duration::from_secs(2);
/// How long a stopping session waits for HedgeDoc to acknowledge its edits.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// Ends a session from another thread: `stop` lets it send its last edits
/// first, `abort` drops the connection at once.
#[derive(Clone, Default)]
pub struct ShareStop {
    stop: Arc<AtomicBool>,
    started: Arc<AtomicBool>,
    cancel: CancelHandle,
}

impl std::fmt::Debug for ShareStop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ShareStop")
            .field("stop", &self.requested())
            .finish_non_exhaustive()
    }
}

impl ShareStop {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stops after sending pending edits (or at once while still connecting).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if !self.started.load(Ordering::SeqCst) {
            self.cancel.cancel();
        }
    }

    /// Drops the connection without waiting for acknowledgments.
    pub fn abort(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.cancel.cancel();
    }

    fn requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

pub struct ShareRequest<'a> {
    /// The bound note (path, file name, or alias).
    pub note: &'a str,
    /// Vulcan permission profile, overriding the route's and profile's.
    pub permissions: Option<&'a str>,
    /// Recorded in the session registry: `cli` or `daemon`.
    pub holder: &'a str,
}

/// What a session reports as it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ShareEvent {
    /// Connected and reconciled; both sides hold the same text.
    Started {
        path: String,
        note_url: String,
        revision: u64,
    },
    /// HedgeDoc edits were written into the note (merged with local edits
    /// made meanwhile when `merged` is set).
    Pulled { revision: u64, merged: bool },
    /// A save of the note was sent (and others' concurrent edits written
    /// back into it when `merged` is set).
    Pushed { revision: u64, merged: bool },
    /// The connection dropped; the session reconnects on its own.
    Disconnected { message: String },
    /// Reconnected and caught up.
    Resynced { revision: u64 },
}

#[derive(Debug, Clone, Serialize)]
pub struct ShareSummary {
    pub path: String,
    pub note_url: String,
    pub pulled: usize,
    pub pushed: usize,
    /// `stopped` (asked to), or `aborted`.
    pub ended: String,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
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
    let claim = claim(
        paths,
        &SessionRecord {
            path: link.path.clone(),
            connector: "hedgedoc".into(),
            remote_url: link.note_url.clone(),
            holder: request.holder.to_string(),
            pid: std::process::id(),
            started_unix_ms: now_unix_ms(),
        },
    )?;
    let base = synced_base(paths, target, &link.note_url, &link.path)?;
    let client = HedgeDocClient::for_profile(&target.server_url, target.profile, None)?;
    let session = match client.open_live(&link.note_id, stop.cancel.clone()) {
        Ok(session) => session,
        Err(error) if stop.requested() => {
            let _ = error;
            return Ok(ShareSummary {
                path: link.path,
                note_url: link.note_url,
                pulled: 0,
                pushed: 0,
                ended: "stopped".into(),
            });
        }
        Err(error) => return Err(error),
    };
    stop.started.store(true, Ordering::SeqCst);
    let mut live = Live {
        paths,
        path: link.path.clone(),
        session,
        last: String::new(),
        last_hash: String::new(),
        dirty: false,
        last_scan: Instant::now(),
        summary: ShareSummary {
            path: link.path.clone(),
            note_url: link.note_url.clone(),
            pulled: 0,
            pushed: 0,
            ended: "stopped".into(),
        },
    };
    let result = live.run(base.as_deref(), stop, &claim, on_event);
    live.scan_now();
    result.map(|()| live.summary)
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

/// The text the target's route last agreed on for this note, if any.
fn synced_base(
    paths: &VaultPaths,
    target: &HedgeDocTarget<'_>,
    url: &str,
    path: &str,
) -> Result<Option<String>, AppError> {
    let Some(route) = target.route else {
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

struct Live<'a> {
    paths: &'a VaultPaths,
    path: String,
    session: LiveSession,
    /// The body both sides held when the session last synced.
    last: String,
    /// The file's hash when the session last read or wrote it.
    last_hash: String,
    /// Written since the last index refresh.
    dirty: bool,
    last_scan: Instant,
    summary: ShareSummary,
}

impl Live<'_> {
    fn run(
        &mut self,
        base: Option<&str>,
        stop: &ShareStop,
        claim: &SessionClaim,
        on_event: &mut dyn FnMut(&ShareEvent),
    ) -> Result<(), AppError> {
        self.reconcile(base)?;
        on_event(&ShareEvent::Started {
            path: self.summary.path.clone(),
            note_url: self.summary.note_url.clone(),
            revision: self.session.revision(),
        });
        loop {
            if stop.requested() || claim.stop_requested() {
                return match self.session.flush(FLUSH_TIMEOUT) {
                    Err(error) if error.kind == ErrorKind::Cancelled => {
                        self.summary.ended = "aborted".into();
                        Ok(())
                    }
                    Err(error) => Err(stopped(&error)),
                    Ok(()) => Ok(()),
                };
            }
            match self.session.next_event(Some(Instant::now() + TICK)) {
                Ok(Some(Event::Remote { .. })) => {
                    if let Some(merged) = self.pull()? {
                        on_event(&ShareEvent::Pulled {
                            revision: self.session.revision(),
                            merged,
                        });
                    }
                }
                Ok(Some(Event::Resynced(_))) => {
                    self.pull()?;
                    on_event(&ShareEvent::Resynced {
                        revision: self.session.revision(),
                    });
                }
                Ok(Some(Event::Disconnected { error, .. })) => {
                    on_event(&ShareEvent::Disconnected {
                        message: error.message.clone(),
                    });
                }
                Ok(Some(Event::Stopped(error))) => return Err(stopped(&error)),
                Ok(Some(_)) => {}
                Ok(None) => {
                    if let Some(merged) = self.push()? {
                        on_event(&ShareEvent::Pushed {
                            revision: self.session.revision(),
                            merged,
                        });
                    }
                    self.scan_if_due();
                }
                Err(error) if error.kind == ErrorKind::Cancelled => {
                    self.summary.ended = "aborted".into();
                    return Ok(());
                }
                Err(error) => return Err(stopped(&error)),
            }
        }
    }

    /// Brings the file and HedgeDoc to the same text when the session
    /// starts: merging from `base` when both changed since, filling an
    /// empty side, and refusing two different texts without a base.
    fn reconcile(&mut self, base: Option<&str>) -> Result<(), AppError> {
        let _lock = self.write_lock()?;
        let (head, local) = self.read()?;
        let remote = self.session.text().to_string();
        let shared = if local == remote || local.is_empty() {
            remote
        } else if remote.is_empty() {
            self.session.set_text(&local).map_err(|e| stopped(&e))?;
            local.clone()
        } else if let Some(base) = base {
            self.session
                .merge(base, &local)
                .map_err(|e| stopped(&e))?
                .text
        } else {
            return Err(AppError::operation_with_code(
                "conflict",
                format!(
                    "`{}` and its HedgeDoc note hold different texts and have never been synced; run the note's route first, or empty one side",
                    self.path
                ),
            ));
        };
        self.write(&head, &local, &shared)?;
        self.last = shared;
        Ok(())
    }

    /// Writes HedgeDoc's current text into the note, merging local edits the
    /// session has not sent yet. `None` when nothing changed, else whether
    /// local edits were merged.
    fn pull(&mut self) -> Result<Option<bool>, AppError> {
        if self.session.text() == self.last {
            return Ok(None);
        }
        let _lock = self.write_lock()?;
        let (head, body) = self.read()?;
        let (text, merged) = if body == self.last {
            (self.session.text().to_string(), false)
        } else {
            let merge = self
                .session
                .merge(&self.last, &body)
                .map_err(|e| stopped(&e))?;
            self.summary.pushed += 1;
            (merge.text, true)
        };
        self.write(&head, &body, &text)?;
        self.last = text;
        self.summary.pulled += 1;
        Ok(Some(merged))
    }

    /// Sends a save of the note, writing others' concurrent edits back into
    /// it. `None` when the file did not change, else whether others' edits
    /// were merged.
    fn push(&mut self) -> Result<Option<bool>, AppError> {
        let current = self.read_hash()?;
        if current == self.last_hash {
            return Ok(None);
        }
        let _lock = self.write_lock()?;
        let (head, body) = self.read()?;
        if body == self.last {
            return Ok(None);
        }
        let merge = self
            .session
            .merge(&self.last, &body)
            .map_err(|e| stopped(&e))?;
        self.write(&head, &body, &merge.text)?;
        self.last = merge.text;
        self.summary.pushed += 1;
        Ok(Some(merge.merged_others))
    }

    fn write_lock(&self) -> Result<vulcan_core::write_lock::WriteLockGuard, AppError> {
        vulcan_core::write_lock::acquire_write_lock(self.paths).map_err(AppError::operation)
    }

    fn read_bytes(&self) -> Result<Vec<u8>, AppError> {
        secure_read(self.paths.vault_root(), Path::new(&self.path)).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                AppError::operation_with_code(
                    "local_changed",
                    format!(
                        "`{}` was moved or deleted; the live session stopped",
                        self.path
                    ),
                )
            } else {
                AppError::operation(format!("failed to read `{}`: {error}", self.path))
            }
        })
    }

    fn read_hash(&self) -> Result<String, AppError> {
        Ok(local_hash(&self.read_bytes()?))
    }

    /// The file's head (frontmatter) and body, recording its hash.
    fn read(&mut self) -> Result<(String, String), AppError> {
        let bytes = self.read_bytes()?;
        self.last_hash = local_hash(&bytes);
        let markdown = String::from_utf8(bytes)
            .map_err(|_| AppError::operation(format!("`{}` is not UTF-8", self.path)))?;
        let (_, body) = split_frontmatter(&markdown);
        let head = markdown[..markdown.len() - body.len()].to_string();
        Ok((head, body.to_string()))
    }

    /// Replaces the body `old` with `new` (keeping `head`), under the write
    /// lock the caller holds.
    fn write(&mut self, head: &str, old: &str, new: &str) -> Result<(), AppError> {
        if old == new {
            return Ok(());
        }
        let file = format!("{head}{new}");
        secure_write_atomic(
            self.paths.vault_root(),
            Path::new(&self.path),
            file.as_bytes(),
        )
        .map_err(|error| {
            AppError::operation(format!("failed to write `{}`: {error}", self.path))
        })?;
        self.last_hash = local_hash(file.as_bytes());
        self.dirty = true;
        Ok(())
    }

    fn scan_if_due(&mut self) {
        if self.dirty && self.last_scan.elapsed() >= SCAN_EVERY {
            self.scan_now();
        }
    }

    fn scan_now(&mut self) {
        if self.dirty {
            // The index is rebuildable; a failed refresh only delays it.
            let _ = vulcan_core::scan_vault(self.paths, vulcan_core::ScanMode::Incremental);
            self.dirty = false;
            self.last_scan = Instant::now();
        }
    }
}

fn stopped(error: &hedgesync_core::Error) -> AppError {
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
}
