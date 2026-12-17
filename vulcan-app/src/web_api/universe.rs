//! The notes one reader may read: the wiki API's universe
//! (`docs/specs/wiki-shell.md` §2.2).
//!
//! A permission filter alone judges paths, and a path cannot show a note's
//! tags, so a `tag:` rule needs the index: the universe is the set of notes
//! the profile's read rules admit with tags checked there, and, for a
//! profile with a policy hook, that the hook lets it read. Every listing,
//! link and backlink is judged by membership in it, so they agree with
//! single-note reads.

use std::collections::BTreeSet;
use std::sync::Arc;

use vulcan_core::{PermissionFilter, PermissionGuard as _, ProfilePermissionGuard, VaultPaths};

/// The notes the reader `guard` bounds may read; `None` when it reads
/// every note (no read rule and no policy hook), which needs no set.
///
/// A policy hook is asked about every note, once per call: such a profile
/// pays for that on every listing.
///
/// # Errors
///
/// When the index cannot be read.
pub fn readable_notes(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<Option<Arc<BTreeSet<String>>>, vulcan_core::PropertyError> {
    let filter = guard.read_filter();
    if filter.path_permission().is_unrestricted() && !guard.has_policy_hook() {
        return Ok(None);
    }
    let mut notes = vulcan_core::properties::load_readable_note_paths(paths, &filter)?;
    if guard.has_policy_hook() {
        // One revision of the hook decides every note; a hook that cannot
        // run admits none.
        let decisions = guard.snapshot_read_policy().ok();
        notes.retain(|path| {
            decisions.as_ref().is_some_and(|decisions| {
                decisions.check_policy_decision("read", Some(path)).is_ok()
            })
        });
    }
    Ok(Some(Arc::new(notes)))
}

/// The filter that admits exactly `notes` among Markdown files (other
/// files by the profile's path rules); `None` when `notes` is `None`.
#[must_use]
pub fn universe_filter(
    guard: &ProfilePermissionGuard,
    notes: Option<&Arc<BTreeSet<String>>>,
) -> Option<PermissionFilter> {
    notes.map(|notes| {
        guard
            .read_filter()
            .with_readable_note_set(Arc::clone(notes))
    })
}
