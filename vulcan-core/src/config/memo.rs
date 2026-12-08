//! Reuse of loaded vault configurations while the files they came from are
//! unchanged.
//!
//! A daemon loads each hosted vault's configuration many times a second
//! across its workers; every load read and parsed up to a dozen files,
//! among them the device's `daemon.toml`. A load records each file it
//! consulted, present or not, and a later load of the same vault reuses the
//! result while [`FileStamps`] prove every one of them unchanged.

use crate::file_stamp::FileStamps;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Vaults remembered at once; one more evicts an arbitrary entry.
const MAX_ENTRIES: usize = 64;

thread_local! {
    /// Files consulted by the load running on this thread, if one records.
    static CONSULTED: RefCell<Option<Vec<PathBuf>>> = const { RefCell::new(None) };
}

/// Note that the running load consulted `path`, whether or not it exists.
pub(crate) fn consulted(path: &Path) {
    CONSULTED.with(|consulted| {
        if let Some(paths) = consulted.borrow_mut().as_mut() {
            if !paths.iter().any(|known| known == path) {
                paths.push(path.to_path_buf());
            }
        }
    });
}

/// What a load depends on besides its files' contents: the vault and where
/// the device files are looked for, which the environment decides.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    vault_root: PathBuf,
    device_file: Option<PathBuf>,
    trusted_vaults_file: Option<PathBuf>,
}

struct Entry<T> {
    stamps: FileStamps,
    value: T,
}

type Entries = HashMap<Key, Entry<super::ConfigLoadResult>>;

fn entries() -> &'static Mutex<Entries> {
    static ENTRIES: OnceLock<Mutex<Entries>> = OnceLock::new();
    ENTRIES.get_or_init(Mutex::default)
}

fn lock(entries: &Mutex<Entries>) -> std::sync::MutexGuard<'_, Entries> {
    entries
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `load()` for `vault_root`, or its earlier result while every file that
/// load consulted is provably unchanged.
pub(super) fn load_cached(
    vault_root: &Path,
    load: impl FnOnce() -> super::ConfigLoadResult,
) -> super::ConfigLoadResult {
    let key = Key {
        vault_root: vault_root.to_path_buf(),
        device_file: super::device::daemon_config_file(),
        trusted_vaults_file: crate::paths::trusted_vaults_file(),
    };
    if let Some(entry) = lock(entries()).get(&key) {
        if entry.stamps.unchanged() {
            return entry.value.clone();
        }
    }
    let previous = CONSULTED.with(|consulted| consulted.borrow_mut().replace(Vec::new()));
    #[cfg(test)]
    LOADS.with(|loads| loads.set(loads.get() + 1));
    let value = load();
    let paths = CONSULTED
        .with(|consulted| std::mem::replace(&mut *consulted.borrow_mut(), previous))
        .unwrap_or_default();
    // Stamped after loading: a file changed during the load either shows
    // in a later stamp or, being that recent, leaves the stamps unsettled.
    let stamps = FileStamps::of(paths);
    let mut entries = lock(entries());
    if entries.len() >= MAX_ENTRIES && !entries.contains_key(&key) {
        if let Some(evicted) = entries.keys().next().cloned() {
            entries.remove(&evicted);
        }
    }
    entries.insert(
        key,
        Entry {
            stamps,
            value: value.clone(),
        },
    );
    value
}

#[cfg(test)]
thread_local! {
    /// Loads that ran on this thread rather than being reused.
    static LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(all(test, unix))]
pub(super) fn loads_on_this_thread() -> usize {
    LOADS.with(std::cell::Cell::get)
}

#[cfg(all(test, unix))]
pub(super) fn consulted_paths(vault_root: &Path) -> Vec<PathBuf> {
    lock(entries())
        .iter()
        .filter(|(key, _)| key.vault_root == vault_root)
        .flat_map(|(_, entry)| entry.stamps.paths().map(Path::to_path_buf))
        .collect()
}
