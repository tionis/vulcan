use crate::config::LinkResolutionMode;
use crate::parser::LinkKind;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolverDocument {
    pub id: String,
    pub path: String,
    pub filename: String,
    pub aliases: Vec<String>,
}

/// Pre-computed document with normalized paths for fast lookup.
struct IndexedDoc {
    id: String,
    path: String,
    directory: String,
}

/// Pre-built index for O(1) link resolution instead of O(N) document scans.
pub struct ResolverIndex {
    docs: Vec<IndexedDoc>,
    /// Exact normalized path (with and without .md extension) → doc index.
    by_path: HashMap<String, usize>,
    /// Lowercase filename → list of doc indices.
    by_filename: HashMap<String, Vec<usize>>,
    /// Lowercase alias → list of doc indices.
    by_alias: HashMap<String, Vec<usize>>,
    /// Normalized path suffix (everything after last `/`) → list of doc indices.
    /// Used for suffix matching in shortest mode.
    by_path_suffix: HashMap<String, Vec<usize>>,
}

impl ResolverIndex {
    #[must_use]
    pub fn build(documents: &[ResolverDocument]) -> Self {
        let mut docs = Vec::with_capacity(documents.len());
        let mut by_path = HashMap::with_capacity(documents.len() * 2);
        let mut by_filename: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_alias: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_path_suffix: HashMap<String, Vec<usize>> = HashMap::new();

        for (index, document) in documents.iter().enumerate() {
            let normalized_path = normalize_path(&document.path);
            let normalized_path_no_ext = strip_markdown_extension(&normalized_path);
            let directory = source_directory_from_normalized(&normalized_path);
            let filename_lower = document.filename.to_ascii_lowercase();
            let aliases_lower = document
                .aliases
                .iter()
                .map(|a| a.to_ascii_lowercase())
                .collect::<Vec<_>>();

            by_path.insert(normalized_path.clone(), index);
            if normalized_path != normalized_path_no_ext {
                by_path.insert(normalized_path_no_ext.clone(), index);
            }

            by_filename
                .entry(filename_lower.clone())
                .or_default()
                .push(index);

            for alias in &aliases_lower {
                by_alias.entry(alias.clone()).or_default().push(index);
            }

            // Build suffix entries for each path segment boundary.
            // e.g. "a/b/c.md" → suffixes "a/b/c.md", "b/c.md", "c.md"
            // and without extension: "a/b/c", "b/c", "c"
            for path_variant in [&normalized_path, &normalized_path_no_ext] {
                let mut remaining = path_variant.as_str();
                while let Some(slash_pos) = remaining.find('/') {
                    remaining = &remaining[slash_pos + 1..];
                    by_path_suffix
                        .entry(remaining.to_string())
                        .or_default()
                        .push(index);
                }
            }

            docs.push(IndexedDoc {
                id: document.id.clone(),
                path: document.path.clone(),
                directory,
            });
        }

        Self {
            docs,
            by_path,
            by_filename,
            by_alias,
            by_path_suffix,
        }
    }

    #[must_use]
    pub fn resolve(&self, link: &ResolverLink, mode: LinkResolutionMode) -> LinkResolutionResult {
        if matches!(link.link_kind, LinkKind::External) {
            return LinkResolutionResult {
                resolved_target_id: None,
                problem: None,
            };
        }

        let Some(target) = link.target_path_candidate.as_deref() else {
            return LinkResolutionResult {
                resolved_target_id: Some(link.source_document_id.clone()),
                problem: None,
            };
        };

        // A canvas names its files by vault path, which Obsidian reads exactly.
        if matches!(link.link_kind, LinkKind::CanvasFileRef) {
            return self.resolve_absolute_indexed(target);
        }

        // `absolute` and `relative` only choose which exact path interpretation wins. Obsidian
        // resolves every link by name and alias regardless of its `newLinkFormat`, so an exact
        // miss falls back to the shortest-path matcher.
        let exact = match mode {
            LinkResolutionMode::Absolute => self.resolve_absolute_indexed(target),
            LinkResolutionMode::Relative => {
                self.resolve_relative_indexed(&link.source_path, target)
            }
            LinkResolutionMode::Shortest => {
                return self.resolve_shortest_indexed(&link.source_path, target)
            }
        };
        if exact.resolved_target_id.is_some() || is_explicit_relative(target) {
            exact
        } else {
            self.resolve_shortest_indexed(&link.source_path, target)
        }
    }

    fn resolve_absolute_indexed(&self, target: &str) -> LinkResolutionResult {
        let normalized = normalize_path(target);
        if let Some(&idx) = self.by_path.get(&normalized) {
            return LinkResolutionResult {
                resolved_target_id: Some(self.docs[idx].id.clone()),
                problem: None,
            };
        }
        LinkResolutionResult {
            resolved_target_id: None,
            problem: Some(LinkResolutionProblem::Unresolved),
        }
    }

    fn resolve_relative_indexed(&self, source_path: &str, target: &str) -> LinkResolutionResult {
        let source_dir = source_directory(source_path);
        if escapes_vault_root(&source_dir, target) {
            return LinkResolutionResult {
                resolved_target_id: None,
                problem: Some(LinkResolutionProblem::OutsideVault),
            };
        }
        let normalized = normalize_joined_path(&source_dir, target);
        if let Some(&idx) = self.by_path.get(&normalized) {
            return LinkResolutionResult {
                resolved_target_id: Some(self.docs[idx].id.clone()),
                problem: None,
            };
        }
        LinkResolutionResult {
            resolved_target_id: None,
            problem: Some(LinkResolutionProblem::Unresolved),
        }
    }

    fn resolve_shortest_indexed(&self, source_path: &str, target: &str) -> LinkResolutionResult {
        if is_explicit_relative(target) {
            return self.resolve_relative_indexed(source_path, target);
        }
        let target_normalized = normalize_path(target);
        let target_name = file_name_without_extension(&target_normalized);
        let target_name_lower = target_name.to_ascii_lowercase();
        let target_lower = target.to_ascii_lowercase();
        let source_dir = source_directory(source_path);
        let mut scored: Vec<(usize, &IndexedDoc)> = Vec::new();

        // 1. Exact path match → score 0 (instant HashMap lookup).
        if let Some(&idx) = self.by_path.get(&target_normalized) {
            return LinkResolutionResult {
                resolved_target_id: Some(self.docs[idx].id.clone()),
                problem: None,
            };
        }

        // 2. Path suffix match → score 2 + distance.
        if let Some(indices) = self.by_path_suffix.get(&target_normalized) {
            for &idx in indices {
                let doc = &self.docs[idx];
                let distance = folder_distance_precomputed(&source_dir, &doc.directory);
                scored.push((2 + distance, doc));
            }
        }
        // Also check suffix without extension.
        let target_normalized_no_ext = strip_markdown_extension(&target_normalized);
        if target_normalized_no_ext != target_normalized {
            if let Some(indices) = self.by_path_suffix.get(&target_normalized_no_ext) {
                for &idx in indices {
                    let doc = &self.docs[idx];
                    let distance = folder_distance_precomputed(&source_dir, &doc.directory);
                    scored.push((2 + distance, doc));
                }
            }
        }

        // 3. Filename match (case-insensitive) → score 4 or 10 + distance.
        if let Some(indices) = self.by_filename.get(&target_name_lower) {
            for &idx in indices {
                let doc = &self.docs[idx];
                let score = if doc.directory == source_dir {
                    4
                } else {
                    10 + folder_distance_precomputed(&source_dir, &doc.directory)
                };
                scored.push((score, doc));
            }
        }

        // 4. Alias match (case-insensitive) → score 20 + distance.
        if let Some(indices) = self.by_alias.get(&target_lower) {
            for &idx in indices {
                let doc = &self.docs[idx];
                let distance = folder_distance_precomputed(&source_dir, &doc.directory);
                scored.push((20 + distance, doc));
            }
        }

        // Deduplicate by document id (a doc could match via multiple paths).
        // Ties are listed by path, which unlike ids is the same in every
        // cache.
        scored.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.path.cmp(&b.1.path))
                .then_with(|| a.1.id.cmp(&b.1.id))
        });
        scored.dedup_by(|a, b| a.1.id == b.1.id);

        match scored.first() {
            None => LinkResolutionResult {
                resolved_target_id: None,
                problem: Some(LinkResolutionProblem::Unresolved),
            },
            Some(&(best_score, best)) => {
                let tied: Vec<String> = scored
                    .iter()
                    .filter(|(score, _)| *score == best_score)
                    .map(|(_, doc)| doc.id.clone())
                    .collect();

                if tied.len() == 1 {
                    LinkResolutionResult {
                        resolved_target_id: Some(best.id.clone()),
                        problem: None,
                    }
                } else {
                    LinkResolutionResult {
                        resolved_target_id: None,
                        problem: Some(LinkResolutionProblem::Ambiguous(tied)),
                    }
                }
            }
        }
    }
}

/// What a set of links can match: a superset of every document any
/// [`ResolverIndex`] lookup could return for them. Exact and suffix path
/// matches share the target's last path segment, file-name matches its name,
/// and alias matches its text, all compared case-insensitively, so an index
/// built from [`ResolverCandidates::admits`] documents resolves the links
/// exactly like one built from every document, ambiguity included.
pub struct ResolverCandidates {
    segments: std::collections::HashSet<String>,
    aliases: std::collections::HashSet<String>,
}

impl ResolverCandidates {
    #[must_use]
    pub fn for_links(links: &[&ResolverLink]) -> Self {
        let mut segments = std::collections::HashSet::new();
        let mut aliases = std::collections::HashSet::new();
        for link in links {
            let keys = link_resolution_keys(
                &link.source_path,
                link.target_path_candidate.as_deref(),
                link.link_kind,
            );
            segments.extend(keys.segments);
            aliases.extend(keys.aliases);
        }
        Self { segments, aliases }
    }

    /// Whether `document` could match one of the links.
    #[must_use]
    pub fn admits(&self, document: &ResolverDocument) -> bool {
        let segment = last_segment(&normalize_path(&document.path)).to_ascii_lowercase();
        self.segments.contains(&segment)
            || self.segments.contains(&strip_markdown_extension(&segment))
            || self
                .segments
                .contains(&document.filename.to_ascii_lowercase())
            || document
                .aliases
                .iter()
                .any(|alias| self.aliases.contains(&alias.to_ascii_lowercase()))
    }
}

/// Lowercase keys through which a link or a document takes part in
/// resolution: a link can resolve to a document only if they share a
/// segment key or an alias key (see [`ResolverCandidates`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ResolutionKeys {
    pub segments: std::collections::BTreeSet<String>,
    pub aliases: std::collections::BTreeSet<String>,
}

/// The keys a link's resolution consults.
#[must_use]
pub fn link_resolution_keys(
    source_path: &str,
    target_path_candidate: Option<&str>,
    link_kind: LinkKind,
) -> ResolutionKeys {
    let mut keys = ResolutionKeys::default();
    if matches!(link_kind, LinkKind::External) {
        return keys;
    }
    let Some(target) = target_path_candidate else {
        return keys;
    };
    let source_dir = source_directory(source_path);
    for key in [
        normalize_path(target),
        normalize_joined_path(&source_dir, target),
    ] {
        let segment = last_segment(&key).to_ascii_lowercase();
        keys.segments.insert(strip_markdown_extension(&segment));
        keys.segments.insert(segment);
    }
    keys.segments
        .insert(file_name_without_extension(&normalize_path(target)).to_ascii_lowercase());
    keys.aliases.insert(target.to_ascii_lowercase());
    keys
}

/// The keys through which a document can be a link target: exactly those
/// [`ResolverCandidates::admits`] compares.
#[must_use]
pub fn document_resolution_keys(path: &str, filename: &str, aliases: &[String]) -> ResolutionKeys {
    let segment = last_segment(&normalize_path(path)).to_ascii_lowercase();
    let mut keys = ResolutionKeys::default();
    keys.segments.insert(strip_markdown_extension(&segment));
    keys.segments.insert(segment);
    keys.segments.insert(filename.to_ascii_lowercase());
    keys.aliases
        .extend(aliases.iter().map(|alias| alias.to_ascii_lowercase()));
    keys
}

fn last_segment(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, segment)| segment)
}

/// Compute folder distance from pre-normalized directory strings.
fn folder_distance_precomputed(left: &str, right: &str) -> usize {
    if left == right {
        return 0;
    }
    let left_parts: Vec<&str> = left.split('/').filter(|s| !s.is_empty()).collect();
    let right_parts: Vec<&str> = right.split('/').filter(|s| !s.is_empty()).collect();
    let shared = left_parts
        .iter()
        .zip(right_parts.iter())
        .take_while(|(l, r)| l == r)
        .count();
    (left_parts.len() - shared) + (right_parts.len() - shared)
}

/// Extract directory from an already-normalized path.
fn source_directory_from_normalized(normalized_path: &str) -> String {
    normalized_path
        .rsplit_once('/')
        .map_or_else(String::new, |(dir, _)| dir.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolverLink {
    pub source_document_id: String,
    pub source_path: String,
    pub target_path_candidate: Option<String>,
    pub link_kind: LinkKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkResolutionProblem {
    Unresolved,
    Ambiguous(Vec<String>),
    /// A relative target climbs above the vault root, for example a link from
    /// an MkDocs `docs/` vault to the repository's `../README.md`.
    OutsideVault,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkResolutionResult {
    pub resolved_target_id: Option<String>,
    pub problem: Option<LinkResolutionProblem>,
}

#[must_use]
pub fn resolve_link(
    documents: &[ResolverDocument],
    link: &ResolverLink,
    mode: LinkResolutionMode,
) -> LinkResolutionResult {
    if matches!(link.link_kind, LinkKind::External) {
        return LinkResolutionResult {
            resolved_target_id: None,
            problem: None,
        };
    }

    let Some(target) = link.target_path_candidate.as_deref() else {
        return LinkResolutionResult {
            resolved_target_id: Some(link.source_document_id.clone()),
            problem: None,
        };
    };

    if matches!(link.link_kind, LinkKind::CanvasFileRef) {
        return resolve_absolute(documents, target);
    }
    let exact = match mode {
        LinkResolutionMode::Absolute => resolve_absolute(documents, target),
        LinkResolutionMode::Relative => resolve_relative(documents, &link.source_path, target),
        LinkResolutionMode::Shortest => {
            return resolve_shortest(documents, &link.source_path, target)
        }
    };
    if exact.resolved_target_id.is_some() || is_explicit_relative(target) {
        exact
    } else {
        resolve_shortest(documents, &link.source_path, target)
    }
}

fn resolve_absolute(documents: &[ResolverDocument], target: &str) -> LinkResolutionResult {
    let normalized = normalize_path(target);
    let matches = documents
        .iter()
        .filter(|document| matches_exact_path(document, &normalized))
        .collect::<Vec<_>>();

    finalize_matches(matches)
}

fn resolve_relative(
    documents: &[ResolverDocument],
    source_path: &str,
    target: &str,
) -> LinkResolutionResult {
    let source_dir = source_directory(source_path);
    if escapes_vault_root(&source_dir, target) {
        return LinkResolutionResult {
            resolved_target_id: None,
            problem: Some(LinkResolutionProblem::OutsideVault),
        };
    }
    let normalized = normalize_joined_path(&source_dir, target);
    let matches = documents
        .iter()
        .filter(|document| matches_exact_path(document, &normalized))
        .collect::<Vec<_>>();

    finalize_matches(matches)
}

fn resolve_shortest(
    documents: &[ResolverDocument],
    source_path: &str,
    target: &str,
) -> LinkResolutionResult {
    if is_explicit_relative(target) {
        return resolve_relative(documents, source_path, target);
    }
    let target_normalized = normalize_path(target);
    let target_name = file_name_without_extension(&target_normalized);
    let source_dir = source_directory(source_path);
    let mut scored = Vec::new();

    for document in documents {
        let document_path = normalize_path(&document.path);
        let document_path_no_ext = strip_markdown_extension(&document_path);
        let document_dir = source_directory(&document.path);
        let distance = folder_distance(&source_dir, &document_dir);

        let score =
            if document_path == target_normalized || document_path_no_ext == target_normalized {
                0
            } else if document_path.ends_with(&format!("/{target_normalized}"))
                || document_path_no_ext.ends_with(&format!("/{target_normalized}"))
            {
                2 + distance
            } else if document.filename.eq_ignore_ascii_case(&target_name) {
                if document_dir == source_dir {
                    4
                } else {
                    10 + distance
                }
            } else if document
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(target))
            {
                20 + distance
            } else {
                continue;
            };

        scored.push((score, document.path.as_str(), document.id.clone()));
    }

    // Ties are listed by path, which unlike ids is the same in every cache.
    scored.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.cmp(right.1))
            .then_with(|| left.2.cmp(&right.2))
    });

    match scored.first() {
        None => LinkResolutionResult {
            resolved_target_id: None,
            problem: Some(LinkResolutionProblem::Unresolved),
        },
        Some((best_score, _, best_id)) => {
            let tied = scored
                .iter()
                .filter(|(score, _, _)| score == best_score)
                .map(|(_, _, id)| id.clone())
                .collect::<Vec<_>>();

            if tied.len() == 1 {
                LinkResolutionResult {
                    resolved_target_id: Some(best_id.clone()),
                    problem: None,
                }
            } else {
                LinkResolutionResult {
                    resolved_target_id: None,
                    problem: Some(LinkResolutionProblem::Ambiguous(tied)),
                }
            }
        }
    }
}

fn is_explicit_relative(target: &str) -> bool {
    target.starts_with("./") || target.starts_with("../")
}

/// The vault path an explicitly relative target (`./` or `../`) written in
/// `source_path` names, or `None` for other targets and for ones that climb
/// above the vault root.
pub(crate) fn explicit_relative_path(source_path: &str, target: &str) -> Option<String> {
    if !is_explicit_relative(target) {
        return None;
    }
    let source_dir = source_directory(source_path);
    (!escapes_vault_root(&source_dir, target)).then(|| normalize_joined_path(&source_dir, target))
}

fn matches_exact_path(document: &ResolverDocument, target: &str) -> bool {
    let document_path = normalize_path(&document.path);
    let document_path_no_ext = strip_markdown_extension(&document_path);

    document_path == target || document_path_no_ext == target
}

/// The result for the documents a path matched exactly; several are
/// listed by path.
fn finalize_matches(mut documents: Vec<&ResolverDocument>) -> LinkResolutionResult {
    documents.sort_by(|left, right| left.path.cmp(&right.path).then(left.id.cmp(&right.id)));
    let matches = documents
        .into_iter()
        .map(|document| document.id.clone())
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => LinkResolutionResult {
            resolved_target_id: None,
            problem: Some(LinkResolutionProblem::Unresolved),
        },
        [single] => LinkResolutionResult {
            resolved_target_id: Some(single.clone()),
            problem: None,
        },
        _ => LinkResolutionResult {
            resolved_target_id: None,
            problem: Some(LinkResolutionProblem::Ambiguous(matches)),
        },
    }
}

fn source_directory(path: &str) -> String {
    normalize_path(path)
        .rsplit_once('/')
        .map_or_else(String::new, |(dir, _)| dir.to_string())
}

/// Whether joining `target` onto `base_dir` climbs above the vault root.
fn escapes_vault_root(base_dir: &str, target: &str) -> bool {
    let mut depth = 0_usize;
    for component in Path::new(base_dir).join(target).components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            Component::CurDir | Component::Prefix(_) | Component::RootDir => {}
        }
    }
    false
}

fn normalize_joined_path(base_dir: &str, target: &str) -> String {
    let mut joined = PathBuf::from(base_dir);
    joined.push(target);
    normalize_path(&joined.to_string_lossy())
}

fn normalize_path(path: &str) -> String {
    let mut parts = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir | Component::Prefix(_) | Component::RootDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(part) => parts.push(percent_decode_lossy(&part.to_string_lossy())),
        }
    }

    parts.join("/")
}

fn percent_decode_lossy(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                decoded.push((high << 4) | low);
                index += 3;
                continue;
            }
        }

        decoded.push(bytes[index]);
        index += 1;
    }

    String::from_utf8(decoded)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn strip_markdown_extension(path: &str) -> String {
    if let Some(stripped) = path.strip_suffix(".md") {
        stripped.to_string()
    } else {
        path.to_string()
    }
}

fn file_name_without_extension(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .or_else(|| Path::new(path).file_name())
        .map_or_else(String::new, |value| value.to_string_lossy().into_owned())
}

fn folder_distance(left: &str, right: &str) -> usize {
    let left_normalized = normalize_path(left);
    let right_normalized = normalize_path(right);
    let left_parts = left_normalized
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    let right_parts = right_normalized
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    let shared_prefix = left_parts
        .iter()
        .zip(right_parts.iter())
        .take_while(|(left, right)| left == right)
        .count();

    (left_parts.len() - shared_prefix) + (right_parts.len() - shared_prefix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LinkResolutionMode;
    use crate::parser::LinkKind;

    #[test]
    fn shortest_prefers_same_folder_match() {
        let documents = fixture_documents();
        let link = ResolverLink {
            source_document_id: "source".to_string(),
            source_path: "projects/source.md".to_string(),
            target_path_candidate: Some("Topic".to_string()),
            link_kind: LinkKind::Wikilink,
        };

        let result = resolve_link(&documents, &link, LinkResolutionMode::Shortest);

        assert_eq!(result.resolved_target_id.as_deref(), Some("projects-topic"));
    }

    #[test]
    fn absolute_requires_full_vault_relative_path() {
        let documents = fixture_documents();
        let link = ResolverLink {
            source_document_id: "source".to_string(),
            source_path: "projects/source.md".to_string(),
            target_path_candidate: Some("archive/Topic".to_string()),
            link_kind: LinkKind::Wikilink,
        };

        let result = resolve_link(&documents, &link, LinkResolutionMode::Absolute);

        assert_eq!(result.resolved_target_id.as_deref(), Some("archive-topic"));
    }

    #[test]
    fn relative_resolves_against_source_directory() {
        let documents = fixture_documents();
        let link = ResolverLink {
            source_document_id: "source".to_string(),
            source_path: "projects/source.md".to_string(),
            target_path_candidate: Some("../archive/Topic".to_string()),
            link_kind: LinkKind::Markdown,
        };

        let result = resolve_link(&documents, &link, LinkResolutionMode::Relative);

        assert_eq!(result.resolved_target_id.as_deref(), Some("archive-topic"));
    }

    #[test]
    fn shortest_honors_explicit_relative_paths_in_both_resolvers() {
        let documents = fixture_documents();
        let index = ResolverIndex::build(&documents);
        for kind in [LinkKind::Markdown, LinkKind::Wikilink] {
            for (target, expected) in [
                ("../archive/Topic.md", Some("archive-topic")),
                ("./Topic.md", Some("projects-topic")),
                ("../missing/Topic.md", None),
                ("./missing/Topic.md", None),
            ] {
                let link = ResolverLink {
                    source_document_id: "source".into(),
                    source_path: "projects/source.md".into(),
                    target_path_candidate: Some(target.into()),
                    link_kind: kind,
                };
                let scanned = resolve_link(&documents, &link, LinkResolutionMode::Shortest);
                let indexed = index.resolve(&link, LinkResolutionMode::Shortest);
                assert_eq!(scanned, indexed, "{target}");
                assert_eq!(scanned.resolved_target_id.as_deref(), expected, "{target}");
                assert_eq!(
                    scanned.problem,
                    expected
                        .is_none()
                        .then_some(LinkResolutionProblem::Unresolved)
                );
            }
        }
    }

    #[test]
    fn relative_targets_above_the_vault_root_are_not_clamped() {
        // `../Topic.md` from `projects/` stays inside the vault, but one more
        // `..` would previously clamp to the vault root and match `Topic.md`.
        let mut documents = fixture_documents();
        documents.push(ResolverDocument {
            id: "root-readme".to_string(),
            path: "README.md".to_string(),
            filename: "README".to_string(),
            aliases: Vec::new(),
        });
        let index = ResolverIndex::build(&documents);
        for mode in [LinkResolutionMode::Relative, LinkResolutionMode::Shortest] {
            for (source, target, expected) in [
                ("index.md", "../README.md", None),
                ("projects/source.md", "../../README.md", None),
                ("projects/source.md", "../README.md", Some("root-readme")),
                (
                    "projects/source.md",
                    "./../x/../README.md",
                    Some("root-readme"),
                ),
            ] {
                let link = ResolverLink {
                    source_document_id: "source".into(),
                    source_path: source.into(),
                    target_path_candidate: Some(target.into()),
                    link_kind: LinkKind::Markdown,
                };
                let scanned = resolve_link(&documents, &link, mode);
                assert_eq!(scanned, index.resolve(&link, mode), "{source} -> {target}");
                assert_eq!(
                    scanned.resolved_target_id.as_deref(),
                    expected,
                    "{source} -> {target}"
                );
                if expected.is_none() {
                    assert_eq!(scanned.problem, Some(LinkResolutionProblem::OutsideVault));
                }
            }
        }
    }

    #[test]
    fn absolute_and_relative_modes_fall_back_to_name_and_alias_matching() {
        let documents = fixture_documents();
        let index = ResolverIndex::build(&documents);
        for mode in [LinkResolutionMode::Absolute, LinkResolutionMode::Relative] {
            for (target, expected) in [
                ("Target", Some("alias-target")),
                ("Second Name", Some("alias-target")),
                ("Topic", Some("projects-topic")),
                ("../missing/Target.md", None),
            ] {
                let link = ResolverLink {
                    source_document_id: "source".into(),
                    source_path: "projects/source.md".into(),
                    target_path_candidate: Some(target.into()),
                    link_kind: LinkKind::Wikilink,
                };
                let scanned = resolve_link(&documents, &link, mode);
                let indexed = index.resolve(&link, mode);
                assert_eq!(scanned, indexed, "{mode:?} {target}");
                assert_eq!(
                    scanned.resolved_target_id.as_deref(),
                    expected,
                    "{mode:?} {target}"
                );
            }
        }
    }

    #[test]
    fn percent_encoded_paths_are_decoded_before_resolution() {
        let documents = vec![ResolverDocument {
            id: "ssh-ca".to_string(),
            path: "notes/SSH CA.md".to_string(),
            filename: "SSH CA".to_string(),
            aliases: Vec::new(),
        }];
        let link = ResolverLink {
            source_document_id: "source".to_string(),
            source_path: "notes/index.md".to_string(),
            target_path_candidate: Some("notes/SSH%20CA.md".to_string()),
            link_kind: LinkKind::Markdown,
        };

        let result = resolve_link(&documents, &link, LinkResolutionMode::Absolute);

        assert_eq!(result.resolved_target_id.as_deref(), Some("ssh-ca"));
    }

    #[test]
    fn alias_resolution_works() {
        let documents = fixture_documents();
        let link = ResolverLink {
            source_document_id: "source".to_string(),
            source_path: "source.md".to_string(),
            target_path_candidate: Some("Second Name".to_string()),
            link_kind: LinkKind::Wikilink,
        };

        let result = resolve_link(&documents, &link, LinkResolutionMode::Shortest);

        assert_eq!(result.resolved_target_id.as_deref(), Some("alias-target"));
    }

    #[test]
    fn ambiguous_results_are_reported() {
        let documents = vec![
            ResolverDocument {
                id: "one".to_string(),
                path: "one/Note.md".to_string(),
                filename: "Note".to_string(),
                aliases: Vec::new(),
            },
            ResolverDocument {
                id: "two".to_string(),
                path: "two/Note.md".to_string(),
                filename: "Note".to_string(),
                aliases: Vec::new(),
            },
        ];
        let link = ResolverLink {
            source_document_id: "source".to_string(),
            source_path: "source.md".to_string(),
            target_path_candidate: Some("Note".to_string()),
            link_kind: LinkKind::Wikilink,
        };

        let result = resolve_link(&documents, &link, LinkResolutionMode::Shortest);

        assert!(matches!(
            result.problem,
            Some(LinkResolutionProblem::Ambiguous(_))
        ));
    }

    /// Ambiguous matches are listed by path, which every cache agrees on,
    /// not by document id, which differs between caches of one vault.
    #[test]
    fn ambiguous_matches_are_listed_by_path() {
        let document = |id: &str, path: &str| ResolverDocument {
            id: id.to_string(),
            path: path.to_string(),
            filename: "Note".to_string(),
            aliases: Vec::new(),
        };
        // Ids sort the opposite way to paths.
        let documents = vec![
            document("z-later", "alpha/Note.md"),
            document("a-earlier", "beta/Note.md"),
            document("m-middle", "gamma/Note.md"),
        ];
        let link = ResolverLink {
            source_document_id: "source".to_string(),
            source_path: "source.md".to_string(),
            target_path_candidate: Some("Note".to_string()),
            link_kind: LinkKind::Wikilink,
        };
        let expected = vec![
            "z-later".to_string(),
            "a-earlier".to_string(),
            "m-middle".to_string(),
        ];
        for reversed in [false, true] {
            let mut documents = documents.clone();
            if reversed {
                documents.reverse();
            }
            for result in [
                resolve_link(&documents, &link, LinkResolutionMode::Shortest),
                ResolverIndex::build(&documents).resolve(&link, LinkResolutionMode::Shortest),
            ] {
                assert_eq!(
                    result.problem,
                    Some(LinkResolutionProblem::Ambiguous(expected.clone()))
                );
            }
        }
    }

    #[test]
    fn missing_targets_remain_unresolved() {
        let documents = fixture_documents();
        let link = ResolverLink {
            source_document_id: "source".to_string(),
            source_path: "source.md".to_string(),
            target_path_candidate: Some("Missing".to_string()),
            link_kind: LinkKind::Wikilink,
        };

        let result = resolve_link(&documents, &link, LinkResolutionMode::Shortest);

        assert_eq!(result.resolved_target_id, None);
        assert_eq!(result.problem, Some(LinkResolutionProblem::Unresolved));
    }

    #[test]
    fn candidate_indexes_resolve_like_full_indexes() {
        let mut documents = fixture_documents();
        for (id, path, filename, aliases) in [
            ("a", "A/Topic.md", "Topic", vec![]),
            ("b", "B/sub/topic.md", "topic", vec!["Other".to_string()]),
            ("c", "C/Note%20One.md", "Note%20One", vec![]),
            ("d", "D/Plain.txt", "Plain", vec![]),
            (
                "e",
                "E/Deep/Leaf.md",
                "Leaf",
                vec!["second name".to_string()],
            ),
            ("f", "F/Unrelated.md", "Unrelated", vec![]),
        ] {
            documents.push(ResolverDocument {
                id: id.to_string(),
                path: path.to_string(),
                filename: filename.to_string(),
                aliases,
            });
        }
        let full = ResolverIndex::build(&documents);
        for source in ["projects/source.md", "B/x.md", "E/Deep/y.md", "root.md"] {
            for target in [
                "Topic",
                "topic",
                "Topic.md",
                "sub/topic",
                "A/Topic",
                "../A/Topic.md",
                "./Leaf",
                "Deep/Leaf",
                "Note One",
                "Note%20One",
                "Plain.txt",
                "Second Name",
                "OTHER",
                "missing",
            ] {
                let link = ResolverLink {
                    source_document_id: "source".to_string(),
                    source_path: source.to_string(),
                    target_path_candidate: Some(target.to_string()),
                    link_kind: LinkKind::Wikilink,
                };
                let candidates = ResolverCandidates::for_links(&[&link]);
                let admitted = documents
                    .iter()
                    .filter(|document| candidates.admits(document))
                    .cloned()
                    .collect::<Vec<_>>();
                assert!(admitted.len() < documents.len(), "{target}");
                let narrow = ResolverIndex::build(&admitted);
                for mode in [
                    LinkResolutionMode::Shortest,
                    LinkResolutionMode::Absolute,
                    LinkResolutionMode::Relative,
                ] {
                    assert_eq!(
                        narrow.resolve(&link, mode),
                        full.resolve(&link, mode),
                        "{source} -> {target} ({mode:?})"
                    );
                }
            }
        }
    }

    fn fixture_documents() -> Vec<ResolverDocument> {
        vec![
            ResolverDocument {
                id: "projects-topic".to_string(),
                path: "projects/Topic.md".to_string(),
                filename: "Topic".to_string(),
                aliases: Vec::new(),
            },
            ResolverDocument {
                id: "archive-topic".to_string(),
                path: "archive/Topic.md".to_string(),
                filename: "Topic".to_string(),
                aliases: Vec::new(),
            },
            ResolverDocument {
                id: "alias-target".to_string(),
                path: "aliases/Target.md".to_string(),
                filename: "Target".to_string(),
                aliases: vec!["Second Name".to_string()],
            },
        ]
    }
}
