//! The Claude Code channel's durable feed cursor
//! (`docs/design/hub-channel-replay.md` §2): one small JSON file per
//! delivered identity in the user state directory, owned by the newest
//! channel that started with that identity.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

const CURSOR_VERSION: u32 = 1;
/// A cursor not updated for this long is treated as absent, and other
/// channels may remove it.
const STALE: jiff::SignedDuration = jiff::SignedDuration::from_hours(90 * 24);
/// How long a channel waits for the cursor's lock. The lock is only held
/// for a file read or write, never across network or standard output, so
/// a longer wait means a stuck process.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// The file name (without extension) of the cursor for a feed `source`
/// (`local|<stream>` or `remote|<api>|<vault>`) and its `reader`.
#[must_use]
pub fn cursor_key(source: &str, reader: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"vulcan-hub-channel/v1\0");
    hasher.update(source.as_bytes());
    hasher.update(b"\0");
    hasher.update(reader.as_bytes());
    hasher.finalize().to_hex()[..32].to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CursorFile {
    version: u32,
    stream: Option<String>,
    position: u64,
    /// RFC 3339.
    updated: String,
    owner: String,
    pid: u32,
}

/// How a channel starts (`docs/design/hub-channel-replay.md` §3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    /// The cursor to resume after; `None` on a first start, which starts
    /// at the tail.
    pub resume: Option<u64>,
    /// Why the saved cursor was not used, for standard error.
    pub reset: Option<String>,
    /// The previous owner's process is still running (it stops pushing).
    pub replaced_live_owner: bool,
    /// The lock could not be taken within a few seconds, so the cursor was
    /// claimed without it.
    pub claimed_unlocked: bool,
}

/// Who holds the cursor file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    Owned,
    /// Another channel claimed it.
    Displaced,
    /// The file is gone (or unreadable as a cursor): lost, not taken over.
    Missing,
}

/// What became of a save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    Saved,
    /// Another channel claimed the cursor; nothing was written.
    Displaced,
}

/// One channel's claim on a cursor file.
#[derive(Debug, Clone)]
pub struct ChannelCursor {
    dir: PathBuf,
    key: String,
    owner: String,
    stream: Option<String>,
}

impl ChannelCursor {
    /// Claims the cursor `key` in `dir` for a new channel: the newest start
    /// wins. `stream` is the stream fingerprint the hub reports and `tail`
    /// the tail read at this start.
    pub fn claim(
        dir: &Path,
        key: &str,
        stream: Option<&str>,
        tail: u64,
        now: jiff::Timestamp,
    ) -> io::Result<(Self, Claimed)> {
        create_private_dir(dir)?;
        remove_stale(dir, key, now);
        let cursor = Self {
            dir: dir.to_path_buf(),
            key: key.to_string(),
            owner: ulid::Ulid::new().to_string(),
            stream: stream.map(str::to_string),
        };
        // A stuck holder must not keep the new channel from answering
        // `initialize`: after a bounded wait it claims without the lock
        // (the write is still an atomic rename).
        let lock = match cursor.lock() {
            Ok(lock) => Some(lock),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => None,
            Err(error) => return Err(error),
        };
        let previous = read_file(&cursor.json_path())?;
        let mut claimed = Claimed {
            resume: None,
            reset: None,
            replaced_live_owner: false,
            claimed_unlocked: lock.is_none(),
        };
        if let Some(previous) = &previous {
            claimed.replaced_live_owner =
                previous.pid != std::process::id() && process_alive(previous.pid);
            if is_stale(&previous.updated, now) {
                claimed.reset = Some("the saved cursor is over 90 days old".to_string());
            } else if previous.stream.is_some()
                && stream.is_some()
                && previous.stream.as_deref() != stream
            {
                claimed.reset = Some("the hub stream was replaced".to_string());
            } else if previous.position > tail {
                claimed.reset = Some(format!(
                    "the saved cursor {} is past the hub's tail {tail}; the stream was reset",
                    previous.position
                ));
            } else {
                claimed.resume = Some(previous.position);
            }
        }
        cursor.write(claimed.resume.unwrap_or(tail), now)?;
        drop(lock);
        Ok((cursor, claimed))
    }

    /// Whether this channel still owns the cursor.
    pub fn ownership(&self) -> io::Result<Ownership> {
        let _lock = self.lock()?;
        Ok(match read_file(&self.json_path())? {
            Some(file) if file.owner == self.owner => Ownership::Owned,
            Some(_) => Ownership::Displaced,
            None => Ownership::Missing,
        })
    }

    /// Saves `position` as the last event pushed or passed over, unless
    /// another channel claimed the cursor since. A missing file is lost,
    /// not taken over: the save writes it anew with this channel's nonce.
    pub fn save(&self, position: u64, now: jiff::Timestamp) -> io::Result<Saved> {
        let _lock = self.lock()?;
        if read_file(&self.json_path())?.is_some_and(|file| file.owner != self.owner) {
            return Ok(Saved::Displaced);
        }
        self.write(position, now)?;
        Ok(Saved::Saved)
    }

    fn json_path(&self) -> PathBuf {
        self.dir.join(format!("{}.json", self.key))
    }

    /// The cursor's lock, waited for at most [`LOCK_WAIT`]; released when
    /// the file is dropped.
    fn lock(&self) -> io::Result<File> {
        let file = open_lock(&self.dir.join(format!("{}.lock", self.key)))?;
        let deadline = std::time::Instant::now() + LOCK_WAIT;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => return Ok(file),
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the hub channel cursor is locked by a process that does not let go",
                    ))
                }
            }
        }
    }

    fn write(&self, position: u64, now: jiff::Timestamp) -> io::Result<()> {
        let file = CursorFile {
            version: CURSOR_VERSION,
            stream: self.stream.clone(),
            position,
            updated: now.to_string(),
            owner: self.owner.clone(),
            pid: std::process::id(),
        };
        let bytes = serde_json::to_vec(&file).map_err(io::Error::other)?;
        let path = self.json_path();
        let temp = self
            .dir
            .join(format!(".{}.{}.tmp", self.key, std::process::id()));
        let _ = fs::remove_file(&temp);
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        out.write_all(&bytes)?;
        out.sync_all()?;
        drop(out);
        fs::rename(&temp, &path)
    }
}

/// Whether a cursor updated at `updated` is too old to resume; one whose
/// time does not parse is.
fn is_stale(updated: &str, now: jiff::Timestamp) -> bool {
    updated
        .parse::<jiff::Timestamp>()
        .map_or(true, |updated| now.duration_since(updated) > STALE)
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Opens a lock file, refusing a symlink in its place.
fn open_lock(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

/// The cursor file, or `None` when there is none, it is not a regular file,
/// or it does not parse (a first start rewrites it).
fn read_file(path: &Path) -> io::Result<Option<CursorFile>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let bytes = fs::read(path)?;
    Ok(serde_json::from_slice::<CursorFile>(&bytes)
        .ok()
        .filter(|file| file.version == CURSOR_VERSION))
}

/// Removes other keys' cursors that are regular files, over 90 days old and
/// not locked by a running channel.
fn remove_stale(dir: &Path, own: &str, now: jiff::Timestamp) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(key) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        if key == own || key.starts_with('.') {
            continue;
        }
        let Ok(Some(file)) = read_file(&path) else {
            continue;
        };
        if !is_stale(&file.updated, now) {
            continue;
        }
        let lock_path = dir.join(format!("{key}.lock"));
        let Ok(lock) = open_lock(&lock_path) else {
            continue;
        };
        // Only the cursor goes: removing the lock file would let a channel
        // that opens it now lock another inode than one that opened it
        // before.
        if lock.try_lock_exclusive().is_ok() {
            let _ = fs::remove_file(&path);
            let _ = FileExt::unlock(&lock);
        }
    }
}

/// Whether process `pid` still runs; `false` where this cannot be told
/// without `unsafe` (the warning is then skipped).
fn process_alive(pid: u32) -> bool {
    cfg!(target_os = "linux") && Path::new("/proc").join(pid.to_string()).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_800_000_000 + seconds).unwrap()
    }

    #[test]
    fn keys_separate_sources_and_readers() {
        let key = cursor_key("local|abc", "session:a/g1");
        assert_eq!(key.len(), 32);
        assert_ne!(key, cursor_key("local|abc", "session:b/g1"));
        assert_ne!(key, cursor_key("local|abc", "grant:g1"));
        assert_ne!(key, cursor_key("local|abd", "session:a/g1"));
        assert_ne!(
            key,
            cursor_key("remote|https://h/mcp/hub/api|", "session:a/g1")
        );
        assert_eq!(key, cursor_key("local|abc", "session:a/g1"));
    }

    #[test]
    fn a_claim_resumes_starts_fresh_or_resets() {
        let dir = tempfile::tempdir().unwrap();
        let (cursor, first) = ChannelCursor::claim(dir.path(), "k", Some("s1"), 7, at(0)).unwrap();
        assert_eq!(first.resume, None);
        assert_eq!(first.reset, None);
        assert_eq!(cursor.save(9, at(1)).unwrap(), Saved::Saved);
        drop(cursor);

        let (_, resumed) = ChannelCursor::claim(dir.path(), "k", Some("s1"), 12, at(2)).unwrap();
        assert_eq!(resumed.resume, Some(9));
        // A replaced stream, a cursor past the tail read at start, and an
        // old cursor each start fresh.
        let (_, replaced) = ChannelCursor::claim(dir.path(), "k", Some("s2"), 12, at(3)).unwrap();
        assert_eq!(replaced.resume, None);
        assert!(replaced.reset.unwrap().contains("replaced"));
        let (_, at_tail) = ChannelCursor::claim(dir.path(), "k", Some("s2"), 12, at(4)).unwrap();
        assert_eq!(at_tail.resume, Some(12));
        let (_, reset) = ChannelCursor::claim(dir.path(), "k", Some("s2"), 5, at(5)).unwrap();
        assert_eq!(reset.resume, None);
        assert!(reset.reset.unwrap().contains("past the hub's tail"));
        let late = at(6) + jiff::SignedDuration::from_hours(91 * 24);
        let (_, stale) = ChannelCursor::claim(dir.path(), "k", Some("s2"), 5, late).unwrap();
        assert_eq!(stale.resume, None);
        assert!(stale.reset.unwrap().contains("90 days"));
        // A hub that reports no stream is checked by the tail alone.
        let (_, unknown) = ChannelCursor::claim(dir.path(), "k", None, 5, late).unwrap();
        assert_eq!(unknown.resume, Some(5));
    }

    #[test]
    fn the_newest_claim_owns_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let (old, _) = ChannelCursor::claim(dir.path(), "k", None, 3, at(0)).unwrap();
        assert_eq!(old.ownership().unwrap(), Ownership::Owned);
        let (new, _) = ChannelCursor::claim(dir.path(), "k", None, 3, at(1)).unwrap();
        assert_eq!(old.ownership().unwrap(), Ownership::Displaced);
        // The old channel's save after the claim writes nothing.
        assert_eq!(old.save(9, at(2)).unwrap(), Saved::Displaced);
        assert_eq!(new.save(4, at(2)).unwrap(), Saved::Saved);
        assert_eq!(old.ownership().unwrap(), Ownership::Displaced);
        let file = read_file(&dir.path().join("k.json")).unwrap().unwrap();
        assert_eq!(file.position, 4);
        assert_eq!(file.owner, new.owner);
    }

    #[test]
    fn only_stale_unlocked_regular_cursors_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (_, _) = ChannelCursor::claim(dir.path(), "old", None, 1, at(0)).unwrap();
        let (_, _) = ChannelCursor::claim(dir.path(), "held", None, 1, at(0)).unwrap();
        let (_, _) = ChannelCursor::claim(dir.path(), "fresh", None, 1, at(0)).unwrap();
        let later = at(0) + jiff::SignedDuration::from_hours(91 * 24);
        // A channel is writing "held" right now; "fresh" is updated recently.
        let running = open_lock(&dir.path().join("held.lock")).unwrap();
        running.lock_exclusive().unwrap();
        let (fresh, _) = ChannelCursor::claim(dir.path(), "fresh", None, 1, later).unwrap();
        drop(fresh);
        assert!(!dir.path().join("old.json").exists());
        // Its lock file stays, so every channel keeps locking one inode.
        assert!(dir.path().join("old.lock").exists());
        fs::copy(dir.path().join("held.json"), dir.path().join("old.json")).unwrap();
        #[cfg(unix)]
        {
            let target = dir.path().join("elsewhere.json");
            fs::copy(dir.path().join("old.json"), &target).unwrap();
            std::os::unix::fs::symlink(&target, dir.path().join("link.json")).unwrap();
        }
        let (_, _) = ChannelCursor::claim(dir.path(), "new", None, 1, later).unwrap();
        assert!(!dir.path().join("old.json").exists());
        assert!(dir.path().join("held.json").exists());
        assert!(dir.path().join("fresh.json").exists());
        #[cfg(unix)]
        {
            assert!(fs::symlink_metadata(dir.path().join("link.json")).is_ok());
            // The symlink's target is a regular stale file named as a key,
            // and is removed on its own account, never through the link.
            assert!(!dir.path().join("elsewhere.json").exists());
        }
        drop(running);
    }

    #[test]
    fn a_claim_does_not_wait_for_a_stuck_holder() {
        let dir = tempfile::tempdir().unwrap();
        let (old, _) = ChannelCursor::claim(dir.path(), "k", None, 3, at(0)).unwrap();
        let stuck = open_lock(&dir.path().join("k.lock")).unwrap();
        stuck.lock_exclusive().unwrap();
        let started = std::time::Instant::now();
        let (new, claimed) = ChannelCursor::claim(dir.path(), "k", None, 5, at(1)).unwrap();
        assert!(started.elapsed() < LOCK_WAIT * 3);
        assert!(claimed.claimed_unlocked);
        assert_eq!(claimed.resume, Some(3));
        let file = read_file(&dir.path().join("k.json")).unwrap().unwrap();
        assert_eq!(file.owner, new.owner);
        // Reads and saves give up with an error instead of hanging.
        assert_eq!(old.ownership().unwrap_err().kind(), io::ErrorKind::TimedOut);
        drop(stuck);
        assert_eq!(old.ownership().unwrap(), Ownership::Displaced);
        assert_eq!(new.ownership().unwrap(), Ownership::Owned);
    }

    #[test]
    fn a_deleted_cursor_file_is_lost_not_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let (cursor, _) = ChannelCursor::claim(dir.path(), "k", None, 3, at(0)).unwrap();
        fs::remove_file(dir.path().join("k.json")).unwrap();
        assert_eq!(cursor.ownership().unwrap(), Ownership::Missing);
        // A save writes it anew with this channel's nonce.
        assert_eq!(cursor.save(7, at(1)).unwrap(), Saved::Saved);
        assert_eq!(cursor.ownership().unwrap(), Ownership::Owned);
        let file = read_file(&dir.path().join("k.json")).unwrap().unwrap();
        assert_eq!((file.position, file.owner), (7, cursor.owner.clone()));
    }
}
