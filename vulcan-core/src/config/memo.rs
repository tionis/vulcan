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
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Vaults remembered at once; one more evicts the least recently used.
const MAX_ENTRIES: usize = 64;

/// Orders uses of entries, so eviction can find the least recent.
static USES: AtomicU64 = AtomicU64::new(0);

fn next_use() -> u64 {
    USES.fetch_add(1, Ordering::Relaxed)
}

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
    last_used: u64,
}

/// Makes room for `key` in a full map by dropping its least recently used
/// entry. An arbitrary victim could be a vault loaded a moment ago, which
/// then reloads while other vaults churn through the map.
fn make_room<K: Eq + Hash + Clone, T>(entries: &mut HashMap<K, Entry<T>>, key: &K) {
    if entries.len() < MAX_ENTRIES || entries.contains_key(key) {
        return;
    }
    if let Some(evicted) = entries
        .iter()
        .min_by_key(|(_, entry)| entry.last_used)
        .map(|(key, _)| key.clone())
    {
        entries.remove(&evicted);
    }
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
    if crate::pinned_files::is_active() {
        // A trusted run reads pinned files; neither reuse a load of the
        // working tree nor remember one of the snapshot.
        return load();
    }
    let key = Key {
        vault_root: vault_root.to_path_buf(),
        device_file: super::device::daemon_config_file(),
        trusted_vaults_file: crate::paths::trusted_vaults_file(),
    };
    if let Some(entry) = lock(entries()).get_mut(&key) {
        if entry.stamps.unchanged() {
            entry.last_used = next_use();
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
    make_room(&mut entries, &key);
    entries.insert(
        key,
        Entry {
            stamps,
            value: value.clone(),
            last_used: next_use(),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(last_used: u64) -> Entry<()> {
        Entry {
            stamps: FileStamps::of(Vec::<PathBuf>::new()),
            value: (),
            last_used,
        }
    }

    #[test]
    fn a_full_map_drops_its_least_recently_used_entry() {
        let mut entries: HashMap<usize, Entry<()>> = (0..MAX_ENTRIES)
            .map(|key| (key, entry(key as u64 + 10)))
            .collect();
        // The oldest insert was used last, so the next oldest goes.
        entries.get_mut(&0).expect("entry").last_used = 1_000;
        make_room(&mut entries, &MAX_ENTRIES);
        assert_eq!(entries.len(), MAX_ENTRIES - 1);
        assert!(entries.contains_key(&0));
        assert!(!entries.contains_key(&1));

        // Room is only made for a new key in a full map.
        entries.insert(1, entry(5));
        make_room(&mut entries, &1);
        assert_eq!(entries.len(), MAX_ENTRIES);
        entries.remove(&2);
        make_room(&mut entries, &MAX_ENTRIES);
        assert_eq!(entries.len(), MAX_ENTRIES - 1);
    }
}
