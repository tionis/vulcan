//! Moves and deletes of co-edited notes (design §9.4): the move and delete
//! workflows ask the process co-editing the note to flush first and to
//! follow the note to its new path (or give it up), and re-key or end a
//! parked epoch themselves, so editors keep their document across a
//! rename and a client resuming at the old path finds it by its epoch.

use super::log::{CollabStore, EpochState};
use crate::integrations::live::now_unix_ms;
use crate::integrations::sessions::{self, RekeyTicket};
use crate::state_lock::{StateLock, STATE_LOCKED};
use crate::AppError;
use std::time::Duration;
use vulcan_core::VaultPaths;

/// How long a move or delete waits for the editors' process to flush.
const READY_WAIT: Duration = Duration::from_secs(10);

/// A move made ready for: report how it went with [`Self::finish`].
#[derive(Debug, Default)]
pub struct MoveGuard {
    ticket: Option<RekeyTicket>,
    parked: Option<ParkedMove>,
}

#[derive(Debug)]
struct ParkedMove {
    store: CollabStore,
    _lock: StateLock,
    from: String,
    to: String,
}

impl MoveGuard {
    /// Tells the editors' process whether the note moved (it follows the
    /// note or stays), and re-keys a parked epoch when it did.
    pub fn finish(self, moved: bool) {
        if let Some(ticket) = self.ticket {
            ticket.finish(moved);
        }
        if let Some(parked) = self.parked.filter(|_| moved) {
            let _ = parked.store.update_index(|index| {
                index.rekey(&parked.from, &parked.to, now_unix_ms());
            });
        }
    }
}

/// Before moving `from` to `to`: a live document flushes and gets ready to
/// follow; a parked epoch is locked so nobody revives it mid-move.
///
/// # Errors
///
/// `live_session_busy` when the editors' process does not get ready in
/// time or another process is reviving the parked epoch.
pub fn before_move(paths: &VaultPaths, from: &str, to: &str) -> Result<MoveGuard, AppError> {
    if let Some(ticket) = sessions::request_flush_rekey(paths, from, Some(to), READY_WAIT)? {
        return Ok(MoveGuard {
            ticket: Some(ticket),
            parked: None,
        });
    }
    let Some((store, epoch)) = indexed_epoch(paths, from, None)? else {
        return Ok(MoveGuard::default());
    };
    let lock = lock(&store, &epoch, from)?;
    Ok(MoveGuard {
        ticket: None,
        parked: Some(ParkedMove {
            store,
            _lock: lock,
            from: from.to_string(),
            to: to.to_string(),
        }),
    })
}

/// Before deleting `path`: a live document flushes, closes its editors with
/// `deleted` and keeps its text as a recovery record; a parked epoch ends
/// (its text is the file's) and its log goes.
///
/// # Errors
///
/// `live_session_busy` when the editors' process does not let go in time.
pub fn before_delete(paths: &VaultPaths, path: &str) -> Result<(), AppError> {
    sessions::request_flush_rekey(paths, path, None, READY_WAIT)?;
    let Some((store, epoch)) = indexed_epoch(paths, path, Some(EpochState::Parked))? else {
        return Ok(());
    };
    let lock = lock(&store, &epoch, path)?;
    store.update_index(|index| index.end(&epoch, path, true, now_unix_ms()))?;
    store.remove_log(&epoch)?;
    drop(lock);
    Ok(())
}

/// How many editors have `path` open, in any process on this device, for
/// move and delete previews.
#[must_use]
pub fn live_editors(paths: &VaultPaths, path: &str) -> usize {
    sessions::editors(paths, path)
}

fn indexed_epoch(
    paths: &VaultPaths,
    path: &str,
    state: Option<EpochState>,
) -> Result<Option<(CollabStore, String)>, AppError> {
    let store = CollabStore::open(paths)?;
    let epoch = store
        .index()?
        .paths
        .get(path)
        .filter(|entry| state.is_none_or(|state| entry.state == state))
        .map(|entry| entry.epoch.clone());
    Ok(epoch.map(|epoch| (store, epoch)))
}

fn lock(store: &CollabStore, epoch: &str, path: &str) -> Result<StateLock, AppError> {
    store.lock_epoch(epoch).map_err(|error| {
        if error.code() == Some(STATE_LOCKED) {
            AppError::operation_with_code(
                "live_session_busy",
                format!("`{path}` is being opened for co-editing; try again"),
            )
        } else {
            error
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collab::log::EpochState;

    fn store() -> (tempfile::TempDir, VaultPaths, CollabStore) {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        let store = CollabStore::open(&paths).unwrap();
        (dir, paths, store)
    }

    #[test]
    fn a_parked_epoch_follows_a_move_that_happened_and_ends_with_a_delete() {
        let (_dir, paths, store) = store();
        store
            .update_index(|index| index.set("A.md", "E1", EpochState::Parked, 1))
            .unwrap();
        // A move that failed leaves the epoch where it was.
        before_move(&paths, "A.md", "B.md").unwrap().finish(false);
        assert!(store.index().unwrap().paths.contains_key("A.md"));
        // While the move runs, nobody can revive the epoch.
        let guard = before_move(&paths, "A.md", "B.md").unwrap();
        assert_eq!(
            store.lock_epoch("E1").unwrap_err().code(),
            Some(STATE_LOCKED)
        );
        guard.finish(true);
        let index = store.index().unwrap();
        assert!(!index.paths.contains_key("A.md"));
        assert_eq!(index.paths["B.md"].epoch, "E1");

        before_delete(&paths, "B.md").unwrap();
        let index = store.index().unwrap();
        assert!(index.paths.is_empty());
        assert_eq!(index.flushed("E1"), Some(true));
        // Notes nobody co-edits move and go as before.
        before_move(&paths, "C.md", "D.md").unwrap().finish(true);
        before_delete(&paths, "C.md").unwrap();
        assert_eq!(live_editors(&paths, "C.md"), 0);
    }
}
