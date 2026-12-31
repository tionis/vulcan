//! Duplicate and orphan attachments: reporting files with identical bytes,
//! merging them by rewriting references before removing the extra copies,
//! and moving unreferenced attachments to the vault's `.trash/`. Nothing
//! here runs as a side effect of localization.

use crate::note_writes::{apply_planned_note_write, PlannedNoteWrite};
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use vulcan_core::doctor::is_attachment_target_candidate;
use vulcan_core::permissions::{PermissionFilter, PermissionGuard, ProfilePermissionGuard};
use vulcan_core::VaultPaths;

/// The folder removed attachments are moved to, as Obsidian's "move to
/// Obsidian trash" does; Vulcan never indexes it.
pub const TRASH_FOLDER: &str = ".trash";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DuplicateAssetGroup {
    /// BLAKE3 of the shared bytes.
    pub hash: String,
    pub bytes: u64,
    /// The copy references are pointed at: the most referenced, then the
    /// shortest path, then the first by name.
    pub keep: String,
    /// The other copies.
    pub duplicates: Vec<String>,
    /// Inbound links and embeds per copy.
    pub references: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DuplicateAssetsReport {
    pub groups: Vec<DuplicateAssetGroup>,
    /// Bytes the duplicates take.
    pub reclaimable_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrashedAsset {
    pub path: String,
    /// Where it went below `.trash/` (planned, in a dry run).
    pub trash_path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DedupeAssetsReport {
    pub dry_run: bool,
    pub groups: Vec<DuplicateAssetGroup>,
    /// Notes whose references were (or would be) pointed at the kept copy.
    pub updated: Vec<String>,
    pub trashed: Vec<TrashedAsset>,
    /// Duplicates left in place, with why.
    pub skipped: Vec<SkippedAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedAsset {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct OrphanAssetsReport {
    pub dry_run: bool,
    /// Attachments nothing links or embeds.
    pub orphans: Vec<String>,
    /// Moved to `.trash/` (or, in a dry run, would be); empty unless asked.
    pub trashed: Vec<TrashedAsset>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssetMaintenanceRequest {
    pub dry_run: bool,
    pub permission_profile: Option<String>,
}

pub(super) struct IndexedAsset {
    pub(super) path: String,
    references: usize,
}

pub(super) fn indexed_assets(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<IndexedAsset>, AppError> {
    let connection = vulcan_core::open_cache_connection(paths).map_err(AppError::operation)?;
    let mut statement = connection
        .prepare(
            "SELECT documents.path,
                    (SELECT COUNT(*) FROM links WHERE links.resolved_target_id = documents.id)
             FROM documents ORDER BY documents.path",
        )
        .map_err(AppError::operation)?;
    let rows = statement
        .query_map([], |row| {
            Ok(IndexedAsset {
                path: row.get(0)?,
                references: usize::try_from(row.get::<_, i64>(1)?).unwrap_or_default(),
            })
        })
        .map_err(AppError::operation)?;
    let mut assets = Vec::new();
    for row in rows {
        let asset = row.map_err(AppError::operation)?;
        if is_attachment_target_candidate(&asset.path)
            && filter.is_none_or(|filter| filter.is_allowed(&asset.path))
        {
            assets.push(asset);
        }
    }
    Ok(assets)
}

/// The vault files notes reference from HTML `<img>`/`<source>` elements,
/// which the link index does not track: resolved against the note's folder,
/// or the vault root for a leading `/`, percent-decoded.
pub(super) fn html_referenced_files(paths: &VaultPaths) -> Result<BTreeSet<String>, AppError> {
    let connection = vulcan_core::open_cache_connection(paths).map_err(AppError::operation)?;
    let mut statement = connection
        .prepare("SELECT path FROM documents ORDER BY path")
        .map_err(AppError::operation)?;
    let notes = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(AppError::operation)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(AppError::operation)?;
    let mut referenced = BTreeSet::new();
    for note in notes.iter().filter(|path| {
        Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    }) {
        let Ok(text) =
            vulcan_core::paths::secure_read_to_string(paths.vault_root(), Path::new(note))
        else {
            continue;
        };
        let folder = note.rsplit_once('/').map_or("", |(folder, _)| folder);
        for reference in vulcan_core::assets::html_local_references(&text) {
            let decoded = percent_decode(&reference);
            let joined = match decoded.strip_prefix('/') {
                Some(rooted) => rooted.to_string(),
                None => vulcan_core::assets::naming::join(folder, &decoded),
            };
            if let Some(path) = normalize(&joined) {
                referenced.insert(path);
            }
        }
    }
    Ok(referenced)
}

/// `a/./b/../c` as `a/c`; `None` when it climbs out of the vault.
fn normalize(path: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = |byte: u8| char::from(byte).to_digit(16);
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push(u8::try_from(high * 16 + low).unwrap_or_default());
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn file_hash(paths: &VaultPaths, path: &str) -> Option<String> {
    vulcan_core::paths::secure_read(paths.vault_root(), Path::new(path))
        .ok()
        .map(|bytes| blake3::hash(&bytes).to_hex().to_string())
}

/// Groups of attachments with identical bytes. Files are compared by size
/// first, so only same-size files are read.
///
/// # Errors
///
/// When the cache cannot be read.
pub fn find_duplicate_assets(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<DuplicateAssetsReport, AppError> {
    let assets = indexed_assets(paths, filter)?;
    let mut by_size = BTreeMap::<u64, Vec<&IndexedAsset>>::new();
    for asset in &assets {
        let Ok(metadata) = std::fs::symlink_metadata(paths.vault_root().join(&asset.path)) else {
            continue;
        };
        if metadata.is_file() {
            by_size.entry(metadata.len()).or_default().push(asset);
        }
    }
    let mut groups = Vec::new();
    for (bytes, candidates) in by_size {
        if candidates.len() < 2 {
            continue;
        }
        let mut by_hash = BTreeMap::<String, Vec<&IndexedAsset>>::new();
        for asset in candidates {
            if let Some(hash) = file_hash(paths, &asset.path) {
                by_hash.entry(hash).or_default().push(asset);
            }
        }
        for (hash, mut copies) in by_hash {
            if copies.len() < 2 {
                continue;
            }
            copies.sort_by(|left, right| {
                right
                    .references
                    .cmp(&left.references)
                    .then(left.path.len().cmp(&right.path.len()))
                    .then(left.path.cmp(&right.path))
            });
            groups.push(DuplicateAssetGroup {
                hash,
                bytes,
                keep: copies[0].path.clone(),
                duplicates: copies[1..].iter().map(|asset| asset.path.clone()).collect(),
                references: copies
                    .iter()
                    .map(|asset| (asset.path.clone(), asset.references))
                    .collect(),
            });
        }
    }
    groups.sort_by(|left, right| left.keep.cmp(&right.keep));
    let reclaimable_bytes = groups
        .iter()
        .map(|group| group.bytes * group.duplicates.len() as u64)
        .sum();
    Ok(DuplicateAssetsReport {
        groups,
        reclaimable_bytes,
    })
}

/// Point every reference to a duplicate at its group's kept copy, then
/// move the duplicate to `.trash/`. A duplicate is trashed only once no
/// link to it is left; one whose references could not all be rewritten
/// stays where it is.
///
/// # Errors
///
/// When the cache cannot be read, a permission check fails, or a note
/// write is refused (notes edited since planning).
pub fn dedupe_assets(
    paths: &VaultPaths,
    request: &AssetMaintenanceRequest,
    filter: Option<&PermissionFilter>,
) -> Result<DedupeAssetsReport, AppError> {
    let found = find_duplicate_assets(paths, filter)?;
    let guard = guard(paths, request)?;
    let mut report = DedupeAssetsReport {
        dry_run: request.dry_run,
        ..DedupeAssetsReport::default()
    };
    let mut updated = BTreeSet::new();
    let mut claimed = BTreeSet::new();
    let html = html_referenced_files(paths)?;
    for group in &found.groups {
        for duplicate in &group.duplicates {
            if html.contains(duplicate) {
                report.skipped.push(SkippedAsset {
                    path: duplicate.clone(),
                    reason:
                        "an HTML <img> references it; link rewrites do not cover HTML, so it stays"
                            .to_string(),
                });
                continue;
            }
            if let Err(error) = guard.check_write_path(duplicate) {
                report.skipped.push(SkippedAsset {
                    path: duplicate.clone(),
                    reason: error.to_string(),
                });
                continue;
            }
            let changes =
                vulcan_core::move_rewrite::plan_link_retarget(paths, duplicate, &group.keep)
                    .map_err(AppError::operation)?;
            for change in &changes {
                guard
                    .check_write_path(&change.path)
                    .map_err(AppError::operation)?;
            }
            apply_planned_note_write(
                paths,
                &PlannedNoteWrite::new(&changes, request.permission_profile.as_deref())
                    .rewrite_journal()
                    .dry_run(request.dry_run),
            )?;
            updated.extend(changes.iter().map(|change| change.path.clone()));
            if !request.dry_run {
                let left =
                    vulcan_core::move_rewrite::plan_link_retarget(paths, duplicate, &group.keep)
                        .map_err(AppError::operation)?;
                if !left.is_empty() {
                    report.skipped.push(SkippedAsset {
                        path: duplicate.clone(),
                        reason: "some references to it could not be rewritten".to_string(),
                    });
                    continue;
                }
            }
            match move_to_trash(paths, duplicate, request.dry_run, &mut claimed) {
                Ok(trashed) => report.trashed.push(trashed),
                Err(reason) => report.skipped.push(SkippedAsset {
                    path: duplicate.clone(),
                    reason,
                }),
            }
        }
    }
    if !request.dry_run && !report.trashed.is_empty() {
        vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
    }
    report.groups = found.groups;
    report.updated = updated.into_iter().collect();
    Ok(report)
}

/// Attachments nothing links or embeds, as `doctor` reports them, less
/// those an HTML `<img>` names (which the link index does not track); with
/// `trash`, moved to `.trash/`.
///
/// # Errors
///
/// When the vault cannot be checked or a permission check fails.
pub fn orphan_assets(
    paths: &VaultPaths,
    request: &AssetMaintenanceRequest,
    trash: bool,
    filter: Option<&PermissionFilter>,
) -> Result<OrphanAssetsReport, AppError> {
    let doctor = vulcan_core::doctor_vault(paths).map_err(AppError::operation)?;
    let html = html_referenced_files(paths)?;
    let orphans = doctor
        .orphan_assets
        .into_iter()
        .filter(|path| !html.contains(path))
        .filter(|path| filter.is_none_or(|filter| filter.is_allowed(path)))
        .collect::<Vec<_>>();
    let mut report = OrphanAssetsReport {
        dry_run: request.dry_run,
        orphans,
        trashed: Vec::new(),
    };
    if !trash {
        return Ok(report);
    }
    let guard = guard(paths, request)?;
    for path in &report.orphans {
        guard.check_write_path(path).map_err(AppError::operation)?;
    }
    let mut claimed = BTreeSet::new();
    for path in &report.orphans {
        let trashed = move_to_trash(paths, path, request.dry_run, &mut claimed)
            .map_err(|reason| AppError::operation_with_code("trash_failed", reason))?;
        report.trashed.push(trashed);
    }
    if !request.dry_run && !report.trashed.is_empty() {
        vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
    }
    Ok(report)
}

fn guard(
    paths: &VaultPaths,
    request: &AssetMaintenanceRequest,
) -> Result<ProfilePermissionGuard, AppError> {
    let selection =
        vulcan_core::resolve_permission_profile(paths, request.permission_profile.as_deref())
            .map_err(AppError::operation)?;
    Ok(ProfilePermissionGuard::new(paths, selection))
}

/// The free `.trash/` path for `path`: the same relative path, or with
/// ` (1)`, ` (2)`, ... before the extension when taken.
fn trash_path(paths: &VaultPaths, path: &str, claimed: &BTreeSet<String>) -> String {
    let (stem, extension) = match path.rsplit_once('.') {
        Some((stem, extension)) if !stem.ends_with('/') && !extension.contains('/') => {
            (stem.to_string(), format!(".{extension}"))
        }
        _ => (path.to_string(), String::new()),
    };
    for counter in 0..10_000u32 {
        let candidate = if counter == 0 {
            format!("{TRASH_FOLDER}/{path}")
        } else {
            format!("{TRASH_FOLDER}/{stem} ({counter}){extension}")
        };
        if !claimed.contains(&candidate)
            && std::fs::symlink_metadata(paths.vault_root().join(&candidate)).is_err()
        {
            return candidate;
        }
    }
    format!("{TRASH_FOLDER}/{path}.{}", ulid::Ulid::new())
}

/// Copy `path` into `.trash/` through a synced staging file, check the
/// copy, then remove the original: a crash leaves both, never neither.
pub(super) fn move_to_trash(
    paths: &VaultPaths,
    path: &str,
    dry_run: bool,
    claimed: &mut BTreeSet<String>,
) -> Result<TrashedAsset, String> {
    let destination = trash_path(paths, path, claimed);
    claimed.insert(destination.clone());
    if !dry_run {
        let _lock = vulcan_core::write_lock::acquire_write_lock(paths)
            .map_err(|error| error.to_string())?;
        let root = paths.vault_root();
        let bytes = vulcan_core::paths::secure_read(root, Path::new(path))
            .map_err(|error| format!("failed to read `{path}`: {error}"))?;
        vulcan_core::paths::secure_create_atomic(root, Path::new(&destination), &bytes)
            .map_err(|error| format!("failed to write `{destination}`: {error}"))?;
        let copied = vulcan_core::paths::secure_read(root, Path::new(&destination))
            .map_err(|error| format!("failed to read back `{destination}`: {error}"))?;
        if copied != bytes {
            return Err(format!("`{destination}` did not read back as written"));
        }
        vulcan_core::paths::secure_remove(root, Path::new(path))
            .map_err(|error| format!("failed to remove `{path}`: {error}"))?;
    }
    Ok(TrashedAsset {
        path: path.to_string(),
        trash_path: destination,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;
    use vulcan_core::{scan_vault, ScanMode};

    fn vault(files: &[(&str, &[u8])]) -> (TempDir, VaultPaths) {
        let temp = TempDir::new().expect("temp dir");
        fs::create_dir_all(temp.path().join(".vulcan")).expect(".vulcan");
        for (path, contents) in files {
            let path = temp.path().join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            fs::write(path, contents).expect("write");
        }
        let paths = VaultPaths::new(temp.path());
        scan_vault(&paths, ScanMode::Full).expect("scan");
        (temp, paths)
    }

    const NOTE_A: &[u8] = b"![[img/a.png]]\n![md](img/a.png)\n";
    const NOTE_B: &[u8] = b"![[copy/a-1.png|200]]\n![[b.png]]\n";

    #[test]
    fn duplicates_are_grouped_by_bytes_and_keep_the_most_referenced() {
        let (_temp, paths) = vault(&[
            ("A.md", NOTE_A),
            ("B.md", NOTE_B),
            ("img/a.png", b"same bytes"),
            ("copy/a-1.png", b"same bytes"),
            ("b.png", b"other byte"),
        ]);
        let report = find_duplicate_assets(&paths, None).expect("duplicates");
        assert_eq!(report.groups.len(), 1);
        let group = &report.groups[0];
        assert_eq!(group.keep, "img/a.png");
        assert_eq!(group.duplicates, vec!["copy/a-1.png".to_string()]);
        assert_eq!(group.references["img/a.png"], 2);
        assert_eq!(report.reclaimable_bytes, 10);
    }

    #[test]
    fn dedupe_rewrites_references_before_trashing_duplicates() {
        let (temp, paths) = vault(&[
            ("A.md", NOTE_A),
            ("B.md", NOTE_B),
            ("img/a.png", b"same bytes"),
            ("copy/a-1.png", b"same bytes"),
            ("b.png", b"other byte"),
        ]);
        let request = |dry_run| AssetMaintenanceRequest {
            dry_run,
            permission_profile: None,
        };
        let preview = dedupe_assets(&paths, &request(true), None).expect("preview");
        assert_eq!(preview.updated, vec!["B.md".to_string()]);
        assert_eq!(preview.trashed[0].trash_path, ".trash/copy/a-1.png");
        assert!(
            temp.path().join("copy/a-1.png").exists(),
            "dry runs change nothing"
        );
        assert_eq!(fs::read(temp.path().join("B.md")).expect("B"), NOTE_B);

        let report = dedupe_assets(&paths, &request(false), None).expect("dedupe");
        assert_eq!(report.trashed.len(), 1);
        assert!(!temp.path().join("copy/a-1.png").exists());
        assert_eq!(
            fs::read(temp.path().join(".trash/copy/a-1.png")).expect("trash"),
            b"same bytes"
        );
        let b = fs::read_to_string(temp.path().join("B.md")).expect("B");
        assert!(b.contains("a.png|200]]"), "{b}");
        assert!(!b.contains("copy/"), "{b}");
        let doctor = vulcan_core::doctor_vault(&paths).expect("doctor");
        assert!(
            doctor.broken_embeds.is_empty(),
            "{:?}",
            doctor.broken_embeds
        );
        assert!(find_duplicate_assets(&paths, None)
            .expect("again")
            .groups
            .is_empty());
    }

    #[test]
    fn orphans_are_listed_and_trashed_only_when_asked() {
        let (temp, paths) = vault(&[
            ("A.md", b"![[used.png]]\n"),
            ("sub/H.md", b"<img src=\"../img/html%20only.png\">\n"),
            ("img/html only.png", b"h"),
            ("used.png", b"u"),
            ("unused.png", b"x"),
            (".trash/unused.png", b"older"),
        ]);
        let request = AssetMaintenanceRequest::default();
        let listed = orphan_assets(&paths, &request, false, None).expect("orphans");
        assert_eq!(listed.orphans, vec!["unused.png".to_string()]);
        // Referenced only from HTML: not an orphan here.
        assert!(!listed.orphans.contains(&"img/html only.png".to_string()));
        assert!(listed.trashed.is_empty());
        assert!(temp.path().join("unused.png").exists());

        let trashed = orphan_assets(&paths, &request, true, None).expect("trash");
        assert_eq!(trashed.trashed[0].trash_path, ".trash/unused (1).png");
        assert!(!temp.path().join("unused.png").exists());
        assert_eq!(
            fs::read(temp.path().join(".trash/unused.png")).expect("old"),
            b"older"
        );
        assert!(temp.path().join("used.png").exists());
        assert!(temp.path().join("img/html only.png").exists());
    }

    #[test]
    fn duplicates_referenced_from_html_are_kept() {
        let (temp, paths) = vault(&[
            ("A.md", b"![[img/a.png]]\n![[img/a.png]]\n"),
            ("B.md", b"<img src=\"copy/a.png\">\n"),
            ("img/a.png", b"same"),
            ("copy/a.png", b"same"),
        ]);
        let report =
            dedupe_assets(&paths, &AssetMaintenanceRequest::default(), None).expect("dedupe");
        assert!(report.trashed.is_empty());
        assert_eq!(report.skipped[0].path, "copy/a.png");
        assert!(temp.path().join("copy/a.png").exists());
    }
}
