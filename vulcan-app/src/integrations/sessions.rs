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

impl SessionClaim {
    /// Whether a stop request ([`request_stop`]) asked this session to end.
    #[must_use]
    pub fn stop_requested(&self) -> bool {
        self.stop.exists()
    }
}

impl Drop for SessionClaim {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.record);
        let _ = std::fs::remove_file(&self.stop);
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
}
