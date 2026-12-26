//! The registry of live sessions on this device, for every connector.
//!
//! A live session keeps one vault note and one remote document in step
//! (`integrations::live`). It holds an OS lock per note (released when its
//! process ends, even after a crash) beside a small record saying which
//! connector and holder have it. Routes skip a note whose lock is held;
//! `vulcan hedgedoc sessions` lists the records whose locks are held;
//! `vulcan hedgedoc stop` leaves a stop request the session notices on its
//! next tick, wherever it runs (a terminal, the daemon, or an editor's
//! language server).
//!
//! A web co-editing claim (`connector = "app"`) answers one more request,
//! `flush_rekey` ([`request_flush_rekey`]): a move or delete asks the holder
//! to flush and follow the note to its new path, or give it up, before the
//! move or delete runs (`docs/design/web-coediting.md` §7, §9.4). The holder
//! also keeps the number of open editors beside its record ([`editors`]),
//! for previews in any process.

use crate::state_lock::{StateLock, STATE_LOCKED};
use crate::AppError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vulcan_core::VaultPaths;

fn sessions_relative() -> PathBuf {
    Path::new("integrations").join("sessions")
}

/// The file stem for a note's session files.
fn key(path: &str) -> String {
    blake3::hash(path.as_bytes()).to_hex()[..32].to_string()
}

fn session_file(paths: &VaultPaths, path: &str, extension: &str) -> Result<PathBuf, AppError> {
    Ok(crate::device_state::path(paths, &sessions_relative())?
        .join(format!("{}.{extension}", key(path))))
}

/// Who holds a live session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// The vault note.
    pub path: String,
    /// The connector syncing it, such as `hedgedoc`.
    pub connector: String,
    /// The remote document.
    pub remote_url: String,
    /// `cli` (a `vulcan hedgedoc share` in a terminal), `daemon`, or
    /// `editor` (`vulcan lsp`, while the note is open).
    pub holder: String,
    pub pid: u32,
    pub started_unix_ms: u64,
}

/// A held session; dropping it releases the note and removes the record.
#[derive(Debug)]
pub struct SessionClaim {
    _lock: StateLock,
    record: PathBuf,
    stop: PathBuf,
}

/// A move or delete asking the holder of a co-edited note to flush and
/// follow the note to `to`, or with `to: None` to give it up; with `hold`,
/// a script transaction asking it to flush and leave the file alone until
/// the transaction ends ([`request_hold`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RekeyRequest {
    pub id: String,
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RekeyReply {
    id: String,
    error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RekeyDone {
    id: String,
    ok: bool,
}

fn with_extension(record: &Path, extension: &str) -> PathBuf {
    record.with_extension(extension)
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

impl SessionClaim {
    /// Whether a stop request ([`request_stop`]) asked this session to end.
    #[must_use]
    pub fn stop_requested(&self) -> bool {
        self.stop.exists()
    }

    /// A `flush_rekey` request ([`request_flush_rekey`]) not yet answered.
    #[must_use]
    pub fn rekey_requested(&self) -> Option<RekeyRequest> {
        let request: RekeyRequest = read_json(&with_extension(&self.record, "rekey"))?;
        let answered = read_json::<RekeyReply>(&with_extension(&self.record, "rekey-reply"))
            .is_some_and(|reply| reply.id == request.id);
        (!answered).then_some(request)
    }

    /// Answers request `id`: `Ok` once the note is flushed and, for a move,
    /// the destination claimed (the requester then moves and reports with
    /// [`RekeyTicket::finish`]); `Err` refuses the move or delete.
    ///
    /// # Errors
    ///
    /// When the reply cannot be written.
    pub fn answer_rekey(&self, id: &str, result: Result<(), String>) -> Result<(), AppError> {
        let reply = RekeyReply {
            id: id.to_string(),
            error: result.err(),
        };
        let bytes = serde_json::to_vec(&reply).map_err(AppError::operation)?;
        crate::durable_file::replace(&with_extension(&self.record, "rekey-reply"), &bytes)
    }

    /// Whether the move of request `id` happened, once the requester said;
    /// for a hold, that the transaction ended.
    #[must_use]
    pub fn rekey_done(&self, id: &str) -> Option<bool> {
        read_json::<RekeyDone>(&with_extension(&self.record, "rekey-done"))
            .filter(|done| done.id == id)
            .map(|done| done.ok)
    }

    /// Records how many editors have the note open, for previews.
    pub fn set_editors(&self, count: usize) {
        let _ = crate::durable_file::replace(
            &with_extension(&self.record, "editors"),
            count.to_string().as_bytes(),
        );
    }
}

impl Drop for SessionClaim {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.record);
        let _ = std::fs::remove_file(&self.stop);
        for extension in ["rekey", "rekey-reply", "rekey-done", "editors"] {
            let _ = std::fs::remove_file(with_extension(&self.record, extension));
        }
    }
}

/// Claims `record.path` for a live session.
///
/// # Errors
///
/// `state_locked` when another session holds the note; I/O errors.
pub fn claim(paths: &VaultPaths, record: &SessionRecord) -> Result<SessionClaim, AppError> {
    let lock = StateLock::acquire(&session_file(paths, &record.path, "lock")?, || {
        format!("`{}` is already shared in a live session", record.path)
    })?;
    let stop = session_file(paths, &record.path, "stop")?;
    // A stop request left for an earlier session must not end this one.
    let _ = std::fs::remove_file(&stop);
    let record_path = session_file(paths, &record.path, "json")?;
    let bytes = serde_json::to_vec_pretty(record).map_err(AppError::operation)?;
    crate::durable_file::replace(&record_path, &bytes)?;
    Ok(SessionClaim {
        _lock: lock,
        record: record_path,
        stop,
    })
}

/// The connector name web co-editing claims notes under.
pub const APP_CONNECTOR: &str = "app";

/// Claims `path` for web co-editing (design §6.1): the app, `vulcan
/// hedgedoc share`, an editor's live session and another listener process
/// then exclude each other per note, whichever comes first. `holder` is
/// `app` (a `vulcan mcp --transport http` listener) or `daemon`. Pass the
/// note's resolved path, so two spellings of one file share one claim.
///
/// # Errors
///
/// `state_locked` when another session holds the note (read its record with
/// [`holder`]); I/O errors.
pub fn claim_app(paths: &VaultPaths, path: &str, holder: &str) -> Result<SessionClaim, AppError> {
    claim(
        paths,
        &SessionRecord {
            path: path.to_string(),
            connector: APP_CONNECTOR.to_string(),
            remote_url: String::new(),
            holder: holder.to_string(),
            pid: std::process::id(),
            started_unix_ms: super::live::now_unix_ms(),
        },
    )
}

/// The record of the session holding `path`, if one holds it.
#[must_use]
pub fn holder(paths: &VaultPaths, path: &str) -> Option<SessionRecord> {
    if !is_held(paths, path) {
        return None;
    }
    let bytes = std::fs::read(session_file(paths, path, "json").ok()?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether a live session holds `path`.
#[must_use]
pub fn is_held(paths: &VaultPaths, path: &str) -> bool {
    let Ok(lock) = session_file(paths, path, "lock") else {
        return false;
    };
    if !lock.exists() {
        return false;
    }
    match StateLock::acquire(&lock, String::new) {
        Ok(_probe) => false,
        Err(error) => error.code() == Some(STATE_LOCKED),
    }
}

/// The sessions whose locks are held, by note path. Records left behind by
/// a crashed session are removed.
///
/// # Errors
///
/// When the registry cannot be read.
pub fn active_sessions(paths: &VaultPaths) -> Result<Vec<SessionRecord>, AppError> {
    let directory = crate::device_state::path(paths, &sessions_relative())?;
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(AppError::operation(error)),
    };
    let mut sessions = Vec::new();
    for entry in entries.flatten() {
        let file = entry.path();
        if file.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let Ok(record) = std::fs::read(&file)
            .map_err(|_| ())
            .and_then(|bytes| serde_json::from_slice::<SessionRecord>(&bytes).map_err(|_| ()))
        else {
            continue;
        };
        if is_held(paths, &record.path) {
            sessions.push(record);
        } else {
            let _ = std::fs::remove_file(&file);
        }
    }
    sessions.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(sessions)
}

/// Asks the session holding `path` to stop and waits up to `wait` for it to
/// let go. Returns whether it did; `false` with no session at all is
/// reported as an error.
///
/// # Errors
///
/// `not_shared` when no session holds the note; I/O errors.
pub fn request_stop(paths: &VaultPaths, path: &str, wait: Duration) -> Result<bool, AppError> {
    if !is_held(paths, path) {
        return Err(AppError::operation_with_code(
            "not_shared",
            format!("no live session holds `{path}`"),
        ));
    }
    let stop = session_file(paths, path, "stop")?;
    crate::durable_file::replace(&stop, b"stop\n")?;
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if !is_held(paths, path) {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(!is_held(paths, path))
}

/// How many editors have `path` open in a web co-editing session, in any
/// process on this device; `0` when no co-editing claim holds it.
#[must_use]
pub fn editors(paths: &VaultPaths, path: &str) -> usize {
    let Some(record) = holder(paths, path).filter(|record| record.connector == APP_CONNECTOR)
    else {
        return 0;
    };
    let Ok(file) = session_file(paths, &record.path, "editors") else {
        return 0;
    };
    std::fs::read_to_string(file)
        .ok()
        .and_then(|count| count.trim().parse().ok())
        .unwrap_or(0)
}

/// A move, delete or hold the holder of a co-edited note made ready for:
/// report how it went with [`Self::finish`].
#[derive(Debug)]
pub struct RekeyTicket {
    done: PathBuf,
    id: String,
}

impl RekeyTicket {
    /// Tells the holder whether the move happened: it follows the note to
    /// the destination, or stays where it was. A hold ends either way.
    pub fn finish(self, ok: bool) {
        let done = RekeyDone { id: self.id, ok };
        if let Ok(bytes) = serde_json::to_vec(&done) {
            let _ = crate::durable_file::replace(&self.done, &bytes);
        }
    }
}

/// Asks the web co-editing session holding `path` (design §9.4) to flush
/// and follow the note to `to`, or with `to: None` to flush and give the
/// note up, and waits up to `wait` for it to be ready. `Ok(None)` when no
/// co-editing session holds the note (another connector's session is not
/// asked) or, for a delete, once the holder let go; `Ok(Some(ticket))` for
/// a move, which the caller reports with [`RekeyTicket::finish`].
///
/// # Errors
///
/// `live_session_busy` when the holder refused or did not answer in time;
/// I/O errors.
pub fn request_flush_rekey(
    paths: &VaultPaths,
    path: &str,
    to: Option<&str>,
    wait: Duration,
) -> Result<Option<RekeyTicket>, AppError> {
    request(
        paths,
        path,
        &RekeyRequest {
            id: ulid::Ulid::new().to_string(),
            to: to.map(str::to_string),
            hold: false,
        },
        wait,
    )
}

/// Asks the web co-editing session holding `path` to flush and then leave
/// the file alone, neither flushing nor looking at it, until the returned
/// ticket is finished (design §18): a script transaction writes uncommitted
/// states into the vault, which the document must not take up. Edits made
/// meanwhile stay in the document and merge with what the file holds when
/// the hold ends. `Ok(None)` when no co-editing session holds the note.
///
/// # Errors
///
/// `live_session_busy` when the holder refused or did not answer in time;
/// I/O errors.
pub fn request_hold(
    paths: &VaultPaths,
    path: &str,
    wait: Duration,
) -> Result<Option<RekeyTicket>, AppError> {
    request(
        paths,
        path,
        &RekeyRequest {
            id: ulid::Ulid::new().to_string(),
            to: None,
            hold: true,
        },
        wait,
    )
}

fn request(
    paths: &VaultPaths,
    path: &str,
    request: &RekeyRequest,
    wait: Duration,
) -> Result<Option<RekeyTicket>, AppError> {
    if holder(paths, path).is_none_or(|record| record.connector != APP_CONNECTOR) {
        return Ok(None);
    }
    let reply_path = session_file(paths, path, "rekey-reply")?;
    // The previous request's report stays: it names its own request, and
    // the holder may not have read it yet (a transaction ending its hold
    // and deleting the note at once).
    let done = session_file(paths, path, "rekey-done")?;
    let bytes = serde_json::to_vec(request).map_err(AppError::operation)?;
    let request_path = session_file(paths, path, "rekey")?;
    crate::durable_file::replace(&request_path, &bytes)?;
    let outcome = await_rekey_reply(paths, path, wait, request, &reply_path, done);
    // A request nobody took up must not reach a later holder of the note, nor
    // outlive the holder that let go meanwhile; a newer request is left alone.
    if read_json::<RekeyRequest>(&request_path).is_some_and(|pending| pending.id == request.id) {
        let _ = std::fs::remove_file(&request_path);
    }
    outcome
}

fn await_rekey_reply(
    paths: &VaultPaths,
    path: &str,
    wait: Duration,
    request: &RekeyRequest,
    reply_path: &Path,
    done: PathBuf,
) -> Result<Option<RekeyTicket>, AppError> {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(reply) =
            read_json::<RekeyReply>(reply_path).filter(|reply| reply.id == request.id)
        {
            return match reply.error {
                Some(error) => Err(AppError::operation_with_code("live_session_busy", error)),
                None if request.to.is_none() && !request.hold => {
                    // A delete is ready once the holder let go of the note.
                    while is_held(paths, path) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Ok(None)
                }
                None => Ok(Some(RekeyTicket {
                    done,
                    id: request.id.clone(),
                })),
            };
        }
        if !is_held(paths, path) {
            // The holder let go (a delete's answer, or it stopped).
            return Ok(None);
        }
        if Instant::now() >= deadline {
            return Err(AppError::operation_with_code(
                "live_session_busy",
                format!("the editors of `{path}` did not get ready in time; try again"),
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(path: &str) -> SessionRecord {
        SessionRecord {
            path: path.to_string(),
            connector: "hedgedoc".into(),
            remote_url: "https://md.example/plan".into(),
            holder: "cli".into(),
            pid: std::process::id(),
            started_unix_ms: 0,
        }
    }

    #[test]
    fn claims_are_exclusive_listed_and_released() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        assert!(!is_held(&paths, "Plan.md"));
        assert!(active_sessions(&paths).unwrap().is_empty());

        let claim = claim(&paths, &record("Plan.md")).unwrap();
        assert!(is_held(&paths, "Plan.md"));
        assert_eq!(active_sessions(&paths).unwrap(), [record("Plan.md")]);
        let second = super::claim(&paths, &record("Plan.md")).unwrap_err();
        assert_eq!(second.code(), Some(STATE_LOCKED));
        assert!(!claim.stop_requested());

        // A stop request is seen by the holder; it times out while held.
        assert!(!request_stop(&paths, "Plan.md", Duration::from_millis(100)).unwrap());
        assert!(claim.stop_requested());
        drop(claim);
        assert!(!is_held(&paths, "Plan.md"));
        assert!(active_sessions(&paths).unwrap().is_empty());
        assert_eq!(
            request_stop(&paths, "Plan.md", Duration::ZERO)
                .unwrap_err()
                .code(),
            Some("not_shared")
        );

        // A leftover stop request does not end the next session.
        let again = super::claim(&paths, &record("Plan.md")).unwrap();
        assert!(!again.stop_requested());
    }

    #[test]
    fn an_app_claim_and_a_hedgedoc_share_exclude_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();

        // The app first: a HedgeDoc share is refused and sees who holds it.
        let app = claim_app(&paths, "Plan.md", "daemon").unwrap();
        let refused = claim(&paths, &record("Plan.md")).unwrap_err();
        assert_eq!(refused.code(), Some(STATE_LOCKED));
        let held = holder(&paths, "Plan.md").unwrap();
        assert_eq!(
            (held.connector.as_str(), held.holder.as_str()),
            (APP_CONNECTOR, "daemon")
        );
        assert!(held.remote_url.is_empty());
        // `vulcan hedgedoc sessions` lists app claims too.
        assert_eq!(active_sessions(&paths).unwrap(), [held]);
        // A second listener process cannot co-edit it either.
        assert_eq!(
            claim_app(&paths, "Plan.md", "app").unwrap_err().code(),
            Some(STATE_LOCKED)
        );
        drop(app);
        assert!(holder(&paths, "Plan.md").is_none());

        // A HedgeDoc share first: the app is refused and learns the holder.
        let share = claim(&paths, &record("Plan.md")).unwrap();
        assert_eq!(
            claim_app(&paths, "Plan.md", "daemon").unwrap_err().code(),
            Some(STATE_LOCKED)
        );
        assert_eq!(holder(&paths, "Plan.md").unwrap().connector, "hedgedoc");
        drop(share);
        assert!(claim_app(&paths, "Plan.md", "daemon").is_ok());
    }

    #[test]
    fn a_flush_rekey_request_is_answered_and_its_outcome_reported() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        // Nobody holds the note: nothing to ask.
        assert!(
            request_flush_rekey(&paths, "Plan.md", Some("New.md"), Duration::ZERO)
                .unwrap()
                .is_none()
        );
        // A HedgeDoc share is not asked either.
        let share = claim(&paths, &record("Plan.md")).unwrap();
        assert!(
            request_flush_rekey(&paths, "Plan.md", Some("New.md"), Duration::ZERO)
                .unwrap()
                .is_none()
        );
        assert_eq!(editors(&paths, "Plan.md"), 0);
        drop(share);

        let app = claim_app(&paths, "Plan.md", "daemon").unwrap();
        app.set_editors(2);
        assert_eq!(editors(&paths, "Plan.md"), 2);
        assert!(app.rekey_requested().is_none());
        let holder_paths = paths.clone();
        let requester = std::thread::spawn(move || {
            request_flush_rekey(
                &holder_paths,
                "Plan.md",
                Some("New.md"),
                Duration::from_secs(10),
            )
        });
        let request = loop {
            if let Some(request) = app.rekey_requested() {
                break request;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(request.to.as_deref(), Some("New.md"));
        assert_eq!(app.rekey_done(&request.id), None);
        app.answer_rekey(&request.id, Ok(())).unwrap();
        assert!(app.rekey_requested().is_none(), "answered");
        let ticket = requester
            .join()
            .unwrap()
            .unwrap()
            .expect("a move gets a ticket");
        ticket.finish(true);
        assert_eq!(app.rekey_done(&request.id), Some(true));

        // A refusal and a holder that never answers are busy.
        let holder_paths = paths.clone();
        let requester = std::thread::spawn(move || {
            request_flush_rekey(&holder_paths, "Plan.md", None, Duration::from_secs(10))
        });
        let request = loop {
            if let Some(request) = app.rekey_requested() {
                break request;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        app.answer_rekey(&request.id, Err("unflushed".into()))
            .unwrap();
        assert_eq!(
            requester.join().unwrap().unwrap_err().code(),
            Some("live_session_busy")
        );
        assert_eq!(
            request_flush_rekey(&paths, "Plan.md", None, Duration::from_millis(50))
                .unwrap_err()
                .code(),
            Some("live_session_busy")
        );

        // A delete is ready once the holder lets go.
        let holder_paths = paths.clone();
        let requester = std::thread::spawn(move || {
            request_flush_rekey(&holder_paths, "Plan.md", None, Duration::from_secs(10))
        });
        while app.rekey_requested().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(app);
        assert!(requester.join().unwrap().unwrap().is_none());
        assert_eq!(editors(&paths, "Plan.md"), 0);
        let leftovers: Vec<_> =
            std::fs::read_dir(crate::device_state::path(&paths, &sessions_relative()).unwrap())
                .unwrap()
                .flatten()
                .map(|entry| entry.file_name())
                .filter(|name| !name.to_string_lossy().ends_with(".lock"))
                .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
