//! The deterministic hierarchy planner: the list a waypoint or landmark in a
//! folder note generates, from a snapshot of the vault's files and the shared
//! folder-note convention (Phase 9.31).
//!
//! It follows Waypoint 3.0.1's tree: entries sorted naturally and
//! case-insensitively, folders first, folder notes hidden, subfolders shown
//! as bold names or bold links to their folder notes, and descent stopping
//! at subfolders whose folder note is a waypoint (or, with
//! `stop_at = "folder_notes"`, any folder note).

use super::markers::{NavigationKind, NavigationMarkers};
use super::{NavigationConfig, NavigationIndent, NavigationLabel, NavigationLinkStyle};
use crate::folder_notes::FolderNotesConfig;
use regex::Regex;
use serde::Serialize;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use unicode_normalization::UnicodeNormalization;

/// What the planner knows about one note.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavigationNoteMeta {
    pub title: Option<String>,
    pub aliases: Vec<String>,
    /// The generated-navigation kind its markers declare, if any.
    pub kind: Option<NavigationKind>,
}

/// The vault's files as the planner sees them: every indexed path, with
/// metadata for notes.
#[derive(Debug, Clone, Default)]
pub struct NavigationSnapshot {
    files: BTreeSet<String>,
    notes: BTreeMap<String, NavigationNoteMeta>,
    /// Folder path to its direct child files and folders.
    children: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)>,
    /// Lowercased file names (with extension) to how many files carry them.
    names: HashMap<String, usize>,
}

impl NavigationSnapshot {
    pub fn new(
        files: impl IntoIterator<Item = String>,
        notes: BTreeMap<String, NavigationNoteMeta>,
    ) -> Self {
        let mut snapshot = Self {
            notes,
            ..Self::default()
        };
        for path in files {
            snapshot.insert_file(path);
        }
        snapshot
    }

    fn insert_file(&mut self, path: String) {
        let (parent, name) = split_parent(&path);
        *self.names.entry(name.to_lowercase()).or_default() += 1;
        self.children
            .entry(parent.to_string())
            .or_default()
            .0
            .insert(path.clone());
        let mut folder = parent.to_string();
        while !folder.is_empty() {
            let (grandparent, _) = split_parent(&folder);
            let grandparent = grandparent.to_string();
            let inserted = self
                .children
                .entry(grandparent.clone())
                .or_default()
                .1
                .insert(folder.clone());
            if !inserted {
                break;
            }
            folder = grandparent;
        }
        self.files.insert(path);
    }

    /// A copy with the file at `from` moved to `to`, for planning the effect
    /// of a move before it happens.
    #[must_use]
    pub fn with_move(&self, from: &str, to: &str) -> Self {
        let files = self
            .files
            .iter()
            .map(|path| {
                if path == from {
                    to.to_string()
                } else {
                    path.clone()
                }
            })
            .collect::<Vec<_>>();
        let mut notes = self.notes.clone();
        if let Some(meta) = notes.remove(from) {
            notes.insert(to.to_string(), meta);
        }
        Self::new(files, notes)
    }

    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        self.files.contains(path)
    }

    #[must_use]
    pub fn folder_exists(&self, folder: &str) -> bool {
        self.children.contains_key(folder)
    }

    fn meta(&self, path: &str) -> Option<&NavigationNoteMeta> {
        self.notes.get(path)
    }

    /// The notes that declare generated navigation.
    pub fn navigation_notes(&self) -> impl Iterator<Item = (&str, NavigationKind)> {
        self.notes
            .iter()
            .filter_map(|(path, meta)| meta.kind.map(|kind| (path.as_str(), kind)))
    }
}

fn split_parent(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

fn extension(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(_, extension)| extension)
}

/// Why a note's generated navigation cannot be planned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NavigationPlanError {
    /// The note is not a folder note under the configured convention, or
    /// its folder does not exist.
    NotAFolderNote { convention: String },
    /// The note is the folder note of the vault root.
    RootFolder,
    /// Two entries of the tree differ only in letter case.
    PathCollision { first: String, second: String },
}

impl NavigationPlanError {
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::NotAFolderNote { convention } => format!(
                "generated navigation only works in folder notes, and this note is not one under the folder-note convention ({convention})"
            ),
            Self::RootFolder => {
                "generated navigation cannot list the vault root; use it in a subfolder's folder note"
                    .to_string()
            }
            Self::PathCollision { first, second } => format!(
                "`{first}` and `{second}` differ only in letter case, so their generated links would collide"
            ),
        }
    }
}

/// The folder a note's generated navigation lists.
pub fn navigation_folder(
    note_path: &str,
    snapshot: &NavigationSnapshot,
    folder_notes: &FolderNotesConfig,
) -> Result<String, NavigationPlanError> {
    let not_a_folder_note = || NavigationPlanError::NotAFolderNote {
        convention: format!(
            "{} folder notes named `{}`",
            match folder_notes.placement {
                crate::FolderNotePlacement::Inside => "inside",
                crate::FolderNotePlacement::Outside => "outside",
            },
            folder_notes.name
        ),
    };
    // A note at the top level can only be the vault root's folder note
    // under an inside convention, which navigation refuses, as Waypoint does.
    if !note_path.contains('/') && folder_notes.placement == crate::FolderNotePlacement::Inside {
        return Err(NavigationPlanError::RootFolder);
    }
    let folder = folder_notes
        .folder_for_note_path(note_path)
        .ok_or_else(not_a_folder_note)?;
    if folder.is_empty() {
        return Err(NavigationPlanError::RootFolder);
    }
    if !snapshot.folder_exists(&folder) {
        return Err(not_a_folder_note());
    }
    Ok(folder)
}

/// The generated list lines for the navigation in `note_path`, without line
/// endings.
pub fn plan_navigation_tree(
    note_path: &str,
    snapshot: &NavigationSnapshot,
    config: &NavigationConfig,
    folder_notes: &FolderNotesConfig,
) -> Result<Vec<String>, NavigationPlanError> {
    let folder = navigation_folder(note_path, snapshot, folder_notes)?;
    let planner = Planner {
        snapshot,
        config,
        folder_notes,
        exclude: config.exclude_patterns(),
        note_dir: split_parent(note_path).0,
        indent: match config.indent {
            NavigationIndent::Tab => "\t".to_string(),
            NavigationIndent::Spaces => " ".repeat(config.indent_width),
        },
        seen: std::cell::RefCell::new(HashMap::new()),
    };
    let lines = planner.folder(&folder, 0, true);
    if let Some(error) = planner.collision() {
        return Err(error);
    }
    Ok(lines)
}

struct Planner<'a> {
    snapshot: &'a NavigationSnapshot,
    config: &'a NavigationConfig,
    folder_notes: &'a FolderNotesConfig,
    exclude: Vec<Regex>,
    note_dir: &'a str,
    indent: String,
    /// Lowercased linked paths to the first path seen, to find collisions.
    seen: std::cell::RefCell<HashMap<String, Vec<String>>>,
}

impl Planner<'_> {
    fn excluded(&self, path: &str) -> bool {
        self.exclude.iter().any(|pattern| pattern.is_match(path))
    }

    fn bullet(&self, level: usize) -> String {
        format!("{}-", self.indent.repeat(level))
    }

    fn record(&self, path: &str) {
        let mut seen = self.seen.borrow_mut();
        let entry = seen.entry(path.to_lowercase()).or_default();
        if !entry.iter().any(|existing| existing == path) {
            entry.push(path.to_string());
        }
    }

    fn collision(&self) -> Option<NavigationPlanError> {
        let seen = self.seen.borrow();
        let mut collisions = seen
            .values()
            .filter(|paths| paths.len() > 1)
            .map(|paths| {
                let mut paths = paths.clone();
                paths.sort();
                (paths[0].clone(), paths[1].clone())
            })
            .collect::<Vec<_>>();
        collisions.sort();
        collisions
            .into_iter()
            .next()
            .map(|(first, second)| NavigationPlanError::PathCollision { first, second })
    }

    fn folder_note(&self, folder: &str) -> Option<String> {
        self.folder_notes
            .note_path_for_folder(folder)
            .filter(|path| self.snapshot.contains(path))
    }

    fn folder(&self, folder: &str, level: usize, top: bool) -> Vec<String> {
        if self.excluded(folder) {
            return Vec::new();
        }
        let name = split_parent(folder).1;
        let mut lines = Vec::new();
        if !top || self.config.show_enclosing_note {
            let bullet = self.bullet(level);
            match self.folder_note(folder) {
                Some(note) => {
                    self.record(&note);
                    lines.push(format!("{bullet} **{}**", self.link(&note)));
                    let stops = match self.config.stop_at {
                        super::NavigationStopAt::FolderNotes => true,
                        super::NavigationStopAt::Waypoints => {
                            self.snapshot.meta(&note).and_then(|meta| meta.kind)
                                == Some(NavigationKind::Waypoint)
                        }
                    };
                    if !top && stops {
                        return lines;
                    }
                }
                None => lines.push(format!("{bullet} **{name}**")),
            }
        }
        let Some((files, folders)) = self.snapshot.children.get(folder) else {
            return lines;
        };
        // Folder notes of this folder and of its subfolders are listed only
        // when configured.
        let hidden = if self.config.include_folder_notes {
            BTreeSet::new()
        } else {
            std::iter::once(folder)
                .chain(folders.iter().map(String::as_str))
                .filter_map(|folder| self.folder_note(folder))
                .collect()
        };
        let mut entries = files
            .iter()
            .filter(|path| !hidden.contains(*path) && !self.excluded(path))
            .map(|path| (path.as_str(), false))
            .chain(
                folders
                    .iter()
                    .filter(|path| !self.excluded(path))
                    .map(|path| (path.as_str(), true)),
            )
            .collect::<Vec<_>>();
        entries.sort_by(|(left, left_folder), (right, right_folder)| {
            let by_kind = if self.config.folders_first {
                right_folder.cmp(left_folder)
            } else {
                Ordering::Equal
            };
            by_kind.then_with(|| natural_cmp(split_parent(left).1, split_parent(right).1))
        });
        let next = if top && !self.config.show_enclosing_note {
            level
        } else {
            level + 1
        };
        for (path, is_folder) in entries {
            if is_folder {
                lines.extend(self.folder(path, next, false));
            } else if let Some(line) = self.file(path, next) {
                lines.push(line);
            }
        }
        lines
    }

    fn file(&self, path: &str, level: usize) -> Option<String> {
        let name = split_parent(path).1;
        let extension = extension(name);
        let is_note = extension.eq_ignore_ascii_case("md");
        let is_base = extension.eq_ignore_ascii_case("base");
        if !is_note && !is_base && !self.config.include_attachments {
            return None;
        }
        self.record(path);
        Some(format!("{} {}", self.bullet(level), self.link(path)))
    }

    fn label(&self, path: &str) -> String {
        let name = split_parent(path).1;
        let extension = extension(name);
        if !extension.eq_ignore_ascii_case("md") && !extension.eq_ignore_ascii_case("base") {
            return name.to_string();
        }
        let file_name = stem(name).to_string();
        let meta = self.snapshot.meta(path);
        let title = || meta.and_then(|meta| meta.title.clone());
        let alias = || meta.and_then(|meta| meta.aliases.first().cloned());
        match self.config.label {
            NavigationLabel::FileName => None,
            NavigationLabel::Title => title(),
            NavigationLabel::Alias => alias().or_else(title),
        }
        .filter(|label| !label.trim().is_empty())
        .unwrap_or(file_name)
    }

    fn link(&self, path: &str) -> String {
        let name = split_parent(path).1;
        let label = self.label(path);
        match self.config.link_style {
            NavigationLinkStyle::Wikilink => {
                let is_note = extension(name).eq_ignore_ascii_case("md");
                // A name shared by several files is linked by its vault path,
                // which Obsidian also does when the name alone is ambiguous.
                let unique = self.snapshot.names.get(&name.to_lowercase()) == Some(&1);
                let target = match (is_note, unique) {
                    (true, true) => stem(name).to_string(),
                    (true, false) => path.strip_suffix(".md").unwrap_or(path).to_string(),
                    (false, true) => name.to_string(),
                    (false, false) => path.to_string(),
                };
                let is_base = extension(name).eq_ignore_ascii_case("base");
                // Waypoint always shows a base's name without `.base`.
                if is_base || label != split_parent(&target).1 {
                    format!("[[{target}|{label}]]")
                } else {
                    format!("[[{target}]]")
                }
            }
            NavigationLinkStyle::Markdown => {
                let relative = if self.note_dir.is_empty() {
                    path
                } else {
                    path.strip_prefix(self.note_dir)
                        .and_then(|rest| rest.strip_prefix('/'))
                        .unwrap_or(path)
                };
                format!("[{label}](./{})", encode_uri(relative))
            }
        }
    }
}

/// JavaScript's `encodeURI`, which Waypoint uses for Markdown links.
fn encode_uri(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b";,/?:@&=+$-_.!~*'()#".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Natural, case- and accent-insensitive order, close to Waypoint's
/// `localeCompare(…, { numeric: true, sensitivity: "base" })`; exact ties
/// fall back to the raw names so the order is total.
#[must_use]
pub fn natural_cmp(left: &str, right: &str) -> Ordering {
    fn fold(value: &str) -> Vec<char> {
        value
            .nfd()
            .filter(|ch| !('\u{300}'..='\u{36f}').contains(ch))
            .flat_map(char::to_lowercase)
            .collect()
    }
    let (left_chars, right_chars) = (fold(left), fold(right));
    let (mut i, mut j) = (0, 0);
    while i < left_chars.len() && j < right_chars.len() {
        let (a, b) = (left_chars[i], right_chars[j]);
        if a.is_ascii_digit() && b.is_ascii_digit() {
            let start_i = i;
            while i < left_chars.len() && left_chars[i].is_ascii_digit() {
                i += 1;
            }
            let start_j = j;
            while j < right_chars.len() && right_chars[j].is_ascii_digit() {
                j += 1;
            }
            let digits_a = left_chars[start_i..i]
                .iter()
                .skip_while(|ch| **ch == '0')
                .collect::<String>();
            let digits_b = right_chars[start_j..j]
                .iter()
                .skip_while(|ch| **ch == '0')
                .collect::<String>();
            let order = digits_a
                .len()
                .cmp(&digits_b.len())
                .then_with(|| digits_a.cmp(&digits_b));
            if order != Ordering::Equal {
                return order;
            }
            continue;
        }
        if a != b {
            return a.cmp(&b);
        }
        i += 1;
        j += 1;
    }
    (left_chars.len() - i)
        .cmp(&(right_chars.len() - j))
        .then_with(|| left.cmp(right))
}

/// The planned state of one note's generated navigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationStatus {
    /// The region matches what the planner generates.
    Current,
    /// The region differs from what the planner generates.
    Stale,
    /// A trigger waits to be expanded.
    Pending,
    /// The markers are malformed or the note cannot hold navigation.
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NavigationProblem {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

/// One note's planned generated navigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteNavigationPlan {
    pub path: String,
    pub kind: NavigationKind,
    pub status: NavigationStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<NavigationProblem>,
    /// The generated list lines.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub generated: Vec<String>,
    /// The note text after reconciliation, when it differs.
    #[serde(skip)]
    pub updated_text: Option<String>,
}

/// Plan the generated navigation of the note at `path` with content `text`;
/// `None` when the note has no navigation markers.
#[must_use]
pub fn plan_note_navigation(
    path: &str,
    text: &str,
    markers: &NavigationMarkers,
    snapshot: &NavigationSnapshot,
    config: &NavigationConfig,
    folder_notes: &FolderNotesConfig,
) -> Option<NoteNavigationPlan> {
    let kind = markers.kind()?;
    let mut plan = NoteNavigationPlan {
        path: path.to_string(),
        kind,
        status: NavigationStatus::Invalid,
        folder: None,
        line: markers.markers.first().map(|marker| marker.line),
        problems: Vec::new(),
        generated: Vec::new(),
        updated_text: None,
    };
    for issue in &markers.issues {
        plan.problems.push(NavigationProblem {
            code: match issue.kind {
                super::markers::MarkerIssueKind::UnclosedRegion
                | super::markers::MarkerIssueKind::UnopenedRegion => "orphan_marker",
                super::markers::MarkerIssueKind::NestedRegion => "nested_region",
                super::markers::MarkerIssueKind::SharedTriggerLine => "shared_trigger_line",
            },
            message: issue.message(),
            line: Some(issue.line),
        });
    }
    if markers.markers.len() > 1 {
        let lines = markers
            .markers
            .iter()
            .map(|marker| marker.line.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        plan.problems.push(NavigationProblem {
            code: "multiple_regions",
            message: format!(
                "a note holds one generated region, but this one has markers on lines {lines}"
            ),
            line: markers.markers.get(1).map(|marker| marker.line),
        });
    }
    match navigation_folder(path, snapshot, folder_notes) {
        Ok(folder) => plan.folder = Some(folder),
        Err(error) => plan.problems.push(NavigationProblem {
            code: match error {
                NavigationPlanError::RootFolder => "root_folder",
                _ => "not_a_folder_note",
            },
            message: error.message(),
            line: plan.line,
        }),
    }
    if !plan.problems.is_empty() {
        return Some(plan);
    }
    let marker = &markers.markers[0];
    match plan_navigation_tree(path, snapshot, config, folder_notes) {
        Ok(lines) => {
            let rendered = marker.render(text, &lines);
            plan.generated = lines;
            plan.status = match marker.form {
                super::markers::MarkerForm::Trigger => NavigationStatus::Pending,
                super::markers::MarkerForm::Region if rendered == text => NavigationStatus::Current,
                super::markers::MarkerForm::Region => NavigationStatus::Stale,
            };
            if rendered != text {
                plan.updated_text = Some(rendered);
            }
        }
        Err(error) => plan.problems.push(NavigationProblem {
            code: "path_collision",
            message: error.message(),
            line: plan.line,
        }),
    }
    Some(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder_notes::{FolderNotePlacement, FOLDER_NAME_TOKEN};
    use crate::navigation::markers::parse_navigation_markers;
    use crate::navigation::NavigationStopAt;

    fn inside() -> FolderNotesConfig {
        FolderNotesConfig::default()
    }

    fn snapshot(files: &[&str], kinds: &[(&str, NavigationKind)]) -> NavigationSnapshot {
        let mut notes = BTreeMap::new();
        for path in files
            .iter()
            .filter(|path| extension(path).eq_ignore_ascii_case("md"))
        {
            notes.insert((*path).to_string(), NavigationNoteMeta::default());
        }
        for (path, kind) in kinds {
            notes.entry((*path).to_string()).or_default().kind = Some(*kind);
        }
        NavigationSnapshot::new(files.iter().map(ToString::to_string), notes)
    }

    fn tree(
        note: &str,
        snapshot: &NavigationSnapshot,
        config: &NavigationConfig,
        folder_notes: &FolderNotesConfig,
    ) -> Vec<String> {
        plan_navigation_tree(note, snapshot, config, folder_notes).expect("plan")
    }

    #[test]
    fn waypoint_lists_files_and_subfolders_naturally_with_folders_first() {
        let snapshot = snapshot(
            &[
                "Area/Area.md",
                "Area/Note 10.md",
                "Area/note 2.md",
                "Area/Émile.md",
                "Area/Board.base",
                "Area/image.png",
                "Area/Sub/Sub.md",
                "Area/Sub/Deep/x.md",
                "Area/Plain/y.md",
            ],
            &[("Area/Area.md", NavigationKind::Waypoint)],
        );
        assert_eq!(
            tree(
                "Area/Area.md",
                &snapshot,
                &NavigationConfig::default(),
                &inside()
            ),
            [
                "- **Plain**",
                "\t- [[y]]",
                "- **[[Sub]]**",
                "\t- **Deep**",
                "\t\t- [[x]]",
                "- [[Board.base|Board]]",
                "- [[Émile]]",
                "- [[note 2]]",
                "- [[Note 10]]",
            ]
        );
    }

    #[test]
    fn child_waypoints_prune_and_landmarks_pass_through() {
        let files = [
            "A/A.md",
            "A/B/B.md",
            "A/B/b1.md",
            "A/C/C.md",
            "A/C/c1.md",
            "A/D/D.md",
            "A/D/d1.md",
        ];
        let snapshot = snapshot(
            &files,
            &[
                ("A/A.md", NavigationKind::Waypoint),
                ("A/B/B.md", NavigationKind::Waypoint),
                ("A/C/C.md", NavigationKind::Landmark),
            ],
        );
        let config = NavigationConfig::default();
        assert_eq!(
            tree("A/A.md", &snapshot, &config, &inside()),
            [
                "- **[[B]]**",
                "- **[[C]]**",
                "\t- [[c1]]",
                "- **[[D]]**",
                "\t- [[d1]]",
            ]
        );
        let nearest = NavigationConfig {
            stop_at: NavigationStopAt::FolderNotes,
            ..NavigationConfig::default()
        };
        assert_eq!(
            tree("A/A.md", &snapshot, &nearest, &inside()),
            ["- **[[B]]**", "- **[[C]]**", "- **[[D]]**"]
        );
        // A landmark gets its own tree and also stops at child waypoints.
        assert_eq!(
            tree("A/C/C.md", &snapshot, &config, &inside()),
            ["- [[c1]]"]
        );
    }

    #[test]
    fn every_folder_note_convention_finds_and_hides_folder_notes() {
        let config = NavigationConfig::default();
        for (folder_notes, files, note) in [
            (
                FolderNotesConfig {
                    placement: FolderNotePlacement::Inside,
                    name: "index".to_string(),
                },
                vec!["P/index.md", "P/a.md", "P/S/index.md", "P/S/b.md"],
                "P/index.md",
            ),
            (
                FolderNotesConfig {
                    placement: FolderNotePlacement::Inside,
                    name: "README".to_string(),
                },
                vec!["P/README.md", "P/a.md", "P/S/README.md", "P/S/b.md"],
                "P/README.md",
            ),
            (
                FolderNotesConfig {
                    placement: FolderNotePlacement::Outside,
                    name: FOLDER_NAME_TOKEN.to_string(),
                },
                vec!["P.md", "P/a.md", "P/S.md", "P/S/b.md"],
                "P.md",
            ),
        ] {
            let snapshot = snapshot(&files, &[(note, NavigationKind::Waypoint)]);
            let lines = tree(note, &snapshot, &config, &folder_notes);
            assert_eq!(lines.len(), 3, "{folder_notes:?}: {lines:?}");
            assert!(lines[0].starts_with("- **[["), "{lines:?}");
            assert_eq!(lines[1], "\t- [[b]]");
            assert_eq!(lines[2], "- [[a]]");
        }
    }

    #[test]
    fn options_change_entries_labels_links_and_indentation() {
        let mut notes = BTreeMap::new();
        notes.insert(
            "My Area/My Area.md".to_string(),
            NavigationNoteMeta {
                kind: Some(NavigationKind::Waypoint),
                ..NavigationNoteMeta::default()
            },
        );
        notes.insert(
            "My Area/a b.md".to_string(),
            NavigationNoteMeta {
                title: Some("Titled".to_string()),
                aliases: vec!["Aliased".to_string()],
                kind: None,
            },
        );
        notes.insert(
            "My Area/S/c.md".to_string(),
            NavigationNoteMeta {
                title: Some("See".to_string()),
                ..NavigationNoteMeta::default()
            },
        );
        let snapshot = NavigationSnapshot::new(
            [
                "My Area/My Area.md",
                "My Area/a b.md",
                "My Area/ä.pdf",
                "My Area/_attachments/z.png",
                "My Area/S/c.md",
            ]
            .map(ToString::to_string),
            notes,
        );
        let config = NavigationConfig {
            include_folder_notes: true,
            include_attachments: true,
            folders_first: false,
            show_enclosing_note: true,
            link_style: NavigationLinkStyle::Markdown,
            label: NavigationLabel::Title,
            exclude: vec!["_attachments".to_string()],
            indent: NavigationIndent::Spaces,
            indent_width: 4,
            ..NavigationConfig::default()
        };
        assert_eq!(
            tree("My Area/My Area.md", &snapshot, &config, &inside()),
            [
                "- **[My Area](./My%20Area.md)**",
                "    - [Titled](./a%20b.md)",
                "    - [ä.pdf](./%C3%A4.pdf)",
                "    - [My Area](./My%20Area.md)",
                "    - **S**",
                "        - [See](./S/c.md)",
            ]
        );
        let aliases = NavigationConfig {
            label: NavigationLabel::Alias,
            ..NavigationConfig::default()
        };
        assert_eq!(
            tree("My Area/My Area.md", &snapshot, &aliases, &inside()),
            [
                "- **_attachments**",
                "- **S**",
                "\t- [[c|See]]",
                "- [[a b|Aliased]]"
            ]
        );
    }

    #[test]
    fn ambiguous_names_link_by_path_and_case_collisions_fail() {
        let snapshot = snapshot(
            &["A/A.md", "A/x.md", "B/x.md", "A/S/y.png"],
            &[("A/A.md", NavigationKind::Waypoint)],
        );
        assert_eq!(
            tree("A/A.md", &snapshot, &NavigationConfig::default(), &inside()),
            ["- **S**", "- [[A/x]]"]
        );
        let collision = self::snapshot(&["A/A.md", "A/x.md", "A/X.md"], &[]);
        assert!(matches!(
            plan_navigation_tree(
                "A/A.md",
                &collision,
                &NavigationConfig::default(),
                &inside()
            ),
            Err(NavigationPlanError::PathCollision { .. })
        ));
    }

    #[test]
    fn invalid_hosts_are_reported() {
        let snapshot = snapshot(&["root.md", "A/note.md", "Outside.md"], &[]);
        assert_eq!(
            navigation_folder("A/note.md", &snapshot, &inside()).unwrap_err(),
            NavigationPlanError::NotAFolderNote {
                convention: "inside folder notes named `{{folder_name}}`".to_string()
            }
        );
        let index = FolderNotesConfig {
            placement: FolderNotePlacement::Inside,
            name: "index".to_string(),
        };
        let root = self::snapshot(&["index.md"], &[]);
        assert_eq!(
            navigation_folder("index.md", &root, &index).unwrap_err(),
            NavigationPlanError::RootFolder
        );
        let outside = FolderNotesConfig {
            placement: FolderNotePlacement::Outside,
            name: FOLDER_NAME_TOKEN.to_string(),
        };
        assert!(navigation_folder("Outside.md", &snapshot, &outside).is_err());
    }

    #[test]
    fn note_plans_report_status_problems_and_idempotent_text() {
        let config = NavigationConfig::default();
        let files = ["A/A.md", "A/x.md"];
        let snapshot = snapshot(&files, &[("A/A.md", NavigationKind::Waypoint)]);
        let plan = |text: &str| {
            let markers = parse_navigation_markers(text, &config);
            plan_note_navigation("A/A.md", text, &markers, &snapshot, &config, &inside())
        };
        assert!(plan("# A\n").is_none());
        let pending = plan("# A\n%% Waypoint %%\n").expect("plan");
        assert_eq!(pending.status, NavigationStatus::Pending);
        let updated = pending.updated_text.expect("text");
        assert_eq!(
            updated,
            "# A\n%% Begin Waypoint %%\n- [[x]]\n\n%% End Waypoint %%\n"
        );
        let current = plan(&updated).expect("plan");
        assert_eq!(current.status, NavigationStatus::Current);
        assert!(current.updated_text.is_none());
        let stale = plan("%% Begin Waypoint %%\n- [[gone]]\n%% End Waypoint %%\n").expect("plan");
        assert_eq!(stale.status, NavigationStatus::Stale);

        let multiple = plan("%% Waypoint %%\n%% Landmark %%\n").expect("plan");
        assert_eq!(multiple.status, NavigationStatus::Invalid);
        assert_eq!(multiple.problems[0].code, "multiple_regions");
        let orphan = plan("%% Begin Waypoint %%\n").expect("plan");
        assert_eq!(orphan.problems[0].code, "orphan_marker");
        let markers = parse_navigation_markers("%% Waypoint %%\n", &config);
        let misplaced = plan_note_navigation(
            "A/x.md",
            "%% Waypoint %%\n",
            &markers,
            &snapshot,
            &config,
            &inside(),
        )
        .expect("plan");
        assert_eq!(misplaced.problems[0].code, "not_a_folder_note");
    }

    #[test]
    fn moves_are_planned_on_a_snapshot_copy() {
        let before = snapshot(
            &["A/A.md", "A/x.md", "B/y.md"],
            &[("A/A.md", NavigationKind::Waypoint)],
        );
        let after = before.with_move("B/y.md", "A/y.md");
        let config = NavigationConfig::default();
        assert_eq!(tree("A/A.md", &before, &config, &inside()), ["- [[x]]"]);
        assert_eq!(
            tree("A/A.md", &after, &config, &inside()),
            ["- [[x]]", "- [[y]]"]
        );
        assert!(!after.folder_exists("B"));
    }

    #[test]
    fn natural_order_is_total_and_numeric() {
        let mut names = vec!["b", "B", "a10", "a2", "a02", "Ä1", "a"];
        names.sort_by(|left, right| natural_cmp(left, right));
        assert_eq!(names, ["a", "Ä1", "a02", "a2", "a10", "B", "b"]);
    }
}
