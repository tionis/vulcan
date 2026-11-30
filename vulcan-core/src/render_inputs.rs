//! What a render read besides the cache, so a long-lived host can tell
//! whether a rendered note may be reused and when it goes stale.
//!
//! A render's output follows from the cache's contents, the effective
//! configuration, the permission scope, and its options, except for what
//! the evaluators read from elsewhere: the clock, randomness, files read
//! from disk (the note itself, embedded notes, `.base` files, `dv.view`
//! scripts and styles, `CustomJS` classes, and vault files a script reads
//! with `dv.io` or `vault.note()`), the network, and host commands. Each
//! evaluator reports those reads here while
//! [`capture`] runs, and the host keeps a render only when
//! [`RenderInputs::reusable`] says it may, checking its
//! [`RenderInputs::dependencies`] before every reuse.
//!
//! Reads are recorded on the rendering thread, which is the only thread
//! that evaluates anything: work handed to other threads (building note
//! records from cache rows, reading a host command's output) reads neither
//! the clock nor files that a render depends on.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// How precisely a render read the current time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClockRead {
    /// Only today's date (`today`, `date(sow)`, a Tasks `due before today`):
    /// the output holds until the local date changes.
    Date,
    /// The time of day or finer (`now`, `Date.now()`, `DateTime.now()`).
    Time,
}

/// Something read from disk that a reused render must find unchanged.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RenderDependency {
    /// A file and the BLAKE3 hash of its contents, or `None` when it was
    /// missing.
    File {
        path: PathBuf,
        hash: Option<[u8; 32]>,
    },
    /// The vault-relative `.js` files under a `CustomJS` folder, in order.
    CustomJsFolder { prefix: String, files: Vec<String> },
}

impl RenderDependency {
    /// A file dependency on `path` as read: its contents, or `None` when
    /// it could not be read.
    #[must_use]
    pub fn file(path: &Path, contents: Option<&[u8]>) -> Self {
        Self::File {
            path: path.to_path_buf(),
            hash: contents.map(|contents| *blake3::hash(contents).as_bytes()),
        }
    }

    /// Whether the dependency still reads the same under `vault_root`.
    #[must_use]
    pub fn is_current(&self, vault_root: &Path) -> bool {
        match self {
            Self::File { path, hash } => {
                let now = std::fs::read(path)
                    .ok()
                    .map(|contents| *blake3::hash(&contents).as_bytes());
                now == *hash
            }
            Self::CustomJsFolder { prefix, files } => {
                crate::customjs::vault_js_files_under(vault_root, prefix) == *files
            }
        }
    }
}

/// What one render read besides the cache.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderInputs {
    /// The most precise clock read, if any.
    pub clock: Option<ClockRead>,
    /// Why the render may not be reused at all (randomness, raw file
    /// reads, the network, host commands), if it may not.
    pub unrepeatable: Option<String>,
    dependencies: BTreeSet<RenderDependency>,
}

impl RenderInputs {
    /// Whether a host may reuse the render while the cache, configuration,
    /// scope, options, and [`Self::dependencies`] are unchanged (and, after
    /// a [`ClockRead::Date`] read, on the same local date).
    #[must_use]
    pub fn reusable(&self) -> bool {
        self.unrepeatable.is_none() && self.clock != Some(ClockRead::Time)
    }

    /// The files and listings the render read from disk.
    pub fn dependencies(&self) -> impl Iterator<Item = &RenderDependency> {
        self.dependencies.iter()
    }

    fn merge(&mut self, other: Self) {
        self.clock = self.clock.max(other.clock);
        if self.unrepeatable.is_none() {
            self.unrepeatable = other.unrepeatable;
        }
        self.dependencies.extend(other.dependencies);
    }
}

thread_local! {
    static ACTIVE: RefCell<Vec<RenderInputs>> = const { RefCell::new(Vec::new()) };
}

/// Runs `render` and returns what it read besides the cache. Captures nest:
/// an inner capture's reads also count for the outer one.
pub fn capture<T>(render: impl FnOnce() -> T) -> (T, RenderInputs) {
    struct Frame;
    impl Drop for Frame {
        fn drop(&mut self) {
            // Only on unwinding; a normal return pops the frame itself.
            if std::thread::panicking() {
                ACTIVE.with(|active| active.borrow_mut().pop());
            }
        }
    }
    ACTIVE.with(|active| active.borrow_mut().push(RenderInputs::default()));
    let frame = Frame;
    let value = render();
    std::mem::forget(frame);
    let inputs = ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let inputs = active.pop().unwrap_or_default();
        if let Some(outer) = active.last_mut() {
            outer.merge(inputs.clone());
        }
        inputs
    });
    (value, inputs)
}

fn with_active(record: impl FnOnce(&mut RenderInputs)) {
    ACTIVE.with(|active| {
        if let Some(inputs) = active.borrow_mut().last_mut() {
            record(inputs);
        }
    });
}

/// The local day number (days since 1970-01-01) on the device's clock and
/// in `config`'s Dataview time zone, the two zones in which an evaluator
/// reads "today". A render that read [`ClockRead::Date`] holds while both
/// are unchanged.
#[must_use]
pub fn local_days(config: &crate::config::VaultConfig) -> [i64; 2] {
    use crate::expression::value::DataviewTimeZone;
    let now = crate::current_utc_timestamp_ms();
    let configured = DataviewTimeZone::parse(config.dataview.timezone.as_deref());
    [DataviewTimeZone::System, configured]
        .map(|zone| zone.localize_utc_ms(now).div_euclid(86_400_000))
}

/// Records a read of the current time.
pub fn record_clock(read: ClockRead) {
    with_active(|inputs| inputs.clock = inputs.clock.max(Some(read)));
}

/// Records that the render read something it cannot read again with the
/// same result, such as randomness, a raw file, or the network.
pub fn record_unrepeatable(reason: &str) {
    with_active(|inputs| {
        if inputs.unrepeatable.is_none() {
            inputs.unrepeatable = Some(reason.to_string());
        }
    });
}

/// Records a file the render read from disk, as it read it.
pub fn record_file(path: &Path, contents: Option<&[u8]>) {
    with_active(|inputs| {
        inputs
            .dependencies
            .insert(RenderDependency::file(path, contents));
    });
}

/// Records another dependency, such as a `CustomJS` folder's listing.
pub fn record_dependency(dependency: RenderDependency) {
    with_active(|inputs| {
        inputs.dependencies.insert(dependency);
    });
}

/// Whether a capture is running on this thread, so evaluators can skip
/// work that only feeds the record.
#[must_use]
pub fn capturing() -> bool {
    ACTIVE.with(|active| !active.borrow().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_recorded_outside_a_capture() {
        record_clock(ClockRead::Time);
        record_unrepeatable("random");
        assert!(!capturing());
        let ((), inputs) = capture(|| assert!(capturing()));
        assert_eq!(inputs, RenderInputs::default());
        assert!(inputs.reusable());
    }

    #[test]
    fn the_most_precise_clock_read_counts() {
        let ((), inputs) = capture(|| {
            record_clock(ClockRead::Date);
            record_clock(ClockRead::Time);
            record_clock(ClockRead::Date);
        });
        assert_eq!(inputs.clock, Some(ClockRead::Time));
        assert!(!inputs.reusable());
        let ((), inputs) = capture(|| record_clock(ClockRead::Date));
        assert!(inputs.reusable());
    }

    #[test]
    fn inner_captures_count_for_outer_ones() {
        let temp = tempfile::tempdir().expect("temp dir");
        let file = temp.path().join("Embed.md");
        std::fs::write(&file, "one").expect("write");
        let (inner, outer) = capture(|| {
            let ((), inner) = capture(|| {
                record_file(&file, Some(b"one"));
                record_unrepeatable("Math.random()");
            });
            inner
        });
        assert_eq!(inner.unrepeatable.as_deref(), Some("Math.random()"));
        assert_eq!(outer.unrepeatable.as_deref(), Some("Math.random()"));
        let dependencies: Vec<_> = outer.dependencies().collect();
        assert_eq!(dependencies.len(), 1);
        assert!(dependencies[0].is_current(temp.path()));
        std::fs::write(&file, "two").expect("write");
        assert!(!dependencies[0].is_current(temp.path()));
        std::fs::remove_file(&file).expect("remove");
        assert!(RenderDependency::file(&file, None).is_current(temp.path()));
    }

    #[test]
    fn a_panicking_render_leaves_no_capture_behind() {
        let result = std::panic::catch_unwind(|| capture(|| panic!("render failed")));
        assert!(result.is_err());
        assert!(!capturing());
    }
}
