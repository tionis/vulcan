//! Exporting a vault selection as a SilverBullet space (roadmap SB.3): a
//! folder or ZIP archive of ordinary Markdown pages and attachments that
//! `silverbullet publish <folder>` serves as a read-only site, or that a
//! SilverBullet server opens as a space.
//!
//! Planning reads the vault and never writes to it. Each selected note
//! becomes a page at its vault path, except folder notes, which move to the
//! page SilverBullet shows for their folder (`Folder.md` beside `Folder/`).
//! The ordered outbound transforms then run on every page:
//!
//! 1. executable and generated content follows its policy (`preserve`,
//!    `evaluate`, `strip`, or `error`), and evaluated results are marked as
//!    projections;
//! 2. links SilverBullet would resolve differently, or not at all, are
//!    rewritten to the target's full space path, and links to Obsidian block
//!    ids become links to `$anchor`s;
//! 3. block ids that are valid anchor names become `$anchor`s;
//! 4. callouts of the shared types become admonitions, the transform push
//!    routes use (SB.5.3).
//!
//! Embedded and linked attachments are copied under their vault paths.
//! Missing files, links to notes left out, unsafe paths, and paths that
//! differ only by case or Unicode normalization fail the plan; everything
//! else that changes meaning is reported.

use super::{ExportEvaluation, ExportLinkRecord, ExportedNoteDocument};
use crate::publication::{apply_link_replacements, link_span, LinkReplacement};
use crate::silverbullet::transform::transform_outbound;
use crate::silverbullet::{is_conflict_copy, is_safe_space_path, SpaceDiagnostic};
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;
use vulcan_core::config::{
    GeneratedContentPolicy, SilverBulletSpaceExportConfig, SpaceExcludedTargetPolicy,
};
use vulcan_core::folder_notes::FolderNotesConfig;
use vulcan_core::paths::secure_read;
use vulcan_core::permissions::PermissionFilter;
use vulcan_core::silverbullet::constructs::FenceKind;
use vulcan_core::silverbullet::{
    decode_uri, is_valid_anchor_name, page_constructs, parse_ref, resolve_markdown_link,
    resolve_space_path, SpaceIndex,
};
use vulcan_core::{load_vault_config, parse_document_at, VaultConfig, VaultPaths};

/// The hidden file a directory export records its files in, so a later
/// export into the same directory replaces them and removes the ones that
/// left the selection. `silverbullet publish` skips files starting with `.`.
pub const SPACE_EXPORT_MANIFEST: &str = ".vulcan-space-export.json";

/// How one export plans its pages.
#[derive(Clone, Copy, Debug)]
pub struct SpaceExportOptions<'a> {
    /// The export selects the whole vault (no query), so nothing under
    /// `Library/` is exported; an explicit query exports what it selects.
    pub whole_vault: bool,
    pub policies: SilverBulletSpaceExportConfig,
    /// The guard and `DataviewJS` policy evaluation runs with, when a
    /// policy is `evaluate`; the whole vault and the vault's `DataviewJS`
    /// policy when `None`.
    pub evaluation: Option<ExportEvaluation<'a>>,
    /// Links to notes this filter hides were dropped from the selection's
    /// link records.
    pub read_filter: Option<&'a PermissionFilter>,
}

/// Whether a planned file is a page or an attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceFileKind {
    Page,
    Attachment,
}

/// One file of the exported space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceExportFile {
    /// The path inside the space.
    pub path: String,
    /// The vault file it comes from.
    pub source_path: String,
    pub kind: SpaceFileKind,
    pub bytes: usize,
    /// BLAKE3 of the content written.
    pub hash: String,
    /// What a directory export does with the file; absent in a plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<SpaceFileStatus>,
    #[serde(skip)]
    pub content: Vec<u8>,
}

/// What a directory export did with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceFileStatus {
    Created,
    Updated,
    Unchanged,
}

/// One link the export rewrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceRewrittenReference {
    pub source_path: String,
    pub line: usize,
    pub from: String,
    pub to: String,
    /// Why: `space-path` (SilverBullet would resolve it elsewhere, or the
    /// target moved), `anchor` (an Obsidian block reference), or
    /// `plain-text` (the target was left out).
    pub reason: &'static str,
}

/// One block id that became a `$anchor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceAnchor {
    pub source_path: String,
    pub line: usize,
    pub block_id: String,
}

/// What happened to one executable or generated region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceRegionAction {
    Preserved,
    Evaluated,
    Stripped,
    Refused,
}

/// One executable or generated region of a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceExecutableRegion {
    pub source_path: String,
    pub line: usize,
    /// `dataview`, `inline-dataview`, `tasks`, `base`, `dataviewjs`,
    /// `inline-dataviewjs`, `space-lua`, `space-style`, `lua-directive`, or
    /// `baked-section`.
    pub kind: &'static str,
    pub policy: GeneratedContentPolicy,
    pub action: SpaceRegionAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceDiagnosticSeverity {
    Error,
    Warning,
}

/// A problem with the plan. Errors refuse the export.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct SpaceExportDiagnostic {
    pub severity: SpaceDiagnosticSeverity,
    pub path: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub message: String,
}

/// The planned space, or what an export wrote.
#[allow(clippy::struct_excessive_bools)] // a report: each flag is one fact
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceExportReport {
    /// The directory or archive; empty for a plan not yet written.
    pub path: String,
    pub archive: bool,
    pub dry_run: bool,
    /// Whether anything was written.
    pub applied: bool,
    /// Whether the plan holds no errors.
    pub ok: bool,
    pub pages: usize,
    pub attachments: usize,
    /// BLAKE3 over every file's path and hash, in path order: equal for
    /// equal exports.
    pub output_hash: String,
    pub files: Vec<SpaceExportFile>,
    /// Files an earlier export into the directory wrote that this one
    /// removes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    pub rewritten_references: Vec<SpaceRewrittenReference>,
    pub anchors: Vec<SpaceAnchor>,
    pub executable_regions: Vec<SpaceExecutableRegion>,
    /// What the space needs to show the preserved regions as their authors
    /// meant: `dataview`, `dataviewjs`, `tasks`, `bases` (Obsidian plugins
    /// SilverBullet lacks), and `space-lua`, `space-style` (which 3.0 runs
    /// only from pages under `Library/`).
    pub required_runtime_capabilities: Vec<&'static str>,
    pub diagnostics: Vec<SpaceExportDiagnostic>,
}

impl SpaceExportReport {
    fn errors(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == SpaceDiagnosticSeverity::Error)
            .count()
    }
}

fn diagnostic(
    severity: SpaceDiagnosticSeverity,
    path: &str,
    kind: &str,
    target: Option<&str>,
    message: impl Into<String>,
) -> SpaceExportDiagnostic {
    SpaceExportDiagnostic {
        severity,
        path: path.to_string(),
        kind: kind.to_string(),
        target: target.map(ToString::to_string),
        message: message.into(),
    }
}

fn error(
    path: &str,
    kind: &str,
    target: Option<&str>,
    message: impl Into<String>,
) -> SpaceExportDiagnostic {
    diagnostic(SpaceDiagnosticSeverity::Error, path, kind, target, message)
}

fn warning(
    path: &str,
    kind: &str,
    target: Option<&str>,
    message: impl Into<String>,
) -> SpaceExportDiagnostic {
    diagnostic(
        SpaceDiagnosticSeverity::Warning,
        path,
        kind,
        target,
        message,
    )
}

fn is_library_path(path: &str) -> bool {
    path == "Library" || path.starts_with("Library/")
}

fn is_markdown(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

fn line_of(content: &str, offset: usize) -> usize {
    content[..offset.min(content.len())].matches('\n').count() + 1
}

fn hash_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// The space path of a note: its vault path, or for a folder note under the
/// configured convention, the page beside its folder.
fn page_path(note_path: &str, folder_notes: &FolderNotesConfig) -> String {
    match folder_notes.folder_for_note_path(note_path) {
        Some(folder) if !folder.is_empty() => format!("{folder}.md"),
        _ => note_path.to_string(),
    }
}

/// A kind of executable or generated region and the policy that governs it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RegionGroup {
    Queries,
    Scripts,
    SpaceRuntime,
}

struct Region {
    start: usize,
    end: usize,
    kind: &'static str,
    group: RegionGroup,
    block: bool,
}

fn policy_for(
    policies: SilverBulletSpaceExportConfig,
    group: RegionGroup,
) -> GeneratedContentPolicy {
    match group {
        RegionGroup::Queries => policies.queries,
        RegionGroup::Scripts => policies.scripts,
        RegionGroup::SpaceRuntime => policies.space_runtime,
    }
}

fn capability(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "dataview" | "inline-dataview" => "dataview",
        "dataviewjs" | "inline-dataviewjs" => "dataviewjs",
        "tasks" => "tasks",
        "base" => "bases",
        "space-lua" => "space-lua",
        "space-style" => "space-style",
        _ => return None,
    })
}

/// Rejects policies that cannot apply: SilverBullet's own runtime content
/// is never evaluated by Vulcan.
///
/// # Errors
///
/// When `space_runtime` is `evaluate`.
pub fn validate_space_export_policies(
    policies: SilverBulletSpaceExportConfig,
) -> Result<(), AppError> {
    if policies.space_runtime == GeneratedContentPolicy::Evaluate {
        return Err(AppError::operation(
            "the `space_runtime` policy cannot be `evaluate`: Vulcan never runs Space Lua, Space Style, or `${…}` directives; use preserve, strip, or error",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn find_regions(content: &str, path: &str, config: &VaultConfig) -> Vec<Region> {
    let parsed = parse_document_at(content, config, path);
    let mut regions = Vec::new();
    for block in &parsed.dataview_blocks {
        let (kind, group) = if block.language.eq_ignore_ascii_case("dataviewjs") {
            ("dataviewjs", RegionGroup::Scripts)
        } else {
            ("dataview", RegionGroup::Queries)
        };
        regions.push(Region {
            start: block.byte_range.start,
            end: block.byte_range.end,
            kind,
            group,
            block: true,
        });
    }
    for block in &parsed.tasks_blocks {
        regions.push(Region {
            start: block.byte_range.start,
            end: block.byte_range.end,
            kind: "tasks",
            group: RegionGroup::Queries,
            block: true,
        });
    }
    for expression in &parsed.inline_expressions {
        regions.push(Region {
            start: expression.byte_range.start,
            end: expression.byte_range.end,
            kind: "inline-dataview",
            group: RegionGroup::Queries,
            block: false,
        });
    }
    for expression in &parsed.inline_js_expressions {
        regions.push(Region {
            start: expression.byte_range.start,
            end: expression.byte_range.end,
            kind: "inline-dataviewjs",
            group: RegionGroup::Scripts,
            block: false,
        });
    }
    for link in &parsed.links {
        if link.link_kind == vulcan_core::parser::LinkKind::Embed
            && link.target_path_candidate.as_deref().is_some_and(|target| {
                Path::new(target)
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("base"))
            })
        {
            regions.push(Region {
                start: link.byte_offset,
                end: link.byte_offset + link.raw_text.len(),
                kind: "base",
                group: RegionGroup::Queries,
                block: true,
            });
        }
    }
    let constructs = page_constructs(content);
    for fence in &constructs.fences {
        let kind = match fence.kind {
            FenceKind::SpaceLua => "space-lua",
            FenceKind::SpaceStyle => "space-style",
            FenceKind::DataBlock { .. } => continue,
        };
        regions.push(Region {
            start: fence.range.start,
            end: fence.range.end,
            kind,
            group: RegionGroup::SpaceRuntime,
            block: true,
        });
    }
    for directive in &constructs.directives {
        regions.push(Region {
            start: directive.range.start,
            end: directive.range.end,
            kind: "lua-directive",
            group: RegionGroup::SpaceRuntime,
            block: false,
        });
    }
    for section in &constructs.baked_sections {
        regions.push(Region {
            start: section.range.start,
            end: section.range.end,
            kind: "baked-section",
            group: RegionGroup::SpaceRuntime,
            block: true,
        });
    }
    regions.sort_by_key(|region| (region.start, std::cmp::Reverse(region.end)));
    // An inline region inside a block one (a directive in a Lua fence) is
    // governed by the block.
    let mut kept: Vec<Region> = Vec::new();
    for region in regions {
        if kept.last().is_some_and(|last| region.start < last.end) {
            continue;
        }
        kept.push(region);
    }
    kept
}

struct ExecutableOutcome {
    content: String,
    regions: Vec<SpaceExecutableRegion>,
    diagnostics: Vec<SpaceExportDiagnostic>,
}

/// Applies the executable-content policies to one page.
fn apply_executable_policies(
    entry: &ExportedNoteDocument,
    config: &VaultConfig,
    policies: SilverBulletSpaceExportConfig,
    evaluate: &mut dyn FnMut(&ExportedNoteDocument) -> vulcan_core::EvaluatedRegions,
) -> ExecutableOutcome {
    let path = entry.note.document_path.as_str();
    let content = entry.content.as_str();
    let regions = find_regions(content, path, config);
    let mut outcome = ExecutableOutcome {
        content: String::new(),
        regions: Vec::new(),
        diagnostics: Vec::new(),
    };
    if regions.is_empty() {
        outcome.content = content.to_string();
        return outcome;
    }
    let evaluated = regions
        .iter()
        .any(|region| policy_for(policies, region.group) == GeneratedContentPolicy::Evaluate)
        .then(|| evaluate(entry));
    let mut replacements = Vec::new();
    for region in &regions {
        let policy = policy_for(policies, region.group);
        let line = line_of(content, region.start);
        let action = match policy {
            GeneratedContentPolicy::Preserve => SpaceRegionAction::Preserved,
            GeneratedContentPolicy::Strip => {
                replacements.push(LinkReplacement {
                    start: region.start,
                    end: region.end,
                    text: String::new(),
                });
                SpaceRegionAction::Stripped
            }
            GeneratedContentPolicy::Error => {
                outcome.diagnostics.push(error(
                    path,
                    "executable-content",
                    None,
                    format!(
                        "line {line}: {} content is refused by its policy",
                        region.kind
                    ),
                ));
                SpaceRegionAction::Refused
            }
            GeneratedContentPolicy::Evaluate => {
                let result = evaluated.as_ref().and_then(|evaluated| {
                    evaluated
                        .regions
                        .iter()
                        .find(|candidate| candidate.start == region.start)
                        .filter(|candidate| candidate.source != "notice")
                });
                if let Some(result) = result {
                    let text = if region.block {
                        let trailing = if content[..region.end].ends_with('\n') {
                            "\n"
                        } else {
                            ""
                        };
                        format!(
                            "<!-- vulcan:projection {} -->\n{}\n<!-- /vulcan:projection -->{trailing}",
                            region.kind,
                            result.markdown.trim_end_matches('\n')
                        )
                    } else {
                        result.markdown.clone()
                    };
                    replacements.push(LinkReplacement {
                        start: region.start,
                        end: region.end,
                        text,
                    });
                    SpaceRegionAction::Evaluated
                } else {
                    outcome.diagnostics.push(warning(
                        path,
                        "evaluation-failed",
                        None,
                        format!(
                            "line {line}: {} content could not be evaluated; kept as written",
                            region.kind
                        ),
                    ));
                    SpaceRegionAction::Preserved
                }
            }
        };
        outcome.regions.push(SpaceExecutableRegion {
            source_path: path.to_string(),
            line,
            kind: region.kind,
            policy,
            action,
        });
    }
    outcome.content = apply_link_replacements(content, replacements);
    outcome
}

/// The wiki link parts of `[[dest#fragment|alias]]` or `![[…]]`.
struct WikiParts<'a> {
    embed: bool,
    page: &'a str,
    alias: Option<&'a str>,
}

fn wiki_parts(raw: &str) -> Option<WikiParts<'_>> {
    let (embed, inner) = if let Some(rest) = raw.strip_prefix("![[") {
        (true, rest)
    } else {
        (false, raw.strip_prefix("[[")?)
    };
    let inner = inner.strip_suffix("]]")?;
    if inner.contains("\\|") {
        return None;
    }
    let (destination, alias) = match inner.split_once('|') {
        Some((destination, alias)) => (destination, Some(alias)),
        None => (inner, None),
    };
    let page = destination
        .split_once('#')
        .map_or(destination, |(page, _)| page);
    Some(WikiParts { embed, page, alias })
}

/// `[label](destination)` or `![alt](destination)`, split.
fn markdown_parts(raw: &str) -> Option<(&str, &str)> {
    let at = raw.rfind("](")?;
    let destination = raw[at + 2..].strip_suffix(')')?;
    Some((&raw[..=at], destination))
}

fn encode_markdown_destination(path: &str) -> String {
    let encoded = path.replace('%', "%25");
    if encoded.contains([' ', '(', ')', '<', '>']) {
        format!("</{}>", encoded.replace('<', "%3C").replace('>', "%3E"))
    } else {
        format!("/{encoded}")
    }
}

fn plain_label(link: &ExportLinkRecord) -> String {
    link.display_text
        .clone()
        .filter(|label| !label.is_empty())
        .or_else(|| link.target_path_candidate.clone())
        .unwrap_or_else(|| link.raw_text.clone())
}

struct PlannedPage {
    space_path: String,
    note: ExportedNoteDocument,
}

/// Plans a SilverBullet space from the selected notes, which hold their
/// content after redaction and content transforms. Reads attachments from
/// the vault; writes nothing.
///
/// # Errors
///
/// When a file or the cache cannot be read; problems with the selection
/// are diagnostics in the report.
#[allow(clippy::too_many_lines)]
pub fn plan_silverbullet_space(
    paths: &VaultPaths,
    notes: Vec<ExportedNoteDocument>,
    options: &SpaceExportOptions<'_>,
) -> Result<SpaceExportReport, AppError> {
    validate_space_export_policies(options.policies)?;
    let config = load_vault_config(paths).config;
    let mut diagnostics = Vec::new();
    let mut regions = Vec::new();

    let mut skipped_library = 0;
    let notes = notes
        .into_iter()
        .filter(|entry| {
            let library = options.whole_vault && is_library_path(&entry.note.document_path);
            skipped_library += usize::from(library);
            !library
        })
        .collect::<Vec<_>>();
    if skipped_library > 0 {
        diagnostics.push(warning(
            "Library",
            "library-skipped",
            None,
            format!(
                "left out {skipped_library} note(s) under `Library/`; select them with an explicit query to export them"
            ),
        ));
    }

    // 1. Executable and generated content.
    let evaluation = options.evaluation.unwrap_or_else(|| ExportEvaluation {
        guard: None,
        dataview_js: vulcan_core::vault_dataview_js_policy(paths, None),
    });
    let renderer = vulcan_core::EvaluatedMarkdownRenderer::load(paths, evaluation.guard);
    let permission_profile = evaluation
        .guard
        .map(vulcan_core::PermissionGuard::profile_name);
    let mut evaluate = |entry: &ExportedNoteDocument| {
        renderer.render_regions(
            &entry.content,
            &vulcan_core::EvaluatedMarkdownOptions {
                note_store: None,
                source_path: Some(&entry.note.document_path),
                dataview_js: evaluation.dataview_js,
                guard: evaluation.guard,
                permission_profile,
                deterministic: true,
            },
        )
    };
    let mut executed = BTreeMap::new();
    for entry in &notes {
        let outcome = apply_executable_policies(entry, &config, options.policies, &mut evaluate);
        regions.extend(outcome.regions);
        diagnostics.extend(outcome.diagnostics);
        executed.insert(entry.note.document_path.clone(), outcome.content);
    }
    let prepared =
        super::prepare_rewritten_export_data(paths, notes, options.read_filter, |entry| {
            executed
                .remove(&entry.note.document_path)
                .unwrap_or_default()
        })?;

    // 2. Paths.
    let mut pages = prepared
        .notes
        .into_iter()
        .map(|note| PlannedPage {
            space_path: page_path(&note.note.document_path, &config.folder_notes),
            note,
        })
        .collect::<Vec<_>>();
    pages.sort_by(|left, right| left.space_path.cmp(&right.space_path));
    let page_paths = pages
        .iter()
        .map(|page| {
            (
                page.note.note.document_path.clone(),
                page.space_path.clone(),
            )
        })
        .collect::<BTreeMap<_, _>>();

    let mut attachments = BTreeMap::<String, Vec<u8>>::new();
    let mut skipped_attachments = BTreeSet::new();
    for link in &prepared.links {
        let Some(target) = link.resolved_target_path.as_deref() else {
            continue;
        };
        if is_markdown(target) || attachments.contains_key(target) {
            continue;
        }
        if options.whole_vault && is_library_path(target) {
            skipped_attachments.insert(target.to_string());
            continue;
        }
        match secure_read(paths.vault_root(), Path::new(target)) {
            Ok(bytes) => {
                if target.ends_with(".canvas") {
                    diagnostics.push(warning(
                        target,
                        "canvas",
                        None,
                        "copied as a file; SilverBullet does not render canvases",
                    ));
                }
                attachments.insert(target.to_string(), bytes);
            }
            Err(_) => diagnostics.push(error(
                &link.source_document_path,
                "missing-file",
                Some(target),
                format!("`{target}` is linked but cannot be read"),
            )),
        }
    }

    let mut space_paths = BTreeMap::<String, String>::new();
    for (space_path, source) in pages
        .iter()
        .map(|page| (&page.space_path, &page.note.note.document_path))
        .chain(attachments.keys().map(|path| (path, path)))
    {
        if !is_safe_space_path(space_path)
            || space_path
                .split('/')
                .any(|segment| segment.starts_with('.'))
            || is_conflict_copy(space_path)
        {
            diagnostics.push(error(
                source,
                "unsafe-path",
                Some(space_path),
                format!("`{space_path}` is not a path SilverBullet serves"),
            ));
        }
        let key = space_path.nfc().collect::<String>().to_lowercase();
        if let Some(other) = space_paths.insert(key, source.clone()) {
            diagnostics.push(error(
                source,
                "collision",
                Some(space_path),
                format!(
                    "`{source}` and `{other}` export to the same space path, ignoring case and Unicode normalization"
                ),
            ));
        }
    }

    // 3. Links and anchors.
    let index = SpaceIndex::new(
        pages
            .iter()
            .map(|page| page.space_path.clone())
            .chain(attachments.keys().cloned()),
    );
    let mut grouped = BTreeMap::<&str, Vec<&ExportLinkRecord>>::new();
    for link in &prepared.links {
        grouped
            .entry(link.source_document_path.as_str())
            .or_default()
            .push(link);
    }
    let mut converted_anchors = BTreeMap::<String, BTreeSet<String>>::new();
    let mut parsed_pages = BTreeMap::new();
    for page in &pages {
        let path = &page.note.note.document_path;
        let parsed = parse_document_at(&page.note.content, &config, path);
        let ids = parsed
            .block_refs
            .iter()
            .map(|block| block.block_id_text.trim_start_matches('^').to_string())
            .filter(|id| is_valid_anchor_name(id))
            .collect();
        converted_anchors.insert(path.clone(), ids);
        parsed_pages.insert(path.clone(), parsed);
    }

    let mut rewritten = Vec::new();
    let mut anchors = Vec::new();
    let mut files = Vec::new();
    let mut outbound = Vec::new();
    for page in &pages {
        let path = page.note.note.document_path.as_str();
        let content = page.note.content.as_str();
        let mut replacements = Vec::new();
        for link in grouped.get(path).map_or(&[][..], Vec::as_slice) {
            if link.origin_context != "body"
                || matches!(link.link_kind.as_str(), "external" | "canvas_file_ref")
            {
                continue;
            }
            let line = line_of(content, usize::try_from(link.byte_offset).unwrap_or(0));
            let Some(target) = link.resolved_target_path.as_deref() else {
                let candidate = link.target_path_candidate.as_deref();
                if link.link_kind == "embed" {
                    diagnostics.push(error(
                        path,
                        "missing-file",
                        candidate,
                        format!("line {line}: embed `{}` finds no file", link.raw_text),
                    ));
                } else if candidate.is_some_and(|candidate| !candidate.is_empty()) {
                    diagnostics.push(warning(
                        path,
                        "unresolved-link",
                        candidate,
                        format!(
                            "line {line}: `{}` finds no note; kept as written",
                            link.raw_text
                        ),
                    ));
                }
                continue;
            };
            let space_target = page_paths
                .get(target)
                .cloned()
                .or_else(|| attachments.contains_key(target).then(|| target.to_string()));
            let Some(space_target) = space_target else {
                if skipped_attachments.contains(target) {
                    diagnostics.push(error(
                        path,
                        "excluded-target",
                        Some(target),
                        format!(
                            "line {line}: `{target}` lies under `Library/`, which a whole-vault export leaves out"
                        ),
                    ));
                    continue;
                }
                match options.policies.excluded_targets {
                    SpaceExcludedTargetPolicy::Error => diagnostics.push(error(
                        path,
                        "excluded-target",
                        Some(target),
                        format!(
                            "line {line}: `{}` links to `{target}`, which the export leaves out",
                            link.raw_text
                        ),
                    )),
                    SpaceExcludedTargetPolicy::PlainText => {
                        let (start, end) = link_span(content, link)?;
                        let text = if link.link_kind == "embed" {
                            String::new()
                        } else {
                            plain_label(link)
                        };
                        rewritten.push(SpaceRewrittenReference {
                            source_path: path.to_string(),
                            line,
                            from: link.raw_text.clone(),
                            to: text.clone(),
                            reason: "plain-text",
                        });
                        replacements.push(LinkReplacement { start, end, text });
                    }
                }
                continue;
            };
            let from_page = &page.space_path;
            let block = link
                .target_block
                .as_deref()
                .map(|id| id.trim_start_matches('^'));
            let anchor = block.filter(|id| {
                converted_anchors
                    .get(target)
                    .is_some_and(|ids| ids.contains(*id))
            });
            if let (Some(id), None) = (block, anchor) {
                diagnostics.push(warning(
                    path,
                    "block-reference",
                    Some(target),
                    format!(
                        "line {line}: block `^{id}` is not a valid SilverBullet anchor name; the link points at the page"
                    ),
                ));
            }
            let fragment = match (anchor, link.target_heading.as_deref()) {
                (Some(id), _) => format!("${id}"),
                (None, Some(heading)) if block.is_none() => format!("#{heading}"),
                _ => String::new(),
            };
            let replacement = if let Some(parts) = wiki_parts(&link.raw_text) {
                let reaches = if parts.page.is_empty() {
                    target == path
                } else {
                    parse_ref(parts.page).is_some_and(|reference| {
                        let found = resolve_space_path(&reference.path, from_page, &index);
                        found.exists && !found.ambiguous && found.path == space_target
                    })
                };
                if reaches && block.is_none() {
                    continue;
                }
                let page_text = if is_markdown(&space_target) {
                    space_target.strip_suffix(".md").unwrap_or(&space_target)
                } else {
                    space_target.as_str()
                };
                if parts.embed {
                    let alias = parts
                        .alias
                        .map_or_else(String::new, |alias| format!("|{alias}"));
                    format!("![[{page_text}{fragment}{alias}]]")
                } else {
                    let written = &link.raw_text[2..link.raw_text.len() - 2];
                    let label = match (parts.alias, block) {
                        (Some(alias), _) => alias.to_string(),
                        (None, Some(id)) if parts.page.is_empty() => id.to_string(),
                        (None, Some(_)) => parts.page.to_string(),
                        (None, None) => written.to_string(),
                    };
                    format!("[[{page_text}{fragment}|{label}]]")
                }
            } else if let Some((label, destination)) = markdown_parts(&link.raw_text) {
                let page_part = destination
                    .split_once('#')
                    .map_or(destination, |(page, _)| page);
                let reaches = decode_uri(page_part).is_some_and(|decoded| {
                    let text = resolve_markdown_link(from_page, &decoded);
                    parse_ref(&text).is_some_and(|reference| {
                        reference.path == space_target && index.contains(&reference.path)
                    })
                });
                if reaches && block.is_none() {
                    continue;
                }
                let fragment = fragment.replace(' ', "%20");
                format!(
                    "{label}({}{fragment})",
                    encode_markdown_destination(&space_target)
                )
            } else {
                continue;
            };
            let (start, end) = link_span(content, link)?;
            rewritten.push(SpaceRewrittenReference {
                source_path: path.to_string(),
                line,
                from: link.raw_text.clone(),
                to: replacement.clone(),
                reason: if anchor.is_some() {
                    "anchor"
                } else {
                    "space-path"
                },
            });
            replacements.push(LinkReplacement {
                start,
                end,
                text: replacement,
            });
        }
        let parsed = &parsed_pages[path];
        for block in &parsed.block_refs {
            let id = block.block_id_text.trim_start_matches('^');
            if !is_valid_anchor_name(id) {
                continue;
            }
            let start = block.block_id_byte_offset;
            let written = format!("^{id}");
            if content.get(start..start + written.len()) != Some(written.as_str()) {
                continue;
            }
            anchors.push(SpaceAnchor {
                source_path: path.to_string(),
                line: line_of(content, start),
                block_id: id.to_string(),
            });
            replacements.push(LinkReplacement {
                start,
                end: start + written.len(),
                text: format!("${id}"),
            });
        }
        let linked = apply_link_replacements(content, replacements);
        let text = transform_outbound(path, &linked, &mut outbound);
        let bytes = text.into_bytes();
        files.push(SpaceExportFile {
            path: page.space_path.clone(),
            source_path: path.to_string(),
            kind: SpaceFileKind::Page,
            bytes: bytes.len(),
            hash: hash_hex(&bytes),
            status: None,
            content: bytes,
        });
    }
    diagnostics.extend(outbound.into_iter().filter_map(
        |SpaceDiagnostic {
             path,
             kind,
             message,
         }| { (kind == "callout-kept").then(|| warning(&path, &kind, None, message)) },
    ));
    for (path, bytes) in attachments {
        files.push(SpaceExportFile {
            path: path.clone(),
            source_path: path,
            kind: SpaceFileKind::Attachment,
            bytes: bytes.len(),
            hash: hash_hex(&bytes),
            status: None,
            content: bytes,
        });
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));

    let required_runtime_capabilities = regions
        .iter()
        .filter(|region| region.action == SpaceRegionAction::Preserved)
        .filter_map(|region| capability(region.kind))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    diagnostics.sort();
    diagnostics.dedup();
    let mut combined = blake3::Hasher::new();
    for file in &files {
        combined.update(file.path.as_bytes());
        combined.update(&[0]);
        combined.update(file.hash.as_bytes());
        combined.update(&[0]);
    }
    let mut report = SpaceExportReport {
        path: String::new(),
        archive: false,
        dry_run: true,
        applied: false,
        ok: true,
        pages: files
            .iter()
            .filter(|file| file.kind == SpaceFileKind::Page)
            .count(),
        attachments: files
            .iter()
            .filter(|file| file.kind == SpaceFileKind::Attachment)
            .count(),
        output_hash: combined.finalize().to_hex().to_string(),
        files,
        removed: Vec::new(),
        rewritten_references: rewritten,
        anchors,
        executable_regions: regions,
        required_runtime_capabilities,
        diagnostics,
    };
    report.ok = report.errors() == 0;
    Ok(report)
}

#[derive(serde::Deserialize, Serialize)]
struct Manifest {
    files: Vec<String>,
}

fn is_archive(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

/// Writes a plan to `output`: a `.zip` archive, or a directory. A directory
/// must be new, empty, or hold an earlier export (its manifest); changed
/// files are rewritten in place, so a running `silverbullet publish` picks
/// them up, and files the earlier export wrote that left the selection are
/// removed. A dry run, or a plan with errors, writes nothing; the report
/// tells what would change.
///
/// # Errors
///
/// When the plan holds errors (unless dry), the output is a directory inside
/// the vault but outside hidden folders, the directory holds files of
/// something else, or writing fails.
pub fn write_silverbullet_space(
    paths: &VaultPaths,
    mut report: SpaceExportReport,
    output: &Path,
    dry_run: bool,
) -> Result<SpaceExportReport, AppError> {
    report.path = output.display().to_string();
    report.archive = is_archive(output);
    report.dry_run = dry_run;
    let absolute = absolute_path(output)?;
    let vault = absolute_path(paths.vault_root())?;
    // The scan would index pages written into the vault as notes, unless
    // they sit in a hidden folder; an archive is only an attachment.
    if let Ok(relative) = absolute.strip_prefix(&vault) {
        let hidden = relative
            .components()
            .any(|part| part.as_os_str().to_string_lossy().starts_with('.'));
        if !report.archive && !hidden {
            return Err(AppError::operation(format!(
                "`{}` lies inside the vault, where its pages would be indexed as notes; export to a directory outside the vault, a hidden folder such as `.exports/site`, or a `.zip` archive",
                output.display()
            )));
        }
    }
    if !report.ok && !dry_run {
        return Err(AppError::operation(format!(
            "the SilverBullet space export has {} error(s); run with --dry-run to see them",
            report.errors()
        )));
    }
    if report.archive {
        if !dry_run {
            write_archive(output, &report)?;
            report.applied = true;
        }
        return Ok(report);
    }
    let previous = read_manifest(output)?;
    let planned = report
        .files
        .iter()
        .map(|file| file.path.clone())
        .collect::<BTreeSet<_>>();
    report.removed = previous
        .iter()
        .filter(|path| !planned.contains(*path))
        .cloned()
        .collect();
    let mut changed = !report.removed.is_empty();
    for file in &mut report.files {
        let existing = fs::read(output.join(&file.path)).ok();
        let status = match existing {
            None => SpaceFileStatus::Created,
            Some(bytes) if bytes == file.content => SpaceFileStatus::Unchanged,
            Some(_) => SpaceFileStatus::Updated,
        };
        changed |= status != SpaceFileStatus::Unchanged;
        file.status = Some(status);
    }
    if dry_run {
        return Ok(report);
    }
    fs::create_dir_all(output).map_err(AppError::operation)?;
    for file in &report.files {
        if file.status == Some(SpaceFileStatus::Unchanged) {
            continue;
        }
        let target = output.join(&file.path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(AppError::operation)?;
        }
        let temporary = target.with_file_name(format!(
            ".{}.tmp",
            target
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("file")
        ));
        fs::write(&temporary, &file.content).map_err(AppError::operation)?;
        fs::rename(&temporary, &target).map_err(AppError::operation)?;
    }
    for path in &report.removed {
        let target = output.join(path);
        match fs::remove_file(&target) {
            Ok(()) => remove_empty_parents(output, &target),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(AppError::operation(error)),
        }
    }
    let manifest = serde_json::to_string_pretty(&Manifest {
        files: planned.into_iter().collect(),
    })
    .map_err(AppError::operation)?;
    fs::write(output.join(SPACE_EXPORT_MANIFEST), manifest + "\n").map_err(AppError::operation)?;
    report.applied = changed;
    Ok(report)
}

fn absolute_path(path: &Path) -> Result<PathBuf, AppError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(AppError::operation)?
            .join(path)
    };
    // Canonicalize the longest existing ancestor, so symlinks and `..` do
    // not hide a path inside the vault.
    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    while !existing.exists() {
        let Some(parent) = existing.parent() else {
            return Ok(absolute);
        };
        if let Some(name) = existing.file_name() {
            rest.push(name.to_os_string());
        }
        existing = parent;
    }
    let mut resolved = existing.canonicalize().map_err(AppError::operation)?;
    for name in rest.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

fn read_manifest(output: &Path) -> Result<Vec<String>, AppError> {
    let entries = match fs::read_dir(output) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(AppError::operation(error)),
    };
    let empty = entries.count() == 0;
    match fs::read_to_string(output.join(SPACE_EXPORT_MANIFEST)) {
        Ok(text) => {
            let manifest: Manifest = serde_json::from_str(&text).map_err(|error| {
                AppError::operation(format!(
                    "`{}` holds an unreadable {SPACE_EXPORT_MANIFEST}: {error}",
                    output.display()
                ))
            })?;
            Ok(manifest
                .files
                .into_iter()
                .filter(|path| is_safe_space_path(path))
                .collect())
        }
        Err(_) if empty => Ok(Vec::new()),
        Err(_) => Err(AppError::operation(format!(
            "`{}` is not empty and holds no earlier SilverBullet space export; choose a new or empty directory",
            output.display()
        ))),
    }
}

fn remove_empty_parents(root: &Path, file: &Path) {
    let mut current = file.parent();
    while let Some(directory) = current {
        if directory == root || fs::remove_dir(directory).is_err() {
            break;
        }
        current = directory.parent();
    }
}

fn write_archive(output: &Path, report: &SpaceExportReport) -> Result<(), AppError> {
    if let Some(parent) = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(AppError::operation)?;
    }
    let temporary = output.with_file_name(format!(
        ".{}.tmp",
        output
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("space.zip")
    ));
    let file = fs::File::create(&temporary).map_err(AppError::operation)?;
    let mut writer = zip::ZipWriter::new(file);
    // Fixed timestamps keep equal exports byte for byte equal.
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default());
    for entry in &report.files {
        writer
            .start_file(entry.path.as_str(), options)
            .map_err(AppError::operation)?;
        writer
            .write_all(&entry.content)
            .map_err(AppError::operation)?;
    }
    writer.finish().map_err(AppError::operation)?;
    fs::rename(&temporary, output).map_err(AppError::operation)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{execute_export_query, prepare_export_data};
    use tempfile::{tempdir, TempDir};
    use vulcan_core::{scan_vault, ScanMode};

    fn vault(files: &[(&str, &str)]) -> (TempDir, VaultPaths) {
        let temp = tempdir().expect("temporary directory");
        let root = temp.path().join("vault");
        fs::create_dir_all(root.join(".vulcan")).expect("vulcan directory");
        for (path, content) in files {
            let absolute = root.join(path);
            fs::create_dir_all(absolute.parent().expect("parent")).expect("fixture parent");
            fs::write(absolute, content).expect("fixture file");
        }
        let paths = VaultPaths::new(&root);
        scan_vault(&paths, ScanMode::Full).expect("fixture scan");
        (temp, paths)
    }

    fn plan_with(
        paths: &VaultPaths,
        query: Option<&str>,
        policies: SilverBulletSpaceExportConfig,
    ) -> SpaceExportReport {
        let report = execute_export_query(paths, query, None, None).expect("selection");
        let prepared = prepare_export_data(paths, &report, None, None).expect("prepared");
        plan_silverbullet_space(
            paths,
            prepared.notes,
            &SpaceExportOptions {
                whole_vault: query.is_none(),
                policies,
                evaluation: None,
                read_filter: None,
            },
        )
        .expect("plan")
    }

    fn plan(paths: &VaultPaths, query: Option<&str>) -> SpaceExportReport {
        plan_with(paths, query, SilverBulletSpaceExportConfig::default())
    }

    fn page<'a>(report: &'a SpaceExportReport, path: &str) -> &'a str {
        let file = report
            .files
            .iter()
            .find(|file| file.path == path)
            .unwrap_or_else(|| panic!("no `{path}` in {:?}", paths_of(report)));
        std::str::from_utf8(&file.content).expect("page text")
    }

    fn paths_of(report: &SpaceExportReport) -> Vec<&str> {
        report.files.iter().map(|file| file.path.as_str()).collect()
    }

    fn kinds(report: &SpaceExportReport, severity: SpaceDiagnosticSeverity) -> Vec<&str> {
        report
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == severity)
            .map(|diagnostic| diagnostic.kind.as_str())
            .collect()
    }

    fn snapshot(paths: &VaultPaths) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(directory: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(directory).expect("read dir") {
                let path = entry.expect("entry").path();
                if path.ends_with(".vulcan") {
                    continue;
                }
                if path.is_dir() {
                    walk(&path, files);
                } else {
                    files.insert(path.clone(), fs::read(&path).expect("read"));
                }
            }
        }
        let mut files = BTreeMap::new();
        walk(paths.vault_root(), &mut files);
        files
    }

    const VAULT: &[(&str, &str)] = &[
        (
            "Home.md",
            "# Home\n\nSee [[Projects]], [[Projects/Projects]], and [[Alpha#^intro]].\n\n> [!note] Heads up\n> body\n\n![[diagram.png]]\n",
        ),
        ("Projects/Projects.md", "# Projects\n\nThe folder note.\n"),
        ("Projects/Alpha.md", "Intro text ^intro\n\nOld ^123abc\n\nBack to [[Home]] and [[#^intro]].\n"),
        ("Projects/Deep/Beta.md", "Link to [[Alpha#^123abc]] and [[Alpha#Intro text]].\n"),
        ("diagram.png", "png bytes"),
        ("Library/Std.md", "```space-lua\nprint(1)\n```\n"),
    ];

    #[test]
    fn whole_vault_export_maps_paths_links_anchors_callouts_and_attachments() {
        let (_temp, paths) = vault(VAULT);
        let before = snapshot(&paths);
        let report = plan(&paths, None);
        assert_eq!(
            snapshot(&paths),
            before,
            "planning never writes to the vault"
        );
        assert!(report.ok, "{:#?}", report.diagnostics);
        assert_eq!(
            paths_of(&report),
            [
                "Home.md",
                "Projects.md",
                "Projects/Alpha.md",
                "Projects/Deep/Beta.md",
                "diagram.png"
            ]
        );
        assert_eq!((report.pages, report.attachments), (4, 1));
        let home = page(&report, "Home.md");
        // `[[Projects]]` reaches the moved folder note as written; the
        // path link does not, and the block reference becomes an anchor.
        assert!(
            home.contains("See [[Projects]], [[Projects|Projects/Projects]], and [[Projects/Alpha$intro|Alpha]]."),
            "{home}"
        );
        assert!(home.contains("> **note** Heads up\n> body"), "{home}");
        assert!(home.contains("![[diagram.png]]"), "{home}");
        let alpha = page(&report, "Projects/Alpha.md");
        assert!(
            alpha.starts_with("Intro text $intro\n\nOld ^123abc\n"),
            "{alpha}"
        );
        assert!(alpha.contains("[[Projects/Alpha$intro|intro]]"), "{alpha}");
        let beta = page(&report, "Projects/Deep/Beta.md");
        assert!(beta.contains("[[Projects/Alpha|Alpha]]"), "{beta}");
        assert!(beta.contains("[[Alpha#Intro text]]"), "{beta}");
        assert_eq!(
            kinds(&report, SpaceDiagnosticSeverity::Warning),
            ["library-skipped", "block-reference"]
        );
        assert_eq!(report.anchors.len(), 1);
        assert!(report
            .rewritten_references
            .iter()
            .any(|reference| reference.reason == "anchor"));
        assert!(report.required_runtime_capabilities.is_empty());
    }

    #[test]
    fn transclusions_and_markdown_links_reach_their_targets() {
        let (_temp, paths) = vault(&[
            ("Area/Area.md", "# Area\n"),
            ("Area/Deep/Leaf.md", "# Leaf\n"),
            (
                "Area/Deep/Mixed.md",
                "![[Area/Area]]\n\n![[Leaf#Leaf]]\n\n[up](Area/Area.md) and [leaf](Leaf.md)\n",
            ),
        ]);
        let report = plan(&paths, None);
        assert!(report.ok, "{:#?}", report.diagnostics);
        let mixed = page(&report, "Area/Deep/Mixed.md");
        assert!(
            mixed.starts_with("![[Area]]\n\n![[Leaf#Leaf]]\n"),
            "{mixed}"
        );
        assert!(mixed.contains("[up](/Area.md)"), "{mixed}");
        assert!(mixed.contains("[leaf](Leaf.md)"), "{mixed}");
    }

    #[test]
    fn plans_are_deterministic() {
        let (_temp, paths) = vault(VAULT);
        let first = plan(&paths, None);
        let second = plan(&paths, None);
        assert_eq!(first, second);
        assert_eq!(first.output_hash.len(), 64);
    }

    #[test]
    fn explicit_queries_restrict_the_selection_and_may_select_library_pages() {
        let (_temp, paths) = vault(VAULT);
        let report = plan(
            &paths,
            Some("from notes where file.path starts_with \"Library/\""),
        );
        assert!(report.ok, "{:#?}", report.diagnostics);
        assert_eq!(paths_of(&report), ["Library/Std.md"]);
        assert_eq!(report.required_runtime_capabilities, ["space-lua"]);
    }

    #[test]
    fn links_to_left_out_notes_fail_or_become_plain_text() {
        let (_temp, paths) = vault(VAULT);
        let query = Some("from notes where file.path = \"Projects/Deep/Beta.md\"");
        let refused = plan(&paths, query);
        assert!(!refused.ok);
        assert_eq!(
            kinds(&refused, SpaceDiagnosticSeverity::Error),
            ["excluded-target", "excluded-target"]
        );
        let plain = plan_with(
            &paths,
            query,
            SilverBulletSpaceExportConfig {
                excluded_targets: SpaceExcludedTargetPolicy::PlainText,
                ..SilverBulletSpaceExportConfig::default()
            },
        );
        assert!(plain.ok, "{:#?}", plain.diagnostics);
        let beta = page(&plain, "Projects/Deep/Beta.md");
        assert!(!beta.contains("[["), "{beta}");
    }

    #[test]
    fn missing_files_collisions_and_unsafe_paths_fail_the_plan() {
        let (_temp, paths) = vault(&[
            ("Gone.md", "![[missing.png]]\n"),
            ("Topic.md", "beside\n"),
            ("Topic/Topic.md", "inside\n"),
        ]);
        let report = plan(&paths, None);
        assert!(!report.ok);
        let errors = kinds(&report, SpaceDiagnosticSeverity::Error);
        assert!(errors.contains(&"missing-file"), "{errors:?}");
        assert!(errors.contains(&"collision"), "{errors:?}");
    }

    #[test]
    fn case_and_unicode_normalization_conflicts_collide() {
        let (_temp, paths) = vault(&[("Caf\u{e9}.md", "one\n"), ("Cafe\u{301}.md", "two\n")]);
        // APFS and other normalization-insensitive file systems keep only one of
        // the two names, so there is nothing to collide there.
        let names = std::fs::read_dir(paths.vault_root())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".md"))
            .count();
        if names < 2 {
            return;
        }
        let report = plan(&paths, None);
        assert_eq!(
            kinds(&report, SpaceDiagnosticSeverity::Error),
            ["collision"]
        );
    }

    #[test]
    fn every_folder_note_convention_lands_beside_its_folder() {
        for (config, note) in [
            ("", "Area/Area.md"),
            ("[folder_notes]\nname = \"index\"\n", "Area/index.md"),
            (
                "[folder_notes]\nplacement = \"outside\"\nname = \"{{folder_name}}\"\n",
                "Area.md",
            ),
            (
                "[folder_notes]\nplacement = \"outside\"\nname = \"_{{folder_name}}\"\n",
                "_Area.md",
            ),
        ] {
            let (_temp, paths) = vault(&[
                (".vulcan/config.toml", config),
                (note, "folder note\n"),
                ("Area/Child.md", "child\n"),
            ]);
            let report = plan(&paths, None);
            assert!(report.ok, "{config}: {:#?}", report.diagnostics);
            assert_eq!(paths_of(&report), ["Area.md", "Area/Child.md"], "{config}");
        }
    }

    const DYNAMIC: &[(&str, &str)] = &[
        ("Data.md", "---\nstatus: open\n---\n# Data\n"),
        (
            "Report.md",
            "# Report\n\n```dataview\nLIST FROM \"\"\n```\n\nAfter.\n\n```space-lua\nprint(1)\n```\n\nValue ${1 + 1}.\n",
        ),
    ];

    #[test]
    fn executable_content_follows_its_policy() {
        let (_temp, paths) = vault(DYNAMIC);
        let preserved = plan(&paths, None);
        assert!(preserved.ok);
        assert_eq!(page(&preserved, "Report.md"), DYNAMIC[1].1);
        assert_eq!(
            preserved.required_runtime_capabilities,
            ["dataview", "space-lua"]
        );
        assert_eq!(
            preserved
                .executable_regions
                .iter()
                .map(|region| region.kind)
                .collect::<Vec<_>>(),
            ["dataview", "space-lua", "lua-directive"]
        );

        let stripped = plan_with(
            &paths,
            None,
            SilverBulletSpaceExportConfig {
                queries: GeneratedContentPolicy::Strip,
                space_runtime: GeneratedContentPolicy::Strip,
                ..SilverBulletSpaceExportConfig::default()
            },
        );
        let text = page(&stripped, "Report.md");
        assert!(
            !text.contains("dataview") && !text.contains("space-lua"),
            "{text}"
        );
        assert!(!text.contains("${"), "{text}");
        assert!(stripped.required_runtime_capabilities.is_empty());

        let refused = plan_with(
            &paths,
            None,
            SilverBulletSpaceExportConfig {
                space_runtime: GeneratedContentPolicy::Error,
                ..SilverBulletSpaceExportConfig::default()
            },
        );
        assert!(!refused.ok);
        assert_eq!(
            kinds(&refused, SpaceDiagnosticSeverity::Error),
            ["executable-content", "executable-content"]
        );

        let evaluated = plan_with(
            &paths,
            None,
            SilverBulletSpaceExportConfig {
                queries: GeneratedContentPolicy::Evaluate,
                ..SilverBulletSpaceExportConfig::default()
            },
        );
        let text = page(&evaluated, "Report.md");
        assert!(
            text.contains("<!-- vulcan:projection dataview -->\n"),
            "{text}"
        );
        assert!(
            text.contains("<!-- /vulcan:projection -->\n\nAfter."),
            "{text}"
        );
        assert!(text.contains("- [[Data|Data]]\n"), "{text}");
        assert!(!text.contains("```dataview"), "{text}");
        assert!(text.contains("```space-lua"), "{text}");
    }

    #[test]
    fn space_runtime_content_is_never_evaluated() {
        let error = validate_space_export_policies(SilverBulletSpaceExportConfig {
            space_runtime: GeneratedContentPolicy::Evaluate,
            ..SilverBulletSpaceExportConfig::default()
        })
        .expect_err("refused");
        assert!(error.to_string().contains("never runs"), "{error}");
    }

    #[test]
    fn directory_exports_update_in_place_and_remove_what_left() {
        let (temp, paths) = vault(VAULT);
        let output = temp.path().join("site");
        let dry = write_silverbullet_space(&paths, plan(&paths, None), &output, true).expect("dry");
        assert!(!dry.applied && !output.exists());
        assert!(dry
            .files
            .iter()
            .all(|file| file.status == Some(SpaceFileStatus::Created)));

        let written =
            write_silverbullet_space(&paths, plan(&paths, None), &output, false).expect("write");
        assert!(written.applied);
        assert_eq!(
            fs::read_to_string(output.join("Projects.md")).expect("page"),
            "# Projects\n\nThe folder note.\n"
        );
        assert!(output.join(SPACE_EXPORT_MANIFEST).is_file());

        let again =
            write_silverbullet_space(&paths, plan(&paths, None), &output, false).expect("again");
        assert!(!again.applied);
        assert!(again
            .files
            .iter()
            .all(|file| file.status == Some(SpaceFileStatus::Unchanged)));

        fs::remove_file(paths.vault_root().join("Projects/Deep/Beta.md")).expect("remove");
        scan_vault(&paths, ScanMode::Incremental).expect("rescan");
        let shrunk =
            write_silverbullet_space(&paths, plan(&paths, None), &output, false).expect("shrunk");
        assert_eq!(shrunk.removed, ["Projects/Deep/Beta.md"]);
        assert!(!output.join("Projects/Deep").exists());
    }

    #[test]
    fn exports_refuse_foreign_directories_the_vault_and_plans_with_errors() {
        let (temp, paths) = vault(VAULT);
        let foreign = temp.path().join("foreign");
        fs::create_dir_all(&foreign).expect("foreign");
        fs::write(foreign.join("keep.md"), "mine").expect("file");
        let error = write_silverbullet_space(&paths, plan(&paths, None), &foreign, false)
            .expect_err("foreign directory");
        assert!(error.to_string().contains("not empty"), "{error}");
        assert_eq!(
            fs::read_to_string(foreign.join("keep.md")).expect("kept"),
            "mine"
        );

        let inside = paths.vault_root().join("site");
        let error = write_silverbullet_space(&paths, plan(&paths, None), &inside, false)
            .expect_err("inside the vault");
        assert!(error.to_string().contains("inside the vault"), "{error}");
        let hidden = paths.vault_root().join(".exports/site");
        write_silverbullet_space(&paths, plan(&paths, None), &hidden, false)
            .expect("a hidden folder is never indexed");
        let archive = paths.vault_root().join("exports/space.zip");
        write_silverbullet_space(&paths, plan(&paths, None), &archive, false)
            .expect("an archive is only an attachment");

        let failing = plan(
            &paths,
            Some("from notes where file.path = \"Projects/Deep/Beta.md\""),
        );
        let output = temp.path().join("out");
        let error =
            write_silverbullet_space(&paths, failing.clone(), &output, false).expect_err("errors");
        assert!(error.to_string().contains("error(s)"), "{error}");
        assert!(!output.exists());
        let dry =
            write_silverbullet_space(&paths, failing, &output, true).expect("dry run reports");
        assert!(!dry.ok);
    }

    #[test]
    fn archives_are_byte_for_byte_deterministic() {
        let (temp, paths) = vault(VAULT);
        let first = temp.path().join("one.zip");
        let second = temp.path().join("two.zip");
        write_silverbullet_space(&paths, plan(&paths, None), &first, false).expect("first");
        write_silverbullet_space(&paths, plan(&paths, None), &second, false).expect("second");
        assert_eq!(
            fs::read(&first).expect("one"),
            fs::read(&second).expect("two")
        );
        let mut archive = zip::ZipArchive::new(fs::File::open(&first).expect("open")).expect("zip");
        assert_eq!(archive.len(), 5);
        assert!(archive.by_name("Projects.md").is_ok());
    }
}
