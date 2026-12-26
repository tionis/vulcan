use crate::VaultPaths;
use fs2::FileExt;
use std::cell::RefCell;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

#[derive(Debug)]
pub struct WriteLockGuard {
    file: File,
    // Released after the vault lock, so queued readers enter only once the
    // write section is over.
    _intent: File,
}

#[derive(Debug)]
pub struct ReadLockGuard {
    _held: Arc<HeldReadLock>,
}

/// The shared vault lock one acquisition took, released once the last guard
/// sharing it is dropped.
#[derive(Debug)]
struct HeldReadLock(File);

thread_local! {
    /// The read locks this thread took, by lock file. A thread that holds a
    /// vault's read lock and asks for it again shares the lock it holds
    /// instead of passing the turnstile once more: a writer waiting there
    /// waits for this very lock, so the second request would wait for it
    /// forever. A request gate holding the lock while the read it guards
    /// takes it again deadlocked against a watcher's scan that way.
    static HELD_READ_LOCKS: RefCell<Vec<(PathBuf, Weak<HeldReadLock>)>> =
        const { RefCell::new(Vec::new()) };
}

/// A guard sharing the read lock this thread already holds on `path`.
fn held_read_lock(path: &Path) -> Option<ReadLockGuard> {
    HELD_READ_LOCKS.with(|held| {
        let mut held = held.borrow_mut();
        held.retain(|(_, lock)| lock.strong_count() > 0);
        held.iter()
            .find(|(held_path, _)| held_path == path)
            .and_then(|(_, lock)| lock.upgrade())
            .map(|held| ReadLockGuard { _held: held })
    })
}

/// Remember the read lock this thread just took on `path`.
fn hold_read_lock(path: PathBuf, file: File) -> ReadLockGuard {
    let held = Arc::new(HeldReadLock(file));
    HELD_READ_LOCKS.with(|locks| {
        locks.borrow_mut().push((path, Arc::downgrade(&held)));
    });
    ReadLockGuard { _held: held }
}

/// Advisory locks grant no priority, so a steady stream of overlapping
/// readers could starve a writer indefinitely. Writers therefore first take
/// the intent lock exclusively; readers pass through it (shared) on their way
/// to the vault lock and release it at once. A waiting writer thus blocks new
/// readers while those already inside drain. The vault lock is only ever held
/// exclusively by an intent holder, so the turnstile cannot deadlock.
fn open_lock(path: PathBuf) -> Result<File, std::io::Error> {
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
}

pub fn acquire_write_lock(paths: &VaultPaths) -> Result<WriteLockGuard, std::io::Error> {
    validate_lock_directory(paths)?;
    let path = lock_file_path(paths)?;
    let intent = open_lock(path.with_file_name(INTENT_FILE_NAME))?;
    intent.lock_exclusive()?;
    let file = open_lock(path)?;
    file.lock_exclusive()?;

    Ok(WriteLockGuard {
        file,
        _intent: intent,
    })
}

/// [`acquire_write_lock`] that gives up after `timeout`: `None` when readers
/// or another writer kept the vault until then.
pub fn acquire_write_lock_within(
    paths: &VaultPaths,
    timeout: std::time::Duration,
) -> Result<Option<WriteLockGuard>, std::io::Error> {
    validate_lock_directory(paths)?;
    let path = lock_file_path(paths)?;
    let deadline = std::time::Instant::now() + timeout;
    let intent = open_lock(path.with_file_name(INTENT_FILE_NAME))?;
    if !lock_before(&intent, deadline, fs2::FileExt::try_lock_exclusive)? {
        return Ok(None);
    }
    let file = open_lock(path)?;
    if !lock_before(&file, deadline, fs2::FileExt::try_lock_exclusive)? {
        return Ok(None);
    }
    Ok(Some(WriteLockGuard {
        file,
        _intent: intent,
    }))
}

pub fn acquire_read_lock(paths: &VaultPaths) -> Result<ReadLockGuard, std::io::Error> {
    validate_lock_directory(paths)?;
    let path = lock_file_path(paths)?;
    if let Some(guard) = held_read_lock(&path) {
        return Ok(guard);
    }
    let intent = open_lock(path.with_file_name(INTENT_FILE_NAME))?;
    fs2::FileExt::lock_shared(&intent)?;
    let file = open_lock(path.clone())?;
    fs2::FileExt::lock_shared(&file)?;
    drop(intent);

    Ok(hold_read_lock(path, file))
}

/// [`acquire_read_lock`] that gives up after `timeout`: `None` when a writer
/// still holds the vault (or waits for it) by then. A request that must answer
/// within a deadline uses this, so a stuck write section turns into a clear
/// error instead of a request that never returns. It keeps the writer
/// preference: a waiting writer still goes first.
pub fn acquire_read_lock_within(
    paths: &VaultPaths,
    timeout: std::time::Duration,
) -> Result<Option<ReadLockGuard>, std::io::Error> {
    validate_lock_directory(paths)?;
    let path = lock_file_path(paths)?;
    if let Some(guard) = held_read_lock(&path) {
        return Ok(Some(guard));
    }
    let deadline = std::time::Instant::now() + timeout;
    let intent = open_lock(path.with_file_name(INTENT_FILE_NAME))?;
    if !lock_shared_before(&intent, deadline)? {
        return Ok(None);
    }
    let file = open_lock(path.clone())?;
    if !lock_shared_before(&file, deadline)? {
        return Ok(None);
    }
    drop(intent);
    Ok(Some(hold_read_lock(path, file)))
}

/// Polls for a shared lock on `file` until `deadline`.
fn lock_shared_before(file: &File, deadline: std::time::Instant) -> Result<bool, std::io::Error> {
    lock_before(file, deadline, fs2::FileExt::try_lock_shared)
}

/// Polls `try_lock` on `file` until `deadline`; false if it stayed contended.
fn lock_before(
    file: &File,
    deadline: std::time::Instant,
    try_lock: fn(&File) -> Result<(), std::io::Error>,
) -> Result<bool, std::io::Error> {
    const POLL: std::time::Duration = std::time::Duration::from_millis(25);
    loop {
        match try_lock(file) {
            Ok(()) => return Ok(true),
            Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Ok(false);
                }
                std::thread::sleep(POLL.min(deadline - now));
            }
            Err(error) => return Err(error),
        }
    }
}

/// Take the shared vault lock only if no writer holds it, without passing
/// the writer turnstile; `None` while a write section is active.
pub fn try_acquire_read_lock(paths: &VaultPaths) -> Result<Option<ReadLockGuard>, std::io::Error> {
    validate_lock_directory(paths)?;
    let path = lock_file_path(paths)?;
    if let Some(guard) = held_read_lock(&path) {
        return Ok(Some(guard));
    }
    let file = open_lock(path.clone())?;
    match fs2::FileExt::try_lock_shared(&file) {
        Ok(()) => Ok(Some(hold_read_lock(path, file))),
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Writer-preference turnstile beside the vault lock; device-local like it.
pub const INTENT_FILE_NAME: &str = "write.intent";

#[allow(clippy::unnecessary_wraps)] // Android path resolution and directory creation are fallible.
pub(crate) fn lock_file_path(paths: &VaultPaths) -> Result<PathBuf, std::io::Error> {
    #[cfg(target_os = "android")]
    {
        let state_root = crate::vulcan_user_state_dir().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "cannot determine the private Vulcan state directory for the Android vault lock",
            )
        })?;
        return private_lock_file_path(paths, &state_root);
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(paths.vulcan_dir().join("write.lock"))
    }
}

#[cfg(any(test, target_os = "android"))]
fn private_lock_file_path(
    paths: &VaultPaths,
    state_root: &Path,
) -> Result<PathBuf, std::io::Error> {
    let key = crate::paths::device_local_vault_key(paths.vault_root())?;
    let directory = state_root.join("locks").join(key);
    fs::create_dir_all(&directory)?;
    Ok(directory.join("write.lock"))
}

pub(crate) fn validate_lock_directory(paths: &VaultPaths) -> Result<(), std::io::Error> {
    let metadata = fs::symlink_metadata(paths.vulcan_dir()).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "missing {}. Run `vulcan init` in {} first",
                    paths.vulcan_dir().display(),
                    paths.vault_root().display()
                ),
            )
        } else {
            error
        }
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "expected {} to be a directory. Run `vulcan init` after fixing it",
                paths.vulcan_dir().display()
            ),
        ));
    }
    Ok(())
}

impl Drop for WriteLockGuard {
    fn drop(&mut self) {
        // Every exclusive section advances the cooperating-write epoch before
        // releasing, so readers retaining state can detect any Vulcan write.
        let _ = advance_write_epoch(&self.file);
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

/// Monotonic count of completed exclusive write-lock sections for this vault,
/// across processes. Retained read state compares it to detect cooperating
/// writes without waiting for filesystem notifications. A missing lock file
/// reads as zero. Callers hold the shared read lock for a consistent value.
pub fn read_write_epoch(paths: &VaultPaths) -> Result<u64, std::io::Error> {
    let path = lock_file_path(paths)?;
    match File::open(path) {
        Ok(file) => read_epoch(&file),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

fn read_epoch(mut file: &File) -> Result<u64, std::io::Error> {
    use std::io::{Read, Seek, SeekFrom};

    let mut bytes = [0; 8];
    file.seek(SeekFrom::Start(0))?;
    let mut filled = 0;
    while filled < bytes.len() {
        match file.read(&mut bytes[filled..])? {
            0 => return Ok(0),
            read => filled += read,
        }
    }
    Ok(u64::from_le_bytes(bytes))
}

fn advance_write_epoch(mut file: &File) -> Result<(), std::io::Error> {
    use std::io::{Seek, SeekFrom, Write};

    let next = read_epoch(file)?.wrapping_add(1);
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&next.to_le_bytes())
}

impl Drop for HeldReadLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn write_sections_advance_the_shared_epoch() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let paths = VaultPaths::new(temporary.path());
        assert_eq!(read_write_epoch(&paths).unwrap(), 0);
        fs::create_dir(paths.vulcan_dir()).expect("coordination directory");
        drop(acquire_read_lock(&paths).expect("read lock"));
        assert_eq!(read_write_epoch(&paths).unwrap(), 0);
        drop(acquire_write_lock(&paths).expect("write lock"));
        drop(acquire_write_lock(&paths).expect("write lock"));
        assert_eq!(read_write_epoch(&paths).unwrap(), 2);
    }

    #[test]
    fn a_bounded_read_gives_up_while_a_writer_holds_the_vault() {
        use std::time::{Duration, Instant};
        let temporary = tempfile::tempdir().expect("temporary directory");
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir(paths.vulcan_dir()).expect("coordination directory");
        let writer = acquire_write_lock(&paths).expect("write lock");
        let start = Instant::now();
        let read = acquire_read_lock_within(&paths, Duration::from_millis(100)).expect("read");
        assert!(read.is_none());
        let waited = start.elapsed();
        assert!(
            waited >= Duration::from_millis(100),
            "gave up after {waited:?}"
        );
        // The writer never leaves on its own: any bound proves the give-up.
        assert!(
            waited < vulcan_test_support::patient(Duration::from_secs(10)),
            "waited {waited:?}"
        );
        drop(writer);
        assert!(acquire_read_lock_within(&paths, Duration::from_millis(100))
            .expect("read")
            .is_some());
        // Readers share: a held read lock does not stop another bounded read.
        let first = acquire_read_lock(&paths).expect("read lock");
        assert!(acquire_read_lock_within(&paths, Duration::ZERO)
            .expect("read")
            .is_some());
        drop(first);
    }

    #[test]
    fn a_bounded_write_gives_up_while_another_writer_holds_the_vault() {
        use std::time::Duration;
        let temporary = tempfile::tempdir().expect("temporary directory");
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir(paths.vulcan_dir()).expect("coordination directory");
        let other = acquire_write_lock(&paths).expect("write lock");
        assert!(acquire_write_lock_within(&paths, Duration::from_millis(50))
            .expect("write")
            .is_none());
        drop(other);
        let reader = acquire_read_lock(&paths).expect("read lock");
        assert!(acquire_write_lock_within(&paths, Duration::from_millis(50))
            .expect("write")
            .is_none());
        drop(reader);
        // Giving up released the turnstile: readers are not shut out.
        drop(acquire_read_lock(&paths).expect("read lock"));
        assert!(acquire_write_lock_within(&paths, Duration::from_millis(50))
            .expect("write")
            .is_some());
    }

    #[test]
    fn overlapping_readers_cannot_starve_a_writer() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};
        let temporary = tempfile::tempdir().expect("temporary directory");
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir(paths.vulcan_dir()).expect("coordination directory");
        let stop = AtomicBool::new(false);
        let waited = std::thread::scope(|threads| {
            // Staggered readers keep the shared lock continuously held.
            for offset in 0..4 {
                let (paths, stop) = (&paths, &stop);
                threads.spawn(move || {
                    std::thread::sleep(Duration::from_millis(offset * 5));
                    while !stop.load(Ordering::SeqCst) {
                        let _guard = acquire_read_lock(paths).expect("read lock");
                        std::thread::sleep(Duration::from_millis(20));
                    }
                });
            }
            std::thread::sleep(Duration::from_millis(100));
            let start = Instant::now();
            let guard = acquire_write_lock(&paths).expect("write lock");
            let waited = start.elapsed();
            drop(guard);
            // Readers proceed again once the writer leaves.
            drop(acquire_read_lock(&paths).expect("read lock"));
            stop.store(true, Ordering::SeqCst);
            waited
        });
        // Starved, the writer would wait until the readers stop, which they
        // only do after it got the lock.
        assert!(
            waited < vulcan_test_support::patient(Duration::from_secs(10)),
            "writer waited {waited:?}"
        );
    }

    /// Waits until a writer has passed the turnstile and waits for the vault.
    fn wait_for_waiting_writer(paths: &VaultPaths) {
        let intent = open_lock(
            lock_file_path(paths)
                .unwrap()
                .with_file_name(INTENT_FILE_NAME),
        )
        .unwrap();
        let deadline =
            std::time::Instant::now() + vulcan_test_support::patient(Duration::from_secs(10));
        while fs2::FileExt::try_lock_shared(&intent).is_ok() {
            fs2::FileExt::unlock(&intent).unwrap();
            assert!(
                std::time::Instant::now() < deadline,
                "the writer never waited"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_reader_takes_its_lock_again_past_a_waiting_writer() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir(paths.vulcan_dir()).expect("coordination directory");
        let outer = acquire_read_lock(&paths).expect("read lock");
        std::thread::scope(|threads| {
            let writer = threads.spawn(|| drop(acquire_write_lock(&paths).expect("write lock")));
            wait_for_waiting_writer(&paths);
            // A second turn through the turnstile would wait for the writer,
            // which waits for `outer`: every form shares the held lock.
            let (sender, receiver) = std::sync::mpsc::channel();
            let other = &paths;
            threads.spawn(move || {
                drop(acquire_read_lock(other).expect("read lock"));
                sender.send(()).unwrap();
            });
            // That thread holds nothing, so it waits behind the writer.
            assert!(receiver.recv_timeout(Duration::from_millis(200)).is_err());
            // Bounded first, so a regression fails instead of hanging.
            assert!(acquire_read_lock_within(&paths, Duration::from_secs(1))
                .expect("bounded read")
                .is_some());
            assert!(try_acquire_read_lock(&paths).expect("try read").is_some());
            let nested = acquire_read_lock(&paths).expect("nested read lock");
            // The lock stays held until its last guard goes.
            drop(outer);
            std::thread::sleep(Duration::from_millis(50));
            assert!(!writer.is_finished());
            drop(nested);
            writer.join().unwrap();
            receiver
                .recv_timeout(vulcan_test_support::patient(Duration::from_secs(10)))
                .expect("the other reader enters once the writer left");
        });
        // Released, the lock is taken afresh.
        drop(acquire_write_lock(&paths).expect("write lock"));
        drop(acquire_read_lock(&paths).expect("read lock"));
    }

    #[test]
    fn acquiring_a_lock_does_not_scaffold_or_change_vault_inputs() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir(paths.vulcan_dir()).expect("minimal coordination directory");

        let guard = acquire_write_lock(&paths).expect("write lock");

        assert!(paths.vulcan_dir().join("write.lock").is_file());
        assert!(paths.vulcan_dir().join(INTENT_FILE_NAME).is_file());
        assert!(!paths.gitignore_file().exists());
        assert!(!paths.reports_dir().exists());
        drop(guard);
    }

    #[test]
    fn private_lock_path_is_stable_for_equivalent_vault_paths() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault");
        let state = temporary.path().join("private-state");
        let direct = private_lock_file_path(&VaultPaths::new(&vault), &state).expect("lock path");
        fs::create_dir(vault.join("subdir")).expect("subdir");
        let equivalent = private_lock_file_path(
            &VaultPaths::new(vault.join(".").join("subdir").join("..")),
            &state,
        )
        .expect("equivalent lock path");
        assert_eq!(direct, equivalent);
        assert!(direct.starts_with(state));
        assert!(!vault.join(".vulcan/write.lock").exists());
    }
}
