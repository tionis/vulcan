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

/// How long a move or delete waits for the editors' process to answer:
/// longer than that process waits for its flush, so the answer it gives
/// when the flush does not come (a delete's recovery record, a move's
/// error) arrives instead of a timeout.
pub(super) const READY_WAIT: Duration = Duration::from_secs(15);
const _: () = assert!(READY_WAIT.as_millis() > super::service::REKEY_FLUSH_WAIT.as_millis());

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

    /// For a move someone else makes and may never report (an editor's own
    /// rename): the note moved when `to` exists and `from` no longer does.
    pub fn finish_as_found(self, paths: &VaultPaths, from: &str, to: &str) {
        let root = paths.vault_root();
        self.finish(!root.join(from).exists() && root.join(to).exists());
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

/// A co-edited note held for a script transaction: the editors' document
/// leaves the file alone until the guard is released or dropped.
#[derive(Debug)]
pub struct HoldGuard {
    ticket: Option<RekeyTicket>,
}

impl HoldGuard {
    /// Ends the hold: the document looks at the file again.
    pub fn release(mut self) {
        if let Some(ticket) = self.ticket.take() {
            ticket.finish(true);
        }
    }
}

impl Drop for HoldGuard {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket.take() {
            ticket.finish(true);
        }
    }
}

/// Before a script transaction first changes `path` (design §18): a live
/// document flushes, so its text is what the transaction starts from and
/// rolls back to, and then neither flushes nor looks at the file until the
/// guard goes. `None` when nobody co-edits the note in a live document.
///
/// # Errors
///
/// `live_session_busy` when the editors' process does not get ready in
/// time.
pub fn hold(paths: &VaultPaths, path: &str) -> Result<Option<HoldGuard>, AppError> {
    Ok(
        sessions::request_hold(paths, path, READY_WAIT)?.map(|ticket| HoldGuard {
            ticket: Some(ticket),
        }),
    )
}

/// How many editors have `path` open, in any process on this device, for
/// move and delete previews.
#[must_use]
pub fn live_editors(paths: &VaultPaths, path: &str) -> usize {
    sessions::editors(paths, path)
}

/// The co-edited notes a connector run moves or deletes (design §9.4), made
/// ready before the run takes the vault write lock: an editors' process
/// with unsaved text flushes through the note-write workflow, which needs
/// that lock. A run that planned without the lock prepares its planned
/// moves and deletes, takes the lock, checks its notes as before (so text
/// the editors just saved stops the run like any local edit), and asks for
/// each guard as it moves or deletes. What it did not prepare is made ready
/// then; that works under the lock while the editors have nothing unsaved.
/// Guards still held when the run ends report that their note stayed.
#[derive(Debug, Default)]
pub struct ConnectorMoves {
    moves: Vec<(String, String, MoveGuard)>,
    deletes: Vec<String>,
}

impl ConnectorMoves {
    /// Makes the notes of `moves` (`from`, `to`) ready to move and those of
    /// `deletes` ready to go; notes nobody co-edits cost a lookup each.
    ///
    /// # Errors
    ///
    /// `live_session_busy` as [`before_move`] and [`before_delete`]; guards
    /// already made ready report that their note stayed.
    pub fn prepare<'a>(
        paths: &VaultPaths,
        moves: impl IntoIterator<Item = (&'a str, &'a str)>,
        deletes: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, AppError> {
        let mut prepared = Self::default();
        for (from, to) in moves {
            let guard = before_move(paths, from, to)?;
            prepared
                .moves
                .push((from.to_string(), to.to_string(), guard));
        }
        for path in deletes {
            before_delete(paths, path)?;
            prepared.deletes.push(path.to_string());
        }
        Ok(prepared)
    }

    /// The guard for moving `from` to `to`: the one prepared, or one made
    /// now. Report how the move went with [`MoveGuard::finish`].
    ///
    /// # Errors
    ///
    /// `live_session_busy` as [`before_move`].
    pub fn before_move(
        &mut self,
        paths: &VaultPaths,
        from: &str,
        to: &str,
    ) -> Result<MoveGuard, AppError> {
        match self
            .moves
            .iter()
            .position(|(source, destination, _)| source == from && destination == to)
        {
            Some(index) => Ok(self.moves.swap_remove(index).2),
            None => before_move(paths, from, to),
        }
    }

    /// Before deleting `path`: nothing more when it was prepared.
    ///
    /// # Errors
    ///
    /// `live_session_busy` as [`before_delete`].
    pub fn before_delete(&mut self, paths: &VaultPaths, path: &str) -> Result<(), AppError> {
        match self.deletes.iter().position(|prepared| prepared == path) {
            Some(index) => {
                self.deletes.swap_remove(index);
                Ok(())
            }
            None => before_delete(paths, path),
        }
    }
}

impl Drop for ConnectorMoves {
    fn drop(&mut self) {
        for (_, _, guard) in self.moves.drain(..) {
            guard.finish(false);
        }
    }
}

/// Editors per note for a connector plan's moves and deletes (`from`
/// paths), the notes nobody has open left out.
#[must_use]
pub fn live_editors_of<'a>(
    paths: &VaultPaths,
    notes: impl IntoIterator<Item = &'a str>,
) -> std::collections::BTreeMap<String, usize> {
    notes
        .into_iter()
        .filter_map(|path| {
            let editors = live_editors(paths, path);
            (editors > 0).then(|| (path.to_string(), editors))
        })
        .collect()
}

/// Registers the scripting runtime's co-editing host, once per process, so
/// `vault.refactor.move()` without an app committer and transactions that
/// delete notes carry open editors along like the move and delete
/// workflows, and transactions hold the co-edited notes they change.
pub fn install_js_host() {
    vulcan_core::register_dataview_js_coedit_host(std::sync::Arc::new(JsCoeditHost));
}

struct JsCoeditHost;

impl vulcan_core::DataviewJsCoeditHost for JsCoeditHost {
    fn before_move(
        &self,
        paths: &VaultPaths,
        from: &str,
        to: &str,
    ) -> Result<vulcan_core::DataviewJsMoveFinish, String> {
        let guard = before_move(paths, from, to).map_err(|error| error.to_string())?;
        Ok(Box::new(move |moved| guard.finish(moved)))
    }

    fn before_delete(&self, paths: &VaultPaths, path: &str) -> Result<(), String> {
        before_delete(paths, path).map_err(|error| error.to_string())
    }

    fn hold(
        &self,
        paths: &VaultPaths,
        path: &str,
    ) -> Result<Option<vulcan_core::DataviewJsHoldRelease>, String> {
        let guard = hold(paths, path).map_err(|error| error.to_string())?;
        Ok(guard.map(|guard| -> vulcan_core::DataviewJsHoldRelease {
            Box::new(move || guard.release())
        }))
    }

    fn live_editors(&self, paths: &VaultPaths, path: &str) -> usize {
        live_editors(paths, path)
    }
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

    #[test]
    fn connector_moves_hand_out_prepared_guards_and_release_the_rest() {
        let (_dir, paths, store) = store();
        store
            .update_index(|index| {
                index.set("A.md", "E1", EpochState::Parked, 1);
                index.set("B.md", "E2", EpochState::Parked, 1);
                index.set("C.md", "E3", EpochState::Parked, 1);
            })
            .unwrap();
        let mut moves =
            ConnectorMoves::prepare(&paths, [("A.md", "A2.md"), ("B.md", "B2.md")], ["C.md"])
                .unwrap();
        // Prepared epochs stay locked until the run is done with them.
        assert_eq!(
            store.lock_epoch("E2").unwrap_err().code(),
            Some(STATE_LOCKED)
        );
        // The prepared delete ended its epoch.
        assert!(!store.index().unwrap().paths.contains_key("C.md"));
        moves.before_delete(&paths, "C.md").unwrap();
        moves
            .before_move(&paths, "A.md", "A2.md")
            .unwrap()
            .finish(true);
        // A move the run did not prepare is made ready on the spot.
        moves
            .before_move(&paths, "D.md", "D2.md")
            .unwrap()
            .finish(true);
        drop(moves);
        let index = store.index().unwrap();
        assert_eq!(index.paths["A2.md"].epoch, "E1");
        // The unused guard reported that B.md stayed and let go of it.
        assert_eq!(index.paths["B.md"].epoch, "E2");
        drop(store.lock_epoch("E2").unwrap());
        assert!(live_editors_of(&paths, ["A2.md", "B.md"]).is_empty());
    }
}
