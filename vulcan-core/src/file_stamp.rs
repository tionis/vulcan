//! Telling whether a small file read earlier changed, from its metadata
//! alone, so pollers can skip reading and parsing an unchanged file.

use std::path::Path;
#[cfg(unix)]
use std::time::Duration;
use std::time::SystemTime;

/// How close to the moment a stamp is taken a file's timestamps may be for
/// the stamp to still prove anything. File timestamps advance in coarse
/// ticks (a few milliseconds on Linux, up to two seconds on FAT), so a
/// same-size rewrite within one tick leaves the metadata unchanged; Git
/// calls such entries "racily clean" and re-reads them.
#[cfg(unix)]
const RACY_WINDOW: Duration = Duration::from_secs(2);

/// A file's identity, size and change times, or its absence.
///
/// Two equal stamps prove the content unchanged only when the earlier one
/// was [`settled`](Self::settled). The status change time (`ctime`) is part
/// of the stamp because no program can set it: a rewrite that restores the
/// old modification time still changes it. Without it, on platforms other
/// than Unix, no stamp is trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileStamp {
    Missing,
    Present {
        len: u64,
        modified: Option<SystemTime>,
        #[cfg(unix)]
        device: u64,
        #[cfg(unix)]
        inode: u64,
        #[cfg(unix)]
        changed: (i64, i64),
    },
    /// Metadata could not be read: never trusted.
    Unknown,
}

impl FileStamp {
    /// The stamp of `path` now, following symbolic links.
    #[must_use]
    pub fn of(path: &Path) -> Self {
        match std::fs::metadata(path) {
            Ok(metadata) => {
                #[cfg(unix)]
                use std::os::unix::fs::MetadataExt;
                Self::Present {
                    len: metadata.len(),
                    modified: metadata.modified().ok(),
                    #[cfg(unix)]
                    device: metadata.dev(),
                    #[cfg(unix)]
                    inode: metadata.ino(),
                    #[cfg(unix)]
                    changed: (metadata.ctime(), metadata.ctime_nsec()),
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::Missing,
            Err(_) => Self::Unknown,
        }
    }

    /// Whether an equal stamp taken later proves the file unchanged since
    /// this one was taken at `observed`.
    #[must_use]
    #[cfg_attr(not(unix), allow(unused_variables))]
    pub fn settled(&self, observed: SystemTime) -> bool {
        match self {
            Self::Missing => true,
            Self::Unknown => false,
            #[cfg(unix)]
            Self::Present {
                modified, changed, ..
            } => {
                let changed = u64::try_from(changed.0).ok().and_then(|seconds| {
                    SystemTime::UNIX_EPOCH.checked_add(Duration::new(
                        seconds,
                        u32::try_from(changed.1).unwrap_or(0),
                    ))
                });
                [*modified, changed].into_iter().all(|time| {
                    time.is_some_and(|time| {
                        observed
                            .duration_since(time)
                            .is_ok_and(|age| age >= RACY_WINDOW)
                    })
                })
            }
            #[cfg(not(unix))]
            Self::Present { .. } => false,
        }
    }
}

/// Stamps of several files taken together, and whether they prove anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStamps {
    stamps: Vec<(std::path::PathBuf, FileStamp)>,
    settled: bool,
}

impl FileStamps {
    /// Stamp each of `paths` now.
    #[must_use]
    pub fn of<I, P>(paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<std::path::PathBuf>,
    {
        let observed = SystemTime::now();
        let stamps = paths
            .into_iter()
            .map(|path| {
                let path = path.into();
                let stamp = FileStamp::of(&path);
                (path, stamp)
            })
            .collect::<Vec<_>>();
        let settled = stamps.iter().all(|(_, stamp)| stamp.settled(observed));
        Self { stamps, settled }
    }

    /// Whether the files are provably unchanged since these stamps: they
    /// were settled and stamping the same paths again gives equal stamps.
    #[must_use]
    pub fn unchanged(&self) -> bool {
        self.settled
            && self
                .stamps
                .iter()
                .all(|(path, stamp)| FileStamp::of(path) == *stamp)
    }

    /// The stamped paths, in order.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.stamps.iter().map(|(path, _)| path.as_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn missing_files_are_settled_and_appearing_ones_change_the_stamp() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("config.toml");
        let stamps = FileStamps::of([&path]);
        assert!(stamps.unchanged());
        fs::write(&path, "a = 1\n").unwrap();
        assert!(!stamps.unchanged());
    }

    #[test]
    fn recently_written_files_prove_nothing() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("config.toml");
        fs::write(&path, "a = 1\n").unwrap();
        // Just written: a same-size rewrite in the same tick would go
        // unnoticed, so the stamp is not trusted.
        assert!(!FileStamps::of([&path]).unchanged());
    }

    #[cfg(unix)]
    #[test]
    fn settled_files_are_unchanged_until_rewritten_even_with_their_old_times() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("config.toml");
        fs::write(&path, "a = 1\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(3600)),
            )
            .unwrap();
        // The status change time is not settable; stamping it is only
        // trustworthy once that is old too.
        let observed = SystemTime::now() + RACY_WINDOW;
        let stamp = FileStamp::of(&path);
        assert!(stamp.settled(observed));
        assert!(!stamp.settled(SystemTime::now()));
        assert_eq!(FileStamp::of(&path), stamp);

        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        // Past the filesystem's timestamp tick; within it, only the racy
        // window keeps the stamp from being trusted.
        std::thread::sleep(Duration::from_millis(50));
        fs::write(&path, "a = 2\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert_ne!(FileStamp::of(&path), stamp, "ctime moved");
    }
}
