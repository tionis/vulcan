//! Worldbuilding workflows over an mdbase collection that carries the
//! worldbuilding type pack (`_worldbuilding/pack.yaml`).

use crate::AppError;
use serde::Serialize;
use std::collections::BTreeSet;
use vulcan_core::permissions::{PermissionFilter, PermissionGuard};
use vulcan_core::worldbuilding::check::{
    check, explain, player_base_lint, WbCheckInput, WbDiagnostic, WbExplainRequest, WbExplanation,
    WbPack, WbSeverity,
};
use vulcan_core::VaultPaths;

/// Whether the vault is a worldbuilding collection: an mdbase collection
/// with the worldbuilding pack beside its types. MCP lists `wb_check` only
/// there.
#[must_use]
pub fn is_worldbuilding_vault(paths: &VaultPaths) -> bool {
    let root = paths.vault_root();
    root.join("mdbase.yaml").is_file()
        && root
            .join(vulcan_core::worldbuilding::check::PACK_FOLDER)
            .join("pack.yaml")
            .is_file()
}

/// The tag that marks a note for the GM (spec 5.8).
const GM_TAG: &str = "audience/gm";

/// What a permission guard lets the worldbuilding tools read.
#[derive(Debug, Clone)]
pub struct WbReadScope {
    /// The filter notes are loaded with. When the profile selects notes by
    /// tag or asks a policy hook, it is pinned to the notes the guard
    /// admits, so a `tag:` deny holds here as it does for direct reads.
    pub filter: PermissionFilter,
    /// Whether some note tagged `audience/gm` is unreadable: a GM view would
    /// then be missing what the profile may not see.
    pub hides_gm_notes: bool,
}

/// The read scope of `guard` over the worldbuilding collection. Each note
/// the profile's path rules alone cannot settle is judged by the guard
/// with its tags, read from disk.
///
/// # Errors
///
/// Fails when the vault is not an mdbase collection or its files cannot be
/// listed.
pub fn wb_read_scope<G: PermissionGuard + ?Sized>(
    paths: &VaultPaths,
    guard: &G,
) -> Result<WbReadScope, AppError> {
    let filter = guard.read_filter();
    let permission = filter.path_permission();
    if permission.is_unrestricted() && !guard.has_policy_hook() {
        return Ok(WbReadScope {
            filter,
            hides_gm_notes: false,
        });
    }
    let pin = permission.mentions_tags() || guard.has_policy_hook();
    let collection = vulcan_core::mdbase::load_mdbase_collection(paths.vault_root())
        .map_err(AppError::operation)?
        .ok_or_else(|| AppError::operation("not an mdbase collection: missing mdbase.yaml"))?;
    let discovery =
        vulcan_core::mdbase::discover_mdbase_files(&collection).map_err(AppError::operation)?;
    let mut readable = BTreeSet::new();
    let mut hides_gm_notes = false;
    let mut controls_readable = true;
    let controls = discovery.type_files.len() + discovery.contract_files.len();
    for (index, path) in discovery
        .type_files
        .iter()
        .chain(&discovery.contract_files)
        .chain(&discovery.records)
        .enumerate()
    {
        if guard.check_read_path(path).is_ok() {
            readable.insert(path.clone());
            continue;
        }
        controls_readable &= index >= controls;
        if !hides_gm_notes {
            // Tags that cannot be read may be the GM's.
            hides_gm_notes = guard
                .path_tags(path)
                .is_none_or(|tags| tags.iter().any(|tag| tag == GM_TAG));
        }
    }
    Ok(WbReadScope {
        // A tag rule cannot prove a control folder readable by its path,
        // so mdbase refuses it; every control file was just judged with its
        // tags, and when all of them pass the controls may be loaded.
        filter: if pin && controls_readable {
            filter
                .with_readable_notes(readable)
                .with_implicit_control_reads()
        } else if pin {
            filter.with_readable_notes(readable)
        } else {
            filter
        },
        hides_gm_notes,
    })
}

/// The result of `vulcan wb check`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WbCheckReport {
    /// No diagnostic of severity `error`.
    pub valid: bool,
    /// The pack version (`_worldbuilding/pack.yaml` `version`).
    pub pack: String,
    /// Model notes checked: notes whose type carries `x-worldbuilding`.
    pub notes: usize,
    pub errors: usize,
    pub warnings: usize,
    pub diagnostics: Vec<WbDiagnostic>,
}

/// Runs the rule layer over the whole collection. With `path`, only that
/// note's diagnostics are reported; the collection-wide rules (duplicate
/// ids and names, the SL direction) still see every readable note.
///
/// # Errors
///
/// Fails when the vault is not an mdbase collection, the pack cannot be
/// loaded, a path is denied, or `path` is not a record.
pub fn build_wb_check_report(
    paths: &VaultPaths,
    path: Option<&str>,
    filter: Option<&PermissionFilter>,
) -> Result<WbCheckReport, AppError> {
    build_wb_check_report_since(paths, path, filter, None)
}

/// [`build_wb_check_report`] with the history layer's Git codes over the
/// commits after `since` (spec 8.4, 10): agent writes, commits whose
/// `Vulcan-MCP-Profile` trailer names a profile marked `agent`, that raise
/// `canon` (`history.canonRaised`) or add items to `personal` or `table`
/// notes without `cites` (`history.uncited`); and codes a note held at
/// table canon at `since` that differ now (`history.frozenCode`, the working
/// tree included). Commits without a recorded profile, and uncommitted
/// writes, are not attributed.
///
/// # Errors
///
/// As [`build_wb_check_report`], and when `since` names no commit or the
/// vault is not in a Git repository.
pub fn build_wb_check_report_since(
    paths: &VaultPaths,
    path: Option<&str>,
    filter: Option<&PermissionFilter>,
    since: Option<&str>,
) -> Result<WbCheckReport, AppError> {
    if let Some(path) = path {
        if filter.is_some_and(|filter| !filter.is_allowed(path)) {
            return Err(AppError::operation(format!("permission denied: {path}")));
        }
    }
    let (collection, types, records, files) =
        crate::mdbase::load_worldbuilding_inputs(paths, filter)?;
    if let Some(path) = path {
        let base = std::path::Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("base"))
            && files.iter().any(|file| file == path);
        if records.get(path).is_none() && !base {
            return Err(AppError::operation(format!(
                "not a collection record: {path}"
            )));
        }
    }
    let pack = WbPack::load(&collection.root)
        .map_err(|error| AppError::operation(format!("not a worldbuilding collection: {error}")))?;
    let membership = vulcan_core::worldbuilding::check::Membership::of(&pack)
        .map_err(|error| AppError::operation(format!("not a worldbuilding collection: {error}")))?;
    let model: BTreeSet<&str> = records
        .records
        .iter()
        .filter(|record| {
            record.types.first().is_some_and(|type_name| {
                types.get(type_name).is_some_and(|definition| {
                    definition.frontmatter.get("x-worldbuilding").is_some()
                })
            })
        })
        .filter(|record| membership.admits(record))
        .map(|record| record.path.as_str())
        .collect();
    let notes = model
        .iter()
        .filter(|note| path.is_none_or(|path| **note == path))
        .count();
    let input = WbCheckInput {
        types: &types,
        records: &records,
        pack: &pack,
        root: &collection.root,
        files: &files,
    };
    let mut diagnostics: Vec<WbDiagnostic> = check(&input)
        .into_iter()
        .filter(|diagnostic| path.is_none_or(|path| diagnostic.path == path))
        .collect();
    // The history layer's static lint (spec 8.1): bases, not notes.
    diagnostics.extend(
        player_base_lint(&input)
            .into_iter()
            .filter(|diagnostic| path.is_none_or(|path| diagnostic.path == path)),
    );
    if let Some(since) = since {
        let mut history = history_diagnostics(paths, &collection.root, &model, since)?;
        history.retain(|diagnostic| path.is_none_or(|path| diagnostic.path == path));
        diagnostics.extend(history);
    }
    let errors = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == WbSeverity::Error)
        .count();
    Ok(WbCheckReport {
        valid: errors == 0,
        pack: pack.version,
        notes,
        errors,
        warnings: diagnostics.len() - errors,
        diagnostics,
    })
}

/// `vulcan wb explain`: an answer of the model with its reasons (algorithms
/// A.9). Only the notes `filter` may read are loaded, so an SL note the
/// profile cannot read never shapes the answer.
///
/// # Errors
///
/// Fails when the vault is not a worldbuilding collection, the note is
/// denied, missing or no model note, or the question cannot be read.
pub fn build_wb_explanation(
    paths: &VaultPaths,
    request: &WbExplainRequest,
    filter: Option<&PermissionFilter>,
) -> Result<WbExplanation, AppError> {
    let named = request.note.trim();
    for path in [named.to_string(), format!("{named}.md")] {
        if path.contains('/') && filter.is_some_and(|filter| !filter.is_allowed(&path)) {
            return Err(AppError::operation(format!("permission denied: {path}")));
        }
    }
    let (collection, types, records, files) =
        crate::mdbase::load_worldbuilding_inputs(paths, filter)?;
    let pack = WbPack::load(&collection.root)
        .map_err(|error| AppError::operation(format!("not a worldbuilding collection: {error}")))?;
    explain(
        &WbCheckInput {
            types: &types,
            records: &records,
            pack: &pack,
            root: &collection.root,
            files: &files,
        },
        request,
    )
    .map_err(|error| AppError::operation(error.to_string()))
}

/// What `vulcan bases eval` asks of the worldbuilding model (spec 11.2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WbBasesOptions {
    /// `--at`; `None` for the reference timeline's `present`.
    pub at: Option<String>,
    /// `--timeline`.
    pub timeline: Option<String>,
    /// `--players`.
    pub players: bool,
}

impl WbBasesOptions {
    fn asked(&self) -> bool {
        self.at.is_some() || self.timeline.is_some() || self.players
    }
}

/// `vulcan bases eval` with the worldbuilding answers (spec 11.2). Outside a
/// worldbuilding collection it is the plain evaluation. Inside one, each
/// row that is a model note gets its `wb` object, and in the players' view
/// (asked for, or the profile cannot read every GM note) only player-visible
/// notes (spec 8.1, 8.4) and the files they reference become rows. When the answers cannot be computed and
/// none of the options was given, the rows stay plain and a warning says
/// why.
///
/// # Errors
///
/// Fails as the plain evaluation does, when an option is given outside a
/// worldbuilding collection, or when an option is given and the answers
/// cannot be computed (no reference timeline, no `present`, an unreadable
/// time).
pub fn evaluate_base_file_with_wb(
    paths: &VaultPaths,
    file: &str,
    guard: &vulcan_core::ProfilePermissionGuard,
    explain: bool,
    options: &WbBasesOptions,
) -> Result<vulcan_core::BasesEvalReport, AppError> {
    use vulcan_core::worldbuilding::check::{wb_rows, WbRowQuery, WbRowsRequest};
    use vulcan_core::worldbuilding::overlay::Audience;

    if !is_worldbuilding_vault(paths) {
        if options.asked() {
            return Err(AppError::operation(
                "--at, --timeline and --players need a worldbuilding collection (an `mdbase.yaml` with `_worldbuilding/pack.yaml`)",
            ));
        }
        return crate::browse::evaluate_base_file_with_guard_and_plan(paths, file, guard, explain);
    }
    let scope = wb_read_scope(paths, guard)?;
    let audience = if options.players || scope.hides_gm_notes {
        Audience::Players
    } else {
        Audience::Gm
    };
    let (collection, types, records, files) =
        crate::mdbase::load_worldbuilding_inputs(paths, Some(&scope.filter))?;
    let pack = WbPack::load(&collection.root)
        .map_err(|error| AppError::operation(format!("not a worldbuilding collection: {error}")))?;
    let input = WbCheckInput {
        types: &types,
        records: &records,
        pack: &pack,
        root: &collection.root,
        files: &files,
    };
    let mut report = if audience == Audience::Players {
        let players = vulcan_core::worldbuilding::check::players_visible(&input);
        crate::browse::evaluate_base_file_for_players(paths, file, guard, explain, &players)?
    } else {
        crate::browse::evaluate_base_file_with_guard_and_plan(paths, file, guard, explain)?
    };

    let shown: Vec<Vec<String>> = report
        .views
        .iter()
        .map(|view| {
            view.columns
                .iter()
                .map(|column| column.key.clone())
                .collect()
        })
        .collect();
    let queries: Vec<WbRowQuery<'_>> = report
        .views
        .iter()
        .zip(&shown)
        .flat_map(|(view, shown)| {
            view.rows.iter().map(move |row| WbRowQuery {
                path: &row.document_path,
                shown,
            })
        })
        .collect();
    let answered = wb_rows(
        &input,
        &WbRowsRequest {
            at: options.at.clone(),
            timeline: options.timeline.clone(),
            this: Some(file.to_string()),
            audience,
        },
        &queries,
    );
    let answered = match answered {
        Ok(answered) => answered,
        Err(error) if !options.asked() => {
            report.diagnostics.push(vulcan_core::BasesDiagnostic {
                severity: vulcan_core::BasesDiagnosticSeverity::Warning,
                path: None,
                message: format!("worldbuilding answers left out: {error}"),
            });
            return Ok(report);
        }
        Err(error) => return Err(AppError::operation(error.to_string())),
    };
    apply_wb_rows(&mut report, answered.rows);
    report.wb = Some(serde_json::json!({
        "timeline": answered.timeline,
        "at": answered.at,
        "view": answered.view,
    }));
    Ok(report)
}

/// Puts each model row's `wb` object on it and drops the rows the view may
/// not show; `outcomes` lists the rows of every view in order.
fn apply_wb_rows(
    report: &mut vulcan_core::BasesEvalReport,
    outcomes: Vec<vulcan_core::worldbuilding::check::WbRow>,
) {
    use vulcan_core::worldbuilding::check::WbRow;
    let mut outcomes = outcomes.into_iter();
    for view in &mut report.views {
        let rows = std::mem::take(&mut view.rows);
        view.rows = rows
            .into_iter()
            .filter_map(|mut row| match outcomes.next() {
                Some(WbRow::Drop) => None,
                Some(WbRow::Model(wb)) => {
                    row.wb = Some(wb);
                    Some(row)
                }
                Some(WbRow::Keep) | None => Some(row),
            })
            .collect();
    }
}

/// One `sort_derived` a refresh wrote, or would write with `--dry-run`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WbRefreshChange {
    pub path: String,
    /// The time value's path, such as `span.from`.
    pub at: String,
    /// The number written before, if any.
    pub before: Option<f64>,
    pub after: f64,
}

/// A note a refresh could not write, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WbRefreshSkip {
    pub path: String,
    pub reason: String,
}

/// The result of `vulcan wb refresh`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WbRefreshReport {
    pub dry_run: bool,
    pub changes: Vec<WbRefreshChange>,
    /// The notes written (or, with `--dry-run`, that would be).
    pub changed_paths: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<WbRefreshSkip>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_commit: Option<vulcan_core::AutoCommitReport>,
}

/// What [`refresh_wb_sort_derived`] does.
#[derive(Debug, Clone, Copy)]
pub struct WbRefreshRequest<'a> {
    /// Refresh only this collection-relative note.
    pub path: Option<&'a str>,
    /// The notes the caller may read; the rest are not loaded.
    pub filter: Option<&'a PermissionFilter>,
    pub permission_profile: Option<&'a str>,
    /// [`WbReadScope::hides_gm_notes`]: a refresh then refuses, since values
    /// would resolve without notes the profile cannot read.
    pub hides_gm_notes: bool,
    pub dry_run: bool,
    pub no_commit: bool,
}

/// `vulcan wb refresh`: writes `sort_derived` on every `era` and `relative`
/// time value where it is missing or stale (spec 5.4), as every writer does
/// for the notes it writes; dependants of an edited note keep
/// `time.staleSortDerived` until such a refresh. Each note is written
/// through the mdbase transaction on its own, editing only the top-level
/// keys that hold a refreshed value; a note that cannot be written is
/// reported and the others are still written. Nothing else is added (no
/// `id`, no `schema`).
///
/// # Errors
///
/// Fails when the vault is not a worldbuilding collection, `path` is denied
/// or not a record, or the auto-commit fails.
pub fn refresh_wb_sort_derived(
    paths: &VaultPaths,
    request: &WbRefreshRequest<'_>,
) -> Result<WbRefreshReport, AppError> {
    use vulcan_core::worldbuilding::check::sort_derived_refreshes;

    let filter = request.filter;
    if request.hides_gm_notes {
        return Err(AppError::operation(
            "the permission profile cannot read every GM note, so values would resolve without them; refresh with a profile that reads the whole collection",
        ));
    }
    if let Some(path) = request.path {
        if filter.is_some_and(|filter| !filter.is_allowed(path)) {
            return Err(AppError::operation(format!("permission denied: {path}")));
        }
    }
    let (collection, types, records, files) =
        crate::mdbase::load_worldbuilding_inputs(paths, filter)?;
    if let Some(path) = request.path {
        if records.get(path).is_none() {
            return Err(AppError::operation(format!(
                "not a collection record: {path}"
            )));
        }
    }
    let pack = WbPack::load(&collection.root)
        .map_err(|error| AppError::operation(format!("not a worldbuilding collection: {error}")))?;
    let refreshes: Vec<_> = sort_derived_refreshes(&WbCheckInput {
        types: &types,
        records: &records,
        pack: &pack,
        root: &collection.root,
        files: &files,
    })
    .into_iter()
    .filter(|refresh| request.path.is_none_or(|path| refresh.path == path))
    .collect();
    let prefix = collection_prefix(paths, &collection.root);
    let mut report = WbRefreshReport {
        dry_run: request.dry_run,
        changes: Vec::new(),
        changed_paths: Vec::new(),
        skipped: Vec::new(),
        auto_commit: None,
    };
    let notes: BTreeSet<&str> = refreshes
        .iter()
        .map(|refresh| refresh.path.as_str())
        .collect();
    for note in notes {
        let vault_path = format!("{prefix}{note}");
        match refresh_note(
            paths,
            &collection.root,
            note,
            &vault_path,
            &refreshes,
            request,
        ) {
            Ok(true) => {
                report.changed_paths.push(vault_path);
                report
                    .changes
                    .extend(refreshes.iter().filter(|refresh| refresh.path == note).map(
                        |refresh| WbRefreshChange {
                            path: note.to_string(),
                            at: refresh.at.clone(),
                            before: refresh.written,
                            after: refresh.core,
                        },
                    ));
            }
            Ok(false) => {}
            Err(reason) => report.skipped.push(WbRefreshSkip {
                path: note.to_string(),
                reason,
            }),
        }
    }
    if !request.dry_run && !report.changed_paths.is_empty() {
        report.auto_commit =
            crate::commit::AutoCommitPolicy::for_mutation(paths, request.no_commit)
                .commit(
                    paths,
                    "wb-refresh",
                    &report.changed_paths,
                    request.permission_profile,
                    vulcan_core::Verbosity::Quiet,
                )
                .map_err(AppError::operation)?;
    }
    Ok(report)
}

/// The collection root relative to the vault, with a trailing slash, or
/// empty when they are the same.
fn collection_prefix(paths: &VaultPaths, root: &std::path::Path) -> String {
    let vault = std::fs::canonicalize(paths.vault_root());
    let root = std::fs::canonicalize(root);
    match (vault, root) {
        (Ok(vault), Ok(root)) => root
            .strip_prefix(&vault)
            .ok()
            .and_then(std::path::Path::to_str)
            .filter(|prefix| !prefix.is_empty())
            .map_or_default(|prefix| {
                format!("{}/", prefix.replace(std::path::MAIN_SEPARATOR, "/"))
            }),
        _ => String::new(),
    }
}

/// Writes one note's refreshed values; `Ok(false)` when nothing changes.
/// `sort_derived` refreshed in the proposed sources of a write, as every
/// writer does for the notes it writes (spec core-model.md, IX-11): the
/// written notes resolve against the collection as the write leaves it.
/// `proposed` maps vault-relative paths to their new source, `None` for a
/// deletion. The answer holds only the sources that changed.
///
/// Nothing is refreshed outside a worldbuilding collection, or when the
/// guard cannot read every record: a value would then resolve without
/// notes the writer may not see, or bake what they hold into its number.
/// The check keeps warning `time.staleSortDerived` there until `vulcan wb
/// refresh` runs with a profile that reads the whole collection.
pub(crate) fn refresh_sort_derived_in_writes<G: PermissionGuard + ?Sized>(
    paths: &VaultPaths,
    guard: &G,
    proposed: &std::collections::BTreeMap<&str, Option<&str>>,
) -> std::collections::BTreeMap<String, String> {
    use std::collections::BTreeMap;
    use vulcan_core::worldbuilding::check::{refresh_sort_derived, sort_derived_refreshes};

    if !is_worldbuilding_vault(paths) || proposed.values().all(Option::is_none) {
        return BTreeMap::new();
    }
    let Ok((collection, types, records, files)) =
        crate::mdbase::load_worldbuilding_inputs(paths, None)
    else {
        return BTreeMap::new();
    };
    let Ok(pack) = WbPack::load(&collection.root) else {
        return BTreeMap::new();
    };
    let prefix = collection_prefix(paths, &collection.root);
    // Vault path → collection path, for the written notes.
    let written: BTreeMap<String, Option<&str>> = proposed
        .iter()
        .filter_map(|(path, after)| {
            path.strip_prefix(prefix.as_str())
                .map(|note| (note.to_string(), *after))
        })
        .collect();
    let mut sources = BTreeMap::new();
    for record in &records.records {
        if guard
            .check_read_path(&format!("{prefix}{}", record.path))
            .is_err()
        {
            return BTreeMap::new();
        }
        if written.contains_key(&record.path) {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(collection.root.join(&record.path)) else {
            return BTreeMap::new();
        };
        sources.insert(record.path.clone(), source);
    }
    for (note, after) in &written {
        if let Some(after) = after {
            sources.insert(note.clone(), (*after).to_string());
        }
    }
    let Ok(clock) = vulcan_core::mdbase::MdbaseCelClock::new(
        jiff::Timestamp::now(),
        &collection
            .config
            .settings
            .timezone
            .as_deref()
            .map_or_else(vulcan_core::mdbase::default_mdbase_timezone, str::to_string),
    ) else {
        return BTreeMap::new();
    };
    let proposed_records = vulcan_core::mdbase::analyze_mdbase_record_set_sources(
        &collection,
        &types,
        &sources,
        &clock,
    );
    let mut files: Vec<String> = files
        .into_iter()
        .filter(|file| !matches!(written.get(file), Some(None)))
        .collect();
    files.extend(
        written
            .iter()
            .filter(|(note, after)| after.is_some() && !files.contains(note))
            .map(|(note, _)| note.clone())
            .collect::<Vec<_>>(),
    );
    let refreshes: Vec<_> = sort_derived_refreshes(&WbCheckInput {
        types: &types,
        records: &proposed_records,
        pack: &pack,
        root: &collection.root,
        files: &files,
    })
    .into_iter()
    .filter(|refresh| written.contains_key(&refresh.path))
    .collect();
    let mut updated_sources = BTreeMap::new();
    for (note, after) in &written {
        let Some(after) = after else { continue };
        if let Ok(Some(updated)) = refresh_sort_derived(after, note, &refreshes) {
            updated_sources.insert(format!("{prefix}{note}"), updated);
        }
    }
    updated_sources
}

fn refresh_note(
    paths: &VaultPaths,
    root: &std::path::Path,
    note: &str,
    vault_path: &str,
    refreshes: &[vulcan_core::worldbuilding::check::WbSortRefresh],
    request: &WbRefreshRequest<'_>,
) -> Result<bool, String> {
    use crate::mdbase::{
        apply_managed_mdbase_note_write, MdbaseManagedNoteWriteRequest, MdbaseManagedWriteMode,
        MdbaseWriteOperation,
    };

    let source = std::fs::read_to_string(root.join(note)).map_err(|error| error.to_string())?;
    let Some(updated) =
        vulcan_core::worldbuilding::check::refresh_sort_derived(&source, note, refreshes)
            .map_err(|error| error.to_string())?
    else {
        return Ok(false);
    };
    apply_managed_mdbase_note_write(
        paths,
        &MdbaseManagedNoteWriteRequest {
            path: vault_path,
            before: Some(&source),
            after: Some(&updated),
            operation: MdbaseWriteOperation::Update,
            mode: MdbaseManagedWriteMode::Validated,
            dry_run: request.dry_run,
            permission_profile: request.permission_profile,
            verbosity: vulcan_core::Verbosity::Quiet,
        },
    )
    .map_err(|error| error.to_string())?
    .ok_or_else(|| "not a collection record".to_string())?;
    Ok(true)
}

/// The `Vulcan-MCP-Profile` trailers of a commit message.
fn trailer_profiles(message: &str) -> impl Iterator<Item = &str> {
    message
        .lines()
        .filter_map(|line| line.strip_prefix("Vulcan-MCP-Profile:"))
        .map(str::trim)
        .filter(|profile| !profile.is_empty())
}

/// The history layer's Git codes over `model` (collection-relative model
/// notes the caller may read) since `since`.
fn history_diagnostics(
    paths: &VaultPaths,
    root: &std::path::Path,
    model: &BTreeSet<&str>,
    since: &str,
) -> Result<Vec<WbDiagnostic>, AppError> {
    use std::collections::BTreeMap;
    use vulcan_core::git::{git_commits_since, git_resolve_commit, git_show_file_at};
    use vulcan_core::worldbuilding::check::{
        agent_write_diagnostics, frontmatter_object, frozen_code_diagnostics,
    };

    let vault_root = paths.vault_root();
    let base = git_resolve_commit(vault_root, since).map_err(AppError::operation)?;
    let commits = git_commits_since(vault_root, &base).map_err(AppError::operation)?;
    let prefix = collection_prefix(paths, root);
    // Vault-relative path → collection-relative model note.
    let note_of = |vault_path: &str| -> Option<String> {
        let note = vault_path.strip_prefix(prefix.as_str())?;
        model.contains(note).then(|| note.to_string())
    };
    let at = |revision: &str, vault_path: &str| {
        git_show_file_at(vault_root, vault_path, revision)
            .ok()
            .and_then(|source| frontmatter_object(&source))
    };
    let mut agents: BTreeMap<String, bool> = BTreeMap::new();
    let mut is_agent = |profile: &str| {
        *agents.entry(profile.to_string()).or_insert_with(|| {
            vulcan_core::resolve_permission_profile(paths, Some(profile))
                .is_ok_and(|resolved| resolved.profile.agent)
        })
    };
    let mut out = Vec::new();
    // Current vault path → its path at `since`, for the frozen codes.
    let mut origins: BTreeMap<String, String> = BTreeMap::new();
    for commit in &commits {
        let agent = trailer_profiles(&commit.message).any(&mut is_agent);
        for change in &commit.changes {
            let old = change.old_path.as_deref().unwrap_or(&change.path);
            let origin = origins.remove(old).unwrap_or_else(|| old.to_string());
            if change.status != 'D' {
                origins.insert(change.path.clone(), origin);
            }
            if !agent || change.status == 'D' {
                continue;
            }
            let Some(note) = note_of(&change.path) else {
                continue;
            };
            let Some(after) = at(&commit.commit, &change.path) else {
                continue;
            };
            let before = match (&commit.parent, change.status) {
                (Some(parent), status) if status != 'A' => at(parent, old),
                _ => None,
            };
            let short: String = commit.commit.chars().take(8).collect();
            for mut diagnostic in agent_write_diagnostics(&note, before.as_ref(), &after) {
                diagnostic.message = format!("{} (commit {short})", diagnostic.message);
                out.push(diagnostic);
            }
        }
    }
    // Uncommitted changes count for the frozen codes, not as agent writes.
    if let Ok(status) = vulcan_core::git::git_status(vault_root) {
        for changed in status.changed_paths() {
            origins.entry(changed.clone()).or_insert(changed);
        }
    }
    for (current, origin) in &origins {
        let Some(note) = note_of(current) else {
            continue;
        };
        let Some(then) = at(&base, origin) else {
            continue;
        };
        let Some(now) = std::fs::read_to_string(root.join(&note))
            .ok()
            .and_then(|source| frontmatter_object(&source))
        else {
            continue;
        };
        out.extend(frozen_code_diagnostics(&note, &then, &now));
    }
    out.sort_by(|a, b| (&a.path, &a.at, &a.code).cmp(&(&b.path, &b.at, &b.code)));
    Ok(out)
}
