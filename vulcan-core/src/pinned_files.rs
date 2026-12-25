//! Files a trusted run reads from an approved snapshot instead of the disk.
//!
//! Under trusted-commit execution (Roadmap 10.8) a scheduled run must use the
//! shared configuration and the scripts (policy hooks, link transforms) of
//! the signed commit, never what an unsigned change left in the working tree.
//! [`with_pinned_files`] installs a [`PinnedFiles`] source for the current
//! thread while the run executes; the configuration loader and the script
//! readers consult it first.
//!
//! A script read while a source is installed never falls back to the disk:
//! a path the source does not cover fails, so code nobody approved cannot
//! run. Configuration reads the source does not cover (device files such as
//! `config.local.toml` or `daemon.toml`) still come from the disk.

use std::cell::RefCell;
use std::io;
use std::path::Path;
use std::rc::Rc;

/// Where a trusted run's files come from.
pub trait PinnedFiles {
    /// The approved bytes of `path`: `Some(Ok(bytes))` for a file of the
    /// snapshot, `Some(Err(NotFound))` for a path the snapshot covers but
    /// lacks, and `None` for a path outside the snapshot.
    fn read(&self, path: &Path) -> Option<io::Result<Vec<u8>>>;
}

thread_local! {
    static PINNED: RefCell<Option<Rc<dyn PinnedFiles>>> = const { RefCell::new(None) };
}

/// Restores the previous source when the scope ends, also on a panic.
struct Restore(Option<Rc<dyn PinnedFiles>>);

impl Drop for Restore {
    fn drop(&mut self) {
        let previous = self.0.take();
        PINNED.with(|pinned| *pinned.borrow_mut() = previous);
    }
}

/// Runs `run` with `files` as this thread's pinned source.
pub fn with_pinned_files<T>(files: Rc<dyn PinnedFiles>, run: impl FnOnce() -> T) -> T {
    let previous = PINNED.with(|pinned| pinned.borrow_mut().replace(files));
    let _restore = Restore(previous);
    run()
}

/// Whether a pinned source is installed on this thread.
#[must_use]
pub fn is_active() -> bool {
    PINNED.with(|pinned| pinned.borrow().is_some())
}

fn lookup(path: &Path) -> Option<io::Result<Vec<u8>>> {
    let source = PINNED.with(|pinned| pinned.borrow().clone())?;
    source.read(path)
}

fn into_string(bytes: Vec<u8>) -> io::Result<String> {
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// A configuration file: the pinned bytes when the source covers `path`,
/// otherwise the disk. `Ok(None)` means the file does not exist.
pub(crate) fn read_config(path: &Path) -> io::Result<Option<String>> {
    match lookup(path) {
        Some(Ok(bytes)) => into_string(bytes).map(Some),
        Some(Err(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Some(Err(error)) => Err(error),
        None if !path.exists() => Ok(None),
        None => std::fs::read_to_string(path).map(Some),
    }
}

/// A script the run executes: the pinned bytes, or with no source installed,
/// `read_disk()`. With a source installed, a path it does not cover fails
/// rather than reading the disk.
pub fn read_script(
    path: &Path,
    read_disk: impl FnOnce() -> io::Result<String>,
) -> io::Result<String> {
    if !is_active() {
        return read_disk();
    }
    match lookup(path) {
        Some(Ok(bytes)) => into_string(bytes),
        Some(Err(error)) if error.kind() == io::ErrorKind::NotFound => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is not in the signed snapshot", path.display()),
        )),
        Some(Err(error)) => Err(error),
        None => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is outside the signed snapshot, so a trusted run does not execute it",
                path.display()
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Fixed {
        root: PathBuf,
    }

    impl PinnedFiles for Fixed {
        fn read(&self, path: &Path) -> Option<io::Result<Vec<u8>>> {
            let relative = path.strip_prefix(&self.root).ok()?;
            Some(match relative.to_str() {
                Some("hook.js") => Ok(b"signed".to_vec()),
                _ => Err(io::Error::from(io::ErrorKind::NotFound)),
            })
        }
    }

    #[test]
    fn scripts_come_from_the_source_and_never_fall_back_to_the_disk() {
        let source = Rc::new(Fixed {
            root: PathBuf::from("/vault"),
        });
        let disk = || Ok("working tree".to_string());
        assert_eq!(
            read_script(Path::new("/vault/hook.js"), disk).unwrap(),
            "working tree"
        );
        with_pinned_files(source, || {
            assert!(is_active());
            assert_eq!(
                read_script(Path::new("/vault/hook.js"), disk).unwrap(),
                "signed"
            );
            let missing = read_script(Path::new("/vault/other.js"), disk).unwrap_err();
            assert_eq!(missing.kind(), io::ErrorKind::NotFound);
            let outside = read_script(Path::new("/elsewhere/hook.js"), disk).unwrap_err();
            assert_eq!(outside.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(read_config(Path::new("/vault/missing.toml")).unwrap(), None);
        });
        assert!(!is_active());
    }

    #[test]
    fn the_source_is_removed_after_a_panic() {
        let source = Rc::new(Fixed {
            root: PathBuf::from("/vault"),
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_pinned_files(source, || panic!("run failed"));
        }));
        assert!(result.is_err());
        assert!(!is_active());
    }
}
