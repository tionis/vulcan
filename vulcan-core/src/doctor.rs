use crate::dql::parse_dql_with_diagnostics;
use crate::link_diagnostics::{
    diagnose_link, LinkDiagnosticCode, LinkOutcome, LinkRepairSuggestion, TargetAnchors,
};
use crate::maintenance::{repair_fts, RepairFtsQuery};
use crate::parser::{LinkKind, OriginContext, RawLink};
use crate::scan::discover_relative_paths;
use crate::scan::parse_link_kind;
use crate::{initialize_vault, VaultPaths};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::fmt::{Display, Formatter};

mod links;
mod mkdocs;
pub use links::{
    link_target_key, DoctorFilter, DoctorGroupedLinkIssue, DoctorLinkGroup, DoctorLinkGroupBy,
    DoctorLinkGroups, DOCTOR_LINK_CODES,
};
pub use mkdocs::{
    MKDOCS_CONFIG_UNREADABLE, MKDOCS_LINK_OUTSIDE_DOCS, MKDOCS_NAV_MISSING, MKDOCS_NAV_OUTSIDE_DOCS,
};

#[derive(Debug)]
pub enum DoctorError {
    Init(crate::InitError),
    Maintenance(crate::MaintenanceError),
    Scan(crate::ScanError),
    Sqlite(rusqlite::Error),
}

impl Display for DoctorError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Init(error) => write!(formatter, "{error}"),
            Self::Maintenance(error) => write!(formatter, "{error}"),
            Self::Scan(error) => write!(formatter, "{error}"),
            Self::Sqlite(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for DoctorError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Init(error) => Some(error),
            Self::Maintenance(error) => Some(error),
            Self::Scan(error) => Some(error),
            Self::Sqlite(error) => Some(error),
        }
    }
}

impl From<crate::InitError> for DoctorError {
    fn from(error: crate::InitError) -> Self {
        Self::Init(error)
    }
}

impl From<crate::MaintenanceError> for DoctorError {
    fn from(error: crate::MaintenanceError) -> Self {
        Self::Maintenance(error)
    }
}

impl From<crate::ScanError> for DoctorError {
    fn from(error: crate::ScanError) -> Self {
        Self::Scan(error)
    }
}

impl From<rusqlite::Error> for DoctorError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    pub summary: DoctorSummary,
    pub unresolved_links: Vec<DoctorLinkIssue>,
    pub ambiguous_links: Vec<DoctorLinkIssue>,
    /// Links that reach their note but not the heading or block they name,
    /// or whose subpath is malformed (codes `missing-heading`,
    /// `missing-block`, `malformed-subpath`). Checked against the index when
    /// doctor runs, so a renamed heading shows without rescanning the notes
    /// that link to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broken_subpaths: Vec<DoctorLinkIssue>,
    pub broken_embeds: Vec<DoctorLinkIssue>,
    /// Canvas file nodes and group backgrounds naming a vault file that
    /// does not exist. Their unresolved links are reported here only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broken_canvas_refs: Vec<DoctorLinkIssue>,
    /// Auto Link Title placeholders (`[Fetching Title#a1b2](url)`) left
    /// when Obsidian closed before the title arrived (code
    /// `link-title-placeholder`). The link works; its text needs a title.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_title_placeholders: Vec<DoctorLinkIssue>,
    pub parse_failures: Vec<DoctorDiagnosticIssue>,
    /// Attachments the configured `[extraction]` command could not read
    /// when they were last scanned: they are indexed without text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extraction_failures: Vec<DoctorDiagnosticIssue>,
    pub type_mismatches: Vec<DoctorDiagnosticIssue>,
    pub unsupported_syntax: Vec<DoctorDiagnosticIssue>,
    pub stale_index_rows: Vec<String>,
    pub missing_index_rows: Vec<String>,
    pub orphan_notes: Vec<String>,
    pub orphan_assets: Vec<String>,
    pub html_links: Vec<DoctorDiagnosticIssue>,
    /// Conflict copies a file synchronizer left beside the original:
    /// Syncthing's (`Note.sync-conflict-20261123-101500-ABCDEFG.md`) and
    /// Seafile's (`Note.md (SFConflict me@example.com 2026-11-23-10-15-00)`).
    /// They are indexed like any file until someone merges and deletes them.
    pub sync_conflict_copies: Vec<String>,
    /// Plugin settings that risk calendar data: DAV passwords or tokens in
    /// `.obsidian/plugins/*/data.json`, which is usually synced, and one
    /// collection's tasks written by more than one tool.
    pub plugin_settings: Vec<DoctorDiagnosticIssue>,
    /// Problems in the vault's Vulcan configuration: files that do not parse
    /// (their settings are not applied) and keys that were ignored, such as
    /// ones a newer Vulcan wrote.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config: Vec<DoctorDiagnosticIssue>,
    /// Notes a permission profile's `publication` rules would refuse, so
    /// audience problems show before a publish attempt. Filled by the
    /// application layer, which owns the publication gate.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub audience: Vec<DoctorAudienceIssue>,
    /// Integration bindings routes would refuse or skip (for HedgeDoc:
    /// malformed values, bundled pages, unserved servers, shared notes).
    /// Filled by the application layer, which owns the connectors.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<DoctorDiagnosticIssue>,
    /// Generated navigation regions that are stale, malformed, or outside
    /// valid folder notes. Filled by the application layer, which owns the
    /// navigation planner's vault snapshot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub navigation: Vec<DoctorDiagnosticIssue>,
    /// Typed-relationship problems: registry entries that cannot be used,
    /// stray or malformed annotations, relationship properties holding
    /// values that are not links, duplicate and unresolved typed targets,
    /// drift between annotations and mirrored frontmatter, and a Wikilink
    /// Types registry that differs from `[relationships]` (codes in
    /// `docs/guide/relationships.md`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relationships: Vec<DoctorDiagnosticIssue>,
    /// Calendar and contact sources whose replica on this device is stale or
    /// failing, and UIDs held twice within or across sources (codes
    /// `stale-source`, `source-refresh-failed`, `duplicate-source-uid`).
    /// Filled by the application layer, which owns the replicas, for the
    /// sources the profile may read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<DoctorDiagnosticIssue>,
    /// Web co-editing on this device: documents that cannot save, text kept
    /// as recovery records, logs that could not be replayed, and a full log
    /// quota (codes `collab-unflushed`, `collab-recovery`,
    /// `collab-recovery-failed`, `collab-quota`). Filled by the application
    /// layer, which owns the co-editing store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collab: Vec<DoctorDiagnosticIssue>,
    /// Problems on the site MkDocs builds from the vault, for a vault that is
    /// or contains an MkDocs `docs_dir`: `nav` entries naming missing files
    /// or files outside `docs_dir`, and links from pages to vault files
    /// outside it (codes `mkdocs-nav-missing`, `mkdocs-nav-outside-docs`,
    /// `mkdocs-link-outside-docs`, `mkdocs-config-unreadable`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mkdocs: Vec<DoctorDiagnosticIssue>,
    /// Information, never an issue: task notes known only by their
    /// filename stem, and slugs more than one task note shares
    /// (`docs/specs/hub-attention.md` §6.1). Doctor never writes the slug.
    #[serde(default, skip_serializing_if = "DoctorTaskIdentity::is_empty")]
    pub task_identity: DoctorTaskIdentity,
    /// Information, never an issue: links in `[silverbullet]` space folders
    /// that SilverBullet and Obsidian resolve differently, so route
    /// transforms can rewrite only the links that need it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub silverbullet_links: Vec<DoctorSilverBulletLink>,
    /// The link issues grouped by folder, file, or target, when asked for
    /// (`vulcan doctor --group-by`). The sections above still list them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_groups: Option<DoctorLinkGroups>,
}

/// What `vulcan doctor` reports about task-note identity: information only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DoctorTaskIdentity {
    /// The property slugs are read from (`[tasknotes] id_property`).
    pub id_property: String,
    /// Task notes without that property, known by their filename stem.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub without_id: Vec<String>,
    /// Slugs shared by several task notes, with their paths: references to
    /// them are ambiguous and refused.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub duplicate_slugs: std::collections::BTreeMap<String, Vec<String>>,
    /// Task notes whose `id_property` cannot be a slug (too long, a path,
    /// a fraction, an integer too large to read back exactly), with the
    /// value: they are known by their filename stem instead.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub unusable_ids: std::collections::BTreeMap<String, String>,
    /// Task notes with neither a usable `id_property` nor a stem that can
    /// be a slug: no reference can name them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub without_slug: Vec<String>,
}

impl DoctorTaskIdentity {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.without_id.is_empty()
            && self.duplicate_slugs.is_empty()
            && self.unusable_ids.is_empty()
            && self.without_slug.is_empty()
    }
}

/// One note a profile's publication rules would refuse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorAudienceIssue {
    pub profile: String,
    pub document_path: String,
    pub rule: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorSummary {
    pub unresolved_links: usize,
    pub ambiguous_links: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub broken_subpaths: usize,
    pub broken_embeds: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub broken_canvas_refs: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub link_title_placeholders: usize,
    pub parse_failures: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub extraction_failures: usize,
    pub type_mismatches: usize,
    pub unsupported_syntax: usize,
    pub stale_index_rows: usize,
    pub missing_index_rows: usize,
    pub orphan_notes: usize,
    pub orphan_assets: usize,
    pub html_links: usize,
    pub sync_conflict_copies: usize,
    pub plugin_settings: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub config: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub audience: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub bindings: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub navigation: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub relationships: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sources: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub collab: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub mkdocs: usize,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorFixReport {
    pub dry_run: bool,
    pub issues_before: DoctorSummary,
    pub issues_after: Option<DoctorSummary>,
    pub fixes: Vec<DoctorFixAction>,
    pub suggestions: Vec<String>,
}

/// A link SilverBullet and Obsidian resolve differently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorSilverBulletLink {
    pub document_path: String,
    pub message: String,
    /// The link as written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte_offset: Option<usize>,
    /// The 1-based line of `byte_offset`, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(flatten)]
    pub disagreement: crate::silverbullet::LinkDisagreement,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorFixAction {
    pub kind: String,
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DoctorLinkIssue {
    pub document_path: Option<String>,
    pub message: String,
    pub target: Option<String>,
    pub matches: Vec<String>,
    /// Where the link starts in its note, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte_offset: Option<usize>,
    /// The 1-based line of `byte_offset`, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// The stable code of the problem (`unresolved-link`, `ambiguous-link`,
    /// `outside-vault-link`, `missing-heading`, `missing-block`,
    /// `malformed-subpath`, `broken-embed`, `broken-canvas-ref`), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The link's bytes in its note, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte_range: Option<DoctorByteRange>,
    /// The link as written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_text: Option<String>,
    /// The note a link with a broken subpath resolved to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
    /// The subpath as written: `Heading`, `Parent#Child`, or `^block`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    /// Repairs Vulcan proposes but never applies.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<LinkRepairSuggestion>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DoctorDiagnosticIssue {
    pub document_path: Option<String>,
    pub message: String,
    pub byte_range: Option<DoctorByteRange>,
    /// The 1-based line where `byte_range` starts, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// A stable code, for link problems (`missing-heading`, see
    /// [`crate::link_diagnostics::LinkDiagnosticCode`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Repairs Vulcan proposes but never applies.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<LinkRepairSuggestion>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DoctorByteRange {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexedDocument {
    id: String,
    path: String,
    extension: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoredDiagnostic {
    document_path: Option<String>,
    kind: String,
    message: String,
    detail: String,
}

pub fn doctor_vault(paths: &VaultPaths) -> Result<DoctorReport, DoctorError> {
    let on_disk_paths = discover_relative_paths(paths.vault_root())?
        .into_iter()
        .collect::<BTreeSet<_>>();

    let Some(connection) = open_existing_cache(paths)? else {
        let copies = on_disk_paths.clone();
        return empty_report(on_disk_paths)
            .with_sync_conflict_copies(&copies)
            .with_plugin_settings(paths)
            .with_config_diagnostics(paths)
            .with_notification_config_issues(paths)
            .with_mkdocs_issues(paths, None);
    };

    let indexed_documents = load_indexed_documents(&connection)?;
    let path_by_id = indexed_documents
        .iter()
        .map(|document| (document.id.clone(), document.path.clone()))
        .collect::<HashMap<_, _>>();
    let reconciliation = reconcile_paths(&indexed_documents, &on_disk_paths);
    let mut sections = classify_diagnostics(load_diagnostics(&connection)?, &path_by_id);
    sections
        .parse_failures
        .extend(load_dataview_parse_failures(&connection)?);
    sections.parse_failures.sort_by(|left, right| {
        left.document_path
            .cmp(&right.document_path)
            .then(left.message.cmp(&right.message))
    });
    let orphan_notes = load_orphan_notes(&connection, &indexed_documents, &reconciliation.on_disk)?;
    let broken_embeds = load_broken_embeds(&connection)?;
    let orphan_assets =
        load_orphan_assets(&connection, &indexed_documents, &reconciliation.on_disk)?;

    let silverbullet_links = std::mem::take(&mut sections.silverbullet_links);
    let extraction_failures = load_extraction_failures(&connection)?;
    let mut report = DoctorReport::new(
        sections.unresolved_links,
        sections.ambiguous_links,
        broken_embeds,
        sections.parse_failures,
        sections.type_mismatches,
        sections.unsupported_syntax,
        reconciliation.stale_index_rows,
        reconciliation.missing_index_rows,
        orphan_notes,
        orphan_assets,
        sections.html_links,
    )
    .with_sync_conflict_copies(&on_disk_paths)
    .with_plugin_settings(paths)
    .with_config_diagnostics(paths)
    .with_notification_config_issues(paths)
    .with_site_diagnostics(paths)
    .with_broken_canvas_refs(&connection)?
    .with_link_title_placeholders(&connection)?
    .with_task_identity(paths, &connection)?
    .with_link_checks(paths, &connection)?
    .with_relationship_issues(paths, &connection)?
    .with_mkdocs_issues(paths, Some(&connection))?;
    report.silverbullet_links = silverbullet_links;
    report.summary.extraction_failures = extraction_failures.len();
    report.extraction_failures = extraction_failures;
    fill_issue_lines(paths, &mut report);
    Ok(report)
}

pub fn doctor_fix(paths: &VaultPaths, dry_run: bool) -> Result<DoctorFixReport, DoctorError> {
    let before = doctor_vault(paths)?;
    let root_missing = !paths.vulcan_dir().exists();
    let plan = DoctorFixPlan {
        root_missing,
        needs_scaffold: root_missing
            || !paths.config_file().exists()
            || !paths.cache_db().exists()
            || !paths.gitignore_file().exists(),
        needs_scan: false,
        needs_fts_repair: false,
    };
    let plan = DoctorFixPlan {
        needs_scan: plan.needs_scaffold
            || before.summary.stale_index_rows > 0
            || before.summary.missing_index_rows > 0,
        needs_fts_repair: !plan.needs_scaffold && fts_repair_needed(paths)?,
        ..plan
    };
    let fixes = planned_fixes(plan);

    if dry_run {
        let issues_before = before.summary.clone();
        return Ok(DoctorFixReport {
            dry_run: true,
            issues_before,
            issues_after: None,
            fixes,
            suggestions: fix_suggestions(&before.summary),
        });
    }

    if plan.root_missing {
        return Err(DoctorError::Init(crate::InitError::Io(
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "missing {}. Run `vulcan init` in {} first",
                    paths.vulcan_dir().display(),
                    paths.vault_root().display()
                ),
            ),
        )));
    }

    if plan.needs_scaffold {
        initialize_vault(paths)?;
    }
    if plan.needs_scan {
        crate::scan_vault(paths, crate::ScanMode::Incremental)?;
    }
    if plan.needs_fts_repair {
        repair_fts(paths, &RepairFtsQuery { dry_run: false })?;
    }

    let after = doctor_vault(paths)?;
    Ok(DoctorFixReport {
        dry_run: false,
        issues_before: before.summary,
        issues_after: Some(after.summary.clone()),
        fixes,
        suggestions: fix_suggestions(&after.summary),
    })
}

fn empty_report(on_disk_paths: BTreeSet<String>) -> DoctorReport {
    DoctorReport::new(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        on_disk_paths.into_iter().collect(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    )
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy)]
struct DoctorFixPlan {
    root_missing: bool,
    needs_scaffold: bool,
    needs_scan: bool,
    needs_fts_repair: bool,
}

fn planned_fixes(plan: DoctorFixPlan) -> Vec<DoctorFixAction> {
    let mut fixes = Vec::new();
    if plan.needs_scaffold {
        fixes.push(DoctorFixAction {
            kind: "initialize".to_string(),
            description: if plan.root_missing {
                "Run `vulcan init` to create .vulcan scaffolding".to_string()
            } else {
                "Create or repair .vulcan scaffolding".to_string()
            },
        });
    }
    if plan.needs_scan {
        fixes.push(DoctorFixAction {
            kind: "scan".to_string(),
            description: "Refresh the cache from disk".to_string(),
        });
    }
    if plan.needs_fts_repair {
        fixes.push(DoctorFixAction {
            kind: "repair_fts".to_string(),
            description: "Rebuild the full-text search index from cached chunks".to_string(),
        });
    }
    fixes
}

fn fix_suggestions(summary: &DoctorSummary) -> Vec<String> {
    let mut suggestions = Vec::new();
    if summary.unresolved_links > 0 {
        suggestions.push(
            "Review unresolved links manually; automatic retargeting is not safe yet.".to_string(),
        );
    }
    if summary.broken_embeds > 0 {
        suggestions.push(
            "Repair broken attachment embeds or restore the missing asset files.".to_string(),
        );
    }
    if summary.ambiguous_links > 0 {
        suggestions
            .push("Disambiguate ambiguous links by using longer or explicit targets.".to_string());
    }
    if summary.broken_subpaths > 0 {
        suggestions.push(
            "Point broken heading and block links at an existing heading or block, or drop the subpath; each issue lists suggested replacements."
                .to_string(),
        );
    }
    if summary.parse_failures > 0 {
        suggestions.push(
            "Fix malformed frontmatter before expecting property queries to be correct."
                .to_string(),
        );
    }
    if summary.extraction_failures > 0 {
        suggestions.push(
            "Check the failing attachments and the `[extraction]` command; they are searchable again after a scan extracts them."
                .to_string(),
        );
    }
    if summary.type_mismatches > 0 {
        suggestions.push(
            "Normalize conflicting property types so Dataview-style comparisons stay predictable."
                .to_string(),
        );
    }
    if summary.unsupported_syntax > 0 {
        suggestions.push(
            "Review unsupported syntax warnings; some DataviewJS or comment-contained content will not evaluate."
                .to_string(),
        );
    }
    if summary.html_links > 0 {
        suggestions.push("Convert raw HTML links to Markdown or wikilinks if they should participate in the graph.".to_string());
    }
    if summary.link_title_placeholders > 0 {
        suggestions.push(
            "Replace leftover `Fetching Title#…` link text with the page title: `vulcan refactor link-titles` fills it in."
                .to_string(),
        );
    }
    suggestions
}

fn fts_repair_needed(paths: &VaultPaths) -> Result<bool, DoctorError> {
    let Some(connection) = open_existing_cache(paths)? else {
        return Ok(false);
    };
    let chunk_rows: i64 =
        connection.query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))?;
    let search_rows: i64 =
        connection.query_row("SELECT COUNT(*) FROM search_chunk_content", [], |row| {
            row.get(0)
        })?;
    Ok(chunk_rows != search_rows)
}

/// Whether `path` names a Syncthing conflict copy:
/// `<stem>.sync-conflict-<YYYYMMDD>-<HHMMSS>-<device>[.<ext>]`.
#[must_use]
pub fn is_sync_conflict_copy(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((_, rest)) = name.split_once(".sync-conflict-") else {
        return false;
    };
    let mut parts = rest.splitn(3, '-');
    let date = parts.next().unwrap_or_default();
    let time = parts.next().unwrap_or_default();
    let device = parts.next().unwrap_or_default();
    date.len() == 8
        && date.bytes().all(|byte| byte.is_ascii_digit())
        && time.len() == 6
        && time.bytes().all(|byte| byte.is_ascii_digit())
        && !device.is_empty()
}

/// Whether `path` names a Seafile conflict copy:
/// `<name> (SFConflict <account> <YYYY-MM-DD-HH-MM-SS>)` followed by nothing,
/// a `-<N>` counter (Seafile Sync Improved, which keeps the suffix after the
/// extension), or `.<ext>` (the Seafile desktop client, which puts it before).
#[must_use]
pub fn is_seafile_conflict_copy(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((stem, rest)) = name.split_once(" (SFConflict ") else {
        return false;
    };
    let Some((inner, tail)) = rest.split_once(')') else {
        return false;
    };
    let Some((account, stamp)) = inner.rsplit_once(' ') else {
        return false;
    };
    let stamp_ok = stamp.len() == 19
        && stamp.bytes().enumerate().all(|(index, byte)| {
            if [4, 7, 10, 13, 16].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        });
    let tail_ok = tail.is_empty()
        || tail.strip_prefix('-').is_some_and(|counter| {
            !counter.is_empty() && counter.bytes().all(|b| b.is_ascii_digit())
        })
        || tail
            .strip_prefix('.')
            .is_some_and(|extension| !extension.is_empty() && !extension.contains(' '));
    !stem.is_empty() && !account.trim().is_empty() && stamp_ok && tail_ok
}

/// Whether a link's text is the placeholder Auto Link Title writes while it
/// fetches a title: `Fetching Title#` and a short id of letters and digits.
#[must_use]
pub fn is_link_title_placeholder(text: &str) -> bool {
    text.strip_prefix("Fetching Title#").is_some_and(|id| {
        !id.is_empty() && id.len() <= 16 && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

impl DoctorReport {
    /// Attach generated-navigation issues found by the planner.
    #[must_use]
    pub fn with_navigation_issues(mut self, issues: Vec<DoctorDiagnosticIssue>) -> Self {
        self.summary.navigation = issues.len();
        self.navigation = issues;
        self
    }

    /// Typed-relationship findings, from the index and `[relationships]`.
    fn with_relationship_issues(
        mut self,
        paths: &VaultPaths,
        connection: &Connection,
    ) -> Result<Self, DoctorError> {
        let config = crate::load_vault_config(paths).config;
        let issues = crate::relationships::doctor::relationship_doctor_issues(
            paths,
            connection,
            &config.relationships,
        )?;
        self.summary.relationships = issues.len();
        self.relationships = issues;
        Ok(self)
    }

    /// Attach web co-editing issues found in the co-editing store.
    #[must_use]
    pub fn with_collab_issues(mut self, issues: Vec<DoctorDiagnosticIssue>) -> Self {
        self.summary.collab = issues.len();
        self.collab = issues;
        self
    }

    /// MkDocs publication problems, for a vault an MkDocs project publishes.
    fn with_mkdocs_issues(
        mut self,
        paths: &VaultPaths,
        connection: Option<&Connection>,
    ) -> Result<Self, DoctorError> {
        self.mkdocs = mkdocs::mkdocs_issues(paths, connection)?;
        self.summary.mkdocs = self.mkdocs.len();
        Ok(self)
    }

    /// Attach calendar and contact source issues found in the replicas.
    #[must_use]
    pub fn with_source_issues(mut self, issues: Vec<DoctorDiagnosticIssue>) -> Self {
        self.summary.sources = issues.len();
        self.sources = issues;
        self
    }

    /// Attach integration binding issues found by the connectors.
    #[must_use]
    pub fn with_binding_issues(mut self, issues: Vec<DoctorDiagnosticIssue>) -> Self {
        self.summary.bindings = issues.len();
        self.bindings = issues;
        self
    }

    /// Attach audience issues found by the publication rules.
    #[must_use]
    pub fn with_audience_issues(mut self, issues: Vec<DoctorAudienceIssue>) -> Self {
        self.summary.audience = issues.len();
        self.audience = issues;
        self
    }

    /// Codes, byte ranges, and repair suggestions for the stored unresolved
    /// and ambiguous links, and the subpath problems of resolved links,
    /// checked against the indexed headings and block ids of their targets.
    /// A canvas file node's subpath is checked too, its range the node's
    /// `subpath` string in the JSON.
    fn with_link_checks(
        mut self,
        paths: &VaultPaths,
        connection: &Connection,
    ) -> Result<Self, DoctorError> {
        let links = load_checked_links(connection)?;
        let silverbullet_refs = load_silverbullet_refs(connection)?;
        // Links in SilverBullet space folders follow SilverBullet's rules,
        // checked below instead of Obsidian's.
        let silverbullet_sites = silverbullet_refs
            .iter()
            .map(|reference| (reference.source_path.as_str(), reference.byte_offset))
            .collect::<HashSet<_>>();
        let anchors = load_target_anchors(
            connection,
            links
                .iter()
                .filter(|link| link.target_is_note)
                .filter_map(|link| link.resolved_id.as_deref()),
        )?;
        self.describe_link_issues(&links, &silverbullet_sites);
        let mut canvas_sources = HashMap::<&str, Option<String>>::new();
        for checked in &links {
            let (Some(resolved_path), true) = (
                checked.resolved_path.as_deref(),
                checked.link.target_heading.is_some() || checked.link.target_block.is_some(),
            ) else {
                continue;
            };
            if silverbullet_sites
                .contains(&(checked.source_path.as_str(), checked.link.byte_offset))
            {
                continue;
            }
            let outcome = LinkOutcome::Resolved {
                path: resolved_path,
                anchors: checked
                    .resolved_id
                    .as_deref()
                    .filter(|_| checked.target_is_note)
                    .map(|id| anchors.get(id).unwrap_or(&EMPTY_ANCHORS)),
            };
            let Some(mut diagnostic) = diagnose_link(&checked.source_path, &checked.link, &outcome)
            else {
                continue;
            };
            if checked.link.link_kind == LinkKind::CanvasFileRef {
                let source = canvas_sources
                    .entry(checked.source_path.as_str())
                    .or_insert_with(|| {
                        crate::paths::secure_read_to_string(
                            paths.vault_root(),
                            std::path::Path::new(&checked.source_path),
                        )
                        .ok()
                    });
                if let Some(literal) = source.as_deref().and_then(|source| {
                    crate::canvas::node_string_literal_at(
                        source,
                        checked.link.byte_offset,
                        "subpath",
                    )
                }) {
                    diagnostic.byte_range = literal.start + 1..literal.end - 1;
                }
            }
            self.broken_subpaths.push(DoctorLinkIssue {
                document_path: Some(checked.source_path.clone()),
                message: diagnostic.message,
                target: diagnostic.target,
                matches: Vec::new(),
                byte_offset: Some(diagnostic.byte_range.start),
                line: None,
                code: Some(diagnostic.code.as_str().to_string()),
                byte_range: Some(DoctorByteRange {
                    start: diagnostic.byte_range.start,
                    end: diagnostic.byte_range.end,
                }),
                raw_text: Some(diagnostic.raw_text),
                resolved_path: diagnostic.resolved_path,
                subpath: diagnostic.subpath,
                suggestions: diagnostic.suggestions,
            });
        }
        self.check_silverbullet_subpaths(paths, connection, &silverbullet_refs)?;
        self.summary.broken_subpaths = self.broken_subpaths.len();
        Ok(self)
    }

    /// Byte ranges, raw text, and repair suggestions for the stored
    /// unresolved and ambiguous links. Links in SilverBullet space folders
    /// get no Obsidian suggestions (a missing `$anchor` is no note to create).
    fn describe_link_issues(
        &mut self,
        links: &[CheckedLink],
        silverbullet_sites: &HashSet<(&str, usize)>,
    ) {
        let by_site = links
            .iter()
            .map(|link| ((link.source_path.as_str(), link.link.byte_offset), link))
            .collect::<HashMap<_, _>>();
        for issue in self
            .unresolved_links
            .iter_mut()
            .chain(self.ambiguous_links.iter_mut())
        {
            let (Some(path), Some(offset)) = (issue.document_path.as_deref(), issue.byte_offset)
            else {
                continue;
            };
            let Some(checked) = by_site.get(&(path, offset)) else {
                continue;
            };
            if silverbullet_sites.contains(&(path, offset)) {
                issue.byte_range = Some(DoctorByteRange {
                    start: offset,
                    end: offset + checked.link.raw_text.len(),
                });
                issue.raw_text = Some(checked.link.raw_text.clone());
                continue;
            }
            let outcome = match issue.code.as_deref() {
                Some("ambiguous-link") => LinkOutcome::Ambiguous(issue.matches.clone()),
                Some("outside-vault-link") => LinkOutcome::OutsideVault,
                _ => LinkOutcome::Unresolved,
            };
            if let Some(diagnostic) = diagnose_link(path, &checked.link, &outcome) {
                issue.byte_range = Some(DoctorByteRange {
                    start: diagnostic.byte_range.start,
                    end: diagnostic.byte_range.end,
                });
                issue.raw_text = Some(diagnostic.raw_text);
                issue.subpath = diagnostic.subpath;
                issue.suggestions = diagnostic.suggestions;
            }
        }
    }

    /// Checks the header, anchor, and position details of SilverBullet
    /// references against the indexed headers and anchors of the pages they
    /// reached, and positions against the page text.
    fn check_silverbullet_subpaths(
        &mut self,
        paths: &VaultPaths,
        connection: &Connection,
        references: &[SilverBulletCheckedRef],
    ) -> Result<(), DoctorError> {
        use crate::link_diagnostics::{diagnose_silverbullet_subpath, SilverBulletPage};
        let checked = references
            .iter()
            .filter(|reference| reference.target_is_note)
            .filter_map(|reference| {
                let parsed = crate::silverbullet::parse_ref(&reference.reference_text)?;
                parsed.detail.is_some().then_some((reference, parsed))
            })
            .collect::<Vec<_>>();
        let targets = load_silverbullet_targets(
            connection,
            checked
                .iter()
                .filter_map(|(reference, _)| reference.resolved_id.as_deref()),
        )?;
        let mut sources = HashMap::<&str, Option<String>>::new();
        let empty = SilverBulletTargets::default();
        for (reference, parsed) in checked {
            let (Some(id), Some(resolved_path)) = (
                reference.resolved_id.as_deref(),
                reference.resolved_path.as_deref(),
            ) else {
                continue;
            };
            let page = targets.get(id).unwrap_or(&empty);
            let source = match parsed.detail {
                Some(
                    crate::silverbullet::RefDetail::Position(_)
                    | crate::silverbullet::RefDetail::LineColumn { .. },
                ) => sources
                    .entry(resolved_path)
                    .or_insert_with(|| {
                        crate::paths::secure_read_to_string(
                            paths.vault_root(),
                            std::path::Path::new(resolved_path),
                        )
                        .ok()
                    })
                    .as_deref(),
                _ => None,
            };
            let Some(diagnostic) = diagnose_silverbullet_subpath(
                &reference.raw_text,
                reference.byte_offset,
                &reference.reference_text,
                &parsed,
                resolved_path,
                &SilverBulletPage {
                    headers: &page.headers,
                    anchors: &page.anchors,
                    source,
                },
            ) else {
                continue;
            };
            self.broken_subpaths.push(DoctorLinkIssue {
                document_path: Some(reference.source_path.clone()),
                message: diagnostic.message,
                target: diagnostic.target,
                matches: Vec::new(),
                byte_offset: Some(diagnostic.byte_range.start),
                line: None,
                code: Some(diagnostic.code.as_str().to_string()),
                byte_range: Some(DoctorByteRange {
                    start: diagnostic.byte_range.start,
                    end: diagnostic.byte_range.end,
                }),
                raw_text: Some(diagnostic.raw_text),
                resolved_path: diagnostic.resolved_path,
                subpath: diagnostic.subpath,
                suggestions: diagnostic.suggestions,
            });
        }
        Ok(())
    }

    fn with_task_identity(
        mut self,
        paths: &VaultPaths,
        connection: &Connection,
    ) -> Result<Self, DoctorError> {
        let id_property = crate::config::load_vault_config(paths)
            .config
            .tasknotes
            .id_property;
        let mut by_slug = std::collections::BTreeMap::<String, Vec<String>>::new();
        for identity in crate::tasknotes::tasknote_identities(connection, &id_property)? {
            if !identity.has_id {
                self.task_identity.without_id.push(identity.path.clone());
            }
            if let Some(value) = identity.unusable_id {
                self.task_identity
                    .unusable_ids
                    .insert(identity.path.clone(), value);
            }
            match identity.slug {
                Some(slug) => by_slug.entry(slug).or_default().push(identity.path),
                None => self.task_identity.without_slug.push(identity.path),
            }
        }
        by_slug.retain(|_, paths| paths.len() > 1);
        self.task_identity.duplicate_slugs = by_slug;
        if !self.task_identity.is_empty() {
            self.task_identity.id_property = id_property;
        }
        Ok(self)
    }

    fn with_sync_conflict_copies<'a>(
        mut self,
        on_disk: impl IntoIterator<Item = &'a String>,
    ) -> Self {
        self.sync_conflict_copies = on_disk
            .into_iter()
            .filter(|path| is_sync_conflict_copy(path) || is_seafile_conflict_copy(path))
            .cloned()
            .collect();
        self.summary.sync_conflict_copies = self.sync_conflict_copies.len();
        self
    }

    fn with_plugin_settings(mut self, paths: &VaultPaths) -> Self {
        self.plugin_settings =
            crate::pim::plugin_settings::plugin_settings_issues(paths.vault_root());
        self.summary.plugin_settings = self.plugin_settings.len();
        self
    }

    fn with_config_diagnostics(mut self, paths: &VaultPaths) -> Self {
        self.config = crate::config::load_vault_config(paths)
            .diagnostics
            .into_iter()
            .map(|diagnostic| DoctorDiagnosticIssue {
                document_path: Some(
                    diagnostic
                        .path
                        .strip_prefix(paths.vault_root())
                        .unwrap_or(&diagnostic.path)
                        .to_string_lossy()
                        .replace('\\', "/"),
                ),
                message: diagnostic.message,
                byte_range: None,
                line: None,
                ..Default::default()
            })
            .collect();
        self.summary.config = self.config.len();
        self
    }

    /// Problems in `[notifications]` (unknown kinds and channels, email
    /// routes without an address, times that do not parse), reported with
    /// the configuration under code `notification-config`.
    fn with_notification_config_issues(self, paths: &VaultPaths) -> Self {
        let issues = crate::config::load_vault_config(paths)
            .config
            .notifications
            .issues()
            .into_iter()
            .map(|issue| DoctorDiagnosticIssue {
                document_path: Some(".vulcan/config.toml".to_string()),
                message: format!("`{}` {}", issue.key, issue.message),
                code: Some("notification-config".to_string()),
                ..Default::default()
            })
            .collect();
        self.with_config_issues(issues)
    }

    /// Adds configuration problems found elsewhere, such as this device's
    /// notification channels, which the application layer checks.
    #[must_use]
    pub fn with_config_issues(mut self, issues: Vec<DoctorDiagnosticIssue>) -> Self {
        self.config.extend(issues);
        self.summary.config = self.config.len();
        self
    }

    /// Sites whose root, home or selection does not hold up against the
    /// index, reported with the configuration.
    fn with_site_diagnostics(mut self, paths: &VaultPaths) -> Self {
        let sites = crate::config::load_vault_config(paths).config.sites;
        self.config.extend(
            crate::sites::site_diagnostics(paths, &sites)
                .into_iter()
                .map(|message| DoctorDiagnosticIssue {
                    document_path: Some(".vulcan/config.toml".to_string()),
                    message,
                    byte_range: None,
                    line: None,
                    ..Default::default()
                }),
        );
        self.summary.config = self.config.len();
        self
    }

    /// Canvas file references whose file is not in the vault.
    fn with_broken_canvas_refs(mut self, connection: &Connection) -> Result<Self, DoctorError> {
        let mut statement = connection.prepare(
            "SELECT source.path, links.target_path_candidate, links.byte_offset
             FROM links
             JOIN documents AS source ON source.id = links.source_document_id
             WHERE links.link_kind = 'canvas_file_ref'
               AND links.resolved_target_id IS NULL
               AND links.target_path_candidate IS NOT NULL
             ORDER BY source.path, links.byte_offset",
        )?;
        let rows = statement.query_map([], |row| {
            let target = row.get::<_, String>(1)?;
            Ok(DoctorLinkIssue {
                document_path: Some(row.get(0)?),
                message: format!("Broken canvas reference: {target}"),
                target: Some(target.clone()),
                byte_offset: usize::try_from(row.get::<_, i64>(2)?).ok(),
                code: Some("broken-canvas-ref".to_string()),
                raw_text: Some(target),
                ..DoctorLinkIssue::default()
            })
        })?;
        self.broken_canvas_refs = rows.collect::<Result<_, _>>()?;
        self.summary.broken_canvas_refs = self.broken_canvas_refs.len();
        Ok(self)
    }

    /// Links whose text is still an Auto Link Title placeholder.
    fn with_link_title_placeholders(
        mut self,
        connection: &Connection,
    ) -> Result<Self, DoctorError> {
        let mut statement = connection.prepare(
            "SELECT source.path, links.raw_text, links.display_text, links.byte_offset
             FROM links
             JOIN documents AS source ON source.id = links.source_document_id
             WHERE links.link_kind = 'external'
               AND links.display_text LIKE 'Fetching Title#%'
             ORDER BY source.path, links.byte_offset",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        self.link_title_placeholders = Vec::new();
        for row in rows {
            let (path, raw_text, display_text, offset) = row?;
            if !is_link_title_placeholder(&display_text) {
                continue;
            }
            let url = raw_text
                .strip_suffix(')')
                .and_then(|rest| rest.rsplit_once("]("))
                .map(|(_, url)| url.trim().to_string());
            self.link_title_placeholders.push(DoctorLinkIssue {
                document_path: Some(path),
                message: format!(
                    "Auto Link Title placeholder instead of a title: {}",
                    url.as_deref().unwrap_or(&raw_text)
                ),
                target: url,
                byte_offset: usize::try_from(offset).ok(),
                code: Some("link-title-placeholder".to_string()),
                raw_text: Some(raw_text),
                ..DoctorLinkIssue::default()
            });
        }
        self.summary.link_title_placeholders = self.link_title_placeholders.len();
        Ok(self)
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        unresolved_links: Vec<DoctorLinkIssue>,
        ambiguous_links: Vec<DoctorLinkIssue>,
        broken_embeds: Vec<DoctorLinkIssue>,
        parse_failures: Vec<DoctorDiagnosticIssue>,
        type_mismatches: Vec<DoctorDiagnosticIssue>,
        unsupported_syntax: Vec<DoctorDiagnosticIssue>,
        stale_index_rows: Vec<String>,
        missing_index_rows: Vec<String>,
        orphan_notes: Vec<String>,
        orphan_assets: Vec<String>,
        html_links: Vec<DoctorDiagnosticIssue>,
    ) -> Self {
        Self {
            summary: DoctorSummary {
                unresolved_links: unresolved_links.len(),
                ambiguous_links: ambiguous_links.len(),
                broken_subpaths: 0,
                broken_embeds: broken_embeds.len(),
                broken_canvas_refs: 0,
                link_title_placeholders: 0,
                parse_failures: parse_failures.len(),
                extraction_failures: 0,
                type_mismatches: type_mismatches.len(),
                unsupported_syntax: unsupported_syntax.len(),
                stale_index_rows: stale_index_rows.len(),
                missing_index_rows: missing_index_rows.len(),
                orphan_notes: orphan_notes.len(),
                orphan_assets: orphan_assets.len(),
                html_links: html_links.len(),
                sync_conflict_copies: 0,
                plugin_settings: 0,
                config: 0,
                audience: 0,
                bindings: 0,
                navigation: 0,
                relationships: 0,
                sources: 0,
                collab: 0,
                mkdocs: 0,
            },
            unresolved_links,
            ambiguous_links,
            broken_subpaths: Vec::new(),
            broken_embeds,
            broken_canvas_refs: Vec::new(),
            link_title_placeholders: Vec::new(),
            parse_failures,
            extraction_failures: Vec::new(),
            type_mismatches,
            unsupported_syntax,
            stale_index_rows,
            missing_index_rows,
            orphan_notes,
            orphan_assets,
            html_links,
            sync_conflict_copies: Vec::new(),
            plugin_settings: Vec::new(),
            config: Vec::new(),
            audience: Vec::new(),
            bindings: Vec::new(),
            task_identity: DoctorTaskIdentity::default(),
            navigation: Vec::new(),
            relationships: Vec::new(),
            silverbullet_links: Vec::new(),
            sources: Vec::new(),
            collab: Vec::new(),
            mkdocs: Vec::new(),
            link_groups: None,
        }
    }
}

/// Paths of indexed documents that may have diagnostics, sorted, without
/// the full doctor walk: those with stored diagnostics (parse problems and
/// unresolved or ambiguous links) and those with heading or block links,
/// whose subpaths are only checked against their targets on demand.
pub fn diagnostic_candidate_documents(paths: &VaultPaths) -> Result<Vec<String>, DoctorError> {
    let Some(connection) = open_existing_cache(paths)? else {
        return Ok(Vec::new());
    };
    let mut statement = connection.prepare(
        "
        SELECT documents.path
        FROM diagnostics
        JOIN documents ON documents.id = diagnostics.document_id
        UNION
        SELECT documents.path
        FROM links
        JOIN documents ON documents.id = links.source_document_id
        WHERE links.target_heading IS NOT NULL OR links.target_block IS NOT NULL
        ORDER BY 1
        ",
    )?;
    let rows = statement.query_map([], |row| row.get(0))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(DoctorError::from)
}

pub(crate) fn open_existing_cache(paths: &VaultPaths) -> Result<Option<Connection>, DoctorError> {
    if !paths.cache_db().exists() {
        return Ok(None);
    }

    Ok(Some(crate::open_cache_connection(paths)?))
}

struct Reconciliation {
    stale_index_rows: Vec<String>,
    missing_index_rows: Vec<String>,
    on_disk: HashSet<String>,
}

fn reconcile_paths(
    indexed_documents: &[IndexedDocument],
    on_disk_paths: &BTreeSet<String>,
) -> Reconciliation {
    let indexed_paths = indexed_documents
        .iter()
        .map(|document| document.path.clone())
        .collect::<BTreeSet<_>>();

    Reconciliation {
        stale_index_rows: indexed_paths.difference(on_disk_paths).cloned().collect(),
        missing_index_rows: on_disk_paths.difference(&indexed_paths).cloned().collect(),
        on_disk: on_disk_paths.iter().cloned().collect(),
    }
}

fn load_indexed_documents(connection: &Connection) -> Result<Vec<IndexedDocument>, DoctorError> {
    let mut statement =
        connection.prepare("SELECT id, path, extension FROM documents ORDER BY path")?;
    let rows = statement.query_map([], |row| {
        Ok(IndexedDocument {
            id: row.get(0)?,
            path: row.get(1)?,
            extension: row.get(2)?,
        })
    })?;

    rows.collect::<Result<Vec<_>, _>>()
        .map_err(DoctorError::from)
}

fn load_diagnostics(connection: &Connection) -> Result<Vec<StoredDiagnostic>, DoctorError> {
    let mut statement = connection.prepare(
        "
        SELECT documents.path, diagnostics.kind, diagnostics.message, diagnostics.detail
        FROM diagnostics
        LEFT JOIN documents ON documents.id = diagnostics.document_id
        ORDER BY documents.path, diagnostics.created_at, diagnostics.id
        ",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(StoredDiagnostic {
            document_path: row.get(0)?,
            kind: row.get(1)?,
            message: row.get(2)?,
            detail: row.get(3)?,
        })
    })?;

    rows.collect::<Result<Vec<_>, _>>()
        .map_err(DoctorError::from)
}

fn load_orphan_notes(
    connection: &Connection,
    indexed_documents: &[IndexedDocument],
    paths_on_disk: &HashSet<String>,
) -> Result<Vec<String>, DoctorError> {
    let mut statement = connection.prepare(
        "
        SELECT source_document_id, resolved_target_id, link_kind
        FROM links
        ",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;

    let mut outbound = HashSet::new();
    let mut inbound = HashSet::new();
    for row in rows {
        let (source_document_id, resolved_target_id, link_kind) = row?;
        if link_kind == "external" {
            continue;
        }

        outbound.insert(source_document_id);
        if let Some(target_document_id) = resolved_target_id {
            inbound.insert(target_document_id);
        }
    }

    let mut orphan_notes = indexed_documents
        .iter()
        .filter(|document| document.extension == "md")
        .filter(|document| paths_on_disk.contains(&document.path))
        .filter(|document| !outbound.contains(&document.id) && !inbound.contains(&document.id))
        .map(|document| document.path.clone())
        .collect::<Vec<_>>();
    orphan_notes.sort();
    Ok(orphan_notes)
}

fn load_broken_embeds(connection: &Connection) -> Result<Vec<DoctorLinkIssue>, DoctorError> {
    let mut statement = connection.prepare(
        "
        SELECT source.path, links.target_path_candidate, links.byte_offset
        FROM links
        JOIN documents AS source ON source.id = links.source_document_id
        WHERE links.link_kind = 'embed'
          AND links.resolved_target_id IS NULL
          AND links.target_path_candidate IS NOT NULL
        ORDER BY source.path, links.byte_offset
        ",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(DoctorLinkIssue {
            document_path: Some(row.get(0)?),
            message: format!("Broken embed target: {}", row.get::<_, String>(1)?),
            target: row.get(1)?,
            matches: Vec::new(),
            byte_offset: row
                .get::<_, i64>(2)
                .ok()
                .and_then(|offset| usize::try_from(offset).ok()),
            line: None,
            code: Some("broken-embed".to_string()),
            ..Default::default()
        })
    })?;

    let issues = rows
        .filter_map(Result::ok)
        .filter(|issue| {
            issue
                .target
                .as_deref()
                .is_some_and(is_attachment_target_candidate)
        })
        .collect::<Vec<_>>();
    Ok(issues)
}

fn load_orphan_assets(
    connection: &Connection,
    indexed_documents: &[IndexedDocument],
    paths_on_disk: &HashSet<String>,
) -> Result<Vec<String>, DoctorError> {
    let mut statement = connection.prepare(
        "
        SELECT DISTINCT resolved_target_id
        FROM links
        WHERE resolved_target_id IS NOT NULL
        ",
    )?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let referenced_asset_ids = rows.collect::<Result<HashSet<_>, _>>()?;

    let mut orphan_assets = indexed_documents
        .iter()
        // Linking to an attachment (e.g. a thumbnail linking to its full-size
        // image) uses it as much as embedding does. Scripts, configs and other
        // non-media files are not attachments, so they are never orphans.
        .filter(|document| is_attachment_target_candidate(&document.path))
        .filter(|document| paths_on_disk.contains(&document.path))
        .filter(|document| !referenced_asset_ids.contains(&document.id))
        .map(|document| document.path.clone())
        .collect::<Vec<_>>();
    orphan_assets.sort();
    Ok(orphan_assets)
}

/// Whether `target` names a media attachment (image, audio, video, PDF), the
/// files `doctor` reports as orphans when nothing links them.
#[must_use]
pub fn is_attachment_target_candidate(target: &str) -> bool {
    target
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| {
            matches!(
                extension.as_str(),
                "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "svg"
                    | "pdf"
                    | "mp3"
                    | "wav"
                    | "ogg"
                    | "m4a"
                    | "mp4"
                    | "mov"
                    | "avi"
                    | "mkv"
                    | "webm"
                    | "flac"
                    | "bmp"
                    | "tif"
                    | "tiff"
                    | "avif"
            )
        })
}

struct DiagnosticSections {
    silverbullet_links: Vec<DoctorSilverBulletLink>,
    unresolved_links: Vec<DoctorLinkIssue>,
    ambiguous_links: Vec<DoctorLinkIssue>,
    parse_failures: Vec<DoctorDiagnosticIssue>,
    type_mismatches: Vec<DoctorDiagnosticIssue>,
    unsupported_syntax: Vec<DoctorDiagnosticIssue>,
    html_links: Vec<DoctorDiagnosticIssue>,
}

fn classify_diagnostics(
    diagnostics: Vec<StoredDiagnostic>,
    path_by_id: &HashMap<String, String>,
) -> DiagnosticSections {
    let mut sections = DiagnosticSections {
        silverbullet_links: Vec::new(),
        unresolved_links: Vec::new(),
        ambiguous_links: Vec::new(),
        parse_failures: Vec::new(),
        type_mismatches: Vec::new(),
        unsupported_syntax: Vec::new(),
        html_links: Vec::new(),
    };

    for diagnostic in diagnostics {
        let detail = serde_json::from_str::<Value>(&diagnostic.detail).ok();

        match diagnostic.kind.as_str() {
            "unresolved_link" => {
                classify_link_issue(&mut sections, diagnostic, detail.as_ref(), path_by_id);
            }
            "silverbullet_link" => sections
                .silverbullet_links
                .extend(silverbullet_link_issue(diagnostic, detail.as_ref())),
            "parse_error" => sections.parse_failures.push(DoctorDiagnosticIssue {
                document_path: diagnostic.document_path,
                message: diagnostic.message,
                byte_range: detail_byte_range(detail.as_ref()),
                line: None,
                ..Default::default()
            }),
            "type_mismatch" => sections.type_mismatches.push(DoctorDiagnosticIssue {
                document_path: diagnostic.document_path,
                message: diagnostic.message,
                byte_range: detail_byte_range(detail.as_ref()),
                line: None,
                ..Default::default()
            }),
            "unsupported_syntax" if diagnostic.message.contains("HTML link detected") => {
                sections.html_links.push(DoctorDiagnosticIssue {
                    document_path: diagnostic.document_path,
                    message: diagnostic.message,
                    byte_range: detail_byte_range(detail.as_ref()),
                    line: None,
                    ..Default::default()
                });
            }
            "unsupported_syntax" => sections.unsupported_syntax.push(DoctorDiagnosticIssue {
                document_path: diagnostic.document_path,
                message: diagnostic.message,
                byte_range: detail_byte_range(detail.as_ref()),
                line: None,
                ..Default::default()
            }),
            _ => {}
        }
    }

    sections.unresolved_links.sort_by(|left, right| {
        left.document_path
            .cmp(&right.document_path)
            .then(left.target.cmp(&right.target))
            .then(left.message.cmp(&right.message))
    });
    sections.ambiguous_links.sort_by(|left, right| {
        left.document_path
            .cmp(&right.document_path)
            .then(left.target.cmp(&right.target))
            .then(left.message.cmp(&right.message))
    });
    sections.parse_failures.sort_by(|left, right| {
        left.document_path
            .cmp(&right.document_path)
            .then(left.message.cmp(&right.message))
    });
    sections.type_mismatches.sort_by(|left, right| {
        left.document_path
            .cmp(&right.document_path)
            .then(left.message.cmp(&right.message))
    });
    sections.unsupported_syntax.sort_by(|left, right| {
        left.document_path
            .cmp(&right.document_path)
            .then(left.message.cmp(&right.message))
    });
    sections.html_links.sort_by(|left, right| {
        left.document_path
            .cmp(&right.document_path)
            .then(left.message.cmp(&right.message))
    });

    sections
}

/// A stored disagreement between SilverBullet and Obsidian resolution.
fn silverbullet_link_issue(
    diagnostic: StoredDiagnostic,
    detail: Option<&Value>,
) -> Option<DoctorSilverBulletLink> {
    let disagreement =
        serde_json::from_value::<crate::silverbullet::LinkDisagreement>(detail?.clone()).ok()?;
    Some(DoctorSilverBulletLink {
        document_path: diagnostic.document_path.unwrap_or_default(),
        message: diagnostic.message,
        raw_text: detail
            .and_then(|detail| detail.get("raw_text"))
            .and_then(Value::as_str)
            .map(str::to_string),
        byte_offset: detail_byte_offset(detail),
        line: None,
        disagreement,
    })
}

fn classify_link_issue(
    sections: &mut DiagnosticSections,
    diagnostic: StoredDiagnostic,
    detail: Option<&Value>,
    path_by_id: &HashMap<String, String>,
) {
    let target = detail_target(detail);

    // Reported as broken canvas references, from the links themselves.
    if detail
        .and_then(|value| value.get("link_kind"))
        .and_then(Value::as_str)
        == Some("canvas_file_ref")
    {
        return;
    }
    let reason = detail_reason(detail);
    if reason == Some("ambiguous") {
        sections.ambiguous_links.push(DoctorLinkIssue {
            document_path: diagnostic.document_path,
            message: diagnostic.message,
            target,
            matches: detail_matches(detail, path_by_id),
            byte_offset: detail_byte_offset(detail),
            code: Some(LinkDiagnosticCode::AmbiguousLink.as_str().to_string()),
            ..Default::default()
        });
    } else {
        let anchor = detail
            .and_then(|value| value.get("anchor"))
            .is_some_and(Value::is_string);
        let code = if reason == Some("outside_vault") {
            LinkDiagnosticCode::OutsideVaultLink
        } else if anchor {
            // A bare SilverBullet `[[$name]]`: the anchor is what is missing.
            LinkDiagnosticCode::MissingAnchor
        } else {
            LinkDiagnosticCode::UnresolvedLink
        };
        sections.unresolved_links.push(DoctorLinkIssue {
            document_path: diagnostic.document_path,
            message: diagnostic.message,
            target,
            matches: Vec::new(),
            byte_offset: detail_byte_offset(detail),
            code: Some(code.as_str().to_string()),
            ..Default::default()
        });
    }
}

fn detail_reason(detail: Option<&Value>) -> Option<&str> {
    detail
        .and_then(|value| value.get("reason"))
        .and_then(Value::as_str)
}

fn detail_byte_offset(detail: Option<&Value>) -> Option<usize> {
    detail
        .and_then(|value| value.get("byte_offset"))
        .and_then(Value::as_u64)
        .and_then(|offset| usize::try_from(offset).ok())
}

/// Fill in 1-based lines from byte offsets, reading each note once, so
/// editors can jump to the problem.
fn fill_issue_lines(paths: &VaultPaths, report: &mut DoctorReport) {
    let mut texts = HashMap::<String, Option<Vec<u8>>>::new();
    let mut line_of = |path: Option<&String>, offset: Option<usize>| -> Option<usize> {
        let (path, offset) = (path?, offset?);
        let bytes = texts
            .entry(path.clone())
            .or_insert_with(|| std::fs::read(paths.vault_root().join(path)).ok())
            .as_ref()?;
        let end = offset.min(bytes.len());
        Some(bytes[..end].split(|byte| *byte == b'\n').count())
    };
    for issue in report
        .unresolved_links
        .iter_mut()
        .chain(report.ambiguous_links.iter_mut())
        .chain(report.broken_subpaths.iter_mut())
        .chain(report.broken_embeds.iter_mut())
        .chain(report.broken_canvas_refs.iter_mut())
        .chain(report.link_title_placeholders.iter_mut())
    {
        issue.line = line_of(issue.document_path.as_ref(), issue.byte_offset).or(issue.line);
    }
    for issue in report
        .parse_failures
        .iter_mut()
        .chain(report.type_mismatches.iter_mut())
        .chain(report.unsupported_syntax.iter_mut())
        .chain(report.html_links.iter_mut())
        .chain(report.mkdocs.iter_mut())
        .chain(report.relationships.iter_mut())
    {
        let start = issue.byte_range.as_ref().map(|range| range.start);
        issue.line = line_of(issue.document_path.as_ref(), start).or(issue.line);
    }
    for issue in &mut report.silverbullet_links {
        issue.line = line_of(Some(&issue.document_path), issue.byte_offset).or(issue.line);
    }
}

fn detail_target(detail: Option<&Value>) -> Option<String> {
    detail
        .and_then(|value| value.get("target"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn detail_matches(detail: Option<&Value>, path_by_id: &HashMap<String, String>) -> Vec<String> {
    let mut matches = detail
        .and_then(|value| value.get("matches"))
        .and_then(Value::as_array)
        .map_or_default(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(|value| {
                    path_by_id
                        .get(value)
                        .cloned()
                        .unwrap_or_else(|| value.to_string())
                })
                .collect::<Vec<_>>()
        });
    matches.sort();
    matches
}

fn detail_byte_range(detail: Option<&Value>) -> Option<DoctorByteRange> {
    let byte_range = detail
        .and_then(|value| value.get("byte_range"))
        .and_then(Value::as_object)?;

    Some(DoctorByteRange {
        start: usize::try_from(byte_range.get("start")?.as_u64()?).ok()?,
        end: usize::try_from(byte_range.get("end")?.as_u64()?).ok()?,
    })
}

static EMPTY_ANCHORS: TargetAnchors = TargetAnchors {
    headings: Vec::new(),
    blocks: Vec::new(),
};

/// A link doctor checks: unresolved, or resolved with a subpath.
/// A link in a SilverBullet space folder, with the reference SilverBullet
/// parses and the page it reached.
struct SilverBulletCheckedRef {
    source_path: String,
    byte_offset: usize,
    raw_text: String,
    reference_text: String,
    resolved_id: Option<String>,
    resolved_path: Option<String>,
    target_is_note: bool,
}

fn load_silverbullet_refs(
    connection: &Connection,
) -> Result<Vec<SilverBulletCheckedRef>, DoctorError> {
    let mut statement = connection.prepare(
        "SELECT source.path, links.byte_offset, links.raw_text, refs.reference,
             links.resolved_target_id, target.path, target.extension
         FROM silverbullet_refs AS refs
         JOIN links ON links.id = refs.link_id
         JOIN documents AS source ON source.id = links.source_document_id
         LEFT JOIN documents AS target ON target.id = links.resolved_target_id
         ORDER BY source.path, links.byte_offset",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(SilverBulletCheckedRef {
            source_path: row.get(0)?,
            byte_offset: usize::try_from(row.get::<_, i64>(1)?).unwrap_or_default(),
            raw_text: row.get(2)?,
            reference_text: row.get(3)?,
            resolved_id: row.get(4)?,
            resolved_path: row.get(5)?,
            target_is_note: row.get::<_, Option<String>>(6)?.as_deref() == Some("md"),
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(DoctorError::from)
}

/// The indexed SilverBullet headers and anchors of one page.
#[derive(Default)]
struct SilverBulletTargets {
    headers: Vec<String>,
    anchors: Vec<String>,
}

/// The indexed SilverBullet headers and anchors of the given documents.
fn load_silverbullet_targets<'a>(
    connection: &Connection,
    ids: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, SilverBulletTargets>, DoctorError> {
    let ids = ids.collect::<BTreeSet<_>>();
    let mut targets = HashMap::<String, SilverBulletTargets>::new();
    if ids.is_empty() {
        return Ok(targets);
    }
    let id_list = serde_json::to_string(&ids).unwrap_or_default();
    let mut statement = connection.prepare(
        "SELECT document_id, kind, name FROM silverbullet_targets
         WHERE document_id IN (SELECT value FROM json_each(?1))
         ORDER BY document_id, byte_offset",
    )?;
    let rows = statement.query_map([&id_list], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, kind, name) = row?;
        let entry = targets.entry(id).or_default();
        match kind.as_str() {
            "header" => entry.headers.push(name),
            "anchor" => entry.anchors.push(name),
            _ => {}
        }
    }
    Ok(targets)
}

struct CheckedLink {
    source_path: String,
    link: RawLink,
    resolved_id: Option<String>,
    resolved_path: Option<String>,
    target_is_note: bool,
}

// Canvas references are vault paths, not link syntax: missing files are
// checked as `broken_canvas_refs`, only the subpaths of found ones here.
fn load_checked_links(connection: &Connection) -> Result<Vec<CheckedLink>, DoctorError> {
    let mut statement = connection.prepare(
        "
        SELECT source.path, links.raw_text, links.link_kind, links.display_text,
            links.target_path_candidate, links.target_heading, links.target_block,
            links.byte_offset, links.resolved_target_id, target.path, target.extension
        FROM links
        JOIN documents AS source ON source.id = links.source_document_id
        LEFT JOIN documents AS target ON target.id = links.resolved_target_id
        WHERE links.link_kind != 'external'
          AND (links.link_kind != 'canvas_file_ref' OR links.resolved_target_id IS NOT NULL)
          AND (links.resolved_target_id IS NULL
               OR links.target_heading IS NOT NULL
               OR links.target_block IS NOT NULL)
        ORDER BY source.path, links.byte_offset
        ",
    )?;
    let rows = statement.query_map([], |row| {
        let link_kind = parse_link_kind(&row.get::<_, String>(2)?);
        Ok(CheckedLink {
            source_path: row.get(0)?,
            link: RawLink {
                raw_text: row.get(1)?,
                link_kind,
                display_text: row.get(3)?,
                target_path_candidate: row.get(4)?,
                target_heading: row.get(5)?,
                target_block: row.get(6)?,
                origin_context: OriginContext::Body,
                byte_offset: usize::try_from(row.get::<_, i64>(7)?).unwrap_or_default(),
                is_note_embed: false,
            },
            resolved_id: row.get(8)?,
            resolved_path: row.get(9)?,
            target_is_note: row.get::<_, Option<String>>(10)?.as_deref() == Some("md"),
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(DoctorError::from)
}

/// The indexed headings and block ids of the given documents.
fn load_target_anchors<'a>(
    connection: &Connection,
    ids: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, TargetAnchors>, DoctorError> {
    let ids = ids.collect::<BTreeSet<_>>();
    let mut anchors = HashMap::<String, TargetAnchors>::new();
    if ids.is_empty() {
        return Ok(anchors);
    }
    let id_list = serde_json::to_string(&ids).unwrap_or_default();
    let mut headings = connection.prepare(
        "SELECT document_id, level, text FROM headings
         WHERE document_id IN (SELECT value FROM json_each(?1))
         ORDER BY document_id, byte_offset",
    )?;
    let rows = headings.query_map([&id_list], |row| {
        Ok((
            row.get::<_, String>(0)?,
            u8::try_from(row.get::<_, i64>(1)?).unwrap_or(6),
            row.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, level, text) = row?;
        anchors.entry(id).or_default().headings.push((level, text));
    }
    let mut blocks = connection.prepare(
        "SELECT document_id, block_id_text FROM block_refs
         WHERE document_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = blocks.query_map([&id_list], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (id, block) = row?;
        anchors.entry(id).or_default().blocks.push(block);
    }
    Ok(anchors)
}

/// Attachments whose last extraction failed, from `attachment_extractions`,
/// with the outcome as the code (`extraction-failed`, `extraction-timed-out`,
/// `extraction-output-too-large`, `extraction-tool-missing`).
fn load_extraction_failures(
    connection: &Connection,
) -> Result<Vec<DoctorDiagnosticIssue>, DoctorError> {
    // A cache from before v48 that no scan has migrated yet.
    let recorded: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
             WHERE type = 'table' AND name = 'attachment_extractions')",
        [],
        |row| row.get(0),
    )?;
    if !recorded {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare(
        "SELECT documents.path, attachment_extractions.outcome,
             COALESCE(attachment_extractions.message, '')
         FROM attachment_extractions
         JOIN documents ON documents.id = attachment_extractions.document_id
         WHERE attachment_extractions.outcome NOT IN ('extracted', 'no_text')
         ORDER BY documents.path",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(DoctorDiagnosticIssue {
            document_path: Some(row.get(0)?),
            code: Some(format!(
                "extraction-{}",
                row.get::<_, String>(1)?.replace('_', "-")
            )),
            message: row.get(2)?,
            ..Default::default()
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn load_dataview_parse_failures(
    connection: &Connection,
) -> Result<Vec<DoctorDiagnosticIssue>, DoctorError> {
    let mut statement = connection.prepare(
        "
        SELECT documents.path, dataview_blocks.block_index, dataview_blocks.line_number, dataview_blocks.raw_text
        FROM dataview_blocks
        JOIN documents ON documents.id = dataview_blocks.document_id
        WHERE dataview_blocks.language = 'dataview'
        ORDER BY documents.path, dataview_blocks.block_index
        ",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;

    let mut failures = Vec::new();
    for row in rows {
        let (document_path, block_index, line_number, raw_text) = row?;
        let parsed = parse_dql_with_diagnostics(&raw_text);
        if let Some(error) = parsed.diagnostics.first() {
            failures.push(DoctorDiagnosticIssue {
                document_path: Some(document_path),
                message: format!(
                    "Dataview block {block_index} at line {line_number} failed to parse: {}",
                    error.message
                ),
                byte_range: None,
                line: usize::try_from(line_number).ok(),
                ..Default::default()
            });
        }
    }
    Ok(failures)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{scan_vault, search_vault, ScanMode, SearchQuery};
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    #[test]
    fn doctor_reports_ignored_config_keys() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        fs::create_dir_all(temp_dir.path().join(".vulcan")).expect("vulcan dir");
        fs::write(
            temp_dir.path().join(".vulcan/config.toml"),
            "[publish.outline.profiles.p]\nfuture_option = true\n",
        )
        .expect("config");
        let report = doctor_vault(&VaultPaths::new(temp_dir.path())).expect("doctor");
        assert_eq!(report.summary.config, 1);
        assert_eq!(
            report.config[0].document_path.as_deref(),
            Some(".vulcan/config.toml")
        );
        assert!(report.config[0]
            .message
            .contains("`publish.outline.profiles.p.future_option`"));
    }

    #[test]
    fn syncthing_conflict_copies_are_recognized_by_name() {
        assert!(is_sync_conflict_copy(
            "Notes/Plan.sync-conflict-20261123-101500-ABCDEFG.md"
        ));
        assert!(is_sync_conflict_copy(
            "data.sync-conflict-20261123-101500-X"
        ));
        assert!(!is_sync_conflict_copy("Notes/Plan.md"));
        assert!(!is_sync_conflict_copy("Notes/Plan.sync-conflict-later.md"));
        assert!(!is_sync_conflict_copy(
            "Notes/Plan.sync-conflict-2026-101500-A.md"
        ));
    }

    #[test]
    fn link_title_placeholders_are_recognized_by_text() {
        assert!(is_link_title_placeholder("Fetching Title#a1b2"));
        assert!(is_link_title_placeholder("Fetching Title#Z9"));
        assert!(!is_link_title_placeholder("Fetching Title#"));
        assert!(!is_link_title_placeholder("Fetching Title#a1 b2"));
        assert!(!is_link_title_placeholder("Fetching Title"));
        assert!(!is_link_title_placeholder("Example Domain"));
    }

    #[test]
    fn seafile_conflict_copies_are_recognized_by_name() {
        for copy in [
            "Notes/Plan.md (SFConflict eric@example.com 2026-12-20-10-00-00)",
            "Notes/Plan.md (SFConflict eric@example.com 2026-12-20-10-00-00)-2",
            "Notes/Plan (SFConflict eric@example.com 2026-12-20-10-00-00).md",
            "Plan (SFConflict Eric W 2026-12-20-10-00-00).md",
        ] {
            assert!(is_seafile_conflict_copy(copy), "{copy}");
        }
        for other in [
            "Notes/Plan.md",
            "Notes/Plan (SFConflict).md",
            "Notes/Plan (SFConflict eric@example.com 2026-12-20).md",
            "Notes/Plan.md (SFConflict eric@example.com 2026-12-20-10-00-00) notes",
            "Notes/Plan.md (SFConflict eric@example.com 2026-12-20-10-00-00)-x",
            " (SFConflict eric@example.com 2026-12-20-10-00-00).md",
        ] {
            assert!(!is_seafile_conflict_copy(other), "{other}");
        }
    }

    #[test]
    fn doctor_lists_seafile_conflict_copies_from_the_fixture() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("obsidian-plugins/seafile-improved", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        let copy = "Notes/Plan.md (SFConflict eric@example.com 2026-12-20-10-00-00)".to_string();

        let before_scan = doctor_vault(&paths).expect("doctor should succeed");
        assert_eq!(before_scan.sync_conflict_copies, vec![copy.clone()]);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");
        assert_eq!(report.sync_conflict_copies, vec![copy]);
        assert_eq!(report.summary.sync_conflict_copies, 1);
    }

    #[test]
    fn doctor_lists_sync_conflict_copies_with_and_without_a_cache() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("basic", &vault_root);
        let copy = "Home.sync-conflict-20261123-101500-ABCDEFG.md";
        fs::write(vault_root.join(copy), "# Home\n").expect("conflict copy");
        let paths = VaultPaths::new(&vault_root);

        let before_scan = doctor_vault(&paths).expect("doctor should succeed");
        assert_eq!(before_scan.sync_conflict_copies, vec![copy.to_string()]);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");
        assert_eq!(report.sync_conflict_copies, vec![copy.to_string()]);
        assert_eq!(report.summary.sync_conflict_copies, 1);
    }

    #[test]
    fn doctor_reports_clean_basic_vault() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(
            report.summary,
            DoctorSummary {
                unresolved_links: 0,
                ambiguous_links: 0,
                broken_subpaths: 0,
                broken_embeds: 0,
                broken_canvas_refs: 0,
                link_title_placeholders: 0,
                parse_failures: 0,
                extraction_failures: 0,
                type_mismatches: 0,
                unsupported_syntax: 0,
                stale_index_rows: 0,
                missing_index_rows: 0,
                orphan_notes: 0,
                orphan_assets: 0,
                html_links: 0,
                sync_conflict_copies: 0,
                plugin_settings: 0,
                config: 0,
                audience: 0,
                bindings: 0,
                navigation: 0,
                relationships: 0,
                sources: 0,
                collab: 0,
                mkdocs: 0,
            }
        );
    }

    #[test]
    fn doctor_reports_zero_issues_on_clean_fixtures() {
        for fixture in ["basic", "move-rewrite", "attachments"] {
            let temp_dir = TempDir::new().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault(fixture, &vault_root);
            let paths = VaultPaths::new(&vault_root);

            scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
            let report = doctor_vault(&paths).expect("doctor should succeed");

            assert_eq!(
                report.summary,
                DoctorSummary {
                    unresolved_links: 0,
                    ambiguous_links: 0,
                    broken_subpaths: 0,
                    broken_embeds: 0,
                    broken_canvas_refs: 0,
                    link_title_placeholders: 0,
                    parse_failures: 0,
                    extraction_failures: 0,
                    type_mismatches: 0,
                    unsupported_syntax: 0,
                    stale_index_rows: 0,
                    missing_index_rows: 0,
                    orphan_notes: 0,
                    orphan_assets: 0,
                    html_links: 0,
                    sync_conflict_copies: 0,
                    plugin_settings: 0,
                    config: 0,
                    audience: 0,
                    bindings: 0,
                    navigation: 0,
                    relationships: 0,
                    sources: 0,
                    collab: 0,
                    mkdocs: 0,
                },
                "fixture {fixture} should be doctor-clean"
            );
        }
    }

    #[test]
    fn lists_documents_with_stored_diagnostics_or_subpath_links() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let paths = VaultPaths::new(temp_dir.path());
        assert!(diagnostic_candidate_documents(&paths).unwrap().is_empty());
        fs::create_dir_all(temp_dir.path().join(".vulcan")).unwrap();
        fs::write(temp_dir.path().join("Clean.md"), "[[Linked]]\n").unwrap();
        fs::write(temp_dir.path().join("Linked.md"), "x\n").unwrap();
        fs::write(temp_dir.path().join("Broken.md"), "[[Gone]] [[Gone]]\n").unwrap();
        fs::write(temp_dir.path().join("Bad.md"), "---\na: [\n---\n").unwrap();
        fs::write(temp_dir.path().join("Subpath.md"), "[[Linked#Gone]]\n").unwrap();
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        assert_eq!(
            diagnostic_candidate_documents(&paths).unwrap(),
            vec![
                "Bad.md".to_string(),
                "Broken.md".to_string(),
                "Subpath.md".to_string()
            ]
        );
    }

    #[test]
    fn doctor_reports_broken_frontmatter() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("broken-frontmatter", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(report.summary.parse_failures, 1);
        assert_eq!(report.parse_failures.len(), 1);
        assert_eq!(
            report.parse_failures[0].document_path.as_deref(),
            Some("Broken.md")
        );
    }

    #[test]
    fn doctor_reports_dataview_parse_failures_and_unsupported_syntax() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(&vault_root).expect("vault root should be created");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(
            vault_root.join("Dashboard.md"),
            concat!(
                "```dataview\n",
                "TABLE FROM\n",
                "```\n\n",
                "```dataviewjs\n",
                "dv.current()\n",
                "```\n",
            ),
        )
        .expect("note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(report.summary.parse_failures, 1);
        assert_eq!(report.summary.unsupported_syntax, 0);
        assert!(report.parse_failures[0]
            .message
            .contains("Dataview block 0 at line 1 failed to parse"));
        assert!(report.unsupported_syntax.is_empty());
    }

    #[test]
    fn doctor_reports_property_type_mismatches() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join(".obsidian")).expect("obsidian dir should be created");
        fs::write(
            vault_root.join(".obsidian/types.json"),
            "{\n  \"priority\": \"number\"\n}\n",
        )
        .expect("types config should be written");
        fs::write(vault_root.join("Dashboard.md"), "priority:: high\n")
            .expect("note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(report.summary.type_mismatches, 1);
        assert_eq!(
            report.type_mismatches[0].document_path.as_deref(),
            Some("Dashboard.md")
        );
        assert!(report.type_mismatches[0].message.contains("priority"));
    }

    #[test]
    fn doctor_reports_broken_canvas_references_and_invalid_canvases() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(report.summary.broken_canvas_refs, 1);
        assert_eq!(report.summary.unresolved_links, 0);
        let issue = &report.broken_canvas_refs[0];
        assert_eq!(issue.document_path.as_deref(), Some("Boards/Plan.canvas"));
        assert_eq!(issue.target.as_deref(), Some("Projects/Gone.md"));
        assert_eq!(issue.message, "Broken canvas reference: Projects/Gone.md");
        assert_eq!(issue.code.as_deref(), Some("broken-canvas-ref"));
        assert_eq!(report.summary.broken_subpaths, 0);
        assert_eq!(issue.line, Some(7));
        assert_eq!(report.summary.parse_failures, 1);
        assert_eq!(
            report.parse_failures[0].document_path.as_deref(),
            Some("Boards/Broken.canvas")
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["summary"]["broken_canvas_refs"], 1);
        assert_eq!(json["broken_canvas_refs"][0]["target"], "Projects/Gone.md");

        fs::write(vault_root.join("Projects/Gone.md"), "# Back\n").unwrap();
        scan_vault(&paths, ScanMode::Incremental).expect("rescan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");
        assert_eq!(report.summary.broken_canvas_refs, 0);
        assert!(serde_json::to_value(&report).unwrap()["summary"]
            .get("broken_canvas_refs")
            .is_none());
    }

    #[test]
    fn doctor_checks_the_subpaths_of_canvas_file_nodes() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        let plan = vault_root.join("Boards/Plan.canvas");
        let source = fs::read_to_string(&plan)
            .unwrap()
            .replace("\"subpath\":\"#Goals\"", "\"subpath\":\"#Goal\"")
            .replace(
                "\"file\":\"Projects/Beta.md\",",
                "\"file\":\"Projects/Beta.md\",\"subpath\":\"#^gone\",",
            );
        fs::write(&plan, &source).unwrap();
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(report.summary.broken_subpaths, 2);
        assert_eq!(report.summary.broken_canvas_refs, 1);
        let heading = &report.broken_subpaths[0];
        assert_eq!(heading.document_path.as_deref(), Some("Boards/Plan.canvas"));
        assert_eq!(heading.code.as_deref(), Some("missing-heading"));
        assert_eq!(heading.raw_text.as_deref(), Some("Projects/Alpha.md#Goal"));
        assert_eq!(heading.resolved_path.as_deref(), Some("Projects/Alpha.md"));
        assert_eq!(heading.line, Some(5));
        let range = heading.byte_range.as_ref().expect("byte range");
        assert_eq!(&source[range.start..range.end], "#Goal");
        let replacements = heading
            .suggestions
            .iter()
            .map(|suggestion| suggestion.replacement.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(replacements, [Some("#Goals"), Some("")]);
        let block = &report.broken_subpaths[1];
        assert_eq!(block.code.as_deref(), Some("missing-block"));
        let range = block.byte_range.as_ref().expect("byte range");
        assert_eq!(&source[range.start..range.end], "#^gone");
    }

    #[test]
    fn doctor_checks_links_in_canvas_text_nodes() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        let source = concat!(
            "{\"nodes\":[\n",
            "{\"id\":\"t\",\"type\":\"text\",\"text\":\"\\\"Quoted\\\"\\nSee [[Ghost]]\\n",
            "and [[Alpha#Nope]]\",\"x\":0,\"y\":0,\"width\":1,\"height\":1}\n",
            "],\"edges\":[]}\n"
        );
        fs::write(vault_root.join("Boards/Links.canvas"), source).unwrap();
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(report.summary.unresolved_links, 1);
        let issue = &report.unresolved_links[0];
        assert_eq!(issue.document_path.as_deref(), Some("Boards/Links.canvas"));
        assert_eq!(issue.target.as_deref(), Some("Ghost"));
        assert_eq!(issue.line, Some(2));
        let range = issue.byte_range.as_ref().expect("byte range");
        assert_eq!(&source[range.start..range.end], "[[Ghost]]");

        assert_eq!(report.summary.broken_subpaths, 1);
        let issue = &report.broken_subpaths[0];
        assert_eq!(issue.document_path.as_deref(), Some("Boards/Links.canvas"));
        assert_eq!(issue.code.as_deref(), Some("missing-heading"));
        let range = issue.byte_range.as_ref().expect("byte range");
        assert_eq!(&source[range.start..range.end], "[[Alpha#Nope]]");
    }

    #[test]
    fn doctor_reports_ambiguous_and_unresolved_links() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let ambiguous_root = temp_dir.path().join("ambiguous");
        copy_fixture_vault("ambiguous-links", &ambiguous_root);
        let ambiguous_paths = VaultPaths::new(&ambiguous_root);

        scan_vault(&ambiguous_paths, ScanMode::Full).expect("scan should succeed");
        let ambiguous_report = doctor_vault(&ambiguous_paths).expect("doctor should succeed");

        assert_eq!(ambiguous_report.summary.ambiguous_links, 1);
        assert_eq!(ambiguous_report.summary.unresolved_links, 0);
        assert_eq!(
            ambiguous_report.ambiguous_links[0].matches,
            vec![
                "Archive/Topic.md".to_string(),
                "Projects/Topic.md".to_string()
            ]
        );

        let missing_root = temp_dir.path().join("missing");
        fs::create_dir_all(&missing_root).expect("vault root should be created");
        fs::write(
            missing_root.join("Home.md"),
            "# Home\n\nMissing target [[Ghost]].\n",
        )
        .expect("note should be written");
        fs::create_dir_all(missing_root.join(".vulcan")).expect(".vulcan dir should be created");
        let missing_paths = VaultPaths::new(&missing_root);

        scan_vault(&missing_paths, ScanMode::Full).expect("scan should succeed");
        let missing_report = doctor_vault(&missing_paths).expect("doctor should succeed");

        assert_eq!(missing_report.summary.unresolved_links, 1);
        assert_eq!(
            missing_report.unresolved_links[0].target.as_deref(),
            Some("Ghost")
        );
        // Editors jump to the link: "# Home\n\nMissing target [[Ghost]]".
        assert_eq!(missing_report.unresolved_links[0].byte_offset, Some(23));
        assert_eq!(missing_report.unresolved_links[0].line, Some(3));
        // An incremental re-resolution records the position too.
        fs::write(
            missing_root.join("Home.md"),
            "# Home\n\n\nMissing target [[Ghost]].\n",
        )
        .expect("note should be written");
        scan_vault(&missing_paths, ScanMode::Incremental).expect("scan should succeed");
        let missing_report = doctor_vault(&missing_paths).expect("doctor should succeed");
        assert_eq!(missing_report.unresolved_links[0].line, Some(4));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn doctor_tells_link_and_subpath_problems_apart() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let root = temp_dir.path().join("vault");
        fs::create_dir_all(root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(root.join("private")).expect("private dir");
        fs::write(root.join(".ignore"), "private/\n").expect("ignore file");
        fs::write(root.join("private/Secret.md"), "# Hidden\n").expect("excluded note");
        fs::write(
            root.join("Target.md"),
            "---\naliases: [Goal]\n---\n# Status: open\n\n## Notes\n\n# Notes\n\n# Ünïcode Überschrift\n\ntext ^anchor\n",
        )
        .expect("target");
        let source = concat!(
            "# Home\n",
            "[[Target#Status open]] [[Target#Notes]] [[Goal#Notes]] [[#Home]]\n",
            "[x](Target.md#Status%20open) [y](Target.md#%C3%BCn%C3%AFcode-%C3%BCberschrift)\n",
            "![[Target#^anchor]] [[Target#ünïcode überschrift]]\n",
            "[[Target#Statos open]] ![[Target#^gone]] [[#Nowhere]] [[Target#^bad id]]\n",
            "[[Secret#Hidden]] [[Ghost]]\n",
        );
        fs::write(root.join("Home.md"), source).expect("source");
        let paths = VaultPaths::new(&root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let report = doctor_vault(&paths).expect("doctor should succeed");
        let codes = report
            .broken_subpaths
            .iter()
            .map(|issue| {
                (
                    issue.raw_text.as_deref().unwrap(),
                    issue.code.as_deref().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            codes,
            [
                ("[[Target#Statos open]]", "missing-heading"),
                ("![[Target#^gone]]", "missing-block"),
                ("[[#Nowhere]]", "missing-heading"),
                ("[[Target#^bad id]]", "malformed-subpath"),
            ]
        );
        assert_eq!(report.summary.broken_subpaths, 4);
        let renamed = &report.broken_subpaths[0];
        assert_eq!(renamed.resolved_path.as_deref(), Some("Target.md"));
        assert_eq!(renamed.subpath.as_deref(), Some("Statos open"));
        assert_eq!(renamed.line, Some(5));
        let start = source.find("[[Target#Statos").unwrap();
        assert_eq!(
            renamed.byte_range,
            Some(DoctorByteRange {
                start,
                end: start + "[[Target#Statos open]]".len()
            })
        );
        assert_eq!(
            renamed.suggestions[0].replacement.as_deref(),
            Some("[[Target#Status: open]]")
        );
        assert_eq!(
            report.broken_subpaths[2].resolved_path.as_deref(),
            Some("Home.md")
        );

        // An excluded note is missing, not a note without the heading.
        let unresolved = report
            .unresolved_links
            .iter()
            .map(|issue| {
                (
                    issue.raw_text.as_deref().unwrap_or_default(),
                    issue.code.as_deref().unwrap_or_default(),
                    issue.suggestions.first().and_then(|s| s.path.as_deref()),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            unresolved,
            [
                ("[[Ghost]]", "unresolved-link", Some("Ghost.md")),
                ("[[Secret#Hidden]]", "unresolved-link", Some("Secret.md")),
            ]
        );
        // Suggestions are reported, never applied.
        assert_eq!(fs::read_to_string(root.join("Home.md")).unwrap(), source);

        // Renaming a heading breaks links from notes that did not change,
        // and restoring it heals them, after incremental scans.
        fs::write(
            root.join("Target.md"),
            "---\naliases: [Goal]\n---\n# Status: opened\n\n## Notes\n\n# Notes\n\n# Ünïcode Überschrift\n\ntext ^renamed\n",
        )
        .expect("target");
        scan_vault(&paths, ScanMode::Incremental).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");
        let broken = report
            .broken_subpaths
            .iter()
            .map(|issue| issue.raw_text.as_deref().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            broken,
            [
                "[[Target#Status open]]",
                "[x](Target.md#Status%20open)",
                "![[Target#^anchor]]",
                "[[Target#Statos open]]",
                "![[Target#^gone]]",
                "[[#Nowhere]]",
                "[[Target#^bad id]]",
            ]
        );
        assert_eq!(
            report.broken_subpaths[0].suggestions[0]
                .replacement
                .as_deref(),
            Some("[[Target#Status: opened]]")
        );
        assert_eq!(
            report.broken_subpaths[1].suggestions[0]
                .replacement
                .as_deref(),
            Some("[x](Target.md#Status:%20opened)")
        );
    }

    #[test]
    fn doctor_reports_stale_missing_orphan_and_html_rows() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(&vault_root).expect("vault root should be created");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(
            vault_root.join("Alpha.md"),
            "# Alpha\n\n<a href=\"https://example.com\">Example</a>\n",
        )
        .expect("alpha note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        fs::remove_file(vault_root.join("Alpha.md")).expect("alpha note should be removed");
        fs::write(vault_root.join("Beta.md"), "# Beta\n").expect("beta note should be written");

        let report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(report.stale_index_rows, vec!["Alpha.md".to_string()]);
        assert_eq!(report.missing_index_rows, vec!["Beta.md".to_string()]);
        assert!(report.orphan_notes.is_empty());
        assert_eq!(report.summary.html_links, 1);

        scan_vault(&paths, ScanMode::Incremental).expect("scan should succeed");
        let rescanned_report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(rescanned_report.stale_index_rows, Vec::<String>::new());
        assert_eq!(rescanned_report.missing_index_rows, Vec::<String>::new());
        assert_eq!(rescanned_report.orphan_notes, vec!["Beta.md".to_string()]);
        assert!(rescanned_report.html_links.is_empty());
    }

    #[test]
    fn doctor_reports_broken_embeds_and_orphan_assets() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("attachments", &vault_root);
        fs::write(
            vault_root.join("Broken.md"),
            "# Broken\n\n![[assets/missing.png]]\n",
        )
        .expect("broken note should be written");
        fs::write(vault_root.join("assets/orphan.jpg"), "orphan asset")
            .expect("orphan asset should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(report.summary.broken_embeds, 1);
        assert_eq!(report.summary.orphan_assets, 1);
        assert_eq!(
            report.broken_embeds[0].document_path.as_deref(),
            Some("Broken.md")
        );
        assert_eq!(
            report.broken_embeds[0].target.as_deref(),
            Some("assets/missing.png")
        );
        assert_eq!(report.orphan_assets, vec!["assets/orphan.jpg".to_string()]);
    }

    #[test]
    fn doctor_counts_linked_attachments_and_ignores_non_media_files() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("attachments", &vault_root);
        fs::write(
            vault_root.join("Gallery.md"),
            "# Gallery\n\n[![thumb](assets/thumb.png)](assets/full.png)\n\n![](assets/sized.png =30%x)\n",
        )
        .expect("gallery note should be written");
        for asset in ["thumb.png", "full.png", "sized.png"] {
            fs::write(vault_root.join("assets").join(asset), asset).expect("asset written");
        }
        fs::write(vault_root.join("assets/tool.sh"), "echo").expect("script written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");

        // full.png is only linked (not embedded) and tool.sh is not media.
        assert_eq!(report.orphan_assets, vec!["assets/sized.png".to_string()]);
        assert!(report.unsupported_syntax.iter().any(|issue| {
            issue.document_path.as_deref() == Some("Gallery.md")
                && issue.message.contains("`![](assets/sized.png =30%x)`")
        }));
    }

    #[test]
    fn doctor_without_cache_reports_missing_index_rows_only() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(&vault_root).expect("vault root should be created");
        fs::write(vault_root.join("Home.md"), "# Home\n").expect("home note should be written");
        let paths = VaultPaths::new(&vault_root);

        let report = doctor_vault(&paths).expect("doctor should succeed");

        assert_eq!(report.summary.missing_index_rows, 1);
        assert_eq!(report.missing_index_rows, vec!["Home.md".to_string()]);
        assert_eq!(report.summary.stale_index_rows, 0);
    }

    #[test]
    fn doctor_fix_dry_run_reports_scaffold_and_scan_without_mutating() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        fs::remove_dir_all(paths.vulcan_dir()).expect(".vulcan dir should be removable");

        let report = doctor_fix(&paths, true).expect("doctor fix dry run should succeed");

        assert!(report.dry_run);
        assert_eq!(report.fixes.len(), 2);
        assert!(!paths.vulcan_dir().exists());
        assert_eq!(
            report.fixes[0].description,
            "Run `vulcan init` to create .vulcan scaffolding"
        );
    }

    #[test]
    fn doctor_fix_requires_init_when_root_directory_is_missing() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        fs::remove_dir_all(paths.vulcan_dir()).expect(".vulcan dir should be removable");

        let error = doctor_fix(&paths, false).expect_err("doctor fix should require init");
        assert!(
            error.to_string().contains("Run `vulcan init`"),
            "expected actionable init guidance: {error}"
        );
        assert!(!paths.vulcan_dir().exists());
    }

    #[test]
    fn doctor_fix_repairs_missing_cache_rows_and_search_rows() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        fs::write(vault_root.join("New.md"), "# New\n\nFresh note.\n")
            .expect("new note should write");
        let connection = Connection::open(paths.cache_db()).expect("db should open");
        connection
            .execute("DELETE FROM search_chunk_content", [])
            .expect("search rows should delete");

        let report = doctor_fix(&paths, false).expect("doctor fix should succeed");

        assert!(!report.dry_run);
        assert!(report.fixes.iter().any(|fix| fix.kind == "scan"));
        assert!(search_vault(
            &paths,
            &SearchQuery {
                text: "Fresh".to_string(),
                ..SearchQuery::default()
            }
        )
        .expect("search should succeed")
        .hits
        .iter()
        .any(|hit| hit.document_path == "New.md"));
        assert_eq!(
            report
                .issues_after
                .expect("after summary should be present")
                .missing_index_rows,
            0
        );
    }

    fn mkdocs_codes(report: &DoctorReport) -> Vec<(String, Option<usize>, String)> {
        report
            .mkdocs
            .iter()
            .map(|issue| {
                (
                    issue.document_path.clone().unwrap_or_default(),
                    issue.line,
                    issue.code.clone().unwrap_or_default(),
                )
            })
            .collect()
    }

    #[test]
    fn doctor_checks_mkdocs_nav_and_links_from_a_project_root_vault() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("site");
        copy_fixture_vault("mkdocs-site", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        // The nav needs no index.
        let report = doctor_vault(&paths).expect("doctor should succeed");
        assert_eq!(
            mkdocs_codes(&report),
            [
                ("mkdocs.yml".into(), Some(14), MKDOCS_NAV_MISSING.into()),
                (
                    "mkdocs.yml".into(),
                    Some(15),
                    MKDOCS_NAV_OUTSIDE_DOCS.into()
                ),
            ]
        );

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");
        assert_eq!(report.summary.mkdocs, 3);
        assert_eq!(
            mkdocs_codes(&report)[2],
            (
                "docs/index.md".into(),
                Some(3),
                MKDOCS_LINK_OUTSIDE_DOCS.into()
            )
        );
        assert!(report.mkdocs[2].message.contains("`README.md`"));
        // README.md links into docs/, which MkDocs does not care about.
        assert_eq!(report.summary.unresolved_links, 0);

        let filtered = report.filtered(&DoctorFilter {
            path: Some("docs".to_string()),
            ..DoctorFilter::default()
        });
        assert_eq!(filtered.summary.mkdocs, 1);
    }

    #[test]
    fn doctor_checks_mkdocs_nav_from_a_docs_dir_vault() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let site = temp_dir.path().join("site");
        copy_fixture_vault("mkdocs-site", &site);
        let vault_root = site.join("docs");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");
        assert_eq!(
            mkdocs_codes(&report),
            [
                ("../mkdocs.yml".into(), Some(14), MKDOCS_NAV_MISSING.into()),
                (
                    "../mkdocs.yml".into(),
                    Some(15),
                    MKDOCS_NAV_OUTSIDE_DOCS.into()
                ),
            ]
        );
        assert!(report.mkdocs[0].message.contains("`docs/`"));
        // The link above the vault is an outside-vault link already.
        assert_eq!(
            report.unresolved_links[0].code.as_deref(),
            Some("outside-vault-link")
        );
    }

    #[test]
    fn doctor_reports_an_unparsable_mkdocs_config() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("site");
        copy_fixture_vault("mkdocs-site", &vault_root);
        fs::write(vault_root.join("mkdocs.yml"), "nav: [index.md\n").expect("config");
        let report = doctor_vault(&VaultPaths::new(&vault_root)).expect("doctor should succeed");
        assert_eq!(
            mkdocs_codes(&report),
            [("mkdocs.yml".into(), None, MKDOCS_CONFIG_UNREADABLE.into())]
        );
    }

    fn copy_fixture_vault(name: &str, destination: &Path) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults")
            .join(name);

        copy_dir_recursive(&source, destination);
        fs::create_dir_all(destination.join(".vulcan")).expect(".vulcan dir should be created");
    }

    fn copy_dir_recursive(source: &Path, destination: &Path) {
        fs::create_dir_all(destination).expect("destination directory should be created");

        for entry in fs::read_dir(source).expect("source directory should be readable") {
            let entry = entry.expect("directory entry should be readable");
            let file_type = entry.file_type().expect("file type should be readable");
            // Skip .vulcan/ directories — they are test artifacts, not fixture content.
            if entry.file_name() == ".vulcan" {
                continue;
            }
            let target = destination.join(entry.file_name());

            if file_type.is_dir() {
                copy_dir_recursive(&entry.path(), &target);
            } else if file_type.is_file() {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).expect("parent directory should exist");
                }
                fs::copy(entry.path(), target).expect("file should be copied");
            }
        }
    }

    #[test]
    fn doctor_checks_silverbullet_links_by_silverbullet_rules() {
        use crate::silverbullet::DisagreementKind::{DifferentTarget, SilverBulletOnly};
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let root = temp_dir.path();
        let write = |path: &str, contents: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(path, contents).expect("file");
        };
        write(
            ".vulcan/config.toml",
            "[silverbullet]\nspaces = [\"Space\"]\n",
        );
        write("Space/Notes.md", "# Notes\n\nTop $top\n");
        write("Space/docs/Notes.md", "# Other\n");
        write(
            "Space/docs/Page.md",
            "[[Notes]] [[Notes#Notes]] [[Notes#notes]] [[Notes$top]] [[Notes$nope]] \
             [[Notes@L3C5]] [[Notes@L9]] [[Notes@200]] [[$gone]]\n",
        );
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = doctor_vault(&paths).expect("doctor should succeed");

        let subpaths = report
            .broken_subpaths
            .iter()
            .map(|issue| {
                (
                    issue.raw_text.clone().unwrap_or_default(),
                    issue.code.clone().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        let pair = |raw: &str, code: &str| (raw.to_string(), code.to_string());
        assert_eq!(
            subpaths,
            [
                pair("[[Notes#notes]]", "missing-heading"),
                pair("[[Notes$nope]]", "missing-anchor"),
                pair("[[Notes@L9]]", "position-out-of-range"),
                pair("[[Notes@200]]", "position-out-of-range"),
            ]
        );
        let heading = &report.broken_subpaths[0];
        assert_eq!(heading.resolved_path.as_deref(), Some("Space/Notes.md"));
        assert_eq!(heading.line, Some(1));
        assert_eq!(
            heading.suggestions[0].replacement.as_deref(),
            Some("[[Notes]]")
        );

        let anchor = report
            .unresolved_links
            .iter()
            .find(|issue| issue.target.as_deref() == Some("$gone"))
            .expect("bare anchor is reported");
        assert_eq!(anchor.code.as_deref(), Some("missing-anchor"));
        assert!(
            anchor.suggestions.is_empty(),
            "no note to create for an anchor"
        );
        assert!(anchor.byte_range.is_some());

        let disagreements = report
            .silverbullet_links
            .iter()
            .map(|issue| {
                (
                    issue.raw_text.clone().unwrap_or_default(),
                    issue.disagreement.kind,
                )
            })
            .collect::<Vec<_>>();
        assert!(disagreements.contains(&("[[Notes]]".to_string(), DifferentTarget)));
        assert!(disagreements.contains(&("[[Notes@L3C5]]".to_string(), SilverBulletOnly)));
        let first = report
            .silverbullet_links
            .iter()
            .find(|issue| issue.raw_text.as_deref() == Some("[[Notes]]"))
            .expect("root-level exact match is reported");
        assert_eq!(first.document_path, "Space/docs/Page.md");
        assert_eq!(first.line, Some(1));
        assert_eq!(
            first.disagreement.silverbullet.as_deref(),
            Some("Space/Notes.md")
        );
        assert_eq!(
            first.disagreement.obsidian.as_deref(),
            Some("Space/docs/Notes.md")
        );
        let json = serde_json::to_value(&report).expect("report serializes");
        assert!(json["silverbullet_links"]
            .as_array()
            .expect("section")
            .iter()
            .any(|issue| issue["kind"] == "different-target"
                && issue["obsidian"] == "Space/docs/Notes.md"));

        // A path filter narrows the section too.
        let filtered = report.filtered(&DoctorFilter {
            path: Some("Elsewhere".to_string()),
            ..DoctorFilter::default()
        });
        assert!(filtered.silverbullet_links.is_empty());
    }
}
