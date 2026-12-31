//! Asset localization: finding remote and `data:` images in notes, choosing
//! deterministic vault paths for them, and rewriting the references once the
//! files exist. Downloads live in `vulcan-app`; nothing here touches the
//! network or the filesystem.

pub mod config;
pub mod naming;
pub mod references;

pub use config::{
    host_matches_domain, AssetBrowserSource, AssetCredentialProfile, AssetLocalizeConfig,
    AssetSecretSource, AssetsConfig, SUPPORTED_BROWSERS,
};
pub use naming::{
    attachment_folder_for, expand_template, extension_for_image_type, extension_matches_type,
    sanitize_file_stem, sniff_image_type, source_name_from_url_path, NameContext,
};
pub use references::{
    apply_reference_rewrites, discover_asset_references, html_local_references, is_data_url,
    is_remote_url, local_reference_text, AssetReference, AssetReferenceKind, FrontmatterForm,
};

use serde::Serialize;
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

/// Why a candidate path was passed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetCollision {
    /// A different file has exactly this path.
    Exact,
    /// A file differs from the path only in letter case.
    CaseInsensitive,
    /// A file differs only in Unicode normalization (NFC versus NFD).
    UnicodeNormalization,
    /// Another asset of this run, with different bytes, claimed the path.
    Planned,
}

/// A path chosen for an asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedAssetPath {
    pub path: String,
    /// The bytes are already at `path` (an existing file or an earlier
    /// asset of this run), so nothing is written.
    pub reuse: bool,
    /// Candidates passed over, in order.
    pub collisions: Vec<AssetCollision>,
}

/// Chooses collision-free paths for a run's assets against the vault's
/// existing files and the run's earlier choices.
#[derive(Debug, Default)]
pub struct AssetPathPlanner {
    /// Folded key (NFC, lowercase) to the existing paths with that key.
    existing: HashMap<String, Vec<String>>,
    /// Folded key to (path, hash) planned in this run.
    planned: HashMap<String, (String, String)>,
    /// (folder, hash) to the path an earlier asset of this run with those
    /// bytes got in that folder.
    by_hash: HashMap<(String, String), String>,
}

fn fold(path: &str) -> String {
    path.nfc().collect::<String>().to_lowercase()
}

impl AssetPathPlanner {
    /// A planner that knows the vault's existing file paths.
    pub fn new(existing: impl IntoIterator<Item = String>) -> Self {
        let mut planner = Self::default();
        for path in existing {
            planner.existing.entry(fold(&path)).or_default().push(path);
        }
        planner
    }

    /// The path for an asset with the content `hash`, named `stem.extension`
    /// in `folder`. Identical bytes earlier in the run share one file per
    /// folder; an
    /// existing file with the same bytes at the candidate path is reused
    /// (`existing_hash` reads an existing file's hash). Otherwise a numeric
    /// suffix (`-1`, `-2`, ...) avoids every collision.
    pub fn plan(
        &mut self,
        folder: &str,
        stem: &str,
        extension: &str,
        hash: &str,
        existing_hash: impl Fn(&str) -> Option<String>,
    ) -> PlannedAssetPath {
        if let Some(path) = self.by_hash.get(&(folder.to_string(), hash.to_string())) {
            return PlannedAssetPath {
                path: path.clone(),
                reuse: true,
                collisions: Vec::new(),
            };
        }
        let mut collisions = Vec::new();
        for counter in 0..10_000u32 {
            let name = match (counter, extension.is_empty()) {
                (0, true) => stem.to_string(),
                (0, false) => format!("{stem}.{extension}"),
                (_, true) => format!("{stem}-{counter}"),
                (_, false) => format!("{stem}-{counter}.{extension}"),
            };
            let candidate = naming::join(folder, &name);
            let key = fold(&candidate);
            if let Some((path, planned_hash)) = self.planned.get(&key) {
                if planned_hash == hash && *path == candidate {
                    return PlannedAssetPath {
                        path: candidate,
                        reuse: true,
                        collisions,
                    };
                }
                collisions.push(AssetCollision::Planned);
                continue;
            }
            if let Some(paths) = self.existing.get(&key) {
                if paths.contains(&candidate)
                    && paths.len() == 1
                    && existing_hash(&candidate).as_deref() == Some(hash)
                {
                    self.claim(folder, &candidate, hash);
                    return PlannedAssetPath {
                        path: candidate,
                        reuse: true,
                        collisions,
                    };
                }
                collisions.push(if paths.contains(&candidate) {
                    AssetCollision::Exact
                } else if paths.iter().any(|path| {
                    path.nfc().collect::<String>() == candidate.nfc().collect::<String>()
                }) {
                    AssetCollision::UnicodeNormalization
                } else {
                    AssetCollision::CaseInsensitive
                });
                continue;
            }
            self.claim(folder, &candidate, hash);
            return PlannedAssetPath {
                path: candidate,
                reuse: false,
                collisions,
            };
        }
        // Ten thousand taken names: fall back to the full hash, which only
        // the same bytes can claim.
        let candidate = naming::join(folder, &format!("{hash}.{extension}"));
        self.claim(folder, &candidate, hash);
        PlannedAssetPath {
            path: candidate,
            reuse: false,
            collisions,
        }
    }

    fn claim(&mut self, folder: &str, path: &str, hash: &str) {
        self.planned
            .insert(fold(path), (path.to_string(), hash.to_string()));
        self.by_hash
            .insert((folder.to_string(), hash.to_string()), path.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn free_paths_are_taken_as_named() {
        let mut planner = AssetPathPlanner::new(Vec::new());
        let chosen = planner.plan("img", "a", "png", "h1", none);
        assert_eq!(chosen.path, "img/a.png");
        assert!(!chosen.reuse);
        assert!(chosen.collisions.is_empty());
    }

    #[test]
    fn identical_bytes_share_one_file() {
        let mut planner = AssetPathPlanner::new(Vec::new());
        planner.plan("img", "a", "png", "h1", none);
        let second = planner.plan("img", "b", "png", "h1", none);
        assert_eq!(second.path, "img/a.png");
        assert!(second.reuse);
        let elsewhere = planner.plan("other", "b", "png", "h1", none);
        assert_eq!(elsewhere.path, "other/b.png");
        assert!(!elsewhere.reuse);
    }

    #[test]
    fn existing_files_are_reused_or_avoided() {
        let mut planner = AssetPathPlanner::new(vec!["img/a.png".to_string()]);
        let same = planner.plan("img", "a", "png", "h1", |_| Some("h1".to_string()));
        assert_eq!(same.path, "img/a.png");
        assert!(same.reuse);

        let mut planner = AssetPathPlanner::new(vec!["img/a.png".to_string()]);
        let different = planner.plan("img", "a", "png", "h2", |_| Some("h1".to_string()));
        assert_eq!(different.path, "img/a-1.png");
        assert_eq!(different.collisions, vec![AssetCollision::Exact]);
    }

    #[test]
    fn case_and_normalization_variants_collide() {
        let mut planner = AssetPathPlanner::new(vec![
            "img/A.png".to_string(),
            "img/Cafe\u{301}.png".to_string(),
        ]);
        let case = planner.plan("img", "a", "png", "h1", none);
        assert_eq!(case.path, "img/a-1.png");
        assert_eq!(case.collisions, vec![AssetCollision::CaseInsensitive]);
        let unicode = planner.plan("img", "Caf\u{e9}", "png", "h2", none);
        assert_eq!(unicode.path, "img/Caf\u{e9}-1.png");
        assert_eq!(
            unicode.collisions,
            vec![AssetCollision::UnicodeNormalization]
        );
    }

    #[test]
    fn different_bytes_in_one_run_get_different_paths() {
        let mut planner = AssetPathPlanner::new(Vec::new());
        planner.plan("img", "photo", "jpg", "h1", none);
        let second = planner.plan("img", "photo", "jpg", "h2", none);
        assert_eq!(second.path, "img/photo-1.jpg");
        assert_eq!(second.collisions, vec![AssetCollision::Planned]);
    }
}
