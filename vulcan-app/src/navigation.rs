//! Generated navigation workflows: plan and reconcile the waypoint and
//! landmark regions of folder notes, report stale regions to `doctor`, and
//! find the regions a move leaves stale.
//!
//! The planner and the Waypoint format adapter live in
//! `vulcan_core::navigation`; this module builds their vault snapshot from
//! the cache and the files on disk and writes reconciled notes through one
//! planned note write.

use crate::export::execute_export_query;
use crate::note_writes::{apply_planned_note_write, PlannedNoteWrite};
use crate::AppError;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use vulcan_core::doctor::DoctorDiagnosticIssue;
use vulcan_core::navigation::{
    parse_navigation_markers, plan_note_navigation, NavigationExportPolicy, NavigationKind,
    NavigationNoteMeta, NavigationSnapshot, NavigationStatus, NoteNavigationPlan,
};
use vulcan_core::ordinary_write::OrdinaryWriteChange;
use vulcan_core::permissions::PermissionFilter;
use vulcan_core::{
    load_vault_config, FolderNotesConfig, NavigationConfig, PermissionGuard, VaultPaths,
};

/// The persisted format of generated regions. Waypoint's is the only one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationFormat {
    #[default]
    Waypoint,
}

/// The vault as generated navigation sees it: the planner's snapshot and the
/// text of every note that carries navigation markers.
#[derive(Debug, Clone)]
pub struct NavigationVault {
    pub config: NavigationConfig,
    pub folder_notes: FolderNotesConfig,
    pub snapshot: NavigationSnapshot,
    /// Text of the notes with navigation markers, by path.
    pub texts: BTreeMap<String, String>,
}

impl NavigationVault {
    /// Load the snapshot from the cache, reading notes from disk to find
    /// their markers.
    pub fn load(paths: &VaultPaths) -> Result<Self, AppError> {
        let loaded = load_vault_config(paths).config;
        let config = loaded.navigation;
        let folder_notes = loaded.folder_notes;
        let connection = vulcan_core::open_cache_connection(paths).map_err(AppError::operation)?;
        let files = {
            let mut statement = connection
                .prepare("SELECT path FROM documents ORDER BY path")
                .map_err(AppError::operation)?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(AppError::operation)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(AppError::operation)?
        };
        let mut notes = BTreeMap::<String, NavigationNoteMeta>::new();
        {
            let mut statement = connection
                .prepare(
                    "SELECT documents.path, properties.frontmatter_json
                     FROM properties JOIN documents ON documents.id = properties.document_id",
                )
                .map_err(AppError::operation)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .map_err(AppError::operation)?;
            for row in rows {
                let (path, frontmatter) = row.map_err(AppError::operation)?;
                let frontmatter = frontmatter
                    .and_then(|json| serde_json::from_str::<Value>(&json).ok())
                    .unwrap_or(Value::Null);
                notes.insert(path, note_meta(&frontmatter));
            }
        }
        let candidates = indexed_marker_notes(&connection, &config);
        let mut texts = BTreeMap::new();
        for path in files.iter().filter(|path| {
            is_markdown(path)
                && candidates
                    .as_ref()
                    .is_none_or(|candidates| candidates.contains(*path))
        }) {
            let Ok(text) =
                vulcan_core::paths::secure_read_to_string(paths.vault_root(), Path::new(path))
            else {
                continue;
            };
            if !text.contains("%%") {
                continue;
            }
            let markers = parse_navigation_markers(&text, &config);
            if let Some(kind) = markers.kind() {
                notes.entry(path.clone()).or_default().kind = Some(kind);
                texts.insert(path.clone(), text);
            }
        }
        Ok(Self {
            config,
            folder_notes,
            snapshot: NavigationSnapshot::new(files, notes),
            texts,
        })
    }

    /// Plan every navigation note, or those in `selected`.
    #[must_use]
    pub fn plan(&self, selected: Option<&BTreeSet<String>>) -> Vec<NoteNavigationPlan> {
        self.plan_with(&self.snapshot, &BTreeMap::new(), selected)
    }

    /// Plan against another snapshot of the same notes, such as one with
    /// moves applied; `renames` maps a moved note's old path to its new one,
    /// which its plan then carries.
    #[must_use]
    pub fn plan_with(
        &self,
        snapshot: &NavigationSnapshot,
        renames: &BTreeMap<String, String>,
        selected: Option<&BTreeSet<String>>,
    ) -> Vec<NoteNavigationPlan> {
        self.texts
            .iter()
            .filter(|(path, _)| selected.is_none_or(|selected| selected.contains(*path)))
            .filter_map(|(path, text)| {
                let path = renames.get(path).unwrap_or(path);
                let markers = parse_navigation_markers(text, &self.config);
                plan_note_navigation(
                    path,
                    text,
                    &markers,
                    snapshot,
                    &self.config,
                    &self.folder_notes,
                )
            })
            .collect()
    }
}

/// The notes whose indexed `%%` lines contain a configured trigger or a
/// region marker: the only notes that can hold generated navigation. `None`
/// when the index cannot say, because it predates those lines or a note was
/// indexed by an older parser; every note is then read.
fn indexed_marker_notes(
    connection: &rusqlite::Connection,
    config: &NavigationConfig,
) -> Option<BTreeSet<String>> {
    let outdated: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM documents
                 WHERE lower(extension) = 'md' AND parser_version != ?1)",
            [vulcan_core::PARSER_VERSION],
            |row| row.get(0),
        )
        .ok()?;
    if outdated {
        return None;
    }
    let markers = [config.waypoint_marker.trim(), config.landmark_marker.trim()]
        .into_iter()
        .chain(
            [NavigationKind::Waypoint, NavigationKind::Landmark]
                .into_iter()
                .flat_map(|kind| [kind.begin_marker(), kind.end_marker()]),
        )
        .collect::<Vec<_>>();
    let mut statement = connection
        .prepare(
            "SELECT DISTINCT documents.path FROM percent_comment_lines
             JOIN documents ON documents.id = percent_comment_lines.document_id
             WHERE instr(percent_comment_lines.text, ?1) > 0",
        )
        .ok()?;
    let mut notes = BTreeSet::new();
    for marker in markers {
        let rows = statement
            .query_map([marker], |row| row.get::<_, String>(0))
            .ok()?;
        for row in rows {
            notes.insert(row.ok()?);
        }
    }
    Some(notes)
}

fn is_markdown(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

fn note_meta(frontmatter: &Value) -> NavigationNoteMeta {
    let title = frontmatter
        .get("title")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let aliases = ["aliases", "alias"]
        .iter()
        .find_map(|key| frontmatter.get(*key))
        .map_or_default(|value| match value {
            Value::String(alias) => vec![alias.clone()],
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect(),
            _ => Vec::new(),
        });
    NavigationNoteMeta {
        title,
        aliases,
        kind: None,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NavigationSummary {
    pub current: usize,
    pub stale: usize,
    pub pending: usize,
    pub invalid: usize,
}

impl NavigationSummary {
    fn of(notes: &[NoteNavigationPlan]) -> Self {
        let mut summary = Self::default();
        for note in notes {
            match note.status {
                NavigationStatus::Current => summary.current += 1,
                NavigationStatus::Stale => summary.stale += 1,
                NavigationStatus::Pending => summary.pending += 1,
                NavigationStatus::Invalid => summary.invalid += 1,
            }
        }
        summary
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NavigationReport {
    pub format: NavigationFormat,
    pub dry_run: bool,
    pub summary: NavigationSummary,
    pub notes: Vec<NoteNavigationPlan>,
    /// The notes reconciliation updated, or would update on a dry run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub updated: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavigationRequest {
    pub query: Option<String>,
    pub query_json: Option<String>,
    pub format: NavigationFormat,
    pub dry_run: bool,
    pub permission_profile: Option<String>,
}

fn selection(
    paths: &VaultPaths,
    request: &NavigationRequest,
    filter: Option<&PermissionFilter>,
) -> Result<Option<BTreeSet<String>>, AppError> {
    if request.query.is_none() && request.query_json.is_none() && filter.is_none() {
        return Ok(None);
    }
    let report = execute_export_query(
        paths,
        request.query.as_deref(),
        request.query_json.as_deref(),
        filter,
    )?;
    Ok(Some(
        report
            .notes
            .into_iter()
            .map(|note| note.document_path)
            .collect(),
    ))
}

/// Report the state of each selected note's generated navigation without
/// changing anything.
pub fn plan_navigation(
    paths: &VaultPaths,
    request: &NavigationRequest,
    filter: Option<&PermissionFilter>,
) -> Result<NavigationReport, AppError> {
    let vault = NavigationVault::load(paths)?;
    let selected = selection(paths, request, filter)?;
    let notes = vault.plan(selected.as_ref());
    Ok(NavigationReport {
        format: request.format,
        dry_run: true,
        summary: NavigationSummary::of(&notes),
        notes,
        updated: Vec::new(),
    })
}

/// Regenerate the stale and pending regions of the selected notes in one
/// write. Nothing is written when any selected note is invalid: malformed
/// regions are never repaired by guessing.
pub fn reconcile_navigation(
    paths: &VaultPaths,
    request: &NavigationRequest,
    filter: Option<&PermissionFilter>,
) -> Result<NavigationReport, AppError> {
    let vault = NavigationVault::load(paths)?;
    let selected = selection(paths, request, filter)?;
    let notes = vault.plan(selected.as_ref());
    let invalid = notes
        .iter()
        .filter(|note| note.status == NavigationStatus::Invalid)
        .map(|note| {
            let problems = note
                .problems
                .iter()
                .map(|problem| problem.message.clone())
                .collect::<Vec<_>>()
                .join("; ");
            format!("{}: {problems}", note.path)
        })
        .collect::<Vec<_>>();
    if !invalid.is_empty() {
        return Err(AppError::operation_with_code(
            "navigation_invalid",
            format!(
                "generated navigation cannot be reconciled until these notes are fixed by hand: {}",
                invalid.join(" | ")
            ),
        ));
    }
    let updated = write_plans(
        paths,
        &vault,
        &notes,
        request.dry_run,
        request.permission_profile.as_deref(),
    )?;
    Ok(NavigationReport {
        format: request.format,
        dry_run: request.dry_run,
        summary: NavigationSummary::of(&notes),
        notes,
        updated,
    })
}

/// Write the updated text of every plan that has one, as one batch.
fn write_plans(
    paths: &VaultPaths,
    vault: &NavigationVault,
    notes: &[NoteNavigationPlan],
    dry_run: bool,
    permission_profile: Option<&str>,
) -> Result<Vec<String>, AppError> {
    let changes = notes
        .iter()
        .filter_map(|note| {
            let after = note.updated_text.as_ref()?;
            let before = vault.texts.get(&note.path)?;
            Some(OrdinaryWriteChange {
                path: note.path.clone(),
                before: Some(before.clone()),
                after: Some(after.clone()),
            })
        })
        .collect::<Vec<_>>();
    if !changes.is_empty() {
        let selection = vulcan_core::resolve_permission_profile(paths, permission_profile)
            .map_err(AppError::operation)?;
        let guard = vulcan_core::ProfilePermissionGuard::new(paths, selection);
        for change in &changes {
            guard
                .check_write_path(&change.path)
                .map_err(AppError::operation)?;
        }
    }
    apply_planned_note_write(
        paths,
        &PlannedNoteWrite::new(&changes, permission_profile)
            .dry_run(dry_run)
            .rewrite_journal(),
    )?;
    Ok(changes.into_iter().map(|change| change.path).collect())
}

/// `doctor` findings: stale or pending regions, orphan markers, notes with
/// several regions, and navigation outside valid folder notes.
pub fn navigation_doctor_issues(
    paths: &VaultPaths,
) -> Result<Vec<DoctorDiagnosticIssue>, AppError> {
    let vault = NavigationVault::load(paths)?;
    let mut issues = Vec::new();
    for note in vault.plan(None) {
        let kind = note.kind.as_str();
        match note.status {
            NavigationStatus::Current => {}
            NavigationStatus::Stale => issues.push(issue(
                &note.path,
                note.line,
                format!("stale_region: the generated {kind} region no longer matches the folder tree; run `vulcan navigation reconcile`"),
            )),
            NavigationStatus::Pending => issues.push(issue(
                &note.path,
                note.line,
                format!("pending_trigger: the {kind} trigger has not been expanded; run `vulcan navigation reconcile`"),
            )),
            NavigationStatus::Invalid => {
                let has_region = vault
                    .texts
                    .get(&note.path)
                    .is_some_and(|text| text.contains(note.kind.begin_marker()));
                for problem in &note.problems {
                    let message = if problem.code == "not_a_folder_note" && has_region {
                        format!(
                            "invalid_folder_note: this note holds a generated {kind} region but is no longer a folder note (was it or its folder moved or renamed?): {}",
                            problem.message
                        )
                    } else {
                        format!("{}: {}", problem.code, problem.message)
                    };
                    issues.push(issue(&note.path, problem.line, message));
                }
            }
        }
    }
    Ok(issues)
}

fn issue(path: &str, line: Option<usize>, message: String) -> DoctorDiagnosticIssue {
    DoctorDiagnosticIssue {
        document_path: Some(path.to_string()),
        message,
        byte_range: None,
        line,
        ..Default::default()
    }
}

/// Which generated regions a set of moves leaves stale, and the plans that
/// would bring them up to date. Regions already stale before the moves are
/// left out: the moves did not cause them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NavigationMoveImpact {
    /// Notes whose generated navigation the moves change.
    pub affected: Vec<String>,
    /// The notes reconciled in the same operation (`on_change = "reconcile"`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reconciled: Vec<String>,
}

impl NavigationMoveImpact {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.affected.is_empty()
    }
}

/// The generated navigation that moving the files in `moves` (source to
/// destination) changes. With `applied`, the moves have already happened
/// and the cache reflects them; otherwise they are planned.
pub fn navigation_move_impact(
    paths: &VaultPaths,
    moves: &[(String, String)],
    applied: bool,
) -> Result<NavigationMoveImpact, AppError> {
    let vault = NavigationVault::load(paths)?;
    if vault.texts.is_empty() || moves.is_empty() {
        return Ok(NavigationMoveImpact::default());
    }
    let forward = moves.iter().cloned().collect::<BTreeMap<_, _>>();
    let backward = moves
        .iter()
        .map(|(from, to)| (to.clone(), from.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut other = vault.snapshot.clone();
    let (before, after) = if applied {
        for (from, to) in moves.iter().rev() {
            other = other.with_move(to, from);
        }
        (vault.plan_with(&other, &backward, None), vault.plan(None))
    } else {
        for (from, to) in moves {
            other = other.with_move(from, to);
        }
        (vault.plan(None), vault.plan_with(&other, &forward, None))
    };
    // Key both sides by the path after the moves.
    let after_path = |path: &str| -> String {
        forward
            .get(path)
            .cloned()
            .unwrap_or_else(|| path.to_string())
    };
    let stale_before = before
        .into_iter()
        .filter(|plan| plan.status != NavigationStatus::Current)
        .map(|plan| after_path(&plan.path))
        .collect::<BTreeSet<_>>();
    let affected = after
        .into_iter()
        .filter(|plan| plan.status != NavigationStatus::Current)
        .map(|plan| plan.path)
        .filter(|path| !stale_before.contains(path))
        .collect();
    Ok(NavigationMoveImpact {
        affected,
        reconciled: Vec::new(),
    })
}

/// The notes whose generated navigation is not current, recorded before an
/// operation that adds or removes files so that
/// [`navigation_change_impact`] can tell which regions it made stale.
pub fn navigation_not_current(paths: &VaultPaths) -> Result<BTreeSet<String>, AppError> {
    let vault = NavigationVault::load(paths)?;
    if vault.texts.is_empty() {
        return Ok(BTreeSet::new());
    }
    Ok(vault
        .plan(None)
        .into_iter()
        .filter(|plan| plan.status != NavigationStatus::Current)
        .map(|plan| plan.path)
        .collect())
}

/// After an operation added or removed files and refreshed the cache: the
/// generated regions it left stale, leaving out those already not current
/// before it (`before`, from [`navigation_not_current`]). Pass the impact
/// to [`follow_up_navigation_moves`] to reconcile it when configured.
pub fn navigation_change_impact(
    paths: &VaultPaths,
    before: &BTreeSet<String>,
) -> Result<NavigationMoveImpact, AppError> {
    let affected = navigation_not_current(paths)?
        .into_iter()
        .filter(|path| !before.contains(path))
        .collect();
    Ok(NavigationMoveImpact {
        affected,
        reconciled: Vec::new(),
    })
}

/// After moves have been applied: reconcile the regions they left stale when
/// `on_change = "reconcile"`, else only report them. Returns the impact with
/// `reconciled` filled in.
pub fn follow_up_navigation_moves(
    paths: &VaultPaths,
    mut impact: NavigationMoveImpact,
    permission_profile: Option<&str>,
) -> Result<NavigationMoveImpact, AppError> {
    if impact.is_empty()
        || load_vault_config(paths).config.navigation.on_change
            != vulcan_core::navigation::NavigationOnChange::Reconcile
    {
        return Ok(impact);
    }
    let vault = NavigationVault::load(paths)?;
    let selected = impact.affected.iter().cloned().collect::<BTreeSet<_>>();
    let plans = vault
        .plan(Some(&selected))
        .into_iter()
        .filter(|plan| {
            matches!(
                plan.status,
                NavigationStatus::Stale | NavigationStatus::Pending
            )
        })
        .collect::<Vec<_>>();
    impact.reconciled = write_plans(paths, &vault, &plans, false, permission_profile)?;
    Ok(impact)
}

/// Reconcile every stale or pending region after file changes, when
/// `[navigation] on_change = "reconcile"`; the daemon calls this after each
/// incremental scan. Invalid notes are skipped rather than blocking the
/// others, since no one is there to fix them; `doctor` reports them.
pub fn reconcile_after_changes(paths: &VaultPaths) -> Result<Vec<String>, AppError> {
    if load_vault_config(paths).config.navigation.on_change
        != vulcan_core::navigation::NavigationOnChange::Reconcile
    {
        return Ok(Vec::new());
    }
    let vault = NavigationVault::load(paths)?;
    let plans = vault
        .plan(None)
        .into_iter()
        .filter(|plan| {
            matches!(
                plan.status,
                NavigationStatus::Stale | NavigationStatus::Pending
            )
        })
        .collect::<Vec<_>>();
    write_plans(paths, &vault, &plans, false, None)
}

/// The generated-navigation export policy (`[navigation] export`) applied to
/// note text on its way into an export, site build, or publication. The
/// projection uses the same planner as reconciliation and never writes.
#[derive(Debug, Clone)]
pub struct NavigationExportProjection {
    policy: NavigationExportPolicy,
    plans: BTreeMap<String, NoteNavigationPlan>,
    texts: BTreeMap<String, String>,
}

impl NavigationExportProjection {
    /// Load the vault's plans unless the policy publishes notes as stored.
    pub fn load(paths: &VaultPaths) -> Result<Self, AppError> {
        let policy = load_vault_config(paths).config.navigation.export;
        if policy == NavigationExportPolicy::Source {
            return Ok(Self {
                policy,
                plans: BTreeMap::new(),
                texts: BTreeMap::new(),
            });
        }
        let vault = NavigationVault::load(paths)?;
        let plans = vault
            .plan(None)
            .into_iter()
            .map(|plan| (plan.path.clone(), plan))
            .collect();
        Ok(Self {
            policy,
            plans,
            texts: vault.texts,
        })
    }

    /// The text to publish for the note at `path` read as `content`, and
    /// whether it differs from `content`.
    pub fn project(&self, path: &str, content: String) -> Result<(String, bool), AppError> {
        let Some((plan, state)) = self.outdated(path, &content) else {
            return Ok((content, false));
        };
        match self.policy {
            NavigationExportPolicy::Source | NavigationExportPolicy::Warn => Ok((content, false)),
            NavigationExportPolicy::RequireCurrent => Err(AppError::operation_with_code(
                "navigation_not_current",
                format!(
                    "`{path}` has a {state} generated {} region; run `vulcan navigation reconcile` or set `[navigation] export = \"regenerate\"`",
                    plan.kind.as_str()
                ),
            )),
            NavigationExportPolicy::Regenerate => match &plan.updated_text {
                Some(updated) => Ok((updated.clone(), true)),
                None => Ok((content, false)),
            },
        }
    }

    /// With `export = "warn"`, the warning for the note at `path` read as
    /// `content` when its generated region is not current.
    #[must_use]
    pub fn warning(&self, path: &str, content: &str) -> Option<String> {
        if self.policy != NavigationExportPolicy::Warn {
            return None;
        }
        let (plan, state) = self.outdated(path, content)?;
        Some(format!(
            "`{path}` has a {state} generated {} region and is published as stored; run `vulcan navigation reconcile`",
            plan.kind.as_str()
        ))
    }

    /// The plan of a note whose region is not current, and how it is not.
    /// A note changed since the plans were made is published as read.
    fn outdated(&self, path: &str, content: &str) -> Option<(&NoteNavigationPlan, &'static str)> {
        let plan = self.plans.get(path)?;
        if self.texts.get(path).map(String::as_str) != Some(content) {
            return None;
        }
        let state = match plan.status {
            NavigationStatus::Current => return None,
            NavigationStatus::Stale => "stale",
            NavigationStatus::Pending => "pending",
            NavigationStatus::Invalid => "malformed",
        };
        Some((plan, state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;
    use vulcan_core::{scan_vault, ScanMode};

    fn vault(files: &[(&str, &str)]) -> (TempDir, VaultPaths) {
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

    const CURRENT: &str = "%% Begin Waypoint %%\n- [[x]]\n\n%% End Waypoint %%\n";

    #[test]
    fn the_index_names_the_notes_with_markers_without_reading_others() {
        let (temp, paths) = vault(&[
            ("A/A.md", CURRENT),
            ("A/x.md", "x %% a comment %%"),
            ("B/B.md", "> %% Contents %%\n"),
            ("B/y.md", "y"),
        ]);
        let connection = vulcan_core::open_cache_connection(&paths).expect("cache");
        let default = NavigationConfig::default();
        assert_eq!(
            indexed_marker_notes(&connection, &default),
            Some(BTreeSet::from(["A/A.md".to_string()]))
        );
        let custom = NavigationConfig {
            waypoint_marker: "%% Contents %%".to_string(),
            ..NavigationConfig::default()
        };
        assert_eq!(
            indexed_marker_notes(&connection, &custom),
            Some(BTreeSet::from(["A/A.md".to_string(), "B/B.md".to_string()]))
        );
        fs::write(
            temp.path().join(".vulcan/config.toml"),
            "[navigation]\nwaypoint_marker = \"%% Contents %%\"\n",
        )
        .expect("config");
        let loaded = NavigationVault::load(&paths).expect("load");
        assert_eq!(
            loaded.texts.keys().collect::<Vec<_>>(),
            ["A/A.md", "B/B.md"]
        );

        // A note indexed by an older parser has no lines recorded yet, so
        // every note is read until the next scan.
        connection
            .execute(
                "UPDATE documents SET parser_version = 0 WHERE path = 'A/x.md'",
                [],
            )
            .expect("age");
        assert_eq!(indexed_marker_notes(&connection, &default), None);
    }

    #[test]
    fn moves_report_the_regions_they_make_stale() {
        let (_temp, paths) = vault(&[
            ("A/A.md", CURRENT),
            ("A/x.md", "x"),
            ("B/y.md", "y"),
            (
                "C/C.md",
                "%% Begin Waypoint %%\n- [[old]]\n%% End Waypoint %%\n",
            ),
            ("C/z.md", "z"),
        ]);
        let impact = navigation_move_impact(
            &paths,
            &[("B/y.md".to_string(), "A/y.md".to_string())],
            false,
        )
        .expect("impact");
        // C was stale before the move, so the move is not blamed for it.
        assert_eq!(impact.affected, ["A/A.md"]);
        let unrelated = navigation_move_impact(
            &paths,
            &[("B/y.md".to_string(), "B/w.md".to_string())],
            false,
        )
        .expect("impact");
        assert!(unrelated.is_empty());
        // Moving the folder note itself out of its folder invalidates it.
        let moved = navigation_move_impact(
            &paths,
            &[("A/A.md".to_string(), "B/A.md".to_string())],
            false,
        )
        .expect("impact");
        assert_eq!(moved.affected, ["B/A.md"]);
    }

    #[test]
    fn applied_moves_are_compared_with_the_tree_before_them() {
        let (temp, paths) = vault(&[("A/A.md", CURRENT), ("A/x.md", "x"), ("B/y.md", "y")]);
        fs::rename(temp.path().join("B/y.md"), temp.path().join("A/y.md")).expect("move");
        scan_vault(&paths, ScanMode::Incremental).expect("scan");
        let impact = navigation_move_impact(
            &paths,
            &[("B/y.md".to_string(), "A/y.md".to_string())],
            true,
        )
        .expect("impact");
        assert_eq!(impact.affected, ["A/A.md"]);
    }

    #[test]
    fn follow_up_reconciles_only_when_configured() {
        let (temp, paths) = vault(&[("A/A.md", CURRENT), ("A/x.md", "x"), ("A/y.md", "y")]);
        let impact = NavigationMoveImpact {
            affected: vec!["A/A.md".to_string()],
            reconciled: Vec::new(),
        };
        let reported = follow_up_navigation_moves(&paths, impact.clone(), None).expect("report");
        assert!(reported.reconciled.is_empty());
        assert_eq!(
            fs::read_to_string(temp.path().join("A/A.md")).expect("read"),
            CURRENT
        );

        fs::write(
            temp.path().join(".vulcan/config.toml"),
            "[navigation]\non_change = \"reconcile\"\n",
        )
        .expect("config");
        let reconciled = follow_up_navigation_moves(&paths, impact, None).expect("reconcile");
        assert_eq!(reconciled.reconciled, ["A/A.md"]);
        assert_eq!(
            fs::read_to_string(temp.path().join("A/A.md")).expect("read"),
            "%% Begin Waypoint %%\n- [[x]]\n- [[y]]\n\n%% End Waypoint %%\n"
        );
    }

    #[test]
    fn changes_are_reconciled_only_when_configured_and_skip_invalid_notes() {
        let (temp, paths) = vault(&[
            ("A/A.md", "%% Waypoint %%\n"),
            ("A/x.md", "x"),
            ("B/B.md", "%% Begin Waypoint %%\n"),
            ("B/y.md", "y"),
        ]);
        assert!(reconcile_after_changes(&paths).expect("off").is_empty());
        fs::write(
            temp.path().join(".vulcan/config.toml"),
            "[navigation]\non_change = \"reconcile\"\n",
        )
        .expect("config");
        assert_eq!(reconcile_after_changes(&paths).expect("on"), ["A/A.md"]);
        assert_eq!(
            fs::read_to_string(temp.path().join("A/A.md")).expect("read"),
            CURRENT
        );
        assert_eq!(
            fs::read_to_string(temp.path().join("B/B.md")).expect("read"),
            "%% Begin Waypoint %%\n"
        );
        assert!(reconcile_after_changes(&paths).expect("again").is_empty());
    }

    #[test]
    fn added_and_removed_files_report_only_the_regions_they_make_stale() {
        let stale = "%% Begin Waypoint %%\n- [[gone]]\n%% End Waypoint %%\n";
        let (temp, paths) = vault(&[
            ("A/A.md", CURRENT),
            ("A/x.md", "x"),
            ("B/B.md", stale),
            ("B/beta.md", "beta"),
        ]);
        let before = navigation_not_current(&paths).expect("before");
        assert_eq!(before, BTreeSet::from(["B/B.md".to_string()]));
        fs::write(temp.path().join("A/new.md"), "new").expect("add");
        fs::write(temp.path().join("B/other.md"), "other").expect("add");
        scan_vault(&paths, ScanMode::Incremental).expect("scan");
        let impact = navigation_change_impact(&paths, &before).expect("impact");
        assert_eq!(impact.affected, ["A/A.md"]);

        fs::write(
            temp.path().join(".vulcan/config.toml"),
            "[navigation]\non_change = \"reconcile\"\n",
        )
        .expect("config");
        let impact = follow_up_navigation_moves(&paths, impact, None).expect("follow up");
        assert_eq!(impact.reconciled, ["A/A.md"]);
        assert_eq!(
            fs::read_to_string(temp.path().join("A/A.md")).expect("read"),
            "%% Begin Waypoint %%\n- [[new]]\n- [[x]]\n\n%% End Waypoint %%\n"
        );
        assert_eq!(
            fs::read_to_string(temp.path().join("B/B.md")).expect("read"),
            stale
        );
    }

    /// More notes than an ordinary write batch holds (32) reconcile as one
    /// journaled change.
    #[test]
    fn reconciling_many_notes_writes_them_in_one_change() {
        let files = (0..40)
            .flat_map(|index| {
                [
                    (format!("F{index:02}/F{index:02}.md"), "%% Waypoint %%\n"),
                    (format!("F{index:02}/x{index:02}.md"), "x"),
                ]
            })
            .collect::<Vec<_>>();
        let files = files
            .iter()
            .map(|(path, text)| (path.as_str(), *text))
            .collect::<Vec<_>>();
        let (temp, paths) = vault(&files);
        let report =
            reconcile_navigation(&paths, &NavigationRequest::default(), None).expect("reconcile");
        assert_eq!(report.updated.len(), 40, "{report:?}");
        assert_eq!(
            fs::read_to_string(temp.path().join("F39/F39.md")).expect("read"),
            "%% Begin Waypoint %%\n- [[x39]]\n\n%% End Waypoint %%\n"
        );
    }

    #[test]
    fn export_projection_follows_the_policy_without_writing() {
        let stale = "%% Begin Waypoint %%\n- [[gone]]\n%% End Waypoint %%\n";
        let (temp, paths) = vault(&[("A/A.md", stale), ("A/x.md", "x"), ("B/b.md", "b")]);
        let source = NavigationExportProjection::load(&paths).expect("source");
        assert_eq!(
            source
                .project("A/A.md", stale.to_string())
                .expect("project"),
            (stale.to_string(), false)
        );

        fs::write(
            temp.path().join(".vulcan/config.toml"),
            "[navigation]\nexport = \"regenerate\"\n",
        )
        .expect("config");
        let regenerate = NavigationExportProjection::load(&paths).expect("regenerate");
        assert_eq!(
            regenerate
                .project("A/A.md", stale.to_string())
                .expect("project"),
            (CURRENT.to_string(), true)
        );
        assert_eq!(
            regenerate
                .project("B/b.md", "b".to_string())
                .expect("project"),
            ("b".to_string(), false)
        );
        assert_eq!(
            fs::read_to_string(temp.path().join("A/A.md")).expect("read"),
            stale
        );

        fs::write(
            temp.path().join(".vulcan/config.toml"),
            "[navigation]\nexport = \"require_current\"\n",
        )
        .expect("config");
        let strict = NavigationExportProjection::load(&paths).expect("strict");
        let error = strict
            .project("A/A.md", stale.to_string())
            .expect_err("stale region refused");
        assert!(error
            .to_string()
            .contains("stale generated waypoint region"));
        assert!(strict.project("A/A.md", CURRENT.to_string()).is_ok());
        assert_eq!(strict.warning("A/A.md", stale), None);

        fs::write(
            temp.path().join(".vulcan/config.toml"),
            "[navigation]\nexport = \"warn\"\n",
        )
        .expect("config");
        let warn = NavigationExportProjection::load(&paths).expect("warn");
        assert_eq!(
            warn.project("A/A.md", stale.to_string()).expect("project"),
            (stale.to_string(), false)
        );
        let warning = warn.warning("A/A.md", stale).expect("warning");
        assert!(
            warning.contains("stale generated waypoint region and is published as stored"),
            "{warning}"
        );
        assert_eq!(warn.warning("B/b.md", "b"), None);
        // A note changed since the plans were made is published as read.
        assert_eq!(warn.warning("A/A.md", CURRENT), None);
    }

    #[test]
    fn doctor_reports_stale_pending_invalid_and_moved_folder_notes() {
        let (_temp, paths) = vault(&[
            (
                "A/A.md",
                "%% Begin Waypoint %%\n- [[gone]]\n%% End Waypoint %%\n",
            ),
            ("A/x.md", "x"),
            ("B/B.md", "%% Landmark %%\n"),
            ("B/y.md", "y"),
            ("C/note.md", "%% Begin Waypoint %%\n%% End Waypoint %%\n"),
            ("D/D.md", "%% Begin Waypoint %%\n"),
            ("E/E.md", "%% Waypoint %%\n%% Waypoint %%\n"),
        ]);
        let issues = navigation_doctor_issues(&paths).expect("issues");
        let messages = issues
            .iter()
            .map(|issue| {
                format!(
                    "{} {}",
                    issue.document_path.as_deref().unwrap_or(""),
                    issue.message.split(':').next().unwrap_or("")
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            messages,
            [
                "A/A.md stale_region",
                "B/B.md pending_trigger",
                "C/note.md invalid_folder_note",
                "D/D.md orphan_marker",
                "E/E.md multiple_regions",
            ]
        );
    }
}
