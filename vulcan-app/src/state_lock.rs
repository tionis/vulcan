//! Exclusive, non-blocking locks on integration state files.
//!
//! Route runs, Outline publication and pull state, and Git wiki clones each
//! guard their durable state with a `.lock` file beside it. The lock is an
//! advisory OS lock (released when the process exits, even after a crash),
//! taken without waiting: a second run fails at once with `state_locked`
//! instead of queueing behind the first.

use crate::AppError;
use fs2::FileExt;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

/// The code of the error returned when another process holds the lock.
pub const STATE_LOCKED: &str = "state_locked";

/// A held lock; dropping it releases the lock.
#[derive(Debug)]
pub struct StateLock {
    file: File,
    path: PathBuf,
}

impl StateLock {
    /// Locks `path`, creating it and its directory as needed. `busy` names
    /// what is locked, as in "integration route `x` is already running".
    ///
    /// # Errors
    ///
    /// `state_locked` when another process holds the lock; an I/O error when
    /// the lock file cannot be created.
    pub fn acquire(path: &Path, busy: impl FnOnce() -> String) -> Result<Self, AppError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(AppError::operation)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(AppError::operation)?;
        file.try_lock_exclusive()
            .map_err(|_| AppError::operation_with_code(STATE_LOCKED, busy()))?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_holder_is_refused_until_the_first_drops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/route.lock");
        let first = StateLock::acquire(&path, || "busy".into()).unwrap();
        assert_eq!(first.path(), path);
        let refused = StateLock::acquire(&path, || "route `r` is busy".into()).unwrap_err();
        assert_eq!(refused.code(), Some(STATE_LOCKED));
        assert_eq!(refused.message(), "route `r` is busy");
        drop(first);
        StateLock::acquire(&path, || "busy".into()).unwrap();
    }
}
