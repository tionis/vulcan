//! SilverBullet's link resolution: a port of `plug-api/lib/resolve_path.ts`
//! (and its server twin `server/src/link_resolve.rs`) at the reviewed
//! release. Paths here are space paths with their extensions
//! (`Folder/Page.md`), relative to the space root.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Where a reference path resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceResolution {
    /// The file the link reaches, or the path as written when nothing
    /// matches (where following the link would create it).
    pub path: String,
    pub exists: bool,
    /// More than one file matched. SilverBullet still picks the first
    /// ranked one, and flags the link.
    pub ambiguous: bool,
    /// Every match, best first, for ambiguous results only.
    pub candidates: Vec<String>,
}

impl SpaceResolution {
    fn found(path: String) -> Self {
        Self {
            path,
            exists: true,
            ambiguous: false,
            candidates: Vec::new(),
        }
    }

    fn missing(path: &str) -> Self {
        Self {
            path: path.to_string(),
            exists: false,
            ambiguous: false,
            candidates: Vec::new(),
        }
    }
}

/// The files of one space, keyed by lowercase basename: `BasenameIndex`
/// upstream.
#[derive(Debug, Clone, Default)]
pub struct SpaceIndex {
    paths: HashSet<String>,
    by_basename: BTreeMap<String, BTreeSet<String>>,
}

impl SpaceIndex {
    #[must_use]
    pub fn new<I, S>(paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut index = Self::default();
        for path in paths {
            index.insert(path.into());
        }
        index
    }

    pub fn insert(&mut self, path: String) {
        if self.paths.contains(&path) {
            return;
        }
        self.by_basename
            .entry(file_name(&path).to_lowercase())
            .or_default()
            .insert(path.clone());
        self.paths.insert(path);
    }

    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        self.paths.contains(path)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    fn candidates(&self, basename: &str) -> Vec<&str> {
        self.by_basename
            .get(&basename.to_lowercase())
            .map_or_else(Vec::new, |bucket| {
                bucket.iter().map(String::as_str).collect()
            })
    }
}

/// Resolves a normalized reference path (see
/// [`super::refs::parse_ref`]) from the page at `from_page`, `resolvePath`
/// upstream:
///
/// 1. the empty path is the current page;
/// 2. an exact, case-sensitive path from the space root wins, and is never
///    ambiguous;
/// 3. otherwise every file whose path ends, case-insensitively and on a
///    folder boundary, with `/` plus the reference matches (a bare name is
///    the one-segment suffix);
/// 4. one match wins; of several, a single same-case match wins;
/// 5. otherwise the same-case matches (or all, if none is same-case) are
///    ranked by [`rank_candidates`] and the first wins, flagged ambiguous.
#[must_use]
pub fn resolve_space_path(path: &str, from_page: &str, index: &SpaceIndex) -> SpaceResolution {
    if path.is_empty() {
        return SpaceResolution::found(String::new());
    }
    if index.contains(path) {
        return SpaceResolution::found(path.to_string());
    }
    let suffix = format!("/{}", path.to_lowercase());
    let candidates = index
        .candidates(file_name(path))
        .into_iter()
        .filter(|candidate| format!("/{}", candidate.to_lowercase()).ends_with(&suffix))
        .collect::<Vec<_>>();
    match candidates.as_slice() {
        [] => return SpaceResolution::missing(path),
        [only] => return SpaceResolution::found((*only).to_string()),
        _ => {}
    }
    let case_suffix = format!("/{path}");
    let exact_case = candidates
        .iter()
        .copied()
        .filter(|candidate| format!("/{candidate}").ends_with(&case_suffix))
        .collect::<Vec<_>>();
    if let [only] = exact_case.as_slice() {
        return SpaceResolution::found((*only).to_string());
    }
    let ranked = rank_candidates(
        if exact_case.is_empty() {
            &candidates
        } else {
            &exact_case
        },
        from_page,
    );
    SpaceResolution {
        path: ranked[0].clone(),
        exists: true,
        ambiguous: true,
        candidates: ranked,
    }
}

/// Ranks same-basename candidates from the linking page, `rankCandidates`
/// upstream: the deepest folder prefix shared with the linking page first,
/// then the shallowest path, then JavaScript string order (UTF-16 code
/// units). Unlike Obsidian, a nearer folder beats the space root.
#[must_use]
pub fn rank_candidates(candidates: &[&str], from_page: &str) -> Vec<String> {
    let from = folder_segments(from_page);
    let mut ranked = candidates.to_vec();
    ranked.sort_by(|left, right| {
        let left_folder = folder_segments(left);
        let right_folder = folder_segments(right);
        shared_depth(&right_folder, &from)
            .cmp(&shared_depth(&left_folder, &from))
            .then_with(|| left_folder.len().cmp(&right_folder.len()))
            .then_with(|| compare_utf16(left, right))
    });
    ranked.into_iter().map(str::to_string).collect()
}

/// JavaScript's `<` on strings: UTF-16 code unit order, which differs from
/// Rust's byte order above the Basic Multilingual Plane.
pub(crate) fn compare_utf16(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn folder_segments(path: &str) -> Vec<&str> {
    match path.rsplit_once('/') {
        Some((folder, _)) => folder.split('/').collect(),
        None => Vec::new(),
    }
}

fn shared_depth(left: &[&str], right: &[&str]) -> usize {
    left.iter()
        .zip(right)
        .take_while(|(left, right)| left == right)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Fixture {
        cases: Vec<Case>,
    }

    #[derive(Deserialize)]
    struct Case {
        name: String,
        files: Vec<String>,
        from: String,
        link: String,
        expect: Expected,
    }

    #[derive(Deserialize)]
    struct Expected {
        path: String,
        exists: bool,
        ambiguous: bool,
        #[serde(default)]
        candidates: Option<Vec<String>>,
    }

    /// Upstream's shared resolution cases, which its TypeScript resolver and
    /// its Rust twin both run: this port has to agree with them too.
    #[test]
    fn agrees_with_the_upstream_resolution_fixture() {
        let fixture: Fixture =
            serde_json::from_str(include_str!("fixtures/resolve_path_fixture.json"))
                .expect("fixture parses");
        assert!(fixture.cases.len() >= 25);
        for case in fixture.cases {
            let index = SpaceIndex::new(case.files.iter().cloned());
            let resolution = resolve_space_path(&case.link, &case.from, &index);
            assert_eq!(resolution.path, case.expect.path, "{}", case.name);
            assert_eq!(resolution.exists, case.expect.exists, "{}", case.name);
            assert_eq!(resolution.ambiguous, case.expect.ambiguous, "{}", case.name);
            if let Some(candidates) = case.expect.candidates {
                assert_eq!(resolution.candidates, candidates, "{}", case.name);
            }
        }
    }

    #[test]
    fn ties_break_in_javascript_string_order() {
        // U+FF5E sorts before U+1F600 in bytes but after it in UTF-16.
        let index = SpaceIndex::new(["\u{1F600}/Note.md", "\u{FF5E}/Note.md"]);
        let resolution = resolve_space_path("note.md", "Home.md", &index);
        assert!(resolution.ambiguous);
        assert_eq!(resolution.path, "\u{1F600}/Note.md");
    }

    #[test]
    fn exact_paths_are_case_sensitive() {
        let index = SpaceIndex::new(["Notes.md"]);
        let resolution = resolve_space_path("notes.md", "Home.md", &index);
        assert_eq!(resolution, SpaceResolution::found("Notes.md".to_string()));
        assert!(!index.contains("notes.md"));
    }
}
