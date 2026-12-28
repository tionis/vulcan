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
    normalized_path: String,
    filename: String,
    aliases: Vec<String>,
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
    /// Lowercase path without `.md` and each of its suffixes after a `/`
    /// → list of doc indices. Used for suffix matching in shortest mode.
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

            // The whole path and each suffix at a segment boundary, lowercase
            // and without `.md`: "a/b/c.md" → "a/b/c", "b/c", "c".
            let mut remaining = path_match_key(&normalized_path);
            loop {
                by_path_suffix
                    .entry(remaining.clone())
                    .or_default()
                    .push(index);
                let Some((_, rest)) = remaining.split_once('/') else {
                    break;
                };
                remaining = rest.to_string();
            }

            docs.push(IndexedDoc {
                id: document.id.clone(),
                path: document.path.clone(),
                normalized_path,
                filename: document.filename.clone(),
                aliases: document.aliases.clone(),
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
        // An exact path wins outright.
        if let Some(&idx) = self.by_path.get(&normalize_path(target)) {
            return LinkResolutionResult {
                resolved_target_id: Some(self.docs[idx].id.clone()),
                problem: None,
            };
        }

        // Only documents the target can name: by path suffix, by file name
        // (for a target without a folder), and by alias.
        let name_target = NameTarget::new(source_path, target);
        let mut candidates = Vec::new();
        candidates.extend(self.by_path_suffix.get(&name_target.suffix));
        if !name_target.path_qualified {
            candidates.extend(self.by_filename.get(&name_target.name));
        }
        candidates.extend(self.by_alias.get(&name_target.alias));
        let scored = candidates
            .into_iter()
            .flatten()
            .filter_map(|&idx| {
                let doc = &self.docs[idx];
                name_target
                    .score(&doc.normalized_path, &doc.filename, &doc.aliases)
                    .map(|score| (score, doc.path.as_str(), doc.id.as_str()))
            })
            .collect();
        finalize_scored(scored)
    }
}

/// A link target that no exact path names, as Obsidian matches it by name:
/// a target with a folder (`Projects/Alpha/Notes`) names the documents whose
/// path ends with it, and only those; a bare target (`Notes`) also names the
/// documents with that file name. Either can name a document by alias. Paths,
/// names, and aliases compare case-insensitively; the nearest match by folder
/// wins, and equally near matches are ambiguous.
///
/// Every Obsidian-rules resolver ranks candidates with this one rule: the
/// link index ([`ResolverIndex`], [`resolve_link`]) and the expression
/// lookup ([`crate::note_lookup`]).
pub struct NameTarget {
    /// The normalized target, lowercase and without `.md`.
    suffix: String,
    /// The target's file name without extension, lowercase.
    name: String,
    /// The target as written, lowercase, as aliases are compared.
    alias: String,
    /// Whether the target names a folder, so file names alone do not match.
    path_qualified: bool,
    source_dir: String,
}

impl NameTarget {
    #[must_use]
    pub fn new(source_path: &str, target: &str) -> Self {
        let normalized = normalize_path(target);
        let suffix = path_match_key(&normalized);
        Self {
            path_qualified: suffix.contains('/'),
            name: file_name_without_extension(&normalized).to_ascii_lowercase(),
            alias: target.to_ascii_lowercase(),
            suffix,
            source_dir: source_directory(source_path),
        }
    }

    /// How well the document at `path` (with its `filename` and `aliases`)
    /// matches, lower being better; `None` when it does not.
    #[must_use]
    pub fn score(&self, path: &str, filename: &str, aliases: &[String]) -> Option<usize> {
        let normalized = normalize_path(path);
        let directory = source_directory_from_normalized(&normalized);
        let distance = folder_distance_precomputed(&self.source_dir, &directory);
        let key = path_match_key(&normalized);
        if key == self.suffix
            || key
                .strip_suffix(self.suffix.as_str())
                .is_some_and(|prefix| prefix.ends_with('/'))
        {
            Some(2 + distance)
        } else if !self.path_qualified && filename.to_ascii_lowercase() == self.name {
            Some(if directory == self.source_dir {
                4
            } else {
                10 + distance
            })
        } else if aliases
            .iter()
            .any(|alias| alias.to_ascii_lowercase() == self.alias)
        {
            Some(20 + distance)
        } else {
            None
        }
    }
}

impl NameTarget {
    /// The path of the single best match among `(path, filename, aliases)`
    /// candidates; `None` when none matches or the best are tied, as the
    /// link index finds the link ambiguous.
    pub fn best<'a>(
        &self,
        candidates: impl IntoIterator<Item = (&'a str, &'a str, &'a [String])>,
    ) -> Option<&'a str> {
        let mut scored = candidates
            .into_iter()
            .filter_map(|(path, filename, aliases)| {
                self.score(path, filename, aliases)
                    .map(|score| (score, path))
            })
            .collect::<Vec<_>>();
        scored.sort_unstable();
        scored.dedup();
        match scored.as_slice() {
            [(best, path), rest @ ..] if rest.first().is_none_or(|(next, _)| next > best) => {
                Some(path)
            }
            _ => None,
        }
    }
}

/// The resolution among scored `(score, path, id)` candidates: the single
/// best, else the tied best listed by path, which unlike ids is the same in
/// every cache. A document scored more than once counts once.
fn finalize_scored(mut scored: Vec<(usize, &str, &str)>) -> LinkResolutionResult {
    scored.sort_unstable();
    let mut seen = std::collections::HashSet::new();
    scored.retain(|(_, _, id)| seen.insert(*id));
    let Some(&(best_score, _, best_id)) = scored.first() else {
        return LinkResolutionResult {
            resolved_target_id: None,
            problem: Some(LinkResolutionProblem::Unresolved),
        };
    };
    let tied = scored
        .iter()
        .filter(|(score, _, _)| *score == best_score)
        .map(|(_, _, id)| (*id).to_string())
        .collect::<Vec<_>>();
    if tied.len() == 1 {
        LinkResolutionResult {
            resolved_target_id: Some(best_id.to_string()),
            problem: None,
        }
    } else {
        LinkResolutionResult {
            resolved_target_id: None,
            problem: Some(LinkResolutionProblem::Ambiguous(tied)),
        }
    }
}

/// A normalized path as name matching compares it: lowercase, without `.md`.
fn path_match_key(normalized: &str) -> String {
    strip_markdown_extension(&normalized.to_ascii_lowercase())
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
    if let Some(document) = documents
        .iter()
        .find(|document| matches_exact_path(document, &target_normalized))
    {
        return LinkResolutionResult {
            resolved_target_id: Some(document.id.clone()),
            problem: None,
        };
    }
    let name_target = NameTarget::new(source_path, target);
    let scored = documents
        .iter()
        .filter_map(|document| {
            name_target
                .score(&document.path, &document.filename, &document.aliases)
                .map(|score| (score, document.path.as_str(), document.id.as_str()))
        })
        .collect();
    finalize_scored(scored)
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

/// Whether `target`, written in `source_path`, names `document_path` by the
/// configured mode's own rule, before any fallback to shortest-path
/// matching: as a vault path (absolute) or joined onto the source's folder
/// (relative, or any explicitly relative target). Shortest mode has no
/// separate rule and answers `false`.
pub(crate) fn names_by_mode(
    mode: LinkResolutionMode,
    source_path: &str,
    target: &str,
    document_path: &str,
) -> bool {
    let named = if is_explicit_relative(target) || mode == LinkResolutionMode::Relative {
        let source_dir = source_directory(source_path);
        if escapes_vault_root(&source_dir, target) {
            return false;
        }
        normalize_joined_path(&source_dir, target)
    } else if mode == LinkResolutionMode::Absolute {
        normalize_path(target)
    } else {
        return false;
    };
    let document = ResolverDocument {
        id: String::new(),
        path: document_path.to_string(),
        filename: String::new(),
        aliases: Vec::new(),
    };
    matches_exact_path(&document, &named)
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

/// A link target as the link index looks it up among vault paths, which it
/// compares with and without `.md`: `.` and `..` segments folded and
/// percent-escapes decoded.
#[must_use]
pub(crate) fn exact_link_path(target: &str) -> String {
    normalize_path(target)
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
    fn path_qualified_targets_match_only_their_path_suffix() {
        // `Notes` occurs twice, and the namesake shares the source's folder:
        // the path names one file, so it resolves, in every mode.
        let documents = ["space/Projects/Alpha/Notes.md", "space/Notes.md"]
            .into_iter()
            .map(|path| ResolverDocument {
                id: path.to_string(),
                path: path.to_string(),
                filename: "Notes".to_string(),
                aliases: Vec::new(),
            })
            .collect::<Vec<_>>();
        let index = ResolverIndex::build(&documents);
        for target in [
            "Projects/Alpha/Notes",
            "Alpha/Notes",
            "projects/alpha/notes.md",
            "SPACE/Projects/Alpha/Notes",
        ] {
            let link = ResolverLink {
                source_document_id: "source".to_string(),
                source_path: "space/Index.md".to_string(),
                target_path_candidate: Some(target.to_string()),
                link_kind: LinkKind::Wikilink,
            };
            for mode in [
                LinkResolutionMode::Shortest,
                LinkResolutionMode::Absolute,
                LinkResolutionMode::Relative,
            ] {
                let expected = LinkResolutionResult {
                    resolved_target_id: Some("space/Projects/Alpha/Notes.md".to_string()),
                    problem: None,
                };
                assert_eq!(index.resolve(&link, mode), expected, "{target} ({mode:?})");
                assert_eq!(resolve_link(&documents, &link, mode), expected, "{target}");
            }
        }

        // A path no file ends with names nothing, not the file name's owners.
        let link = ResolverLink {
            source_document_id: "source".to_string(),
            source_path: "space/Index.md".to_string(),
            target_path_candidate: Some("Beta/Notes".to_string()),
            link_kind: LinkKind::Wikilink,
        };
        let unresolved = LinkResolutionResult {
            resolved_target_id: None,
            problem: Some(LinkResolutionProblem::Unresolved),
        };
        assert_eq!(
            index.resolve(&link, LinkResolutionMode::Shortest),
            unresolved
        );
        assert_eq!(
            resolve_link(&documents, &link, LinkResolutionMode::Shortest),
            unresolved
        );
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
                "SUB/Topic.md",
                "A/Topic",
                "b/sub/Topic",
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
