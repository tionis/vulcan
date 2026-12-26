//! Renames made outside Vulcan (design §9.4): Git sync, Syncthing, a file
//! manager or `mv` move an open note's file without asking. While the
//! document's file is gone ([`super::host::CollabHost::rename_probe`]), the
//! service looks for a note holding exactly the document's base, by size
//! and then by hash; exactly one such note is taken as the rename and
//! followed like a Vulcan move, more than one leaves the document an orphan
//! at once, and none until the rename grace ends does too.

use super::doc::file_hash;
use std::path::Path;
use vulcan_core::VaultPaths;

/// What the renamed note must hold: the base's hash and size, and the path
/// it left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameProbe {
    pub from: String,
    pub hash: String,
    pub len: u64,
}

/// What a search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameMatch {
    /// Exactly one note holds the base: the rename.
    Found(String),
    /// Several do: a copy or a duplicate, no rename to follow.
    Ambiguous,
    /// None does (yet).
    Missing,
}

/// Matches `candidates` (paths of notes of the probe's size) against the
/// probe, reading each with `read`; the path the note left and unreadable
/// candidates do not count.
pub fn match_rename<I, R>(probe: &RenameProbe, candidates: I, mut read: R) -> RenameMatch
where
    I: IntoIterator<Item = String>,
    R: FnMut(&str) -> Option<Vec<u8>>,
{
    let mut found = None;
    for path in candidates {
        if path == probe.from {
            continue;
        }
        let Some(bytes) = read(&path) else {
            continue;
        };
        if bytes.len() as u64 != probe.len || file_hash(&bytes) != probe.hash {
            continue;
        }
        if found.is_some() {
            return RenameMatch::Ambiguous;
        }
        found = Some(path);
    }
    found.map_or(RenameMatch::Missing, RenameMatch::Found)
}

/// Looks through the vault's notes (those a scan would index) for the
/// renamed note.
#[must_use]
pub fn find_rename(paths: &VaultPaths, probe: &RenameProbe) -> RenameMatch {
    let root = paths.vault_root();
    match_rename(
        probe,
        vulcan_core::scan::notes_with_len(root, probe.len),
        |path| vulcan_core::paths::secure_read(root, Path::new(path)).ok(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn probe(text: &str) -> RenameProbe {
        RenameProbe {
            from: "Old.md".into(),
            hash: file_hash(text.as_bytes()),
            len: text.len() as u64,
        }
    }

    fn search(probe: &RenameProbe, files: &[(&str, &str)]) -> RenameMatch {
        let files: BTreeMap<String, String> = files
            .iter()
            .map(|(path, text)| ((*path).to_string(), (*text).to_string()))
            .collect();
        match_rename(probe, files.keys().cloned(), |path| {
            files.get(path).map(|text| text.as_bytes().to_vec())
        })
    }

    #[test]
    fn the_one_note_holding_the_base_is_the_rename() {
        let probe = probe("a\nb\n");
        assert_eq!(
            search(&probe, &[("New.md", "a\nb\n"), ("Other.md", "a\nc\n")]),
            RenameMatch::Found("New.md".into())
        );
    }

    #[test]
    fn two_notes_holding_the_base_are_ambiguous() {
        let probe = probe("a\nb\n");
        assert_eq!(
            search(&probe, &[("New.md", "a\nb\n"), ("Copy.md", "a\nb\n")]),
            RenameMatch::Ambiguous
        );
    }

    #[test]
    fn a_note_edited_after_the_rename_is_not_found() {
        // Same size, other text: the hash tells them apart.
        let probe = probe("a\nb\n");
        assert_eq!(
            search(&probe, &[("New.md", "a\nB\n")]),
            RenameMatch::Missing
        );
    }

    #[test]
    fn the_old_path_and_unreadable_notes_do_not_count() {
        let probe = probe("a\nb\n");
        let result = match_rename(
            &probe,
            ["Old.md".to_string(), "Gone.md".to_string()],
            |path| (path == "Old.md").then(|| b"a\nb\n".to_vec()),
        );
        assert_eq!(result, RenameMatch::Missing);
    }

    #[test]
    fn a_vault_search_reads_only_notes_a_scan_would_index() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::create_dir_all(dir.path().join(".trash")).unwrap();
        std::fs::write(dir.path().join("sub/New.md"), "a\nb\n").unwrap();
        // Obsidian's trash is hidden: a deleted note is not a rename.
        std::fs::write(dir.path().join(".trash/Old.md"), "a\nb\n").unwrap();
        std::fs::write(dir.path().join("Same size.md"), "abcd").unwrap();
        assert_eq!(
            find_rename(&paths, &probe("a\nb\n")),
            RenameMatch::Found("sub/New.md".into())
        );
        std::fs::write(dir.path().join("Copy.md"), "a\nb\n").unwrap();
        assert_eq!(
            find_rename(&paths, &probe("a\nb\n")),
            RenameMatch::Ambiguous
        );
    }
}
