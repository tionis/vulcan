//! The rule layer of the worldbuilding model (spec section 10): the shared
//! validator Vulcan and the TS library implement with the codes of the spec
//! repository's `spec/diagnostics.md`.
//!
//! [`check`] runs over a loaded mdbase collection. Notes whose type carries
//! `x-worldbuilding` are model notes; every other note is left alone (spec
//! 2.1). For each model note it drops `null` object keys (2.2), runs the
//! type's JSON Schema on the result, then the rules. Drafts (`canon: idea`)
//! downgrade the *incomplete* codes to warnings, and a note written for a
//! newer pack gets `pack.newer` in place of its shape errors.

use crate::mdbase::{MdbaseRecordDocument, MdbaseRecordSet, MdbaseTypeRegistry};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::sync::LazyLock;

/// The pack settings in `_worldbuilding/pack.yaml` and the relation kinds
/// in `_worldbuilding/relation-kinds.yaml`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct WbPack {
    pub version: String,
    /// The pack's schema major version (spec 4.1 `schema`).
    pub schema: u64,
    #[serde(default)]
    pub public_tags: Vec<String>,
    #[serde(default)]
    pub infrastructure: Vec<String>,
    #[serde(default)]
    pub open_vocabularies: Vec<String>,
    /// Globs of folders outside the collection, relative to its root
    /// (spec 2.1, pack 1.1); `None` in a 1.0 pack, which falls back to
    /// spec 2.1's list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded_paths: Option<Vec<String>>,
    #[serde(skip)]
    pub relation_kinds: BTreeMap<String, RelationKind>,
    /// The explain vocabulary with labels per language
    /// (`_worldbuilding/labels.yaml`, algorithms C44), plus the `canon`
    /// labels from `vocabularies.yaml`.
    #[serde(skip)]
    pub labels: WbLabels,
}

/// Labels per group, code and language: `labels["status"]["unknown"]["de"]`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(transparent)]
pub struct WbLabels(pub BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>>);

impl WbLabels {
    /// The label of `code` in `group` for `lang`, else English, else the
    /// code itself, with `{name}` placeholders filled from `params`
    /// (core's `label()`).
    #[must_use]
    pub fn label(&self, group: &str, code: &str, lang: &str, params: &[(&str, &str)]) -> String {
        let entry = self.0.get(group).and_then(|codes| codes.get(code));
        let text = entry
            .and_then(|langs| langs.get(lang).or_else(|| langs.get("en")))
            .map_or(code, String::as_str);
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            let name_len = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            let name = &after[..name_len];
            match params.iter().find(|(key, _)| *key == name) {
                Some((_, value)) if !name.is_empty() && after[name_len..].starts_with('}') => {
                    out.push_str(value);
                    rest = &after[name_len + 1..];
                }
                _ => {
                    out.push('{');
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }
}

/// One relation kind (spec 4.7).
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct RelationKind {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inverse: Option<String>,
    #[serde(default)]
    pub symmetric: bool,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default)]
    pub functional: bool,
}

/// Why the pack could not be loaded.
#[derive(Debug)]
pub enum WbPackError {
    Read {
        path: String,
        source: std::io::Error,
    },
    Parse {
        path: String,
        message: String,
    },
}

impl fmt::Display for WbPackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => write!(f, "cannot read {path}: {source}"),
            Self::Parse { path, message } => write!(f, "cannot parse {path}: {message}"),
        }
    }
}

impl std::error::Error for WbPackError {}

/// The pack folder at a collection root.
pub const PACK_FOLDER: &str = "_worldbuilding";

impl WbPack {
    /// Loads `_worldbuilding/pack.yaml` and, when present,
    /// `_worldbuilding/relation-kinds.yaml` below `root`.
    ///
    /// # Errors
    ///
    /// Returns [`WbPackError`] when `pack.yaml` is missing or either file
    /// does not parse.
    pub fn load(root: &Path) -> Result<Self, WbPackError> {
        let read = |name: &str| {
            let relative = format!("{PACK_FOLDER}/{name}");
            std::fs::read_to_string(root.join(&relative))
                .map(|text| (relative.clone(), text))
                .map_err(|source| WbPackError::Read {
                    path: relative,
                    source,
                })
        };
        let parse_error = |path: &str, error: &dyn fmt::Display| WbPackError::Parse {
            path: path.to_string(),
            message: error.to_string(),
        };
        let (path, text) = read("pack.yaml")?;
        let mut pack: Self =
            yaml_serde::from_str(&text).map_err(|error| parse_error(&path, &error))?;
        match read("relation-kinds.yaml") {
            Ok((path, text)) => {
                pack.relation_kinds =
                    yaml_serde::from_str(&text).map_err(|error| parse_error(&path, &error))?;
            }
            Err(WbPackError::Read { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        for name in ["labels.yaml", "vocabularies.yaml"] {
            match read(name) {
                Ok((path, text)) if name == "labels.yaml" => {
                    let parsed: WbLabels =
                        yaml_serde::from_str(&text).map_err(|error| parse_error(&path, &error))?;
                    pack.labels.0.extend(parsed.0);
                }
                Ok((_, text)) => {
                    // Only the canon and stance labels, read leniently: the
                    // vocabularies themselves are the schemas' business.
                    let vocabularies: Value = yaml_serde::from_str(&text).unwrap_or(Value::Null);
                    for group in ["canon", "stance"] {
                        let Some(codes) = vocabularies
                            .get(group)
                            .cloned()
                            .and_then(|codes| serde_json::from_value(codes).ok())
                        else {
                            continue;
                        };
                        pack.labels.0.entry(group.to_string()).or_insert(codes);
                    }
                }
                Err(WbPackError::Read { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        if let Err(error) = Membership::of(&pack) {
            return Err(parse_error(&path, &error));
        }
        Ok(pack)
    }
}

/// A type's `x-worldbuilding` declarations (spec 12).
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct WbTypeRules {
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub links: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub gm_only: Vec<String>,
    #[serde(default)]
    pub temporal: Vec<String>,
    #[serde(default)]
    pub infrastructure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl_form: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl_of: Option<String>,
    #[serde(default)]
    pub overlay: WbOverlayRules,
}

/// A type's `overlay` declarations (spec 12).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct WbOverlayRules {
    /// The merge rule of each plain scalar: `replace`, `union`, `ignore`.
    #[serde(default)]
    pub merge: BTreeMap<String, String>,
}

/// A diagnostic's severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WbSeverity {
    Warning,
    Error,
}

/// One diagnostic of the rule layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WbDiagnostic {
    pub code: String,
    pub severity: WbSeverity,
    /// The note's collection-relative path.
    pub path: String,
    /// Where in the note: a key, or an item path such as
    /// `placements[1].within`. Empty for the whole note.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub at: String,
    /// The `label` of the item `at` points into, where set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub message: String,
    /// Other notes the diagnostic concerns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_paths: Vec<String>,
}

pub use explain_input::{explain, WbExplainError, WbExplainRequest, WbExplanation, WB_EXPLAIN_OPS};
pub use history::{agent_write_diagnostics, frontmatter_object, frozen_code_diagnostics};
pub use refresh::{refresh_sort_derived, WbRefreshError};
pub use rows::{wb_rows, WbRow, WbRowQuery, WbRows, WbRowsError, WbRowsRequest};
pub use view::{wb_closure, wb_view_answer, WbView, WbViewOp, UNRESOLVED};

/// Codes downgraded to warnings on drafts (`canon: idea`).
mod explain_input;
mod history;
mod player_base;
mod refresh;
mod relation_rules;
mod rows;
mod space_rules;
mod time_rules;
mod view;

const INCOMPLETE: &[&str] = &["key.required", "schema_required", "schema_any_of"];

/// What [`check`] reads.
#[derive(Debug, Clone, Copy)]
pub struct WbCheckInput<'a> {
    pub types: &'a MdbaseTypeRegistry,
    pub records: &'a MdbaseRecordSet,
    pub pack: &'a WbPack,
    /// The collection root, to follow the type schemas' local `$ref`s.
    pub root: &'a Path,
    /// Every file name Obsidian sees, collection-relative (Markdown and
    /// attachments), for name uniqueness and reference resolution. Records
    /// are added when missing.
    pub files: &'a [String],
}

/// Runs the rule layer over every model note; diagnostics sorted by path,
/// then position.
#[must_use]
pub fn check(input: &WbCheckInput<'_>) -> Vec<WbDiagnostic> {
    let world = World::new(input);
    let time = time_rules::TimeModel::new(&world);
    let space = space_rules::SpaceModel::new(&world);
    let mut diagnostics = Vec::new();
    for note in &world.notes {
        world.check_note(note, &time, &mut diagnostics);
        world.space_rules(&space, &time, note, &mut diagnostics);
    }
    diagnostics.extend(world.blocked.values().flatten().cloned());
    diagnostics.extend(world.unknown_types());
    world.check_collection(&mut diagnostics);
    world.relative_cycles(&time, &mut diagnostics);
    world.space_collection_rules(&space, &mut diagnostics);
    world.relation_rules(&mut diagnostics);
    diagnostics.sort_by(|a, b| {
        (&a.path, &a.at, &a.code, &a.message).cmp(&(&b.path, &b.at, &b.code, &b.message))
    });
    diagnostics.dedup();
    diagnostics
}

/// `history.playerBase` over the collection's `.base` files (spec 8.1, the
/// history layer: Vulcan only, outside the conformance set): a player base
/// whose formulas or filters read notes players cannot see. Sorted by path,
/// then position.
#[must_use]
pub fn player_base_lint(input: &WbCheckInput<'_>) -> Vec<WbDiagnostic> {
    let world = World::new(input);
    let mut diagnostics = player_base::lint(input, &world);
    diagnostics.sort_by(|a, b| (&a.path, &a.at, &a.message).cmp(&(&b.path, &b.at, &b.message)));
    diagnostics.dedup();
    diagnostics
}

/// A time value whose `sort_derived` a refresh writes (spec 5.4): missing,
/// or different from the value's resolved core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WbSortRefresh {
    /// The note's collection-relative path.
    pub path: String,
    /// The time value's path, such as `span.from` or `placements[1].to`.
    pub at: String,
    /// The `sort_derived` written now, if it is a number.
    pub written: Option<f64>,
    /// The resolved core on the value's own timeline.
    pub core: f64,
}

/// Every `era` and `relative` time value whose `sort_derived` is missing or
/// stale, sorted by path, then value. Values that do not resolve to a core
/// are left alone, as the check leaves them.
#[must_use]
pub fn sort_derived_refreshes(input: &WbCheckInput<'_>) -> Vec<WbSortRefresh> {
    let world = World::new(input);
    let time = time_rules::TimeModel::new(&world);
    let mut refreshes = Vec::new();
    for note in &world.notes {
        let mut found = Vec::new();
        for (at, written, core) in world.time_rules(&time, note, &mut found) {
            refreshes.push(WbSortRefresh {
                path: note.path().to_string(),
                at,
                written,
                core,
            });
        }
    }
    refreshes.sort_by(|a, b| (&a.path, &a.at).cmp(&(&b.path, &b.at)));
    refreshes.dedup_by(|a, b| a.path == b.path && a.at == b.at);
    refreshes
}

/// A model note with its normalised frontmatter.
struct Note<'a> {
    record: &'a MdbaseRecordDocument,
    type_name: String,
    rules: WbTypeRules,
    /// The frontmatter with `null` object keys dropped (spec 2.2).
    value: Map<String, Value>,
    /// Item paths of `null`s inside lists.
    list_nulls: Vec<String>,
    /// Structural diagnostics that do not block computations
    /// (`shape.integerKey`, `shape.mixedReference`): code, path, message.
    shape_issues: Vec<(&'static str, String, String)>,
}

impl Note<'_> {
    fn path(&self) -> &str {
        &self.record.path
    }

    fn string(&self, key: &str) -> Option<&str> {
        self.value.get(key).and_then(Value::as_str)
    }

    fn is_draft(&self) -> bool {
        self.string("canon") == Some("idea")
    }

    fn is_sl(&self) -> bool {
        self.rules.sl_of.is_some()
    }

    fn tags(&self) -> impl Iterator<Item = &str> {
        self.value
            .get("tags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|tag| tag.trim_start_matches('#'))
    }

    fn is_player(&self) -> bool {
        self.tags().any(|tag| tag == "audience/players")
    }

    /// The type an SL form overlays, else the note's own type.
    fn base_type(&self) -> &str {
        self.rules.sl_of.as_deref().unwrap_or(&self.type_name)
    }
}

/// The whole-reference form of spec 2.3.
static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[\[([^\[\]/|#]+)(?:\|[^\[\]]+)?\]\]$").expect("reference pattern is valid")
});

/// The name a reference string names, if it is a reference.
fn reference_name(value: &str) -> Option<&str> {
    REFERENCE
        .captures(value)
        .and_then(|captures| captures.get(1))
        .map(|name| name.as_str())
}

/// What a reference resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target<'a> {
    Note(&'a str),
    Attachment(&'a str),
}

struct World<'a> {
    input: &'a WbCheckInput<'a>,
    notes: Vec<Note<'a>>,
    /// Record path → index in `notes`, for model notes.
    note_index: BTreeMap<&'a str, usize>,
    /// Record path → its first type, for every record.
    record_types: BTreeMap<&'a str, Option<&'a str>>,
    /// Record path → whether it is tagged `audience/players`.
    record_players: BTreeMap<&'a str, bool>,
    /// Lower-cased link name → files (Markdown by stem, attachments by
    /// file name), sorted by path length then path.
    names: BTreeMap<String, Vec<String>>,
    /// Lower-cased basename (file name without extension, as Obsidian's
    /// `basename`) → files, for name uniqueness.
    basenames: BTreeMap<String, Vec<String>>,
    /// Subject path → the SL notes about it.
    overlays: BTreeMap<String, Vec<usize>>,
    /// Records that break the structural rules computations depend on
    /// (`shape.tooDeep`, `shape.protoKey`), with their only diagnostics:
    /// they are no model notes.
    blocked: BTreeMap<&'a str, Vec<WbDiagnostic>>,
    /// Target path → ties other notes store to it under the inverse name
    /// of a functional kind, built on first use (see
    /// [`World::incoming_functional`]).
    incoming_functional: std::cell::OnceCell<BTreeMap<String, Vec<IncomingTie>>>,
}

/// A tie a note stores to another under the inverse name of a functional
/// kind (`rules` X), as X's own item of the forward kind (`ruled_by`).
#[derive(Debug, Clone)]
struct IncomingTie {
    /// The forward kind.
    kind: String,
    /// The holder's timeline (spec 5.2), which must be the target's.
    timeline: Option<String>,
    /// The item, with `target` naming the holder.
    item: Map<String, Value>,
}

fn is_markdown(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A file name without its extension.
fn basename(path: &str) -> &str {
    let name = file_name(path);
    match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    }
}

/// The name a reference uses for a file: a Markdown note's stem, an
/// attachment's file name.
fn link_name(path: &str) -> &str {
    let name = file_name(path);
    if is_markdown(path) {
        &name[..name.len() - 3]
    } else {
        name
    }
}

/// The paths the players' view of the collection shows (spec 11.2): see
/// [`World::players_visible`].
#[must_use]
pub fn players_visible(input: &WbCheckInput<'_>) -> BTreeSet<String> {
    World::new(input).players_visible()
}

fn record_tags_players(record: &MdbaseRecordDocument) -> bool {
    let from_frontmatter = record
        .frontmatter
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|tag| tag.trim_start_matches('#') == "audience/players");
    from_frontmatter
        || record
            .tags
            .iter()
            .any(|tag| tag.trim_start_matches('#') == "audience/players")
}

impl<'a> World<'a> {
    #[allow(clippy::too_many_lines)] // One pass over the records.
    fn new(input: &'a WbCheckInput<'a>) -> Self {
        let mut notes = Vec::new();
        let mut record_types = BTreeMap::new();
        let mut record_players = BTreeMap::new();
        let mut blocked = BTreeMap::new();
        // Checked when the pack was loaded; an invalid glob excludes nothing.
        let membership = Membership::of(input.pack).unwrap_or_else(|_| {
            Membership::of(&WbPack::default()).expect("the fallback globs are valid")
        });
        for record in &input.records.records {
            record_types.insert(
                record.path.as_str(),
                record.types.first().map(String::as_str),
            );
            record_players.insert(record.path.as_str(), record_tags_players(record));
            let Some(type_name) = record.types.first() else {
                continue;
            };
            let Some(rules) = input.types.get(type_name).and_then(|definition| {
                definition
                    .frontmatter
                    .get("x-worldbuilding")
                    .map(|declarations| {
                        serde_json::from_value::<WbTypeRules>(declarations.clone())
                            .unwrap_or_default()
                    })
            }) else {
                continue;
            };
            // Membership (spec 2.1): story folders, the legacy archive and
            // templates are outside the collection by path, whatever the
            // collection's own excludes say; a note tagged `rating/explicit`
            // is outside too, and with an audience tag as well, that is its
            // only diagnostic.
            if membership.excludes(&record.path) {
                blocked.insert(record.path.as_str(), Vec::new());
                continue;
            }
            if let Some(diagnostics) = explicit_membership(record) {
                blocked.insert(record.path.as_str(), diagnostics);
                continue;
            }
            // The structural rules first, on the raw frontmatter (before
            // nulls are dropped), iteratively; nothing else walks a note
            // that is too deep or has a `__proto__` key (spec 2.2).
            let shape = crate::props_shape::inspect(&record.frontmatter);
            if shape.blocks() {
                blocked.insert(record.path.as_str(), blocked_diagnostics(record, &shape));
                continue;
            }
            let shape_issues = shape_issues(&shape);
            let mut list_nulls = Vec::new();
            let value = match &record.frontmatter {
                Value::Object(object) => normalise_object(object, "", &mut list_nulls),
                _ => Map::new(),
            };
            notes.push(Note {
                record,
                type_name: type_name.clone(),
                rules,
                value,
                list_nulls,
                shape_issues,
            });
        }
        let note_index = notes
            .iter()
            .enumerate()
            .map(|(index, note)| (note.record.path.as_str(), index))
            .collect();
        let mut files: BTreeSet<&str> = input.files.iter().map(String::as_str).collect();
        files.extend(
            input
                .records
                .records
                .iter()
                .map(|record| record.path.as_str()),
        );
        let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut basenames: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for path in files {
            names
                .entry(link_name(path).to_lowercase())
                .or_default()
                .push(path.to_string());
            basenames
                .entry(basename(path).to_lowercase())
                .or_default()
                .push(path.to_string());
        }
        for paths in names.values_mut() {
            paths.sort_by(|a, b| (a.len(), a).cmp(&(b.len(), b)));
        }
        let mut world = Self {
            input,
            notes,
            note_index,
            record_types,
            record_players,
            names,
            basenames,
            overlays: BTreeMap::new(),
            blocked,
            incoming_functional: std::cell::OnceCell::new(),
        };
        let mut overlays: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, note) in world.notes.iter().enumerate() {
            if !note.is_sl() {
                continue;
            }
            if let Some(Target::Note(subject)) =
                note.string("about").and_then(|about| world.resolve(about))
            {
                overlays.entry(subject.to_string()).or_default().push(index);
            }
        }
        world.overlays = overlays;
        world
    }

    /// Resolves a reference string (spec 2.3) by name.
    fn resolve(&self, reference: &str) -> Option<Target<'_>> {
        let name = reference_name(reference)?;
        // A name several files hold is ambiguous and names no target
        // (spec diagnostics: `link_ambiguous`).
        let [path] = self.names.get(&name.trim().to_lowercase())?.as_slice() else {
            return None;
        };
        Some(if is_markdown(path) {
            Target::Note(path)
        } else {
            Target::Attachment(path)
        })
    }

    /// The files the players' view shows (spec 8.1, 8.4, 11.2): Markdown
    /// notes tagged `audience/players` that are no SL form, not `canon:
    /// idea` (a missing or invalid canon counts as idea, C60) and not
    /// `gm_status` `prepared` or `triggered`; and every other file such a
    /// note references (2.3).
    fn players_visible(&self) -> BTreeSet<String> {
        let mut visible = BTreeSet::new();
        let mut files = BTreeSet::new();
        for record in &self.input.records.records {
            let path = record.path.as_str();
            if !self.record_players.get(path).copied().unwrap_or(false)
                || self.blocked.contains_key(path)
            {
                continue;
            }
            if let Some(&index) = self.note_index.get(path) {
                if self.notes[index].is_sl() {
                    continue;
                }
            }
            let field = |key: &str| record.frontmatter.get(key).and_then(Value::as_str);
            if !matches!(field("canon"), Some("personal" | "table")) {
                continue;
            }
            if matches!(field("gm_status"), Some("prepared" | "triggered")) {
                continue;
            }
            visible.insert(path.to_string());
            let mut references = Vec::new();
            if let Value::Object(frontmatter) = &record.frontmatter {
                collect_references(frontmatter, "", &mut references);
            }
            for (_, reference) in references {
                if let Some(Target::Attachment(file)) = self.resolve(&reference) {
                    files.insert(file.to_string());
                }
            }
        }
        visible.extend(files);
        visible
    }

    fn target_type(&self, path: &str) -> Option<&str> {
        self.record_types.get(path).copied().flatten()
    }

    fn check_note(
        &self,
        note: &Note<'_>,
        time: &time_rules::TimeModel,
        out: &mut Vec<WbDiagnostic>,
    ) {
        let mut found = Vec::new();
        let push = |found: &mut Vec<WbDiagnostic>, code: &str, at: &str, message: String| {
            found.push(diagnostic(note, code, at, message));
        };

        for (code, at, message) in &note.shape_issues {
            push(&mut found, code, at, message.clone());
        }

        for at in &note.list_nulls {
            push(
                &mut found,
                "shape.nullInList",
                at,
                "a null inside a list".to_string(),
            );
        }

        // Pack version (spec 4.1, 10).
        let mut newer = false;
        match note.value.get("schema").and_then(Value::as_u64) {
            Some(written) if written > self.input.pack.schema => {
                newer = true;
                push(
                    &mut found,
                    "pack.newer",
                    "schema",
                    format!(
                        "written for pack {written}; this pack is {}, so shape errors are not reported",
                        self.input.pack.schema
                    ),
                );
            }
            Some(_) => {}
            None => push(
                &mut found,
                "pack.schemaMissing",
                "schema",
                "a typed note without `schema`".to_string(),
            ),
        }

        // Shape: the type's schema over the normalised frontmatter.
        if !newer {
            self.shape(note, &mut found);
        }

        // Link diagnostics from mdbase, except target types, which the
        // rule layer checks from `x-worldbuilding.links`.
        for record_diagnostic in &note.record.diagnostics {
            if record_diagnostic.code.starts_with("link_")
                && record_diagnostic.code != "link_target_type_mismatch"
            {
                // mdbase resolves an ambiguous basename as Obsidian does and
                // warns; the model picks no target, so it is an error.
                let code = match record_diagnostic.code.as_str() {
                    "link_ambiguous_basename" => "link_ambiguous",
                    other => other,
                };
                let mut item = diagnostic(
                    note,
                    code,
                    &record_diagnostic.field,
                    record_diagnostic.message.clone(),
                );
                item.related_paths
                    .clone_from(&record_diagnostic.related_paths);
                found.push(item);
            }
        }

        // Required keys; `about` on SL forms has its own code.
        for key in &note.rules.required {
            if note.value.contains_key(key) {
                continue;
            }
            if note.is_sl() && key == "about" {
                push(
                    &mut found,
                    "overlay.aboutMissing",
                    "about",
                    "an SL form without `about`".to_string(),
                );
            } else {
                push(
                    &mut found,
                    "key.required",
                    key,
                    format!("`{key}` is required"),
                );
            }
        }

        self.unknown_keys(note, &mut found);
        Self::calendar_rules(note, &mut found);
        self.audience(note, &mut found);
        self.overlay(note, &mut found);
        self.chain_cycle(note, "merged_into", "id.mergeCycle", &mut found);
        self.code_duplicate(note, &mut found);
        self.played_reference(note, &mut found);
        if note.base_type() == "timeline" {
            self.chain_cycle(note, "derived_from", "time.derivedCycle", &mut found);
        }
        self.items(note, &mut found);
        self.links(note, &mut found);
        let _ = self.time_rules(time, note, &mut found);

        if note.is_draft() {
            for item in &mut found {
                if INCOMPLETE.contains(&item.code.as_str()) {
                    item.severity = WbSeverity::Warning;
                }
            }
        }
        out.extend(found);
    }

    /// Checks on a calendar note's rules.
    fn calendar_rules(note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        if note.base_type() != "calendar"
            || !matches!(note.string("model"), Some("cycle" | "era_prefixed"))
        {
            return;
        }
        let Ok(calendar) = serde_json::from_value::<crate::worldbuilding::time::Calendar>(
            Value::Object(note.value.clone()),
        ) else {
            return; // The shape layer reports malformed rules.
        };
        if let Some((declared, length)) = calendar.cycle_days_per_year_mismatch() {
            found.push(diagnostic(
                note,
                "calendar.daysPerYear",
                "days_per_year",
                format!("`days_per_year` is {declared}, but a common year has {length} days"),
            ));
        }
        for (at, code) in calendar.cycle_unknown_period_codes() {
            found.push(diagnostic(
                note,
                "code.unknown",
                &at,
                format!("`after_month` names `{code}`, which is no period of this calendar"),
            ));
        }
        for index in calendar.colliding_epochs() {
            found.push(diagnostic(
                note,
                "calendar.epochs",
                &format!("epochs[{index}]"),
                "this epoch shares a `prefix` or a `start` with an earlier one".to_string(),
            ));
        }
    }

    fn shape(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        let Some(schema) = self.input.types.compiled_schema(&note.type_name) else {
            return;
        };
        let value = Value::Object(note.value.clone());
        for error in schema.validate(&value) {
            let mut at = pointer_to_item_path(&error.instance_path);
            if let Some(property) = &error.property {
                at = join_key(&at, property);
            }
            // A null in a list is reported once, as shape.nullInList.
            if note.list_nulls.contains(&at) {
                continue;
            }
            found.push(diagnostic(note, &error.code, &at, error.message));
        }
    }

    fn unknown_keys(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        let Some(definition) = self.input.types.get(&note.type_name) else {
            return;
        };
        let mut declared = BTreeSet::new();
        let base = Path::new(&definition.path)
            .parent()
            .map_or_else(std::path::PathBuf::new, Path::to_path_buf);
        let mut documents = BTreeMap::new();
        declared_keys(
            self.input.root,
            &base,
            &definition.schema,
            &mut documents,
            &mut declared,
            0,
        );
        if declared.is_empty() {
            return;
        }
        for key in note.value.keys() {
            // A dotted key is `shape.dotKey` only.
            if !declared.contains(key) && !key.contains('.') {
                found.push(diagnostic(
                    note,
                    "key.unknown",
                    key,
                    format!("`{}` does not declare `{key}`", note.type_name),
                ));
            }
        }
    }

    /// `type_not_found` for every note whose declared type the pack does not
    /// define: it is no model note, but the model must not lose it quietly.
    fn unknown_types(&self) -> Vec<WbDiagnostic> {
        self.input
            .records
            .records
            .iter()
            .filter(|record| !self.blocked.contains_key(record.path.as_str()))
            .flat_map(|record| {
                record
                    .diagnostics
                    .iter()
                    .filter(|diagnostic| diagnostic.code == "type_not_found")
                    .map(|diagnostic| WbDiagnostic {
                        code: diagnostic.code.clone(),
                        severity: WbSeverity::Error,
                        path: record.path.clone(),
                        at: if diagnostic.field.is_empty() {
                            "type".to_string()
                        } else {
                            diagnostic.field.clone()
                        },
                        label: None,
                        message: diagnostic.message.clone(),
                        related_paths: Vec::new(),
                    })
            })
            .collect()
    }

    /// The `content_lang` of the universe `note` belongs to.
    fn content_lang(&self, note: &Note<'_>) -> Option<String> {
        let code = note.string("universe")?;
        self.notes
            .iter()
            .find(|universe| {
                !universe.is_sl()
                    && universe.base_type() == "universe"
                    && universe.string("code") == Some(code)
            })
            .and_then(|universe| universe.string("content_lang"))
            .map(str::to_string)
    }

    /// Whether a universe with code `code` is marked `played: true`.
    fn played(&self, code: Option<&str>) -> bool {
        code.is_some_and(|code| {
            self.notes.iter().any(|note| {
                !note.is_sl()
                    && note.base_type() == "universe"
                    && note.string("code") == Some(code)
                    && note.value.get("played") == Some(&Value::Bool(true))
            })
        })
    }

    /// `canon.playedReference` (spec 8.6): a `canon: table` note of a
    /// universe that is not played references a note of one that is.
    fn played_reference(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        if note.string("canon") != Some("table") || self.played(note.string("universe")) {
            return;
        }
        let mut references = Vec::new();
        collect_references(&note.value, "", &mut references);
        for (at, reference) in references {
            let Some(Target::Note(path)) = self.resolve(&reference) else {
                continue;
            };
            let Some(target) = self.note_index.get(path).map(|&index| &self.notes[index]) else {
                continue;
            };
            if self.played(target.string("universe")) {
                let mut item = diagnostic(
                    note,
                    "canon.playedReference",
                    &at,
                    format!(
                        "{reference} belongs to a played universe, this note to one that is not"
                    ),
                );
                item.related_paths.push(path.to_string());
                found.push(item);
            }
        }
    }

    /// `code.duplicate` (spec 2.3): codes unique within their owner.
    fn code_duplicate(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        self.list_codes(note, found);
        calendar_codes(note, found);
        self.peer_codes(note, found);
        self.placement_codes(note, found);
    }

    /// Continuities, branches and arcs, unique across the subject and its
    /// SL forms.
    fn list_codes(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        let base = note.base_type();
        // Code lists, the subject first, then its SL forms: reported at the
        // later item, on the note that holds it.
        let list = match base {
            "universe" => Some(("continuities", false)),
            "timeline" => Some(("branches", true)),
            "campaign" => Some(("arcs", true)),
            _ => None,
        };
        if let Some((key, in_items)) = list {
            let subject = if note.is_sl() {
                self.subject(note)
            } else {
                Some(note)
            };
            let mut sequence: Vec<&Note<'_>> = Vec::new();
            match subject {
                Some(subject) => {
                    sequence.push(subject);
                    let mut sl_notes: Vec<&Note<'_>> = self
                        .overlays
                        .get(subject.path())
                        .into_iter()
                        .flatten()
                        .map(|&index| &self.notes[index])
                        .collect();
                    sl_notes.sort_by_key(|sl| sl.path());
                    sequence.extend(sl_notes);
                }
                None => sequence.push(note),
            }
            let mut seen: BTreeMap<String, Vec<&str>> = BTreeMap::new();
            for holder in sequence {
                for (index, item) in holder
                    .value
                    .get(key)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let code = if in_items {
                        item.get("code")
                    } else {
                        Some(item)
                    };
                    let Some(code) = code.and_then(Value::as_str) else {
                        continue;
                    };
                    let earlier = seen.entry(code.to_string()).or_default();
                    if !earlier.is_empty() && holder.path() == note.path() {
                        let at = if in_items {
                            format!("{key}[{index}].code")
                        } else {
                            format!("{key}[{index}]")
                        };
                        let mut diagnostic_item = diagnostic(
                            note,
                            "code.duplicate",
                            &at,
                            format!("`{code}` is already a code here"),
                        );
                        diagnostic_item.related_paths = earlier
                            .iter()
                            .filter(|path| **path != note.path())
                            .map(|path| (*path).to_string())
                            .collect();
                        diagnostic_item.related_paths.dedup();
                        found.push(diagnostic_item);
                    }
                    earlier.push(holder.path());
                }
            }
        }
    }

    /// A universe, timeline or era code among its peers: every holder
    /// reports.
    fn peer_codes(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        let base = note.base_type();
        if let (false, Some(code)) = (note.is_sl(), note.string("code")) {
            let merged = |other: &Note<'_>| other.value.contains_key("merged_into");
            let timeline_of = |other: &Note<'_>| match other
                .string("timeline")
                .and_then(|reference| self.resolve(reference))
            {
                Some(Target::Note(path)) => Some(path),
                _ => None,
            };
            let peers: Vec<&str> = if merged(note) {
                Vec::new()
            } else {
                self.notes
                    .iter()
                    .filter(|other| {
                        !other.is_sl()
                            && other.path() != note.path()
                            && other.type_name == note.type_name
                            && other.string("code") == Some(code)
                            && !merged(other)
                    })
                    .filter(|other| match base {
                        "universe" => true,
                        "timeline" => {
                            note.string("universe").is_some()
                                && other.string("universe") == note.string("universe")
                        }
                        "era" => {
                            timeline_of(note).is_some() && timeline_of(other) == timeline_of(note)
                        }
                        _ => false,
                    })
                    .map(Note::path)
                    .collect()
            };
            if !peers.is_empty() {
                let mut item = diagnostic(
                    note,
                    "code.duplicate",
                    "code",
                    format!("another {base} also has the code `{code}`"),
                );
                item.related_paths = peers.iter().map(|path| (*path).to_string()).collect();
                found.push(item);
            }
        }
    }

    /// Placement codes in one frame, between different entities (an SL
    /// form holds for its subject).
    fn placement_codes(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        let holder_of = |other: &Note<'_>| -> String {
            if other.is_sl() {
                self.subject(other).map_or_else(
                    || other.path().to_string(),
                    |subject| subject.path().to_string(),
                )
            } else {
                other.path().to_string()
            }
        };
        let live = |item: &Value| {
            item.as_object().is_some_and(|item| {
                relation_rules::is_truth(item)
                    && !item.contains_key("retracts")
                    && !item.contains_key("annotates")
            })
        };
        let frame_of = |item: &Value| match item
            .get("frame")
            .and_then(Value::as_str)
            .and_then(|reference| self.resolve(reference))
        {
            Some(Target::Note(path)) => Some(path),
            _ => None,
        };
        let me = holder_of(note);
        for (index, item) in note
            .value
            .get("placements")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let (true, Some(code), Some(frame)) = (
                live(item),
                item.get("code").and_then(Value::as_str),
                frame_of(item),
            ) else {
                continue;
            };
            let others: Vec<String> = self
                .notes
                .iter()
                .filter(|other| other.path() != note.path() && holder_of(other) != me)
                .filter(|other| {
                    other
                        .value
                        .get("placements")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .any(|theirs| {
                            live(theirs)
                                && theirs.get("code").and_then(Value::as_str) == Some(code)
                                && frame_of(theirs) == Some(frame)
                        })
                })
                .map(|other| other.path().to_string())
                .collect();
            if !others.is_empty() {
                let mut found_item = diagnostic(
                    note,
                    "code.duplicate",
                    &format!("placements[{index}].code"),
                    format!("another entity also has the placement code `{code}` in this frame"),
                );
                found_item.related_paths = others;
                found.push(found_item);
            }
        }
    }

    /// A chain of `key` references, followed one reference at a time
    /// (merges are not resolved on the way), that leads back to `note`:
    /// `code` at `key`, with the other notes of the cycle as related paths.
    fn chain_cycle(&self, note: &Note<'_>, key: &str, code: &str, found: &mut Vec<WbDiagnostic>) {
        let next = |value: &Map<String, Value>| {
            let reference = value.get(key).and_then(Value::as_str)?;
            match self.resolve(reference)? {
                Target::Note(path) => Some(path),
                Target::Attachment(_) => None,
            }
        };
        let mut chain: Vec<&str> = Vec::new();
        let mut current = next(&note.value);
        while let Some(path) = current {
            if path == note.path() {
                let mut item = diagnostic(
                    note,
                    code,
                    key,
                    format!("the `{key}` chain leads back to this note"),
                );
                item.related_paths = chain.iter().map(|path| (*path).to_string()).collect();
                item.related_paths.sort();
                item.related_paths.dedup();
                found.push(item);
                return;
            }
            if chain.contains(&path) {
                return;
            }
            chain.push(path);
            current = self
                .note_index
                .get(path)
                .and_then(|&index| next(&self.notes[index].value));
        }
    }

    fn audience(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        let audiences: BTreeSet<&str> = note
            .tags()
            .filter(|tag| tag.starts_with("audience/"))
            .collect();
        if audiences.len() > 1 {
            found.push(diagnostic(
                note,
                "audience.multiple",
                "tags",
                format!(
                    "more than one audience tag: {}",
                    audiences.into_iter().collect::<Vec<_>>().join(", ")
                ),
            ));
        }
        if !note.is_player() {
            return;
        }
        if note.is_sl() {
            found.push(diagnostic(
                note,
                "audience.playersOnSl",
                "tags",
                "`audience/players` on an SL form".to_string(),
            ));
        }
        if note.is_draft() {
            found.push(diagnostic(
                note,
                "audience.playersOnIdea",
                "tags",
                "`audience/players` on a `canon: idea` note".to_string(),
            ));
        }
        for key in &note.rules.gm_only {
            if note.value.contains_key(key) {
                found.push(diagnostic(
                    note,
                    "audience.gmOnlyKey",
                    key,
                    format!("`{key}` is GM only"),
                ));
            }
        }
        // The link rule (spec 8.1): every reference, at any depth.
        let mut references = Vec::new();
        collect_references(&note.value, "", &mut references);
        for (at, reference) in references {
            if let Some(Target::Note(target)) = self.resolve(&reference) {
                if target != note.path()
                    && !self.record_players.get(target).copied().unwrap_or(false)
                {
                    let mut item = diagnostic(
                        note,
                        "audience.linkRule",
                        &at,
                        format!("a player note references {reference}, which is not tagged `audience/players`"),
                    );
                    item.related_paths.push(target.to_string());
                    found.push(item);
                }
            }
        }
    }

    fn overlay(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        // SL direction: no note references its own SL notes.
        if let Some(sl_notes) = self.overlays.get(note.path()) {
            let mut references = Vec::new();
            collect_references(&note.value, "", &mut references);
            for (at, reference) in references {
                let Some(Target::Note(target)) = self.resolve(&reference) else {
                    continue;
                };
                // One cause, one code: on a player note the link rule
                // reports it, since refusals key on `audience.*` (spec
                // diagnostics, baf8fee).
                let link_rule =
                    note.is_player() && !self.record_players.get(target).copied().unwrap_or(false);
                if !link_rule
                    && sl_notes
                        .iter()
                        .any(|index| self.notes[*index].path() == target)
                {
                    let mut item = diagnostic(
                        note,
                        "overlay.direction",
                        &at,
                        format!("the note references its own SL note {reference}"),
                    );
                    item.related_paths.push(target.to_string());
                    found.push(item);
                }
            }
        }
        if !note.is_sl() {
            return;
        }
        let Some(about) = note.string("about") else {
            return;
        };
        let Some(Target::Note(subject_path)) = self.resolve(about) else {
            return;
        };
        let subject_type = self.target_type(subject_path);
        if subject_type != Some(note.base_type()) {
            let mut item = diagnostic(
                note,
                "overlay.aboutType",
                "about",
                format!(
                    "`about` targets a {}, not a {}",
                    subject_type.unwrap_or("note without type"),
                    note.base_type()
                ),
            );
            item.related_paths.push(subject_path.to_string());
            found.push(item);
        }
        let subject = self
            .note_index
            .get(subject_path)
            .map(|index| &self.notes[*index]);
        if let (Some(own), Some(subject)) = (
            note.string("universe"),
            subject.and_then(|subject| subject.string("universe")),
        ) {
            if own != subject {
                let mut item = diagnostic(
                    note,
                    "overlay.universeMismatch",
                    "universe",
                    format!(
                        "the SL form's universe `{own}` differs from its subject's `{subject}`"
                    ),
                );
                item.related_paths.push(subject_path.to_string());
                found.push(item);
            }
        }
        if let Some(subject) = subject {
            Self::overlay_actions(note, subject, subject_path, found);
        }
    }

    /// `replaces`, `retracts` and `annotates` name keys of the subject's
    /// list at the same path.
    fn overlay_actions(
        note: &Note<'_>,
        subject: &Note<'_>,
        subject_path: &str,
        found: &mut Vec<WbDiagnostic>,
    ) {
        for (list, value) in &note.value {
            let Some(items) = value.as_array() else {
                continue;
            };
            let subject_keys: BTreeSet<&str> = subject
                .value
                .get(list)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| item.get("key").and_then(Value::as_str))
                .collect();
            for (index, item) in items.iter().enumerate() {
                for action in ["replaces", "retracts", "annotates"] {
                    let Some(key) = item.get(action).and_then(Value::as_str) else {
                        continue;
                    };
                    if !subject_keys.contains(key) {
                        let at = format!("{list}[{index}].{action}");
                        let mut found_item = diagnostic(
                            note,
                            "overlay.unknownKey",
                            &at,
                            format!("the subject's `{list}` has no item `{key}`"),
                        );
                        found_item.label = label(item);
                        found_item.related_paths.push(subject_path.to_string());
                        found.push(found_item);
                    }
                }
            }
        }
    }

    /// Item rules at any depth: duplicate keys, overlay actions outside SL
    /// forms, relation kinds.
    fn items(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        visit_lists(&Value::Object(note.value.clone()), "", &mut |at, items| {
            let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
            for (index, item) in items.iter().enumerate() {
                let Some(object) = item.as_object() else {
                    continue;
                };
                let item_at = format!("{at}[{index}]");
                if let Some(key) = object.get("key").and_then(Value::as_str) {
                    if let Some(first) = seen.insert(key, index) {
                        let mut found_item = diagnostic(
                            note,
                            "item.duplicateKey",
                            &format!("{item_at}.key"),
                            format!("`{key}` is also the key of {at}[{first}]"),
                        );
                        found_item.label = label(item);
                        found.push(found_item);
                    }
                }
                if !note.is_sl() {
                    for action in ["replaces", "retracts", "annotates"] {
                        if object.contains_key(action) {
                            let mut found_item = diagnostic(
                                note,
                                "overlay.notSl",
                                &format!("{item_at}.{action}"),
                                format!("`{action}` outside an SL form"),
                            );
                            found_item.label = label(item);
                            found.push(found_item);
                        }
                    }
                }
            }
        });
        if let Some(relations) = note.value.get("relations").and_then(Value::as_array) {
            for (index, item) in relations.iter().enumerate() {
                let Some(kind) = item.get("kind").and_then(Value::as_str) else {
                    continue;
                };
                // Either name of an inverse pair may be stored (spec 4.7).
                let known = self.input.pack.relation_kinds.contains_key(kind)
                    || self
                        .input
                        .pack
                        .relation_kinds
                        .values()
                        .any(|declared| declared.inverse.as_deref() == Some(kind));
                if !known {
                    let mut found_item = diagnostic(
                        note,
                        "relation.unknownKind",
                        &format!("relations[{index}].kind"),
                        format!("the pack declares no relation kind `{kind}`"),
                    );
                    found_item.label = label(item);
                    found.push(found_item);
                }
            }
        }
    }

    /// Link target types from `x-worldbuilding.links` (spec 10, 12).
    fn links(&self, note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
        let root = Value::Object(note.value.clone());
        for (path, allowed) in &note.rules.links {
            // A wrong `about` is overlay.aboutType.
            if note.is_sl() && path == "about" {
                continue;
            }
            let mut occurrences = Vec::new();
            select_path(&root, path, "", None, &mut occurrences);
            for occurrence in occurrences {
                let Some(target) = self.resolve(occurrence.reference) else {
                    continue;
                };
                let allowed = self.allowed_targets(note, allowed, occurrence.item);
                let Some(allowed) = allowed else {
                    continue;
                };
                let ok = match target {
                    Target::Attachment(_) => allowed.iter().any(|name| name == "attachment"),
                    Target::Note(target_path) => {
                        allowed.iter().any(|name| name == "any")
                            || self.target_type(target_path).is_some_and(|target_type| {
                                allowed.iter().any(|name| name == target_type)
                            })
                    }
                };
                if ok {
                    continue;
                }
                let (what, related) = match target {
                    Target::Attachment(path) => ("an attachment".to_string(), path),
                    Target::Note(path) => (
                        self.target_type(path).map_or_else(
                            || "a note without type".to_string(),
                            |target_type| format!("a {target_type}"),
                        ),
                        path,
                    ),
                };
                let mut item = diagnostic(
                    note,
                    "link.targetType",
                    &occurrence.at,
                    format!(
                        "{} is {what}; `{path}` allows {}",
                        occurrence.reference,
                        allowed.join(", ")
                    ),
                );
                item.label = occurrence.item.and_then(label);
                item.related_paths.push(related.to_string());
                found.push(item);
            }
        }
    }

    /// Expands the placeholders of an allowed-target list; `None` when the
    /// list cannot be decided (an unknown relation kind, reported apart).
    fn allowed_targets(
        &self,
        note: &Note<'_>,
        allowed: &[String],
        item: Option<&Value>,
    ) -> Option<Vec<String>> {
        let mut expanded = Vec::new();
        for name in allowed {
            match name.as_str() {
                "$subject" | "$self" => expanded.push(note.base_type().to_string()),
                "$relation_kind" => {
                    let kind = item?.get("kind")?.as_str()?;
                    expanded.extend(
                        self.input
                            .pack
                            .relation_kinds
                            .get(kind)?
                            .targets
                            .iter()
                            .cloned(),
                    );
                }
                _ => expanded.push(name.clone()),
            }
        }
        Some(expanded)
    }

    fn check_collection(&self, out: &mut Vec<WbDiagnostic>) {
        // Duplicate ids (spec 2.4).
        let mut ids: BTreeMap<&str, Vec<&Note<'_>>> = BTreeMap::new();
        for note in &self.notes {
            if let Some(id) = note.string("id") {
                ids.entry(id).or_default().push(note);
            }
        }
        for (id, notes) in ids {
            if notes.len() < 2 {
                continue;
            }
            for note in &notes {
                let mut item = diagnostic(
                    note,
                    "id.duplicate",
                    "id",
                    format!("`{id}` is also the id of another note"),
                );
                item.related_paths = notes
                    .iter()
                    .map(|other| other.path().to_string())
                    .filter(|path| path != note.path())
                    .collect();
                out.push(item);
            }
        }
        // Name uniqueness (spec 2.3): a typed note's name, and the name of
        // every file a typed note references.
        let clashes = |path: &str| -> Vec<String> {
            self.basenames
                .get(&basename(path).to_lowercase())
                .map_or_else(Vec::new, |paths| {
                    paths
                        .iter()
                        .filter(|other| *other != path)
                        .cloned()
                        .collect()
                })
        };
        for note in &self.notes {
            let others = clashes(note.path());
            if !others.is_empty() {
                let mut item = diagnostic(
                    note,
                    "name.duplicate",
                    "",
                    format!("another file is also named `{}`", basename(note.path())),
                );
                item.related_paths = others;
                out.push(item);
            }
            let mut references = Vec::new();
            collect_references(&note.value, "", &mut references);
            for (at, reference) in references {
                let Some(Target::Note(target) | Target::Attachment(target)) =
                    self.resolve(&reference)
                else {
                    continue;
                };
                // A model note reports its own name.
                if self.note_index.contains_key(target) {
                    continue;
                }
                let others = clashes(target);
                if !others.is_empty() {
                    let mut item = diagnostic(
                        note,
                        "name.duplicate",
                        &at,
                        format!(
                            "{reference} names `{target}`, and another file is also named `{}`",
                            basename(target)
                        ),
                    );
                    item.related_paths.push(target.to_string());
                    item.related_paths.extend(others);
                    out.push(item);
                }
            }
        }
    }
}

/// The top-level keys a schema declares: its `properties`, and those of
/// its `allOf`, `anyOf`, `oneOf` and `$ref` targets, following local
/// references relative to `base` (collection-relative).
fn declared_keys(
    root: &Path,
    base: &Path,
    schema: &Value,
    documents: &mut BTreeMap<std::path::PathBuf, Option<Value>>,
    out: &mut BTreeSet<String>,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        out.extend(properties.keys().cloned());
    }
    for combinator in ["allOf", "anyOf", "oneOf"] {
        for branch in schema
            .get(combinator)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            declared_keys(root, base, branch, documents, out, depth + 1);
        }
    }
    let Some(reference) = schema.get("$ref").and_then(Value::as_str) else {
        return;
    };
    let (file, fragment) = reference.split_once('#').unwrap_or((reference, ""));
    if file.is_empty() {
        return; // Same-document references stay inside the type schema.
    }
    let document_path = normalise_relative(&base.join(file));
    let next_base = document_path
        .parent()
        .map_or_else(std::path::PathBuf::new, Path::to_path_buf);
    let document = documents
        .entry(document_path.clone())
        .or_insert_with(|| {
            let text = std::fs::read_to_string(root.join(&document_path)).ok()?;
            yaml_serde::from_str::<Value>(&text).ok()
        })
        .clone();
    let Some(document) = document else {
        return;
    };
    let target = if fragment.is_empty() {
        Some(&document)
    } else {
        document.pointer(fragment)
    };
    if let Some(target) = target {
        declared_keys(root, &next_base, target, documents, out, depth + 1);
    }
}

/// Resolves `..` and `.` in a relative path without touching the disk.
fn normalise_relative(path: &Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Months and intercalary periods of one calendar (or a timeline's inline
/// notation) share one namespace.
fn calendar_codes(note: &Note<'_>, found: &mut Vec<WbDiagnostic>) {
    let calendar = match note.type_name.as_str() {
        "calendar" => Some(("", &note.value)),
        "timeline" => note
            .value
            .get("notation")
            .and_then(Value::as_object)
            .map(|notation| ("notation.", notation)),
        _ => None,
    };
    if let Some((prefix, calendar)) = calendar {
        let mut seen = BTreeSet::new();
        for list in ["months", "intercalary"] {
            for (index, period) in calendar
                .get(list)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                let Some(code) = period.get("code").and_then(Value::as_str) else {
                    continue;
                };
                if !seen.insert(code) {
                    found.push(diagnostic(
                        note,
                        "code.duplicate",
                        &format!("{prefix}{list}[{index}].code"),
                        format!("`{code}` is already a period of this calendar"),
                    ));
                }
            }
        }
    }
}

/// Spec 2.1's excluded folders, for a pack without `excluded_paths`
/// (pack 1.0): story folders, the legacy archive and templates.
const FALLBACK_EXCLUDED: [&str; 6] = [
    "Stories/**",
    "LoreVault/**",
    "_archive/stories-legacy/**",
    "_archive/pnp-legacy/**",
    "_templates/**",
    "Worlds/*/Stories/**",
];

/// Who belongs to the worldbuilding collection (spec 2.1): not under the
/// pack's `excluded_paths` (`*` one folder, `**` any depth), and not
/// tagged `rating/explicit`.
#[derive(Debug, Clone)]
pub struct Membership {
    excluded: globset::GlobSet,
}

impl Membership {
    /// The membership test of `pack`.
    ///
    /// # Errors
    ///
    /// When one of the pack's `excluded_paths` is not a valid glob.
    pub fn of(pack: &WbPack) -> Result<Self, String> {
        let mut builder = globset::GlobSetBuilder::new();
        let globs: Vec<&str> = match &pack.excluded_paths {
            Some(globs) => globs.iter().map(String::as_str).collect(),
            None => FALLBACK_EXCLUDED.to_vec(),
        };
        for glob in globs {
            let compiled = globset::GlobBuilder::new(glob)
                .literal_separator(true)
                .build()
                .map_err(|error| format!("excluded_paths: `{glob}`: {error}"))?;
            builder.add(compiled);
        }
        let excluded = builder
            .build()
            .map_err(|error| format!("excluded_paths: {error}"))?;
        Ok(Self { excluded })
    }

    /// Whether a collection-relative path lies under an excluded folder.
    #[must_use]
    pub fn excludes(&self, path: &str) -> bool {
        self.excluded.is_match(path)
    }

    /// Whether `record` belongs to the collection.
    #[must_use]
    pub fn admits(&self, record: &MdbaseRecordDocument) -> bool {
        !self.excludes(&record.path) && explicit_membership(record).is_none()
    }
}

/// `Some` when `record` is tagged `rating/explicit` and so outside the
/// collection (spec 2.1, read from `tags` only): `audience.explicitTagged`
/// when it also carries an `audience/*` tag, else nothing.
fn explicit_membership(record: &MdbaseRecordDocument) -> Option<Vec<WbDiagnostic>> {
    let tags: Vec<&str> = record
        .frontmatter
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|tag| tag.trim_start_matches('#'))
        .collect();
    if !tags.contains(&"rating/explicit") {
        return None;
    }
    if !tags.iter().any(|tag| tag.starts_with("audience/")) {
        return Some(Vec::new());
    }
    Some(vec![WbDiagnostic {
        code: "audience.explicitTagged".to_string(),
        severity: WbSeverity::Error,
        path: record.path.clone(),
        at: "tags".to_string(),
        label: None,
        message: "`rating/explicit` with an audience tag; the note stays outside the collection"
            .to_string(),
        related_paths: Vec::new(),
    }])
}

/// The only diagnostics of a record computations skip: `shape.tooDeep`, or
/// one `shape.protoKey` per key.
fn blocked_diagnostics(
    record: &MdbaseRecordDocument,
    shape: &crate::props_shape::Shape,
) -> Vec<WbDiagnostic> {
    let one = |code: &str, at: String, message: String| WbDiagnostic {
        code: code.to_string(),
        severity: WbSeverity::Error,
        path: record.path.clone(),
        at,
        label: None,
        message,
        related_paths: Vec::new(),
    };
    if shape.too_deep {
        return vec![one(
            "shape.tooDeep",
            String::new(),
            format!(
                "frontmatter nested deeper than {} levels; nothing below is checked",
                crate::props_shape::MAX_DEPTH
            ),
        )];
    }
    shape
        .proto_keys
        .iter()
        .map(|path| {
            one(
                "shape.protoKey",
                crate::props_shape::display_path(path),
                "a `__proto__` key; nothing else in the note is checked".to_string(),
            )
        })
        .collect()
}

/// `shape.integerKey` per integer-like key and `shape.mixedReference` per
/// mixed reference object.
fn shape_issues(shape: &crate::props_shape::Shape) -> Vec<(&'static str, String, String)> {
    use crate::props_shape::{display_path, Step};
    let mut issues = Vec::new();
    for path in &shape.integer_keys {
        let key = match path.last() {
            Some(Step::Key(key)) => key.as_str(),
            _ => "",
        };
        issues.push((
            "shape.integerKey",
            display_path(path),
            format!("the integer-like key `{key}`, which JavaScript objects would reorder"),
        ));
    }
    for path in &shape.dot_keys {
        let key = match path.last() {
            Some(Step::Key(key)) => key.as_str(),
            _ => "",
        };
        issues.push((
            "shape.dotKey",
            display_path(path),
            format!("the key `{key}` contains `.`"),
        ));
    }
    for (path, keys) in &shape.mixed_references {
        issues.push((
            "shape.mixedReference",
            display_path(path),
            format!(
                "a reference object ({}) holding more than its form",
                keys.join(", ")
            ),
        ));
    }
    issues
}

fn diagnostic(note: &Note<'_>, code: &str, at: &str, message: String) -> WbDiagnostic {
    let severity = match code {
        "pack.newer"
        | "pack.schemaMissing"
        | "key.unknown"
        | "link_ambiguous_basename"
        | "calendar.daysPerYear"
        | "calendar.epochs"
        | "canon.playedReference"
        | "time.timelineDisagrees"
        | "time.eraOutsideSpan"
        | "time.floruitOutsideSpan"
        | "time.staleSortDerived"
        | "time.fractionWithoutCalendar"
        | "time.eraMarginTie"
        | "time.trackOverlap"
        | "state.openDatedStatus"
        | "space.placementOutsideSpan"
        | "space.duplicateConnection"
        | "relation.inverseDisagrees"
        | "relation.functionalConflict"
        | "overlay.conflict" => WbSeverity::Warning,
        _ => WbSeverity::Error,
    };
    WbDiagnostic {
        code: code.to_string(),
        severity,
        path: note.path().to_string(),
        at: at.to_string(),
        label: item_label(&note.value, at),
        message,
        related_paths: Vec::new(),
    }
}

fn label(item: &Value) -> Option<String> {
    item.get("label")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The label of the innermost item an item path points into.
fn item_label(root: &Map<String, Value>, at: &str) -> Option<String> {
    static STEP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([^.\[\]]+)|\[(\d+)\]").expect("step pattern is valid"));
    let mut current = root.get(STEP.captures(at)?.get(1)?.as_str())?;
    let mut innermost = None;
    for captures in STEP.captures_iter(at).skip(1) {
        current = if let Some(index) = captures.get(2) {
            let item = current.get(index.as_str().parse::<usize>().ok()?)?;
            innermost = Some(item);
            item
        } else {
            current.get(captures.get(1)?.as_str())?
        };
    }
    innermost.and_then(label)
}

/// Drops `null` object keys at any depth; records the paths of `null`s
/// inside lists, which stay.
fn normalise_object(
    object: &Map<String, Value>,
    at: &str,
    list_nulls: &mut Vec<String>,
) -> Map<String, Value> {
    object
        .iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| {
            (
                key.clone(),
                normalise(value, &join_key(at, key), list_nulls),
            )
        })
        .collect()
}

fn normalise(value: &Value, at: &str, list_nulls: &mut Vec<String>) -> Value {
    match value {
        Value::Object(object) => Value::Object(normalise_object(object, at, list_nulls)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let item_at = format!("{at}[{index}]");
                    if item.is_null() {
                        list_nulls.push(item_at.clone());
                    }
                    normalise(item, &item_at, list_nulls)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn join_key(at: &str, key: &str) -> String {
    if at.is_empty() {
        key.to_string()
    } else {
        format!("{at}.{key}")
    }
}

/// `/placements/1/within` → `placements[1].within`.
fn pointer_to_item_path(pointer: &str) -> String {
    let mut out = String::new();
    for step in pointer.split('/').skip(1) {
        let step = step.replace("~1", "/").replace("~0", "~");
        if !step.is_empty() && step.bytes().all(|byte| byte.is_ascii_digit()) {
            out.push('[');
            out.push_str(&step);
            out.push(']');
        } else {
            out = join_key(&out, &step);
        }
    }
    out
}

/// Every reference string at any depth, with its item path.
fn collect_references(object: &Map<String, Value>, at: &str, out: &mut Vec<(String, String)>) {
    fn walk(value: &Value, at: &str, out: &mut Vec<(String, String)>) {
        match value {
            Value::String(text) if reference_name(text).is_some() => {
                out.push((at.to_string(), text.clone()));
            }
            Value::Object(object) => collect_references(object, at, out),
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    walk(item, &format!("{at}[{index}]"), out);
                }
            }
            _ => {}
        }
    }
    for (key, value) in object {
        walk(value, &join_key(at, key), out);
    }
}

/// Calls `visit` for every list of objects at any depth.
fn visit_lists(value: &Value, at: &str, visit: &mut dyn FnMut(&str, &[Value])) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                visit_lists(value, &join_key(at, key), visit);
            }
        }
        Value::Array(items) => {
            visit(at, items);
            for (index, item) in items.iter().enumerate() {
                visit_lists(item, &format!("{at}[{index}]"), visit);
            }
        }
        _ => {}
    }
}

/// A reference found at a link path.
struct Occurrence<'v> {
    at: String,
    reference: &'v str,
    /// The innermost list item the path passed through.
    item: Option<&'v Value>,
}

/// Selects the strings at a link path such as `placements[].within`,
/// `span.claims[].cites` or `campaigns[]`. A value that is a list where
/// the path ends is read item by item (`cites` takes one link or a list).
fn select_path<'v>(
    value: &'v Value,
    path: &str,
    at: &str,
    item: Option<&'v Value>,
    out: &mut Vec<Occurrence<'v>>,
) {
    if path.is_empty() {
        match value {
            Value::String(reference) => out.push(Occurrence {
                at: at.to_string(),
                reference,
                item,
            }),
            Value::Array(items) => {
                for (index, element) in items.iter().enumerate() {
                    if let Value::String(reference) = element {
                        out.push(Occurrence {
                            at: format!("{at}[{index}]"),
                            reference,
                            item,
                        });
                    }
                }
            }
            _ => {}
        }
        return;
    }
    let (step, rest) = match path.find('.') {
        Some(split) => (&path[..split], &path[split + 1..]),
        None => (path, ""),
    };
    let (key, each) = match step.strip_suffix("[]") {
        Some(key) => (key, true),
        None => (step, false),
    };
    let Some(child) = value.get(key) else {
        return;
    };
    let child_at = join_key(at, key);
    if each {
        let Some(items) = child.as_array() else {
            return;
        };
        for (index, element) in items.iter().enumerate() {
            let element_at = format!("{child_at}[{index}]");
            let element_item = if element.is_object() {
                Some(element)
            } else {
                item
            };
            select_path(element, rest, &element_at, element_item, out);
        }
    } else {
        select_path(child, rest, &child_at, item, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nulls_in_objects_drop_and_nulls_in_lists_stay() {
        let mut nulls = Vec::new();
        let value = serde_json::json!({"a": null, "b": {"c": null, "d": 1}, "e": [1, null]});
        let normalised = normalise_object(value.as_object().unwrap(), "", &mut nulls);
        assert_eq!(
            Value::Object(normalised),
            serde_json::json!({"b": {"d": 1}, "e": [1, null]})
        );
        assert_eq!(nulls, vec!["e[1]".to_string()]);
    }

    #[test]
    fn pointers_become_item_paths() {
        assert_eq!(
            pointer_to_item_path("/placements/1/within"),
            "placements[1].within"
        );
        assert_eq!(pointer_to_item_path(""), "");
        assert_eq!(pointer_to_item_path("/span/claims/0"), "span.claims[0]");
    }

    #[test]
    fn link_paths_select_items_and_lists() {
        let value = serde_json::json!({
            "placements": [{"within": "[[A]]"}, {"frame": "[[F]]"}],
            "span": {"claims": [{"cites": ["[[S1]]", "[[S2]]"]}]},
            "campaigns": ["[[C]]"]
        });
        let mut found = Vec::new();
        select_path(&value, "placements[].within", "", None, &mut found);
        select_path(&value, "span.claims[].cites", "", None, &mut found);
        select_path(&value, "campaigns[]", "", None, &mut found);
        let found: Vec<_> = found.iter().map(|o| (o.at.as_str(), o.reference)).collect();
        assert_eq!(
            found,
            vec![
                ("placements[0].within", "[[A]]"),
                ("span.claims[0].cites[0]", "[[S1]]"),
                ("span.claims[0].cites[1]", "[[S2]]"),
                ("campaigns[0]", "[[C]]"),
            ]
        );
    }

    #[test]
    fn item_labels_come_from_the_innermost_item() {
        let value = serde_json::json!({"placements": [{"label": "Sitz", "within": "[[A]]"}]});
        let object = value.as_object().unwrap();
        assert_eq!(
            item_label(object, "placements[0].within"),
            Some("Sitz".to_string())
        );
        assert_eq!(item_label(object, "placements"), None);
    }
}

#[cfg(test)]
mod label_tests {
    use super::WbLabels;

    #[test]
    fn labels_fall_back_and_fill_placeholders() {
        let labels: WbLabels = yaml_serde::from_str(
            "status:\n  unknown:\n    de: unbekannt ({why})\n    en: unknown ({why})\n  yes:\n    en: yes\n",
        )
        .unwrap();
        assert_eq!(
            labels.label("status", "unknown", "de", &[("why", "bewusst offen")]),
            "unbekannt (bewusst offen)"
        );
        // No label in the language: English; no entry: the code itself.
        assert_eq!(labels.label("status", "yes", "fr", &[]), "yes");
        assert_eq!(labels.label("status", "maybe", "de", &[]), "maybe");
        // A placeholder without a parameter stays as written.
        assert_eq!(
            labels.label("status", "unknown", "en", &[]),
            "unknown ({why})"
        );
    }
}

#[cfg(test)]
mod membership_tests {
    use super::{Membership, WbPack};

    #[test]
    fn spec_folders_are_outside_the_collection() {
        // A 1.0 pack falls back to spec 2.1's list; a 1.1 pack's list is
        // the same globs.
        let listed = WbPack {
            excluded_paths: Some(
                super::FALLBACK_EXCLUDED
                    .iter()
                    .map(|glob| (*glob).to_string())
                    .collect(),
            ),
            ..WbPack::default()
        };
        for pack in [WbPack::default(), listed] {
            let membership = Membership::of(&pack).unwrap();
            for path in [
                "Stories/Ferry.md",
                "LoreVault/a/b.md",
                "_archive/stories-legacy/x.md",
                "_archive/pnp-legacy/x.md",
                "_templates/npc.md",
                "Worlds/Chronicles/Stories/Chapter 1.md",
                "Worlds/Chronicles/Stories/Arc/Chapter 2.md",
            ] {
                assert!(membership.excludes(path), "{path}");
            }
            for path in [
                "Worlds/Chronicles/Mara.md",
                "Worlds/Stories/Mara.md",
                "Worlds/Chronicles/Sub/Stories/x.md",
                "_archive/other/x.md",
                "MyStories/x.md",
                "Pilot/Stories.md",
            ] {
                assert!(!membership.excludes(path), "{path}");
            }
        }
    }

    #[test]
    fn the_packs_own_list_replaces_the_fallback() {
        let pack = WbPack {
            excluded_paths: Some(vec!["Drafts/**".to_string()]),
            ..WbPack::default()
        };
        let membership = Membership::of(&pack).unwrap();
        assert!(membership.excludes("Drafts/x.md"));
        assert!(!membership.excludes("Stories/x.md"));
        let bad = WbPack {
            excluded_paths: Some(vec!["[".to_string()]),
            ..WbPack::default()
        };
        assert!(Membership::of(&bad).is_err());
    }
}
