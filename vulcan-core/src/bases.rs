use crate::expression::eval::EvalContext;
use crate::expression::parse_expression;
use crate::expression::value::DataviewTimeZone;
use crate::note_lookup::{IndexedNoteLookup, NoteLookup};
use crate::note_store::{DirectNoteStore, NoteStore};
use crate::paths::{
    normalize_relative_input_path, secure_read_to_string, secure_write, RelativePathError,
    RelativePathOptions,
};
use crate::permissions::{PermissionError, PermissionFilter, PermissionGuard};
use crate::properties::{
    build_note_lookup_index, note_filter_expression_source, query_notes_shared_over,
    query_notes_with_filter, NoteIndexReadScope,
};
use crate::tasknotes::extract_tasknote;
use crate::{load_vault_config, NoteQuery, NoteRecord, PropertyError, VaultPaths};
use serde::Serialize;
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug)]
pub enum BasesError {
    InvalidPath(RelativePathError),
    Io(std::io::Error),
    Property(PropertyError),
    Source(String),
    Yaml(yaml_serde::Error),
}

impl Display for BasesError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPath(error) => write!(formatter, "invalid base file path: {error}"),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Property(error) => write!(formatter, "{error}"),
            Self::Source(error) => write!(formatter, "{error}"),
            Self::Yaml(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for BasesError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Property(error) => Some(error),
            Self::Yaml(error) => Some(error),
            Self::Source(_) => None,
            Self::InvalidPath(error) => Some(error),
        }
    }
}

impl From<std::io::Error> for BasesError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<PropertyError> for BasesError {
    fn from(error: PropertyError) -> Self {
        Self::Property(error)
    }
}

impl From<yaml_serde::Error> for BasesError {
    fn from(error: yaml_serde::Error) -> Self {
        Self::Yaml(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BasesDiagnostic {
    pub path: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesEvalReport {
    pub file: String,
    pub views: Vec<BasesEvaluatedView>,
    pub diagnostics: Vec<BasesDiagnostic>,
    /// Set when rows came from calendar or contact sources: they depend on
    /// this device's replicas and when they were last refreshed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub non_reproducible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BasesFileInfo {
    pub file: String,
    pub source_type: String,
    pub views: Vec<BasesFileViewInfo>,
    pub diagnostics: Vec<BasesDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BasesFileViewInfo {
    pub name: Option<String>,
    pub view_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BasesColumn {
    pub key: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BasesGroupBy {
    pub property: String,
    pub display_name: String,
    pub descending: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesEvaluatedView {
    pub name: Option<String>,
    pub view_type: String,
    pub filters: Vec<String>,
    pub sort_by: Option<String>,
    pub sort_descending: bool,
    pub columns: Vec<BasesColumn>,
    pub group_by: Option<BasesGroupBy>,
    pub rows: Vec<BasesRow>,
    /// The note plan behind `rows`, when explaining (QRY.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<crate::plan::QueryPlanExplain>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesRow {
    pub document_path: String,
    pub file_name: String,
    pub file_ext: String,
    pub file_mtime: i64,
    pub properties: Value,
    pub formulas: BTreeMap<String, Value>,
    pub cells: BTreeMap<String, Value>,
    pub group_value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesSourceRequest {
    pub filters: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<Value>,
    #[serde(skip)]
    pub read_filter: Option<PermissionFilter>,
    /// Rows need stored fields only: nothing in the base reads a row's
    /// tags, links, inlinks, tasks, or lists.
    #[serde(skip)]
    pub stored_only: bool,
    /// Calendar and contact sources the caller may read; `None` when the
    /// evaluation is unrestricted.
    #[serde(skip)]
    pub sources_read: Option<crate::permissions::SourceScope>,
}

pub trait BasesSource: Send + Sync {
    fn rows(
        &self,
        paths: &VaultPaths,
        request: &BasesSourceRequest,
    ) -> Result<Vec<NoteRecord>, BasesError>;

    /// Rows for an evaluation over `universe`, its readable notes, plus the
    /// note plan that produced them for `--explain` output (QRY.5). Rows
    /// need only stored fields when `request.stored_only` is set. The
    /// evaluator still authorizes every row against the universe, so
    /// overriding is an optimization that keeps filters inside it. The
    /// default delegates to [`BasesSource::rows`] and reports no plan.
    fn rows_planned(
        &self,
        paths: &VaultPaths,
        request: &BasesSourceRequest,
        universe: Option<&IndexedNoteLookup<'_>>,
    ) -> Result<(Vec<Arc<NoteRecord>>, Option<crate::plan::QueryPlanExplain>), BasesError> {
        let _ = universe;
        self.rows(paths, request)
            .map(|rows| (rows.into_iter().map(Arc::new).collect(), None))
    }

    /// Whether [`BasesSource::rows_planned`] reads its rows from the
    /// universe it is given, so their incoming links are already limited to
    /// it. Other rows take incoming links from the universe.
    fn rows_from_universe(&self) -> bool {
        false
    }

    /// Whether the rows are exactly the universe notes the request's
    /// filters match, so a view that keeps only its first rows may have
    /// the note query stop early.
    fn rows_are_filtered_universe(&self) -> bool {
        false
    }
}

/// A `.base` file's source, recorded as read for a render that may be
/// reused.
fn read_base_source(paths: &VaultPaths, normalized: &str) -> Result<String, std::io::Error> {
    let source = secure_read_to_string(paths.vault_root(), Path::new(normalized));
    crate::render_inputs::record_file(
        &paths.vault_root().join(normalized),
        source.as_ref().ok().map(String::as_bytes),
    );
    source
}

fn owned(rows: Vec<Arc<NoteRecord>>) -> Vec<NoteRecord> {
    rows.into_iter()
        .map(|row| Arc::try_unwrap(row).unwrap_or_else(|shared| (*shared).clone()))
        .collect()
}

fn query_source_notes_planned(
    paths: &VaultPaths,
    request: &BasesSourceRequest,
    universe: Option<&IndexedNoteLookup<'_>>,
    top: Option<crate::plan::PlanTop<'_>>,
) -> Result<(Vec<Arc<NoteRecord>>, Option<crate::plan::QueryPlanExplain>), BasesError> {
    let query = NoteQuery {
        filters: request.filters.clone(),
        sort_by: None,
        sort_descending: false,
    };
    match universe {
        Some(universe) => query_notes_shared_over(
            paths,
            universe,
            &load_vault_config(paths).config,
            &query,
            request.stored_only,
            top,
        )
        .map(|shared| (shared.notes, Some(shared.plan))),
        None => {
            query_notes_with_filter(paths, &query, request.read_filter.as_ref()).map(|report| {
                (
                    report.notes.into_iter().map(Arc::new).collect(),
                    report.plan,
                )
            })
        }
    }
    .map_err(BasesError::Property)
}

#[derive(Debug, Default)]
pub struct FileSource;

impl BasesSource for FileSource {
    fn rows(
        &self,
        paths: &VaultPaths,
        request: &BasesSourceRequest,
    ) -> Result<Vec<NoteRecord>, BasesError> {
        query_source_notes_planned(paths, request, None, None).map(|(rows, _)| owned(rows))
    }

    fn rows_planned(
        &self,
        paths: &VaultPaths,
        request: &BasesSourceRequest,
        universe: Option<&IndexedNoteLookup<'_>>,
    ) -> Result<(Vec<Arc<NoteRecord>>, Option<crate::plan::QueryPlanExplain>), BasesError> {
        query_source_notes_planned(paths, request, universe, None)
    }

    fn rows_from_universe(&self) -> bool {
        true
    }

    fn rows_are_filtered_universe(&self) -> bool {
        true
    }
}

#[derive(Debug, Default)]
pub struct TaskNotesSource;

impl BasesSource for TaskNotesSource {
    fn rows(
        &self,
        paths: &VaultPaths,
        request: &BasesSourceRequest,
    ) -> Result<Vec<NoteRecord>, BasesError> {
        tasknote_source_rows_planned(paths, request, None).map(|(rows, _)| owned(rows))
    }

    fn rows_planned(
        &self,
        paths: &VaultPaths,
        request: &BasesSourceRequest,
        universe: Option<&IndexedNoteLookup<'_>>,
    ) -> Result<(Vec<Arc<NoteRecord>>, Option<crate::plan::QueryPlanExplain>), BasesError> {
        tasknote_source_rows_planned(paths, request, universe)
    }

    fn rows_from_universe(&self) -> bool {
        true
    }
}

fn tasknote_source_rows_planned(
    paths: &VaultPaths,
    request: &BasesSourceRequest,
    universe: Option<&IndexedNoteLookup<'_>>,
) -> Result<(Vec<Arc<NoteRecord>>, Option<crate::plan::QueryPlanExplain>), BasesError> {
    let config = load_vault_config(paths).config;
    let include_archived = tasknotes_source_include_archived(request.config.as_ref());
    let (mut rows, plan) = query_source_notes_planned(paths, request, universe, None)?;
    rows.retain(|note| {
        extract_tasknote(
            &note.document_path,
            &note.file_name,
            &note.properties,
            &config.tasknotes,
        )
        .is_some_and(|tasknote| include_archived || !tasknote.archived)
    });
    Ok((rows, plan))
}

#[derive(Default)]
pub struct BasesEvaluator {
    sources: HashMap<String, Arc<dyn BasesSource>>,
    /// Report each view's note plan (QRY.5).
    explain: bool,
    /// Hydrate rows even when nothing reads their file objects: the oracle
    /// for stored-only differential tests.
    force_hydrated_rows: bool,
}

impl BasesEvaluator {
    #[must_use]
    pub fn new() -> Self {
        let mut evaluator = Self::default();
        evaluator.register_source("file", FileSource);
        evaluator.register_source("tasknotes", TaskNotesSource);
        evaluator.register_source("calendar", crate::pim::bases::CalendarSource);
        evaluator.register_source("contacts", crate::pim::bases::ContactsSource);
        evaluator
    }

    /// Report each view's note plan in [`BasesEvaluatedView::plan`].
    #[must_use]
    pub fn with_explain(mut self, explain: bool) -> Self {
        self.explain = explain;
        self
    }

    pub fn register_source<S>(&mut self, name: &str, source: S) -> Option<Arc<dyn BasesSource>>
    where
        S: BasesSource + 'static,
    {
        self.sources
            .insert(normalize_source_type(name), Arc::new(source))
    }

    pub fn evaluate_file(
        &self,
        paths: &VaultPaths,
        relative_path: &str,
    ) -> Result<BasesEvalReport, BasesError> {
        self.evaluate_file_with_filter(paths, relative_path, None)
    }

    pub fn evaluate_file_with_filter(
        &self,
        paths: &VaultPaths,
        relative_path: &str,
        read_filter: Option<&PermissionFilter>,
    ) -> Result<BasesEvalReport, BasesError> {
        let normalized = normalize_base_path(relative_path)?;
        let source = read_base_source(paths, &normalized)?;
        self.evaluate_yaml_with_filter(paths, &normalized, &source, read_filter)
    }

    /// Evaluate a base under a caller guard. The `.base` source must be
    /// readable, and rows, incoming links, and linked-note expressions are
    /// limited to one policy-authorized note universe. Policy failures are
    /// returned as errors rather than empty results.
    pub fn evaluate_file_with_guard(
        &self,
        paths: &VaultPaths,
        relative_path: &str,
        guard: &dyn PermissionGuard,
    ) -> Result<BasesEvalReport, BasesError> {
        self.evaluate_file_with_guard_in(&DirectNoteStore::new(paths), paths, relative_path, guard)
    }

    /// [`Self::evaluate_file_with_guard`] reading notes from `store` (QRY.6).
    pub fn evaluate_file_with_guard_in(
        &self,
        store: &dyn NoteStore,
        paths: &VaultPaths,
        relative_path: &str,
        guard: &dyn PermissionGuard,
    ) -> Result<BasesEvalReport, BasesError> {
        let normalized = normalize_base_path(relative_path)?;
        guard
            .check_read_path(&normalized)
            .map_err(|error| BasesError::Property(PropertyError::Permission(error)))?;
        let source = read_base_source(paths, &normalized)?;
        let parsed = parse_base_file(&source)?;
        self.evaluate_parsed(
            store,
            paths,
            &normalized,
            parsed,
            BaseReadScope::Guard(guard),
        )
    }

    /// Evaluate base YAML that does not come from a vault `.base` file (for
    /// example a configured `TaskNotes` view) under a caller guard. Callers that
    /// read YAML from the vault must authorize that source themselves.
    pub fn evaluate_yaml_with_guard(
        &self,
        paths: &VaultPaths,
        normalized: &str,
        yaml: &str,
        guard: &dyn PermissionGuard,
    ) -> Result<BasesEvalReport, BasesError> {
        let parsed = parse_base_file(yaml)?;
        self.evaluate_parsed(
            &DirectNoteStore::new(paths),
            paths,
            normalized,
            parsed,
            BaseReadScope::Guard(guard),
        )
    }

    pub fn evaluate_yaml(
        &self,
        paths: &VaultPaths,
        normalized: &str,
        yaml: &str,
    ) -> Result<BasesEvalReport, BasesError> {
        self.evaluate_yaml_with_filter(paths, normalized, yaml, None)
    }

    pub fn evaluate_yaml_with_filter(
        &self,
        paths: &VaultPaths,
        normalized: &str,
        yaml: &str,
        read_filter: Option<&PermissionFilter>,
    ) -> Result<BasesEvalReport, BasesError> {
        let parsed = parse_base_file(yaml)?;
        self.evaluate_parsed(
            &DirectNoteStore::new(paths),
            paths,
            normalized,
            parsed,
            BaseReadScope::Filter(read_filter),
        )
    }

    fn evaluate_parsed(
        &self,
        store: &dyn NoteStore,
        paths: &VaultPaths,
        normalized: &str,
        parsed: ParsedBaseFile,
        scope: BaseReadScope<'_>,
    ) -> Result<BasesEvalReport, BasesError> {
        let ParsedBaseFile {
            source,
            create_template: _,
            filters: base_filters,
            property_display_names,
            views: parsed_views,
            diagnostics: parsed_diagnostics,
        } = parsed;
        let mut diagnostics = parsed_diagnostics;
        let mut views = Vec::new();
        let read_filter = match scope {
            BaseReadScope::Filter(filter) => filter.cloned(),
            BaseReadScope::Guard(guard) => Some(guard.read_filter()),
        };
        let mut context = BaseEvaluationContext {
            diagnostics: &mut diagnostics,
            read_filter: read_filter.as_ref(),
            guard: match scope {
                BaseReadScope::Filter(_) => None,
                BaseReadScope::Guard(guard) => Some(guard),
            },
            universe: None,
            stored_only: !self.force_hydrated_rows
                && !base_reads_row_file_fields(&source, &base_filters, &parsed_views),
        };
        context.load_universe(store)?;

        for view in parsed_views {
            if let Some(evaluated_view) = evaluate_base_view(
                self,
                paths,
                &source,
                &base_filters,
                &property_display_names,
                view,
                &mut context,
            )? {
                views.push(evaluated_view);
            }
        }
        drop(context);

        Ok(BasesEvalReport {
            file: normalized.to_string(),
            views,
            diagnostics,
            non_reproducible: crate::pim::bases::is_pim_source_type(&normalize_source_type(
                &source.source_type,
            )),
        })
    }

    pub fn inspect_yaml(&self, normalized: &str, yaml: &str) -> Result<BasesFileInfo, BasesError> {
        let parsed = parse_base_file(yaml)?;
        Ok(BasesFileInfo {
            file: normalized.to_string(),
            source_type: parsed.source.source_type,
            views: parsed
                .views
                .into_iter()
                .map(|view| BasesFileViewInfo {
                    name: view.name,
                    view_type: view.view_type,
                })
                .collect(),
            diagnostics: parsed.diagnostics,
        })
    }

    fn source(&self, source_type: &str) -> Option<&Arc<dyn BasesSource>> {
        self.sources.get(&normalize_source_type(source_type))
    }
}

#[derive(Clone, Copy)]
enum BaseReadScope<'a> {
    Filter(Option<&'a PermissionFilter>),
    Guard(&'a dyn PermissionGuard),
}

struct BaseEvaluationContext<'a> {
    diagnostics: &'a mut Vec<BasesDiagnostic>,
    read_filter: Option<&'a PermissionFilter>,
    guard: Option<&'a dyn PermissionGuard>,
    /// The readable universe as identity facts (QRY.4): notes load when a
    /// source selects them or an expression reads or dereferences them.
    /// `None` only for unguarded evaluations without a cache.
    universe: Option<IndexedNoteLookup<'a>>,
    /// Rows need stored fields only (see [`base_reads_row_file_fields`]).
    stored_only: bool,
}

impl<'a> BaseEvaluationContext<'a> {
    fn load_universe(&mut self, store: &'a dyn NoteStore) -> Result<(), BasesError> {
        self.universe = match self.guard {
            // A guarded universe must not silently degrade to empty.
            Some(guard) => Some(store.lookup(NoteIndexReadScope::Guard(guard), None)?),
            // Unguarded custom sources may run without a cache.
            None => store
                .lookup(NoteIndexReadScope::Filter(self.read_filter), None)
                .ok(),
        };
        Ok(())
    }
}

/// Whether some expression of the base may read a row's hydrated
/// file-object fields (tags, links, inlinks, tasks, lists), so rows must be
/// hydrated: filters, formulas, and the column and group expressions (sorts
/// read evaluated cells). In Bases `this` falls back to the row. Notes
/// reached through links hydrate on demand, and custom sources produce their
/// own rows. Unparseable filters count as reading.
fn base_reads_row_file_fields(
    source: &ParsedBaseSource,
    base_filters: &[String],
    views: &[ParsedBaseView],
) -> bool {
    use crate::expression::analysis::{reads_row_file_fields, RowBindings};
    if !matches!(
        normalize_source_type(&source.source_type).as_str(),
        "file" | "tasknotes"
    ) {
        return false;
    }
    let bindings = RowBindings {
        whole_rows: &[],
        this_is_row: true,
    };
    // Expressions that fail to parse evaluate to nothing.
    let reads = |source: &str| {
        crate::expression::parse::Parser::new(source)
            .and_then(crate::expression::parse::Parser::parse)
            .is_ok_and(|expr| reads_row_file_fields(&expr, bindings))
    };
    // Tag and folder filters are selected in SQL, never evaluated per row.
    let filter_reads = |filter: &String| {
        if crate::properties::note_filter_is_source(filter) {
            return false;
        }
        note_filter_expression_source(filter).map_or(true, |source| {
            crate::expression::parse::Parser::new(&source)
                .and_then(crate::expression::parse::Parser::parse)
                .map_or(true, |expr| reads_row_file_fields(&expr, bindings))
        })
    };
    base_filters.iter().any(filter_reads)
        || views.iter().any(|view| {
            view.filters.iter().any(filter_reads)
                || view.formulas.values().any(|formula| reads(formula))
                || view.columns.iter().any(|column| reads(column))
                || view
                    .group_by
                    .as_ref()
                    .is_some_and(|group_by| reads(&group_by.property))
        })
}

/// Keep only rows inside the guarded universe. Rows a source read from the
/// universe keep their incoming links; others take them from it. Existing
/// vault files outside that universe are dropped without a second policy
/// decision, since a path grant alone cannot express tag denials. Rows a
/// custom source synthesized for absent paths need a direct path grant.
/// Denials drop rows; other policy failures abort the evaluation.
fn authorize_guarded_rows(
    paths: &VaultPaths,
    rows: Vec<Arc<NoteRecord>>,
    guard: &dyn PermissionGuard,
    universe: &IndexedNoteLookup<'_>,
    rows_from_universe: bool,
) -> Result<Vec<Arc<NoteRecord>>, BasesError> {
    let mut authorized = Vec::with_capacity(rows.len());
    for mut row in rows {
        // Calendar and contact rows were already limited to the caller's
        // source scope by their source; they are not vault paths.
        if row
            .document_path
            .starts_with(crate::pim::bases::PIM_ROW_PREFIX)
        {
            authorized.push(row);
            continue;
        }
        if universe.contains(&row.document_path) {
            if !rows_from_universe {
                if let Some(indexed) = universe.hydrated_at(&row.document_path) {
                    Arc::make_mut(&mut row).inlinks.clone_from(&indexed.inlinks);
                }
            }
            authorized.push(row);
            continue;
        }
        if paths.vault_root().join(&row.document_path).exists() {
            continue;
        }
        match guard.check_read_path(&row.document_path) {
            Ok(()) => authorized.push(row),
            Err(PermissionError::PathDenied { .. } | PermissionError::PolicyHookDenied { .. }) => {}
            Err(error) => return Err(BasesError::Property(PropertyError::Permission(error))),
        }
    }
    Ok(authorized)
}

/// The readable universe with a view's source rows at their own paths.
struct RowOverlay<'a, 'b> {
    universe: &'a IndexedNoteLookup<'b>,
    rows: HashMap<&'a str, &'a NoteRecord>,
}

impl RowOverlay<'_, '_> {
    fn overlaid<'c>(&'c self, note: &'c NoteRecord) -> &'c NoteRecord {
        self.rows
            .get(note.document_path.as_str())
            .copied()
            .unwrap_or(note)
    }
}

impl NoteLookup for RowOverlay<'_, '_> {
    fn note(&self, key: &str) -> Option<&NoteRecord> {
        self.universe.note(key).map(|note| self.overlaid(note))
    }

    fn notes(&self) -> Box<dyn Iterator<Item = &NoteRecord> + '_> {
        Box::new(self.universe.notes().map(|note| self.overlaid(note)))
    }

    fn hydrated<'c>(&'c self, note: &'c NoteRecord) -> std::borrow::Cow<'c, NoteRecord> {
        self.universe.hydrated(note)
    }

    fn paths(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        self.universe.paths()
    }

    fn note_at(&self, path: &str) -> Option<&NoteRecord> {
        self.rows
            .get(path)
            .copied()
            .or_else(|| self.universe.note_at(path))
    }

    fn resolve(&self, source_path: &str, target: &str) -> Option<&NoteRecord> {
        self.note_at(self.universe.resolve_path(source_path, target)?)
    }
}

// ── View-spec public structs ────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize)]
pub struct BaseViewSpec {
    pub name: Option<String>,
    pub view_type: String,
    pub filters: Vec<String>,
    pub sort_by: Option<String>,
    pub sort_descending: bool,
    pub columns: Vec<String>,
    pub group_by: Option<BaseViewGroupBy>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BaseViewGroupBy {
    pub property: String,
    pub descending: bool,
}

#[derive(Debug, Clone, Default)]
pub struct BaseViewPatch {
    pub set_filters: Option<Vec<String>>,
    pub add_filters: Vec<String>,
    pub remove_filters: Vec<String>,
    pub set_columns: Option<Vec<String>>,
    pub set_sort: Option<Option<String>>,
    pub set_sort_descending: Option<bool>,
    pub set_group_by: Option<Option<BaseViewGroupBy>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BasesViewEditReport {
    pub file: String,
    pub action: String,
    pub dry_run: bool,
    pub eval: BasesEvalReport,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesCreateContext {
    pub file: String,
    pub view_name: Option<String>,
    pub view_type: String,
    pub view_index: usize,
    pub filters: Vec<String>,
    pub folder: Option<String>,
    pub properties: BTreeMap<String, Value>,
    pub template: Option<String>,
}

// ── Serializer ───────────────────────────────────────────────────────────────

fn serialize_base_file(parsed: &ParsedBaseFile) -> Result<String, BasesError> {
    let mut root = yaml_serde::Mapping::new();

    if let Some(source) = serialize_base_source(&parsed.source) {
        root.insert(yaml_serde::Value::String("source".to_string()), source);
    }

    if let Some(create_template) = &parsed.create_template {
        root.insert(
            yaml_serde::Value::String("create_template".to_string()),
            yaml_serde::Value::String(create_template.clone()),
        );
    }

    // filters
    if !parsed.filters.is_empty() {
        let seq: yaml_serde::Sequence = parsed
            .filters
            .iter()
            .map(|f| yaml_serde::Value::String(f.clone()))
            .collect();
        root.insert(
            yaml_serde::Value::String("filters".to_string()),
            yaml_serde::Value::Sequence(seq),
        );
    }

    // properties
    if !parsed.property_display_names.is_empty() {
        let mut props = yaml_serde::Mapping::new();
        for (key, display_name) in &parsed.property_display_names {
            let mut def = yaml_serde::Mapping::new();
            def.insert(
                yaml_serde::Value::String("displayName".to_string()),
                yaml_serde::Value::String(display_name.clone()),
            );
            props.insert(
                yaml_serde::Value::String(key.clone()),
                yaml_serde::Value::Mapping(def),
            );
        }
        root.insert(
            yaml_serde::Value::String("properties".to_string()),
            yaml_serde::Value::Mapping(props),
        );
    }

    // views
    if !parsed.views.is_empty() {
        let seq: yaml_serde::Sequence = parsed.views.iter().map(serialize_view).collect();
        root.insert(
            yaml_serde::Value::String("views".to_string()),
            yaml_serde::Value::Sequence(seq),
        );
    }

    yaml_serde::to_string(&yaml_serde::Value::Mapping(root)).map_err(BasesError::Yaml)
}

fn serialize_base_source(source: &ParsedBaseSource) -> Option<yaml_serde::Value> {
    if source.source_type == "file" && source.config.is_none() {
        return None;
    }

    let mut mapping = yaml_serde::Mapping::new();
    mapping.insert(
        yaml_serde::Value::String("type".to_string()),
        yaml_serde::Value::String(source.source_type.clone()),
    );
    if let Some(config) = source.config.as_ref() {
        mapping.insert(
            yaml_serde::Value::String("config".to_string()),
            json_to_yaml_value(config),
        );
    }
    Some(yaml_serde::Value::Mapping(mapping))
}

fn serialize_view(view: &ParsedBaseView) -> yaml_serde::Value {
    let mut m = yaml_serde::Mapping::new();

    if let Some(name) = &view.name {
        m.insert(
            yaml_serde::Value::String("name".to_string()),
            yaml_serde::Value::String(name.clone()),
        );
    }

    m.insert(
        yaml_serde::Value::String("type".to_string()),
        yaml_serde::Value::String(view.view_type.clone()),
    );

    if !view.filters.is_empty() {
        let seq: yaml_serde::Sequence = view
            .filters
            .iter()
            .map(|f| yaml_serde::Value::String(f.clone()))
            .collect();
        m.insert(
            yaml_serde::Value::String("filters".to_string()),
            yaml_serde::Value::Sequence(seq),
        );
    }

    if !view.columns.is_empty() {
        let seq: yaml_serde::Sequence = view
            .columns
            .iter()
            .map(|c| yaml_serde::Value::String(c.clone()))
            .collect();
        m.insert(
            yaml_serde::Value::String("order".to_string()),
            yaml_serde::Value::Sequence(seq),
        );
    }

    if let Some(sort_by) = &view.sort_by {
        let sort_val = if view.sort_descending {
            let mut sort_map = yaml_serde::Mapping::new();
            sort_map.insert(
                yaml_serde::Value::String("by".to_string()),
                yaml_serde::Value::String(sort_by.clone()),
            );
            sort_map.insert(
                yaml_serde::Value::String("desc".to_string()),
                yaml_serde::Value::Bool(true),
            );
            yaml_serde::Value::Mapping(sort_map)
        } else {
            yaml_serde::Value::String(sort_by.clone())
        };
        m.insert(yaml_serde::Value::String("sort".to_string()), sort_val);
    }

    if let Some(group_by) = &view.group_by {
        let mut gb_map = yaml_serde::Mapping::new();
        gb_map.insert(
            yaml_serde::Value::String("property".to_string()),
            yaml_serde::Value::String(group_by.property.clone()),
        );
        gb_map.insert(
            yaml_serde::Value::String("direction".to_string()),
            yaml_serde::Value::String(if group_by.descending {
                "desc".to_string()
            } else {
                "asc".to_string()
            }),
        );
        m.insert(
            yaml_serde::Value::String("groupBy".to_string()),
            yaml_serde::Value::Mapping(gb_map),
        );
    }

    if let Some(limit) = view.limit {
        m.insert(
            yaml_serde::Value::String("limit".to_string()),
            yaml_serde::Value::Number(u64::try_from(limit).unwrap_or(u64::MAX).into()),
        );
    }

    if !view.formulas.is_empty() {
        let mut formulas_map = yaml_serde::Mapping::new();
        for (name, expr) in &view.formulas {
            formulas_map.insert(
                yaml_serde::Value::String(name.clone()),
                yaml_serde::Value::String(expr.clone()),
            );
        }
        m.insert(
            yaml_serde::Value::String("formulas".to_string()),
            yaml_serde::Value::Mapping(formulas_map),
        );
    }

    yaml_serde::Value::Mapping(m)
}

// ── Conversion helpers ────────────────────────────────────────────────────────

fn spec_to_parsed_view(spec: BaseViewSpec) -> ParsedBaseView {
    let view_type = if spec.view_type.is_empty() {
        "table".to_string()
    } else {
        spec.view_type
    };
    ParsedBaseView {
        name: spec.name,
        view_type,
        filters: spec.filters,
        sort_by: spec.sort_by,
        sort_descending: spec.sort_descending,
        columns: spec.columns,
        group_by: spec.group_by.map(|g| ParsedBaseGroupBy {
            property: g.property,
            descending: g.descending,
        }),
        limit: None,
        formulas: BTreeMap::new(),
    }
}

#[allow(dead_code)]
fn parsed_view_to_spec(view: &ParsedBaseView) -> BaseViewSpec {
    BaseViewSpec {
        name: view.name.clone(),
        view_type: view.view_type.clone(),
        filters: view.filters.clone(),
        sort_by: view.sort_by.clone(),
        sort_descending: view.sort_descending,
        columns: view.columns.clone(),
        group_by: view.group_by.as_ref().map(|g| BaseViewGroupBy {
            property: g.property.clone(),
            descending: g.descending,
        }),
    }
}

// ── Evaluate from string helper ───────────────────────────────────────────────

fn evaluate_base_from_yaml(
    paths: &VaultPaths,
    normalized: &str,
    yaml: &str,
) -> Result<BasesEvalReport, BasesError> {
    BasesEvaluator::new().evaluate_yaml(paths, normalized, yaml)
}

// ── Mutation functions ────────────────────────────────────────────────────────

pub fn bases_view_add(
    paths: &VaultPaths,
    relative_path: &str,
    spec: BaseViewSpec,
    dry_run: bool,
) -> Result<BasesViewEditReport, BasesError> {
    let normalized = normalize_base_path(relative_path)?;
    let source = read_base_source(paths, &normalized)?;
    let mut parsed = parse_base_file(&source)?;

    let view_name = spec.name.clone().unwrap_or_else(|| "(unnamed)".to_string());
    let action = format!("Added view '{view_name}' to {normalized}");
    parsed.views.push(spec_to_parsed_view(spec));

    let yaml = serialize_base_file(&parsed)?;

    if !dry_run {
        let _lock = crate::write_lock::acquire_write_lock(paths).map_err(BasesError::Io)?;
        secure_write(paths.vault_root(), Path::new(&normalized), &yaml)?;
    }

    let eval = evaluate_base_from_yaml(paths, &normalized, &yaml)?;
    Ok(BasesViewEditReport {
        file: normalized,
        action,
        dry_run,
        eval,
    })
}

pub fn bases_view_delete(
    paths: &VaultPaths,
    relative_path: &str,
    name: &str,
    dry_run: bool,
) -> Result<BasesViewEditReport, BasesError> {
    let normalized = normalize_base_path(relative_path)?;
    let source = read_base_source(paths, &normalized)?;
    let mut parsed = parse_base_file(&source)?;

    let pos = parsed
        .views
        .iter()
        .position(|v| v.name.as_deref() == Some(name))
        .ok_or_else(|| BasesError::Io(std::io::Error::other(format!("view not found: {name}"))))?;

    parsed.views.remove(pos);
    let action = format!("Deleted view '{name}' from {normalized}");
    let yaml = serialize_base_file(&parsed)?;

    if !dry_run {
        let _lock = crate::write_lock::acquire_write_lock(paths).map_err(BasesError::Io)?;
        secure_write(paths.vault_root(), Path::new(&normalized), &yaml)?;
    }

    let eval = evaluate_base_from_yaml(paths, &normalized, &yaml)?;
    Ok(BasesViewEditReport {
        file: normalized,
        action,
        dry_run,
        eval,
    })
}

pub fn bases_view_rename(
    paths: &VaultPaths,
    relative_path: &str,
    old_name: &str,
    new_name: &str,
    dry_run: bool,
) -> Result<BasesViewEditReport, BasesError> {
    let normalized = normalize_base_path(relative_path)?;
    let source = read_base_source(paths, &normalized)?;
    let mut parsed = parse_base_file(&source)?;

    let view = parsed
        .views
        .iter_mut()
        .find(|v| v.name.as_deref() == Some(old_name))
        .ok_or_else(|| {
            BasesError::Io(std::io::Error::other(format!("view not found: {old_name}")))
        })?;

    view.name = Some(new_name.to_string());
    let action = format!("Renamed view '{old_name}' to '{new_name}' in {normalized}");
    let yaml = serialize_base_file(&parsed)?;

    if !dry_run {
        let _lock = crate::write_lock::acquire_write_lock(paths).map_err(BasesError::Io)?;
        secure_write(paths.vault_root(), Path::new(&normalized), &yaml)?;
    }

    let eval = evaluate_base_from_yaml(paths, &normalized, &yaml)?;
    Ok(BasesViewEditReport {
        file: normalized,
        action,
        dry_run,
        eval,
    })
}

pub fn bases_view_edit(
    paths: &VaultPaths,
    relative_path: &str,
    name: &str,
    patch: BaseViewPatch,
    dry_run: bool,
) -> Result<BasesViewEditReport, BasesError> {
    let normalized = normalize_base_path(relative_path)?;
    let source = read_base_source(paths, &normalized)?;
    let mut parsed = parse_base_file(&source)?;

    let view = parsed
        .views
        .iter_mut()
        .find(|v| v.name.as_deref() == Some(name))
        .ok_or_else(|| BasesError::Io(std::io::Error::other(format!("view not found: {name}"))))?;

    if let Some(filters) = patch.set_filters {
        view.filters = filters;
    }
    if !patch.add_filters.is_empty() {
        view.filters.extend(patch.add_filters);
    }
    if !patch.remove_filters.is_empty() {
        view.filters.retain(|f| !patch.remove_filters.contains(f));
    }
    if let Some(columns) = patch.set_columns {
        view.columns = columns;
    }
    if let Some(sort) = patch.set_sort {
        view.sort_by = sort;
    }
    if let Some(sort_desc) = patch.set_sort_descending {
        view.sort_descending = sort_desc;
    }
    if let Some(group_by) = patch.set_group_by {
        view.group_by = group_by.map(|g| ParsedBaseGroupBy {
            property: g.property,
            descending: g.descending,
        });
    }

    let action = format!("Edited view '{name}' in {normalized}");
    let yaml = serialize_base_file(&parsed)?;

    if !dry_run {
        let _lock = crate::write_lock::acquire_write_lock(paths).map_err(BasesError::Io)?;
        secure_write(paths.vault_root(), Path::new(&normalized), &yaml)?;
    }

    let eval = evaluate_base_from_yaml(paths, &normalized, &yaml)?;
    Ok(BasesViewEditReport {
        file: normalized,
        action,
        dry_run,
        eval,
    })
}

pub fn plan_base_note_create(
    paths: &VaultPaths,
    relative_path: &str,
    view_index: usize,
) -> Result<BasesCreateContext, BasesError> {
    let normalized = normalize_base_path(relative_path)?;
    let source = read_base_source(paths, &normalized)?;
    let parsed = parse_base_file(&source)?;
    if parsed.source.source_type != "file" {
        return Err(BasesError::Source(format!(
            "base note creation only supports the `file` source, found `{}`",
            parsed.source.source_type
        )));
    }

    let view = parsed.views.get(view_index).cloned().ok_or_else(|| {
        BasesError::Source(format!(
            "base view index {view_index} is out of range for {normalized}"
        ))
    })?;
    let filters = combined_filters(&parsed.filters, &view.filters);

    Ok(BasesCreateContext {
        file: normalized,
        view_name: view.name.clone(),
        view_type: view.view_type.clone(),
        view_index,
        folder: derive_create_folder(&filters),
        properties: derive_create_properties(&filters),
        filters,
        template: parsed.create_template,
    })
}

pub fn evaluate_base_file(
    paths: &VaultPaths,
    relative_path: &str,
) -> Result<BasesEvalReport, BasesError> {
    BasesEvaluator::new().evaluate_file(paths, relative_path)
}

pub fn evaluate_base_file_with_filter(
    paths: &VaultPaths,
    relative_path: &str,
    read_filter: Option<&PermissionFilter>,
) -> Result<BasesEvalReport, BasesError> {
    BasesEvaluator::new().evaluate_file_with_filter(paths, relative_path, read_filter)
}

pub fn evaluate_base_file_with_guard(
    paths: &VaultPaths,
    relative_path: &str,
    guard: &dyn PermissionGuard,
) -> Result<BasesEvalReport, BasesError> {
    BasesEvaluator::new().evaluate_file_with_guard(paths, relative_path, guard)
}

/// [`evaluate_base_file_with_guard`], reporting each view's note plan when
/// `explain` is set (QRY.5).
pub fn evaluate_base_file_with_guard_and_plan(
    paths: &VaultPaths,
    relative_path: &str,
    guard: &dyn PermissionGuard,
    explain: bool,
) -> Result<BasesEvalReport, BasesError> {
    BasesEvaluator::new()
        .with_explain(explain)
        .evaluate_file_with_guard(paths, relative_path, guard)
}

/// [`evaluate_base_file_with_guard_and_plan`] reading notes from `store`
/// (QRY.6).
pub fn evaluate_base_file_in(
    store: &dyn NoteStore,
    paths: &VaultPaths,
    relative_path: &str,
    guard: &dyn PermissionGuard,
    explain: bool,
) -> Result<BasesEvalReport, BasesError> {
    BasesEvaluator::new()
        .with_explain(explain)
        .evaluate_file_with_guard_in(store, paths, relative_path, guard)
}

pub fn inspect_base_file(
    paths: &VaultPaths,
    relative_path: &str,
) -> Result<BasesFileInfo, BasesError> {
    let normalized = normalize_base_path(relative_path)?;
    let source = read_base_source(paths, &normalized)?;
    BasesEvaluator::new().inspect_yaml(&normalized, &source)
}

#[allow(clippy::too_many_lines)]
fn evaluate_base_view(
    evaluator: &BasesEvaluator,
    paths: &VaultPaths,
    source: &ParsedBaseSource,
    base_filters: &[String],
    property_display_names: &BTreeMap<String, String>,
    view: ParsedBaseView,
    context: &mut BaseEvaluationContext<'_>,
) -> Result<Option<BasesEvaluatedView>, BasesError> {
    let diagnostics = &mut *context.diagnostics;
    let read_filter = context.read_filter;
    let view_filters = combined_filters(base_filters, &view.filters);
    if !supports_cli_base_view_type(&view.view_type) {
        diagnostics.push(BasesDiagnostic {
            path: view.name.as_ref().map(|name| format!("views.{name}.type")),
            message: format!("unsupported view type `{}`", view.view_type),
        });
        return Ok(None);
    }

    let Some(source_impl) = evaluator.source(&source.source_type) else {
        diagnostics.push(BasesDiagnostic {
            path: Some("source.type".to_string()),
            message: format!("unsupported base source type `{}`", source.source_type),
        });
        return Ok(None);
    };

    let request = BasesSourceRequest {
        filters: view_filters.clone(),
        config: source.config.clone(),
        read_filter: read_filter.cloned(),
        stored_only: context.stored_only,
        // A guard carries its source scope; a bare path filter cannot, so
        // it sees no calendar or contact sources.
        sources_read: match (context.guard, read_filter) {
            (Some(guard), _) => Some(guard.grant().sources_read.clone()),
            (None, Some(_)) => Some(crate::permissions::SourceScope::default()),
            (None, None) => None,
        },
    };
    let universe = context.universe.as_ref();
    let time_zone =
        DataviewTimeZone::parse(load_vault_config(paths).config.dataview.timezone.as_deref());
    // A view that keeps its first `limit` rows, ungrouped and without
    // formulas (which evaluate for every row), sorted by a value each stored
    // row determines alone, lets the note query stop after those rows. The
    // order reproduces the row sort below exactly.
    let sort_key = view
        .sort_by
        .as_deref()
        .or_else(|| view.columns.first().map(String::as_str));
    let sort_column = sort_key.map(|key| {
        build_view_columns(property_display_names, &view)
            .iter()
            .any(|column| column.key == key)
            .then(|| parse_expression(key).ok())
    });
    let plain_sort = match &sort_column {
        // A cell: a property read, or unparsable (always null).
        Some(Some(parsed)) => matches!(
            parsed,
            None | Some(crate::expression::ast::Expr::Identifier(_))
        ),
        Some(None) | None => true,
    };
    let top_universe = universe.filter(|_| {
        view.limit.is_some()
            && view.group_by.is_none()
            && view.formulas.is_empty()
            && context.stored_only
            && plain_sort
            && source_impl.rows_are_filtered_universe()
    });
    let no_formulas = BTreeMap::new();
    let ordering = crate::plan::KeyedOrdering::new(
        |note: &Arc<NoteRecord>| {
            let value = match (sort_key, &sort_column) {
                (Some(key), Some(Some(parsed))) => evaluate_base_cell(
                    note,
                    &no_formulas,
                    key,
                    parsed.as_ref(),
                    top_universe?,
                    time_zone,
                ),
                (Some(key), _) => note_row_value(note, key),
                (None, _) => Value::Null,
            };
            Some((value, 0))
        },
        |left: &Value, right: &Value| {
            let ordering = compare_json_values(left, right);
            if view.sort_descending {
                ordering.reverse()
            } else {
                ordering
            }
        },
    );
    let top = top_universe
        .and(view.limit)
        .map(|take| crate::plan::PlanTop {
            take,
            order: sort_key.map(|key| crate::plan::PlanOrder {
                key: format!(
                    "bases:{key}:{}:{}",
                    matches!(sort_column, Some(Some(_))),
                    view.sort_descending
                ),
                ordering: &ordering,
            }),
        });
    let mut plan = None;
    let planned_rows = if top.is_some() {
        query_source_notes_planned(paths, &request, universe, top)
    } else {
        source_impl.rows_planned(paths, &request, universe)
    };
    let source_rows = planned_rows.and_then(|(rows, rows_plan)| {
        plan = rows_plan;
        match (context.guard, universe) {
            (Some(guard), Some(universe)) => authorize_guarded_rows(
                paths,
                rows,
                guard,
                universe,
                source_impl.rows_from_universe(),
            ),
            _ => Ok(rows),
        }
    });
    let notes = match source_rows {
        Ok(rows) => rows,
        Err(BasesError::Property(PropertyError::InvalidFilter(filter))) => {
            diagnostics.push(BasesDiagnostic {
                path: view
                    .name
                    .as_ref()
                    .map(|name| format!("views.{name}.filters")),
                message: format!("unsupported filter in base view: {filter}"),
            });
            return Ok(None);
        }
        Err(BasesError::Source(message)) => {
            diagnostics.push(BasesDiagnostic {
                path: Some("source".to_string()),
                message,
            });
            return Ok(None);
        }
        Err(error) => return Err(error),
    };

    // Links resolve over the readable universe (asFile / linksTo) with the
    // source rows overlaid at their own paths. Rows a custom source
    // synthesized outside the universe change lookup keys, so they take an
    // eager, fully hydrated map.
    let eager;
    let overlay;
    let note_index: &dyn NoteLookup = match universe {
        Some(universe)
            if notes
                .iter()
                .all(|note| universe.contains(&note.document_path)) =>
        {
            overlay = RowOverlay {
                universe,
                rows: notes
                    .iter()
                    .map(|note| (note.document_path.as_str(), &**note))
                    .collect(),
            };
            &overlay
        }
        _ => {
            let universe_notes = universe.map_or_else(Vec::new, |universe| {
                universe
                    .notes()
                    .map(|note| universe.hydrated(note).into_owned())
                    .collect()
            });
            eager = build_note_lookup_index(
                universe_notes
                    .into_iter()
                    .chain(notes.iter().map(|note| (**note).clone())),
            );
            &eager
        }
    };
    if let Some(error) = universe.and_then(IndexedNoteLookup::take_error) {
        return Err(BasesError::Property(error));
    }
    let diagnostics = &mut *context.diagnostics;

    let columns = build_view_columns(property_display_names, &view);
    let parsed_formulas = parse_formulas(&view.formulas);
    let parsed_columns = columns
        .iter()
        .map(|column| parse_expression(&column.key).ok())
        .collect::<Vec<_>>();
    let parsed_group = view
        .group_by
        .as_ref()
        .and_then(|group_by| parse_expression(&group_by.property).ok());
    let build_row = |note: &NoteRecord, formulas: BTreeMap<String, Value>| {
        let cells = columns
            .iter()
            .zip(&parsed_columns)
            .map(|(column, parsed)| {
                (
                    column.key.clone(),
                    evaluate_base_cell(
                        note,
                        &formulas,
                        &column.key,
                        parsed.as_ref(),
                        note_index,
                        time_zone,
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let group_value = view.group_by.as_ref().map(|group_by| {
            evaluate_base_cell(
                note,
                &formulas,
                &group_by.property,
                parsed_group.as_ref(),
                note_index,
                time_zone,
            )
        });
        BasesRow {
            document_path: note.document_path.clone(),
            file_name: note.file_name.clone(),
            file_ext: note.file_ext.clone(),
            file_mtime: note.file_mtime,
            properties: note.properties.clone(),
            formulas,
            cells,
            group_value,
        }
    };
    // Formulas evaluate for every row, since they report diagnostics. With a
    // limit and no grouping only the sort value is needed for every row, and
    // the rest of a row's cells only for the rows the limit keeps.
    let sort_key = view
        .sort_by
        .as_deref()
        .or_else(|| view.columns.first().map(String::as_str));
    let mut rows = Vec::new();
    if let (Some(limit), None) = (view.limit, view.group_by.as_ref()) {
        let mut keyed = Vec::with_capacity(notes.len());
        for note in &notes {
            let formulas = evaluate_formulas(
                note,
                &parsed_formulas,
                diagnostics,
                view.name.as_deref(),
                note_index,
                time_zone,
            );
            let value = sort_key.map_or(Value::Null, |key| {
                let column = columns.iter().position(|column| column.key == key);
                match column {
                    Some(index) => evaluate_base_cell(
                        note,
                        &formulas,
                        key,
                        parsed_columns[index].as_ref(),
                        note_index,
                        time_zone,
                    ),
                    None => formulas
                        .get(key)
                        .cloned()
                        .unwrap_or_else(|| note_row_value(note, key)),
                }
            });
            keyed.push((value, note, formulas));
        }
        keyed.sort_by(|(left_value, left, _), (right_value, right, _)| {
            compare_sorted_rows(
                &view,
                (None, left_value, &left.document_path),
                (None, right_value, &right.document_path),
            )
        });
        keyed.truncate(limit);
        rows = keyed
            .into_iter()
            .map(|(_, note, formulas)| build_row(note, formulas))
            .collect();
    } else {
        for note in &notes {
            let formulas = evaluate_formulas(
                note,
                &parsed_formulas,
                diagnostics,
                view.name.as_deref(),
                note_index,
                time_zone,
            );
            rows.push(build_row(note, formulas));
        }
    }
    // A note an expression read or dereferenced failed to load.
    if let Some(error) = universe.and_then(IndexedNoteLookup::take_error) {
        return Err(BasesError::Property(error));
    }
    sort_base_rows(&mut rows, &view);
    if let Some(limit) = view.limit {
        rows.truncate(limit);
    }
    let ParsedBaseView {
        name,
        view_type,
        filters: _,
        sort_by,
        sort_descending,
        columns: _,
        group_by,
        formulas: _,
        limit: _,
    } = view;

    Ok(Some(BasesEvaluatedView {
        name,
        view_type,
        filters: view_filters,
        sort_by,
        sort_descending,
        columns,
        group_by: group_by.map(|group_by| BasesGroupBy {
            display_name: column_display_name(&group_by.property, property_display_names),
            property: group_by.property,
            descending: group_by.descending,
        }),
        rows,
        plan: plan.filter(|_| evaluator.explain),
    }))
}

#[derive(Debug, Clone, PartialEq)]
struct ParsedBaseSource {
    source_type: String,
    config: Option<Value>,
}

impl Default for ParsedBaseSource {
    fn default() -> Self {
        Self {
            source_type: "file".to_string(),
            config: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct ParsedBaseFile {
    source: ParsedBaseSource,
    create_template: Option<String>,
    filters: Vec<String>,
    property_display_names: BTreeMap<String, String>,
    views: Vec<ParsedBaseView>,
    diagnostics: Vec<BasesDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedBaseView {
    name: Option<String>,
    view_type: String,
    filters: Vec<String>,
    sort_by: Option<String>,
    sort_descending: bool,
    columns: Vec<String>,
    group_by: Option<ParsedBaseGroupBy>,
    formulas: BTreeMap<String, String>,
    /// The most rows the view shows, after sorting (Obsidian `limit`).
    limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedBaseGroupBy {
    property: String,
    descending: bool,
}

fn parse_base_file(source: &str) -> Result<ParsedBaseFile, BasesError> {
    let value = yaml_serde::from_str::<yaml_serde::Value>(source)?;
    let mut diagnostics = Vec::new();
    let Some(root) = value.as_mapping() else {
        return Ok(ParsedBaseFile {
            source: ParsedBaseSource::default(),
            create_template: None,
            filters: Vec::new(),
            property_display_names: BTreeMap::new(),
            views: Vec::new(),
            diagnostics: vec![BasesDiagnostic {
                path: None,
                message: "base file must be a YAML object".to_string(),
            }],
        });
    };

    let source = parse_base_source(root, &mut diagnostics);
    let create_template = parse_create_template(root, &mut diagnostics);
    let filters = root
        .get(yaml_serde::Value::String("filters".to_string()))
        .map_or_else(Vec::new, |value| {
            parse_base_filters("filters", value, &mut diagnostics)
        });
    let property_display_names = root
        .get(yaml_serde::Value::String("properties".to_string()))
        .map_or_else(BTreeMap::new, |value| {
            parse_property_display_names(value, &mut diagnostics)
        });
    let mut views = root
        .get(yaml_serde::Value::String("views".to_string()))
        .and_then(yaml_serde::Value::as_sequence)
        .map_or_else(Vec::new, |entries| {
            entries
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| parse_view(index, entry, &mut diagnostics))
                .collect()
        });

    let base_formulas = root
        .get(yaml_serde::Value::String("formulas".to_string()))
        .map_or_else(BTreeMap::new, |value| {
            parse_top_level_formulas(value, &mut diagnostics)
        });

    // Merge top-level formulas into views (view formulas take precedence)
    for view in &mut views {
        for (key, expression) in &base_formulas {
            view.formulas
                .entry(key.clone())
                .or_insert_with(|| expression.clone());
        }
    }
    inject_tasknotes_view_defaults(&source, &mut views);

    for key in root.keys().filter_map(yaml_serde::Value::as_str) {
        if !matches!(
            key,
            "source" | "create_template" | "views" | "filters" | "properties" | "formulas"
        ) {
            diagnostics.push(BasesDiagnostic {
                path: Some(key.to_string()),
                message: format!("unsupported top-level base field `{key}`"),
            });
        }
    }

    Ok(ParsedBaseFile {
        source,
        create_template,
        filters,
        property_display_names,
        views,
        diagnostics,
    })
}

fn parse_view(
    index: usize,
    entry: &yaml_serde::Value,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> Option<ParsedBaseView> {
    let Some(mapping) = entry.as_mapping() else {
        diagnostics.push(BasesDiagnostic {
            path: Some(format!("views[{index}]")),
            message: "view entry must be a YAML object".to_string(),
        });
        return None;
    };

    let name = mapping
        .get(yaml_serde::Value::String("name".to_string()))
        .and_then(yaml_serde::Value::as_str)
        .map(ToOwned::to_owned);
    let view_type = mapping
        .get(yaml_serde::Value::String("type".to_string()))
        .and_then(yaml_serde::Value::as_str)
        .unwrap_or("table")
        .to_string();
    let filters = parse_view_filters(index, mapping, diagnostics);
    let (sort_by, sort_descending) = parse_view_sort(index, mapping, diagnostics);
    let columns = parse_view_columns(index, mapping, diagnostics);
    let group_by = parse_view_group_by(index, mapping, diagnostics);
    let formulas = parse_view_formulas(index, mapping, diagnostics);
    let limit = match mapping.get(yaml_serde::Value::String("limit".to_string())) {
        None => None,
        Some(value) => {
            let limit = value.as_u64().and_then(|limit| usize::try_from(limit).ok());
            if limit.is_none() {
                diagnostics.push(BasesDiagnostic {
                    path: Some(format!("views[{index}].limit")),
                    message: "view limit must be a non-negative integer".to_string(),
                });
            }
            limit
        }
    };

    for key in mapping.keys().filter_map(yaml_serde::Value::as_str) {
        if !matches!(
            key,
            "name"
                | "type"
                | "filters"
                | "sort"
                | "limit"
                | "formulas"
                | "order"
                | "groupBy"
                | "columnSize"
                | "options"
                | "swimLane"
                | "explodeListColumns"
                | "calendarView"
                | "dateProperty"
                | "titleProperty"
        ) {
            diagnostics.push(BasesDiagnostic {
                path: Some(format!("views[{index}].{key}")),
                message: format!("unsupported view field `{key}`"),
            });
        }
    }

    Some(ParsedBaseView {
        name,
        view_type,
        filters,
        sort_by,
        sort_descending,
        columns,
        group_by,
        formulas,
        limit,
    })
}

fn parse_base_source(
    root: &yaml_serde::Mapping,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> ParsedBaseSource {
    let Some(source) = root.get(yaml_serde::Value::String("source".to_string())) else {
        return ParsedBaseSource::default();
    };

    if let Some(source_type) = source.as_str() {
        return ParsedBaseSource {
            source_type: normalize_source_type(source_type),
            config: None,
        };
    }

    let Some(source_mapping) = source.as_mapping() else {
        diagnostics.push(BasesDiagnostic {
            path: Some("source".to_string()),
            message: "source must be a string or object with `type` and optional `config`"
                .to_string(),
        });
        return ParsedBaseSource::default();
    };

    let source_type = source_mapping
        .get(yaml_serde::Value::String("type".to_string()))
        .and_then(yaml_serde::Value::as_str)
        .map_or_else(
            || {
                diagnostics.push(BasesDiagnostic {
                    path: Some("source.type".to_string()),
                    message: "source.type must be a string".to_string(),
                });
                "file".to_string()
            },
            normalize_source_type,
        );
    let config = source_mapping
        .get(yaml_serde::Value::String("config".to_string()))
        .map(yaml_to_json_value);

    for key in source_mapping.keys().filter_map(yaml_serde::Value::as_str) {
        if !matches!(key, "type" | "config") {
            diagnostics.push(BasesDiagnostic {
                path: Some(format!("source.{key}")),
                message: format!("unsupported source field `{key}`"),
            });
        }
    }

    ParsedBaseSource {
        source_type,
        config,
    }
}

fn parse_create_template(
    root: &yaml_serde::Mapping,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> Option<String> {
    let template = root.get(yaml_serde::Value::String("create_template".to_string()))?;

    let Some(template) = template.as_str().map(str::trim) else {
        diagnostics.push(BasesDiagnostic {
            path: Some("create_template".to_string()),
            message: "create_template must be a string".to_string(),
        });
        return None;
    };
    if template.is_empty() {
        diagnostics.push(BasesDiagnostic {
            path: Some("create_template".to_string()),
            message: "create_template must not be empty".to_string(),
        });
        return None;
    }

    Some(template.to_string())
}

fn parse_base_filters(
    path: &str,
    value: &yaml_serde::Value,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> Vec<String> {
    if let Some(sequence) = value.as_sequence() {
        return sequence
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                parse_base_filter_clause(&format!("{path}[{index}]"), entry, diagnostics)
            })
            .collect();
    }

    if let Some(mapping) = value.as_mapping() {
        if let Some(and_filters) = mapping.get(yaml_serde::Value::String("and".to_string())) {
            return parse_base_filters(&format!("{path}.and"), and_filters, diagnostics);
        }
        if mapping.contains_key(yaml_serde::Value::String("or".to_string())) {
            return parse_base_filter_clause(path, value, diagnostics)
                .into_iter()
                .collect();
        }
    }

    diagnostics.push(BasesDiagnostic {
        path: Some(path.to_string()),
        message: "filters must be a list or an `and:`/`or:` group".to_string(),
    });
    Vec::new()
}

fn parse_base_filter_clause(
    path: &str,
    value: &yaml_serde::Value,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> Option<String> {
    if value.is_mapping() {
        let mapping = value.as_mapping()?;
        if let Some(and_filters) = mapping.get(yaml_serde::Value::String("and".to_string())) {
            let clauses = parse_base_filters(&format!("{path}.and"), and_filters, diagnostics);
            if clauses.is_empty() {
                return None;
            }
            return join_filter_clauses(path, &clauses, "&&", diagnostics);
        }
        if let Some(or_filters) = mapping.get(yaml_serde::Value::String("or".to_string())) {
            let clauses = parse_base_filters(&format!("{path}.or"), or_filters, diagnostics);
            if clauses.is_empty() {
                return None;
            }
            return join_filter_clauses(path, &clauses, "||", diagnostics);
        }

        diagnostics.push(BasesDiagnostic {
            path: Some(path.to_string()),
            message: "filter groups must use `and:` or `or:`".to_string(),
        });
        return None;
    }

    parse_base_filter_entry(path, value, diagnostics)
}

fn parse_base_filter_entry(
    path: &str,
    value: &yaml_serde::Value,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> Option<String> {
    let expression = value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    translate_base_filter_expression(expression).or_else(|| {
        diagnostics.push(BasesDiagnostic {
            path: Some(path.to_string()),
            message: format!("unsupported base filter expression `{expression}`"),
        });
        None
    })
}

fn translate_base_filter_expression(expression: &str) -> Option<String> {
    let expression = expression.trim();
    if expression.is_empty() {
        return None;
    }

    if let Some(folder) = parse_in_folder_expression(expression) {
        let prefix = folder.trim_end_matches('/');
        return Some(format!("file.path starts_with \"{prefix}/\""));
    }

    if let Some(tag) = parse_has_tag_expression(expression) {
        return Some(format!("file.tags has_tag \"{tag}\""));
    }

    if should_preserve_base_expression(expression) {
        return Some(normalize_base_expression(expression));
    }

    if let Some((field, value)) = expression.split_once(" is not ") {
        return Some(translate_base_filter_comparison(field, "!=", value));
    }

    if let Some((field, value)) = expression.split_once(" is ") {
        return Some(translate_base_filter_comparison(field, "=", value));
    }

    if let Some((field, value)) = expression.split_once("!=") {
        return Some(translate_base_filter_comparison(field, "!=", value));
    }

    if let Some((field, value)) = expression.split_once("==") {
        return Some(translate_base_filter_comparison(field, "=", value));
    }

    for (separator, operator) in [
        (" starts_with ", "starts_with"),
        (" has_tag ", "has_tag"),
        (" contains ", "contains"),
        (" >= ", ">="),
        (" <= ", "<="),
        (" = ", "="),
        (" > ", ">"),
        (" < ", "<"),
    ] {
        if let Some((field, value)) = expression.split_once(separator) {
            return Some(translate_base_filter_comparison(field, operator, value));
        }
    }

    Some(normalize_base_expression(expression))
}

fn parse_in_folder_expression(expression: &str) -> Option<String> {
    let trimmed = expression.trim();
    let argument = trimmed
        .strip_prefix("file.inFolder(")?
        .strip_suffix(')')?
        .trim();
    strip_matching_quotes(argument).map(ToOwned::to_owned)
}

fn parse_has_tag_expression(expression: &str) -> Option<String> {
    let trimmed = expression.trim();
    let argument = trimmed
        .strip_prefix("file.hasTag(")?
        .strip_suffix(')')?
        .trim();
    strip_matching_quotes(argument).map(ToOwned::to_owned)
}

fn strip_matching_quotes(value: &str) -> Option<&str> {
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        Some(&value[1..value.len() - 1])
    } else {
        None
    }
}

fn translate_base_filter_comparison(field: &str, operator: &str, value: &str) -> String {
    let normalized_field = normalize_base_filter_field(field);
    if normalized_field.is_empty()
        || (normalized_field.contains('.') && !normalized_field.starts_with("file."))
    {
        return normalize_base_expression(&format!(
            "{} {} {}",
            field.trim(),
            operator,
            value.trim()
        ));
    }

    format!("{} {} {}", normalized_field, operator, value.trim())
}

fn normalize_base_filter_field(field: &str) -> String {
    let trimmed = field.trim();
    if let Some(rest) = trimmed.strip_prefix("this.file.") {
        return format!("file.{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("this.note.") {
        return rest.to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("note.") {
        return rest.to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("this.") {
        return rest.to_string();
    }
    trimmed.to_string()
}

fn should_preserve_base_expression(expression: &str) -> bool {
    expression.contains("&&")
        || expression.contains("||")
        || expression.contains('(')
        || expression.contains(')')
        || expression.contains('[')
        || expression.contains(']')
        || expression.contains("formula.")
}

fn normalize_base_expression(expression: &str) -> String {
    expression
        .replace(" is not ", " != ")
        .replace(" is ", " == ")
}

fn join_filter_clauses(
    path: &str,
    clauses: &[String],
    operator: &str,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> Option<String> {
    let sources = clauses
        .iter()
        .map(|clause| note_filter_expression_source(clause).map(|source| format!("({source})")))
        .collect::<Result<Vec<_>, _>>();
    match sources {
        Ok(sources) => Some(sources.join(&format!(" {operator} "))),
        Err(error) => {
            diagnostics.push(BasesDiagnostic {
                path: Some(path.to_string()),
                message: error.to_string(),
            });
            None
        }
    }
}

fn normalize_source_type(source_type: &str) -> String {
    if source_type.eq_ignore_ascii_case("notes") {
        "file".to_string()
    } else {
        source_type.to_ascii_lowercase()
    }
}

fn supports_cli_base_view_type(view_type: &str) -> bool {
    matches!(
        normalize_source_type(view_type).as_str(),
        "table" | "tasknotestasklist" | "tasknoteskanban"
    )
}

fn is_tasknotes_view_type(view_type: &str) -> bool {
    matches!(
        normalize_source_type(view_type).as_str(),
        "tasknotestasklist" | "tasknoteskanban"
    )
}

fn tasknotes_source_view_type(config: Option<&Value>) -> Option<&str> {
    config
        .and_then(Value::as_object)
        .and_then(|config| config.get("type"))
        .and_then(Value::as_str)
}

fn tasknotes_source_include_archived(config: Option<&Value>) -> bool {
    config
        .and_then(Value::as_object)
        .and_then(|config| config.get("includeArchived"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn is_tasknotes_source(source: &ParsedBaseSource) -> bool {
    source.source_type == "tasknotes"
}

fn inject_tasknotes_view_defaults(source: &ParsedBaseSource, views: &mut [ParsedBaseView]) {
    let source_view_type = tasknotes_source_view_type(source.config.as_ref());
    for view in views {
        let tasknotes_view = is_tasknotes_view_type(&view.view_type)
            || (is_tasknotes_source(source)
                && source_view_type.is_some_and(is_tasknotes_view_type));
        if !tasknotes_view {
            continue;
        }
        for (name, expression) in tasknotes_builtin_formulas() {
            view.formulas
                .entry(name.to_string())
                .or_insert_with(|| expression.to_string());
        }
    }
}

fn tasknotes_builtin_formulas() -> [(&'static str, &'static str); 5] {
    [
        (
            "daysUntilDue",
            "if(due, ((number(date(due)) - number(today())) / 86400000).floor(), null)",
        ),
        (
            "isOverdue",
            "due && date(due) < today() && status != \"done\"",
        ),
        (
            "priorityWeight",
            "if(priority==\"none\",0,if(priority==\"low\",1,if(priority==\"normal\",2,if(priority==\"high\",3,999))))",
        ),
        (
            "urgencyScore",
            "formula.priorityWeight + max(0, 10 - default(formula.daysUntilDue, 0))",
        ),
        (
            "efficiencyRatio",
            "if(timeEstimate && timeEstimate > 0 && timeEntries, (list(timeEntries).filter(value.endTime).map((number(date(value.endTime)) - number(date(value.startTime))) / 60000).reduce(acc + value, 0) / timeEstimate * 100).round(), null)",
        ),
    ]
}

fn yaml_to_json_value(value: &yaml_serde::Value) -> Value {
    match value {
        yaml_serde::Value::Null => Value::Null,
        yaml_serde::Value::Bool(value_bool) => Value::Bool(*value_bool),
        yaml_serde::Value::Number(value_number) => value_number.as_i64().map_or_else(
            || {
                value_number.as_u64().map_or_else(
                    || {
                        value_number
                            .as_f64()
                            .and_then(serde_json::Number::from_f64)
                            .map_or(Value::Null, Value::Number)
                    },
                    |value| Value::Number(value.into()),
                )
            },
            |value| Value::Number(value.into()),
        ),
        yaml_serde::Value::String(value_text) => Value::String(value_text.clone()),
        yaml_serde::Value::Sequence(values) => {
            Value::Array(values.iter().map(yaml_to_json_value).collect())
        }
        yaml_serde::Value::Mapping(mapping) => Value::Object(
            mapping
                .iter()
                .map(|(key, value)| (yaml_key_to_string(key), yaml_to_json_value(value)))
                .collect(),
        ),
        yaml_serde::Value::Tagged(value) => yaml_to_json_value(&value.value),
    }
}

fn yaml_key_to_string(value: &yaml_serde::Value) -> String {
    match value {
        yaml_serde::Value::String(value_text) => value_text.clone(),
        _ => yaml_serde::to_string(value)
            .unwrap_or_else(|_| format!("{value:?}"))
            .trim()
            .to_string(),
    }
}

fn json_to_yaml_value(value: &Value) -> yaml_serde::Value {
    match value {
        Value::Null => yaml_serde::Value::Null,
        Value::Bool(value_bool) => yaml_serde::Value::Bool(*value_bool),
        Value::Number(value_number) => yaml_serde::to_value(value_number)
            .unwrap_or_else(|_| yaml_serde::Value::String(value_number.to_string())),
        Value::String(value_text) => yaml_serde::Value::String(value_text.clone()),
        Value::Array(values) => {
            yaml_serde::Value::Sequence(values.iter().map(json_to_yaml_value).collect())
        }
        Value::Object(mapping) => yaml_serde::Value::Mapping(
            mapping
                .iter()
                .map(|(key, value)| {
                    (
                        yaml_serde::Value::String(key.clone()),
                        json_to_yaml_value(value),
                    )
                })
                .collect(),
        ),
    }
}

fn parse_property_display_names(
    value: &yaml_serde::Value,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> BTreeMap<String, String> {
    let Some(mapping) = value.as_mapping() else {
        diagnostics.push(BasesDiagnostic {
            path: Some("properties".to_string()),
            message: "properties must be a mapping".to_string(),
        });
        return BTreeMap::new();
    };

    let mut names = BTreeMap::new();
    for (key, value) in mapping {
        let Some(key) = key.as_str() else {
            diagnostics.push(BasesDiagnostic {
                path: Some("properties".to_string()),
                message: "property keys must be strings".to_string(),
            });
            continue;
        };
        let Some(definition) = value.as_mapping() else {
            diagnostics.push(BasesDiagnostic {
                path: Some(format!("properties.{key}")),
                message: "property definitions must be objects".to_string(),
            });
            continue;
        };
        let display_name = definition
            .get(yaml_serde::Value::String("displayName".to_string()))
            .and_then(yaml_serde::Value::as_str)
            .map_or_else(|| key.to_string(), ToOwned::to_owned);
        names.insert(key.to_string(), display_name);
        for field in definition.keys().filter_map(yaml_serde::Value::as_str) {
            if field != "displayName" {
                diagnostics.push(BasesDiagnostic {
                    path: Some(format!("properties.{key}.{field}")),
                    message: format!("unsupported property field `{field}`"),
                });
            }
        }
    }

    names
}

fn parse_view_filters(
    index: usize,
    mapping: &yaml_serde::Mapping,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> Vec<String> {
    let Some(filters) = mapping.get(yaml_serde::Value::String("filters".to_string())) else {
        return Vec::new();
    };
    parse_base_filters(&format!("views[{index}].filters"), filters, diagnostics)
}

fn parse_view_sort(
    index: usize,
    mapping: &yaml_serde::Mapping,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> (Option<String>, bool) {
    let Some(sort) = mapping.get(yaml_serde::Value::String("sort".to_string())) else {
        return (None, false);
    };

    if let Some(sort_by) = sort.as_str() {
        return (Some(sort_by.to_string()), false);
    }

    // Support Obsidian's list format: [{property: "field", direction: "DESC"}]
    if let Some(sequence) = sort.as_sequence() {
        if let Some(first) = sequence.first().and_then(yaml_serde::Value::as_mapping) {
            let sort_by = first
                .get(yaml_serde::Value::String("property".to_string()))
                .or_else(|| first.get(yaml_serde::Value::String("column".to_string())))
                .and_then(yaml_serde::Value::as_str)
                .map(ToOwned::to_owned);
            let sort_descending = first
                .get(yaml_serde::Value::String("direction".to_string()))
                .and_then(yaml_serde::Value::as_str)
                .is_some_and(|direction| direction.eq_ignore_ascii_case("desc"));
            if sort_by.is_none() {
                diagnostics.push(BasesDiagnostic {
                    path: Some(format!("views[{index}].sort[0].column")),
                    message: "sort[0].column must be a string".to_string(),
                });
            }
            return (sort_by, sort_descending);
        }
    }

    let Some(sort) = sort.as_mapping() else {
        diagnostics.push(BasesDiagnostic {
            path: Some(format!("views[{index}].sort")),
            message: "sort must be a string, list, or object with `by`/`desc`".to_string(),
        });
        return (None, false);
    };

    let sort_by = sort
        .get(yaml_serde::Value::String("by".to_string()))
        .or_else(|| sort.get(yaml_serde::Value::String("property".to_string())))
        .and_then(yaml_serde::Value::as_str)
        .map(ToOwned::to_owned);
    let sort_descending = sort
        .get(yaml_serde::Value::String("desc".to_string()))
        .and_then(yaml_serde::Value::as_bool)
        .unwrap_or_else(|| {
            sort.get(yaml_serde::Value::String("direction".to_string()))
                .and_then(yaml_serde::Value::as_str)
                .is_some_and(|direction| direction.eq_ignore_ascii_case("desc"))
        });
    if sort_by.is_none() {
        diagnostics.push(BasesDiagnostic {
            path: Some(format!("views[{index}].sort.by")),
            message: "sort.by must be a string".to_string(),
        });
    }

    (sort_by, sort_descending)
}

fn parse_view_columns(
    index: usize,
    mapping: &yaml_serde::Mapping,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> Vec<String> {
    let Some(order) = mapping.get(yaml_serde::Value::String("order".to_string())) else {
        return Vec::new();
    };
    let Some(order) = order.as_sequence() else {
        diagnostics.push(BasesDiagnostic {
            path: Some(format!("views[{index}].order")),
            message: "order must be a list of field keys".to_string(),
        });
        return Vec::new();
    };

    order
        .iter()
        .enumerate()
        .filter_map(|(column_index, column)| {
            column.as_str().map(ToOwned::to_owned).or_else(|| {
                diagnostics.push(BasesDiagnostic {
                    path: Some(format!("views[{index}].order[{column_index}]")),
                    message: "order entries must be strings".to_string(),
                });
                None
            })
        })
        .collect()
}

fn parse_view_group_by(
    index: usize,
    mapping: &yaml_serde::Mapping,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> Option<ParsedBaseGroupBy> {
    let group_by = mapping.get(yaml_serde::Value::String("groupBy".to_string()))?;
    let Some(group_by) = group_by.as_mapping() else {
        diagnostics.push(BasesDiagnostic {
            path: Some(format!("views[{index}].groupBy")),
            message: "groupBy must be an object with `property` and optional `direction`"
                .to_string(),
        });
        return None;
    };

    let property = group_by
        .get(yaml_serde::Value::String("property".to_string()))
        .and_then(yaml_serde::Value::as_str)
        .map(ToOwned::to_owned);
    let descending = group_by
        .get(yaml_serde::Value::String("direction".to_string()))
        .and_then(yaml_serde::Value::as_str)
        .is_some_and(|direction| direction.eq_ignore_ascii_case("desc"));
    if property.is_none() {
        diagnostics.push(BasesDiagnostic {
            path: Some(format!("views[{index}].groupBy.property")),
            message: "groupBy.property must be a string".to_string(),
        });
    }

    property.map(|property| ParsedBaseGroupBy {
        property,
        descending,
    })
}

fn parse_top_level_formulas(
    value: &yaml_serde::Value,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> BTreeMap<String, String> {
    let Some(formulas) = value.as_mapping() else {
        diagnostics.push(BasesDiagnostic {
            path: Some("formulas".to_string()),
            message: "formulas must be a mapping of name -> expression".to_string(),
        });
        return BTreeMap::new();
    };

    formulas
        .iter()
        .filter_map(|(key, value)| {
            let Some(key) = key.as_str() else {
                diagnostics.push(BasesDiagnostic {
                    path: Some("formulas".to_string()),
                    message: "formula names must be strings".to_string(),
                });
                return None;
            };
            value
                .as_str()
                .map(|expression| (key.to_string(), expression.to_string()))
                .or_else(|| {
                    diagnostics.push(BasesDiagnostic {
                        path: Some(format!("formulas.{key}")),
                        message: "formula expressions must be strings".to_string(),
                    });
                    None
                })
        })
        .collect()
}

fn parse_view_formulas(
    index: usize,
    mapping: &yaml_serde::Mapping,
    diagnostics: &mut Vec<BasesDiagnostic>,
) -> BTreeMap<String, String> {
    let Some(formulas) = mapping.get(yaml_serde::Value::String("formulas".to_string())) else {
        return BTreeMap::new();
    };
    let Some(formulas) = formulas.as_mapping() else {
        diagnostics.push(BasesDiagnostic {
            path: Some(format!("views[{index}].formulas")),
            message: "formulas must be a mapping of name -> expression".to_string(),
        });
        return BTreeMap::new();
    };

    formulas
        .iter()
        .filter_map(|(key, value)| {
            let Some(key) = key.as_str() else {
                diagnostics.push(BasesDiagnostic {
                    path: Some(format!("views[{index}].formulas")),
                    message: "formula names must be strings".to_string(),
                });
                return None;
            };
            value
                .as_str()
                .map(|expression| (key.to_string(), expression.to_string()))
                .or_else(|| {
                    diagnostics.push(BasesDiagnostic {
                        path: Some(format!("views[{index}].formulas.{key}")),
                        message: "formula expressions must be strings".to_string(),
                    });
                    None
                })
        })
        .collect()
}

/// A view's formulas, parsed once per evaluation.
type ParsedFormulas = Vec<(String, Result<crate::expression::ast::Expr, String>)>;

fn parse_formulas(formulas: &BTreeMap<String, String>) -> ParsedFormulas {
    formulas
        .iter()
        .map(|(name, expression)| {
            (
                name.clone(),
                parse_expression(expression).map_err(|error| error.clone()),
            )
        })
        .collect()
}

fn evaluate_formulas(
    note: &NoteRecord,
    formulas: &ParsedFormulas,
    diagnostics: &mut Vec<BasesDiagnostic>,
    view_name: Option<&str>,
    note_index: &dyn NoteLookup,
    time_zone: DataviewTimeZone,
) -> BTreeMap<String, Value> {
    let mut evaluated = BTreeMap::new();

    for (name, parsed) in formulas {
        match parsed {
            Ok(ast) => {
                let ctx = EvalContext::new(note, &evaluated)
                    .with_note_lookup(note_index)
                    .with_time_zone(time_zone);
                match crate::expression::eval::evaluate(ast, &ctx) {
                    Ok(value) => {
                        evaluated.insert(name.clone(), value);
                    }
                    Err(err) => {
                        let diagnostic = BasesDiagnostic {
                            path: Some(match view_name {
                                Some(view_name) => {
                                    format!("views.{view_name}.formulas.{name}")
                                }
                                None => format!("formulas.{name}"),
                            }),
                            message: format!("formula evaluation error: {err}"),
                        };
                        if !diagnostics.contains(&diagnostic) {
                            diagnostics.push(diagnostic);
                        }
                    }
                }
            }
            Err(err) => {
                let diagnostic = BasesDiagnostic {
                    path: Some(match view_name {
                        Some(view_name) => format!("views.{view_name}.formulas.{name}"),
                        None => format!("formulas.{name}"),
                    }),
                    message: format!("formula parse error: {err}"),
                };
                if !diagnostics.contains(&diagnostic) {
                    diagnostics.push(diagnostic);
                }
            }
        }
    }

    evaluated
}

fn combined_filters(base_filters: &[String], view_filters: &[String]) -> Vec<String> {
    base_filters
        .iter()
        .chain(view_filters.iter())
        .cloned()
        .collect()
}

fn derive_create_folder(filters: &[String]) -> Option<String> {
    filters
        .iter()
        .filter_map(|filter| filter_folder_constraint(filter))
        .max_by_key(|folder| {
            let trimmed = folder.trim_matches('/');
            (
                trimmed
                    .split('/')
                    .filter(|segment| !segment.is_empty())
                    .count(),
                trimmed.len(),
            )
        })
}

fn filter_folder_constraint(filter: &str) -> Option<String> {
    if let Some((field, value)) = split_filter(filter, " = ") {
        if field == "file.folder" {
            let folder = parse_filter_literal(value)?
                .as_str()?
                .trim_matches('/')
                .to_string();
            return (!folder.is_empty()).then_some(folder);
        }
    }

    let (field, value) = split_filter(filter, " starts_with ")?;
    if field != "file.path" {
        return None;
    }

    let value = parse_filter_literal(value)?;
    let prefix = value.as_str()?.trim_end_matches('/');
    if prefix.is_empty() {
        None
    } else {
        Some(prefix.to_string())
    }
}

fn derive_create_properties(filters: &[String]) -> BTreeMap<String, Value> {
    let mut properties = BTreeMap::new();

    for filter in filters {
        let Some((field, value)) = split_filter(filter, " = ") else {
            continue;
        };
        if field.starts_with("file.") {
            continue;
        }
        let Some(value) = parse_filter_literal(value) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        properties.insert(field.to_string(), value);
    }

    properties
}

fn split_filter<'a>(filter: &'a str, separator: &str) -> Option<(&'a str, &'a str)> {
    let (field, value) = filter.split_once(separator)?;
    let field = field.trim();
    let value = value.trim();
    if field.is_empty() || value.is_empty() {
        None
    } else {
        Some((field, value))
    }
}

fn parse_filter_literal(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(value) = strip_matching_quotes(trimmed) {
        return Some(Value::String(value.to_string()));
    }

    if trimmed.eq_ignore_ascii_case("true") {
        return Some(Value::Bool(true));
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return Some(Value::Bool(false));
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return Some(Value::Null);
    }
    if let Ok(value) = trimmed.parse::<i64>() {
        return Some(Value::Number(value.into()));
    }
    if let Ok(value) = trimmed.parse::<u64>() {
        return Some(Value::Number(value.into()));
    }
    if let Ok(value) = trimmed.parse::<f64>() {
        if let Some(number) = serde_json::Number::from_f64(value) {
            return Some(Value::Number(number));
        }
    }

    if trimmed.contains('(') || trimmed.contains(')') {
        return None;
    }

    Some(Value::String(trimmed.to_string()))
}

fn build_view_columns(
    property_display_names: &BTreeMap<String, String>,
    view: &ParsedBaseView,
) -> Vec<BasesColumn> {
    let column_keys = if view.columns.is_empty() {
        let mut keys = vec!["file.name".to_string()];
        if let Some(group_by) = view.group_by.as_ref() {
            if !keys.contains(&group_by.property) {
                keys.push(group_by.property.clone());
            }
        }
        if let Some(sort_by) = view.sort_by.as_ref() {
            if !keys.contains(sort_by) {
                keys.push(sort_by.clone());
            }
        }
        for key in view.formulas.keys() {
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        keys
    } else {
        view.columns.clone()
    };

    column_keys
        .into_iter()
        .map(|key| BasesColumn {
            display_name: column_display_name(&key, property_display_names),
            key,
        })
        .collect()
}

fn column_display_name(key: &str, property_display_names: &BTreeMap<String, String>) -> String {
    if let Some(display_name) = property_display_names.get(key) {
        return display_name.clone();
    }

    match key {
        "file.name" => "Name".to_string(),
        "file.path" => "Path".to_string(),
        "file.ext" => "Extension".to_string(),
        "file.mtime" => "Modified".to_string(),
        _ => key.to_string(),
    }
}

/// A cell: its formula's value, or the column key evaluated as an
/// expression (`parsed`, parsed once per view; `None` when it does not
/// parse).
fn evaluate_base_cell(
    note: &NoteRecord,
    formulas: &BTreeMap<String, Value>,
    key: &str,
    parsed: Option<&crate::expression::ast::Expr>,
    note_index: &dyn NoteLookup,
    time_zone: DataviewTimeZone,
) -> Value {
    if let Some(value) = formulas.get(key) {
        return value.clone();
    }

    match parsed {
        Some(ast) => {
            let ctx = EvalContext::new(note, formulas)
                .with_note_lookup(note_index)
                .with_time_zone(time_zone);
            crate::expression::eval::evaluate(ast, &ctx).unwrap_or(Value::Null)
        }
        None => Value::Null,
    }
}

fn sort_base_rows(rows: &mut Vec<BasesRow>, view: &ParsedBaseView) {
    let sort_key = view
        .sort_by
        .as_deref()
        .or_else(|| view.columns.first().map(String::as_str));
    // Each row's sort value is computed once.
    let mut keyed = rows
        .drain(..)
        .map(|row| {
            let value = sort_key.map_or(Value::Null, |key| lookup_row_value(&row, key));
            (value, row)
        })
        .collect::<Vec<_>>();
    keyed.sort_by(|(left_value, left), (right_value, right)| {
        compare_sorted_rows(
            view,
            (left.group_value.as_ref(), left_value, &left.document_path),
            (
                right.group_value.as_ref(),
                right_value,
                &right.document_path,
            ),
        )
    });
    rows.extend(keyed.into_iter().map(|(_, row)| row));
}

/// A view's row order: group value, then sort value, then path. Each side
/// is (group value, sort value, path).
fn compare_sorted_rows(
    view: &ParsedBaseView,
    left: (Option<&Value>, &Value, &str),
    right: (Option<&Value>, &Value, &str),
) -> Ordering {
    let group_ordering = view.group_by.as_ref().map_or(Ordering::Equal, |group_by| {
        let ordering = compare_json_values(
            left.0.unwrap_or(&Value::Null),
            right.0.unwrap_or(&Value::Null),
        );
        if group_by.descending {
            ordering.reverse()
        } else {
            ordering
        }
    });
    if group_ordering != Ordering::Equal {
        return group_ordering.then_with(|| left.2.cmp(right.2));
    }
    let sort_ordering = compare_json_values(left.1, right.1);
    let sort_ordering = if view.sort_descending {
        sort_ordering.reverse()
    } else {
        sort_ordering
    };
    sort_ordering.then_with(|| left.2.cmp(right.2))
}

/// [`lookup_row_value`] for a key that is neither a cell nor a formula.
fn note_row_value(note: &NoteRecord, key: &str) -> Value {
    match key {
        "file.path" => Value::String(note.document_path.clone()),
        "file.name" => Value::String(note.file_name.clone()),
        "file.ext" => Value::String(note.file_ext.clone()),
        "file.mtime" => Value::Number(note.file_mtime.into()),
        property => note
            .properties
            .get(property)
            .cloned()
            .unwrap_or(Value::Null),
    }
}

fn lookup_row_value(row: &BasesRow, key: &str) -> Value {
    if let Some(value) = row.cells.get(key) {
        return value.clone();
    }
    if let Some(value) = row.formulas.get(key) {
        return value.clone();
    }

    match key {
        "file.path" => Value::String(row.document_path.clone()),
        "file.name" => Value::String(row.file_name.clone()),
        "file.ext" => Value::String(row.file_ext.clone()),
        "file.mtime" => Value::Number(row.file_mtime.into()),
        property => row.properties.get(property).cloned().unwrap_or(Value::Null),
    }
}

#[derive(Debug, Clone, PartialEq)]
enum JsonSortKey {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
}

fn compare_json_values(left: &Value, right: &Value) -> Ordering {
    let left_key = json_sort_key(left);
    let right_key = json_sort_key(right);
    json_sort_rank(&left_key)
        .cmp(&json_sort_rank(&right_key))
        .then_with(|| match (&left_key, &right_key) {
            (JsonSortKey::Bool(left), JsonSortKey::Bool(right)) => left.cmp(right),
            (JsonSortKey::Number(left), JsonSortKey::Number(right)) => {
                left.partial_cmp(right).unwrap_or(Ordering::Equal)
            }
            (JsonSortKey::Text(left), JsonSortKey::Text(right)) => left.cmp(right),
            _ => Ordering::Equal,
        })
}

fn json_sort_key(value: &Value) -> JsonSortKey {
    match value {
        Value::Null => JsonSortKey::Null,
        Value::Bool(value_bool) => JsonSortKey::Bool(*value_bool),
        Value::Number(value_number) => JsonSortKey::Number(value_number.as_f64().unwrap_or(0.0)),
        Value::String(value_text) => JsonSortKey::Text(value_text.clone()),
        Value::Array(_) | Value::Object(_) => JsonSortKey::Text(value.to_string()),
    }
}

fn json_sort_rank(value: &JsonSortKey) -> u8 {
    match value {
        JsonSortKey::Null => 0,
        JsonSortKey::Bool(_) => 1,
        JsonSortKey::Number(_) => 2,
        JsonSortKey::Text(_) => 3,
    }
}

fn normalize_base_path(path: &str) -> Result<String, BasesError> {
    normalize_relative_input_path(
        path,
        RelativePathOptions {
            expected_extension: Some("base"),
            append_extension_if_missing: false,
        },
    )
    .map_err(BasesError::InvalidPath)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{PathPermission, ResourceSpecifier};
    use crate::{scan_vault, ScanMode};
    use serde_json::json;
    use std::fs;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    #[cfg(unix)]
    #[test]
    fn bases_view_edit_rejects_a_symlinked_base_file() {
        use std::os::unix::fs::symlink;

        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(&vault_root).expect("vault dir");
        let outside = temp_dir.path().join("outside.base");
        fs::write(&outside, "views: []\n").expect("outside base");
        symlink(&outside, vault_root.join("linked.base")).expect("base symlink");

        bases_view_add(
            &VaultPaths::new(&vault_root),
            "linked.base",
            BaseViewSpec {
                view_type: "table".to_string(),
                ..BaseViewSpec::default()
            },
            false,
        )
        .expect_err("symlinked base must be rejected");
        assert_eq!(
            fs::read_to_string(outside).expect("outside base"),
            "views: []\n"
        );
    }

    #[test]
    fn parser_accepts_real_world_base_fields() {
        let report = parse_base_file(
            "
            filters:
              and:
                - file.inFolder(\"Rules/Gear\")
                - 'file.ext == \"md\"'
            properties:
              category:
                displayName: Category
            views:
              - name: Gear Table
                type: table
                order:
                  - file.name
                  - category
                groupBy:
                  property: category
                  direction: ASC
            ",
        )
        .expect("base parse should succeed");

        assert_eq!(
            report.filters,
            vec![
                "file.path starts_with \"Rules/Gear/\"".to_string(),
                "file.ext = \"md\"".to_string()
            ]
        );
        assert_eq!(
            report.property_display_names.get("category"),
            Some(&"Category".to_string())
        );
        assert_eq!(report.views.len(), 1);
        assert_eq!(
            report.views[0].columns,
            vec!["file.name".to_string(), "category".to_string()]
        );
        assert_eq!(
            report.views[0].group_by,
            Some(ParsedBaseGroupBy {
                property: "category".to_string(),
                descending: false,
            })
        );
        assert!(report.diagnostics.is_empty());
    }

    #[test]
    fn parser_accepts_tasknotes_view_fields_and_or_filters() {
        let report = parse_base_file(
            "
            filters:
              or:
                - note.status == \"open\"
                - and:
                    - file.hasTag(\"task\")
                    - note.priority == \"high\"
            views:
              - name: Tasks
                type: tasknotesKanban
                order:
                  - file.name
                  - note.status
                sort:
                  - column: due
                    direction: DESC
                groupBy:
                  property: status
                  direction: ASC
                options:
                  hideEmptyColumns: false
                swimLane: note.status
                explodeListColumns: true
            ",
        )
        .expect("base parse should succeed");

        assert!(report.diagnostics.is_empty());
        assert_eq!(report.filters.len(), 1);
        assert!(report.filters[0].contains("||"));
        assert_eq!(report.views.len(), 1);
        assert_eq!(report.views[0].view_type, "tasknotesKanban");
        assert_eq!(report.views[0].sort_by.as_deref(), Some("due"));
        assert!(report.views[0].sort_descending);
        assert!(report.views[0].formulas.contains_key("daysUntilDue"));
        assert!(report.views[0].formulas.contains_key("isOverdue"));
        assert!(report.views[0].formulas.contains_key("urgencyScore"));
        assert!(report.views[0].formulas.contains_key("efficiencyRatio"));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn stored_only_rows_equal_hydrated_rows() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let root = temp_dir.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        for (path, contents) in [
            (
                "A/One.md",
                "---\ntags: [t, visible]\nstatus: open\nup: '[[Two]]'\n---\n[[Two]]\n- [ ] task one\n",
            ),
            ("A/Three.md", "---\ntags: [visible]\nstatus: done\n---\n[[Deux]]\n- [x] done\n"),
            (
                "B/Two.md",
                "---\ntags: [t, visible]\naliases: [Deux]\nstatus: open\nup: '[[One]]'\n---\n[[One]]\n",
            ),
            ("Hidden.md", "---\ntags: [t]\nstatus: open\n---\n[[One]] [[Two]]\n"),
        ] {
            let target = root.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, contents).unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let mut profile = crate::permissions::resolve_permission_profile(&paths, None).unwrap();
        profile.grant.read = PathPermission {
            allow: vec![ResourceSpecifier::Tag("visible".into())],
            deny: Vec::new(),
        };
        let guard = crate::permissions::ProfilePermissionGuard::new(&paths, profile);
        // Columns that read no hydrated field, so the formula and filter
        // decide whether rows are hydrated; `hydrated` forces the oracle.
        let rows = |filter: &str, formula: &str, hydrated: bool, guarded: bool| {
            let yaml = format!(
                "filters:\n  and:\n    - '{filter}'\nformulas:\n  f: '{formula}'\nviews:\n  - type: table\n    name: all\n    order:\n      - file.name\n      - status\n      - formula.f\n"
            );
            let mut evaluator = BasesEvaluator::new().with_explain(true);
            evaluator.force_hydrated_rows = hydrated;
            let report = if guarded {
                evaluator.evaluate_yaml_with_guard(&paths, "v.base", &yaml, &guard)
            } else {
                evaluator.evaluate_yaml(&paths, "v.base", &yaml)
            }
            .unwrap_or_else(|error| panic!("{filter} / {formula}: {error}"));
            let stored = report.views[0].plan.as_ref().map_or(0, |plan| plan.stored);
            (
                serde_json::to_value((
                    &report.views[0].columns,
                    &report.views[0].rows,
                    &report.diagnostics,
                ))
                .unwrap(),
                stored,
            )
        };
        for (filter, formula, stored) in [
            ("file.hasTag(\"t\")", "file.tags", false),
            // Tag and folder filters are SQL sources: rows stay stored-only.
            ("file.hasTag(\"t\")", "up.status", true),
            ("file.inFolder(\"A\")", "up.status", true),
            ("status == \"open\"", "file.inlinks", false),
            ("file.inFolder(\"A\")", "length(file.tasks)", false),
            ("file.folder == \"B\"", "up", true),
            ("status != \"x\"", "up.status", true),
            ("status == \"open\"", "[[Deux]].status", true),
            ("status == \"open\"", "up.linksTo(\"[[Two]]\")", true),
            ("status == \"open\"", "up.asFile().tags", true),
            ("file.hasLink(\"[[One]]\")", "file.links", false),
            ("file.inFolder(\"A\")", "", true),
            // `this` falls back to the row in Bases.
            ("status == \"open\"", "this.file.tags", false),
            ("status == \"open\"", "file", false),
        ] {
            let parsed = parse_base_file(&format!(
                "filters:\n  and:\n    - '{filter}'\nformulas:\n  f: '{formula}'\nviews:\n  - type: table\n    name: all\n"
            ))
            .unwrap();
            assert_eq!(
                base_reads_row_file_fields(&parsed.source, &parsed.filters, &parsed.views),
                !stored,
                "{filter} / {formula}"
            );
            for guarded in [false, true] {
                let (actual, stored_rows) = rows(filter, formula, false, guarded);
                let (expected, oracle_stored) = rows(filter, formula, true, guarded);
                assert_eq!(actual, expected, "{filter} / {formula} guarded={guarded}");
                assert_eq!(oracle_stored, 0);
                assert_eq!(stored_rows > 0, stored, "{filter} / {formula}");
            }
        }
        // Columns reading hydrated fields hydrate the rows.
        let parsed = parse_base_file(
            "views:\n  - type: table\n    name: all\n    order:\n      - file.name\n      - file.backlinks\n",
        )
        .unwrap();
        assert!(base_reads_row_file_fields(
            &parsed.source,
            &parsed.filters,
            &parsed.views
        ));
    }

    #[test]
    fn view_limits_keep_the_first_sorted_rows_and_round_trip() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let root = temp_dir.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        for (name, rank) in [("A", 3), ("B", 1), ("C", 2), ("D", 4)] {
            fs::write(
                root.join(format!("{name}.md")),
                format!("---\nrank: {rank}\n---\n"),
            )
            .unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let yaml = "filters:\n  and:\n    - 'rank > 0'\nviews:\n  - type: table\n    name: top\n    sort: rank\n    limit: 2\n  - type: table\n    name: bad\n    limit: -1\n";
        let report = BasesEvaluator::new()
            .evaluate_yaml(&paths, "v.base", yaml)
            .unwrap();
        let top = report.views[0]
            .rows
            .iter()
            .map(|row| row.document_path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(top, ["B.md", "C.md"]);
        assert_eq!(report.views[1].rows.len(), 4);
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.path.as_deref() == Some("views[1].limit")));
        // Limited views equal the full view truncated, whatever the sort.
        for sort in [
            "sort: rank",
            "sort:\n      - property: rank\n        direction: DESC",
            "sort: formula.double",
            "sort: file.name",
            "sort: missing",
            "order:\n      - file.name\n      - rank",
        ] {
            let view = |limit: &str| {
                format!(
                    "formulas:\n  double: 'rank * 2'\nviews:\n  - type: table\n    name: v\n    {sort}\n{limit}"
                )
            };
            let full = BasesEvaluator::new()
                .evaluate_yaml(&paths, "v.base", &view(""))
                .unwrap();
            let limited = BasesEvaluator::new()
                .evaluate_yaml(&paths, "v.base", &view("    limit: 3\n"))
                .unwrap();
            assert_eq!(
                limited.views[0].rows,
                full.views[0].rows[..3].to_vec(),
                "{sort}"
            );
        }
        let parsed = parse_base_file(yaml).unwrap();
        let serialized = serialize_base_file(&parsed).unwrap();
        assert!(serialized.contains("limit: 2"), "{serialized}");
        assert_eq!(
            parse_base_file(&serialized).unwrap().views[0].limit,
            Some(2)
        );
    }

    #[test]
    fn base_comparison_filters_use_expression_semantics() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let root = temp_dir.path();
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        for (path, contents) in [
            ("A.md", "---\nstatus: done\npriority: 3\n---\n"),
            ("B.md", "no frontmatter\n"),
            ("C.md", "---\nstatus: open\npriority: 1\n---\n"),
            ("D.md", "---\nstatus:\n---\n"),
            ("E.md", "---\nstatus: [done]\n---\n"),
        ] {
            std::fs::write(root.join(path), contents).unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let names = |filter: &str| {
            std::fs::write(
                root.join("view.base"),
                format!(
                    "filters:\n  and:\n    - '{filter}'\nviews:\n  - type: table\n    name: all\n"
                ),
            )
            .unwrap();
            let report = evaluate_base_file(&paths, "view.base").expect("base eval should succeed");
            assert!(
                report.diagnostics.is_empty(),
                "{filter}: {:?}",
                report.diagnostics
            );
            let mut names = report.views[0]
                .rows
                .iter()
                .map(|row| row.file_name.clone())
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        // A missing property is null, as when the evaluator decides.
        assert_eq!(names("status != \"done\""), ["B", "C", "D", "E"]);
        assert_eq!(names("status is not \"done\""), ["B", "C", "D", "E"]);
        assert_eq!(names("status == \"done\""), ["A"]);
        // Simple and preserved (evaluated) forms agree.
        for filter in [
            "status != \"done\"",
            "status == \"open\"",
            "priority > 1",
            "priority <= 1",
            "status != null",
            "file.name == \"C\"",
        ] {
            assert_eq!(
                names(filter),
                names(&format!("{filter} && true")),
                "{filter}"
            );
        }
    }

    #[test]
    fn evaluates_supported_bases_view_and_reports_unsupported_features() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("bases", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = evaluate_base_file(&paths, "release.base").expect("base eval should succeed");

        assert_eq!(report.views.len(), 1);
        assert_eq!(report.views[0].rows.len(), 1);
        assert_eq!(
            report.views[0].filters,
            vec![
                "file.ext = \"md\"".to_string(),
                "status starts_with \"b\"".to_string(),
                "estimate > 2".to_string()
            ]
        );
        assert_eq!(
            report.views[0]
                .columns
                .iter()
                .map(|column| column.key.as_str())
                .collect::<Vec<_>>(),
            vec!["file.name", "due", "note_name"]
        );
        assert_eq!(
            report.views[0].group_by,
            Some(BasesGroupBy {
                property: "status".to_string(),
                display_name: "Status".to_string(),
                descending: false,
            })
        );
        assert_eq!(report.views[0].rows[0].document_path, "Backlog.md");
        assert_eq!(
            report.views[0].rows[0].group_value,
            Some(Value::String("backlog".to_string()))
        );
        assert_eq!(
            report.views[0].rows[0].formulas.get("note_name"),
            Some(&Value::String("Backlog".to_string()))
        );
        assert_eq!(
            report.views[0].rows[0].cells.get("due"),
            Some(&Value::String("2026-04-01".to_string()))
        );
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("unknown function")));
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("unsupported view type `board`")));
    }

    #[test]
    fn filtered_bases_evaluation_excludes_denied_notes_before_rows_are_derived() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join("Public")).expect("public dir");
        std::fs::create_dir_all(vault_root.join("Private")).expect("private dir");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
        std::fs::write(vault_root.join("Public/Visible.md"), "# Visible\n").expect("public note");
        std::fs::write(vault_root.join("Private/Secret.md"), "# Secret\n").expect("private note");
        std::fs::write(
            vault_root.join("all.base"),
            "views:\n  - type: table\n    name: All\n    order: [file.name]\n",
        )
        .expect("base file");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let filter = PermissionFilter::new(PathPermission {
            allow: vec![ResourceSpecifier::Folder("Public/**".to_string())],
            deny: Vec::new(),
        });

        let report = evaluate_base_file_with_filter(&paths, "all.base", Some(&filter))
            .expect("filtered base should evaluate");

        assert_eq!(report.views[0].rows.len(), 1);
        assert_eq!(report.views[0].rows[0].document_path, "Public/Visible.md");
    }

    #[test]
    fn filtered_bases_link_resolution_preserves_duplicate_readable_basenames() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
        for (path, score) in [
            ("Public/One/Item.md", 1),
            ("Public/Two/Item.md", 2),
            ("Private/Item.md", 3),
        ] {
            std::fs::create_dir_all(vault_root.join(path).parent().unwrap()).expect("note dir");
            std::fs::write(vault_root.join(path), format!("---\nscore: {score}\n---\n"))
                .expect("item note");
        }
        std::fs::write(
            vault_root.join("Public/Src.md"),
            concat!(
                "---\n",
                "one: \"[[Public/One/Item]]\"\n",
                "two: \"[[Public/Two/Item]]\"\n",
                "hidden: \"[[Private/Item]]\"\n",
                "---\n",
            ),
        )
        .expect("source note");
        std::fs::write(
            vault_root.join("links.base"),
            concat!(
                "views:\n",
                "  - type: table\n",
                "    name: Links\n",
                "    order: [file.name]\n",
                "    formulas:\n",
                "      one_score: one.asFile().properties.score\n",
                "      two_score: two.asFile().properties.score\n",
                "      hidden_score: hidden.asFile().properties.score\n",
            ),
        )
        .expect("base file");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let filter = PermissionFilter::new(PathPermission {
            allow: vec![ResourceSpecifier::Folder("Public/**".to_string())],
            deny: Vec::new(),
        });

        let report = evaluate_base_file_with_filter(&paths, "links.base", Some(&filter))
            .expect("filtered base should evaluate");

        let rows = &report.views[0].rows;
        let mut row_paths = rows
            .iter()
            .map(|row| row.document_path.as_str())
            .collect::<Vec<_>>();
        row_paths.sort_unstable();
        assert_eq!(
            row_paths,
            vec!["Public/One/Item.md", "Public/Src.md", "Public/Two/Item.md"]
        );
        let source = rows
            .iter()
            .find(|row| row.document_path == "Public/Src.md")
            .expect("source row");
        assert_eq!(
            source.formulas.get("one_score").and_then(Value::as_i64),
            Some(1)
        );
        assert_eq!(
            source.formulas.get("two_score").and_then(Value::as_i64),
            Some(2)
        );
        assert_eq!(source.formulas.get("hidden_score"), Some(&Value::Null));
    }

    struct PolicyGuard {
        grant: crate::permissions::PermissionGrant,
        calls: Mutex<Vec<String>>,
        fail: bool,
    }

    impl PolicyGuard {
        fn new(paths: &VaultPaths, fail: bool) -> Self {
            let mut grant = crate::permissions::resolve_permission_profile(paths, None)
                .unwrap()
                .grant;
            grant.read = PathPermission {
                allow: vec![ResourceSpecifier::Folder("Public/**".to_string())],
                deny: Vec::new(),
            };
            Self {
                grant,
                calls: Mutex::default(),
                fail,
            }
        }
    }

    impl PermissionGuard for PolicyGuard {
        fn profile_name(&self) -> &'static str {
            "test"
        }
        fn grant(&self) -> &crate::permissions::PermissionGrant {
            &self.grant
        }
        fn has_policy_hook(&self) -> bool {
            true
        }
        fn check_policy_decision(
            &self,
            action: &'static str,
            resource: Option<&str>,
        ) -> Result<(), PermissionError> {
            let path = resource.unwrap_or_default().to_string();
            self.calls.lock().unwrap().push(path.clone());
            if self.fail && path == "Public/Policy.md" {
                return Err(PermissionError::PolicyHookFailed {
                    profile: "test".into(),
                    action,
                    resource: Some(path),
                    reason: "broken".into(),
                });
            }
            if path == "Public/Policy.md" || path == "Public/Synthetic.md" {
                return Err(PermissionError::PolicyHookDenied {
                    profile: "test".into(),
                    action,
                    resource: Some(path),
                    reason: "denied".into(),
                });
            }
            Ok(())
        }
    }

    fn guarded_bases_vault() -> (TempDir, VaultPaths) {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let root = temp_dir.path().join("vault");
        for (path, contents) in [
            (
                "Public/Target.md",
                "---\ntitle: Target\nref: \"[[Public/Target]]\"\n---\n",
            ),
            (
                "Public/Visible.md",
                "---\nref: \"[[Public/Policy]]\"\n---\n[[Public/Target]]\n",
            ),
            (
                "Public/Policy.md",
                "---\nsecret: sentinel\nref: \"[[Public/Target]]\"\n---\n[[Public/Target]]\n",
            ),
            (
                "Private/Hidden.md",
                "---\nsecret: hidden\nref: \"[[Public/Target]]\"\n---\n[[Public/Target]]\n",
            ),
            (
                "Public/all.base",
                concat!(
                    "views:\n",
                    "  - type: table\n",
                    "    name: All\n",
                    "    order: [file.name]\n",
                    "    formulas:\n",
                    "      ref_secret: ref.asFile().properties.secret\n",
                    "  - type: table\n",
                    "    name: Oracle\n",
                    "    filters:\n",
                    "      - 'ref.asFile().properties.secret == \"sentinel\"'\n",
                ),
            ),
            (
                "Private/private.base",
                "views:\n  - type: table\n    name: All\n",
            ),
        ] {
            fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            fs::write(root.join(path), contents).unwrap();
        }
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        let paths = VaultPaths::new(&root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        (temp_dir, paths)
    }

    #[test]
    fn guarded_bases_evaluation_scopes_rows_inlinks_and_linked_notes() {
        let (_temp_dir, paths) = guarded_bases_vault();
        let guard = PolicyGuard::new(&paths, false);

        let report = evaluate_base_file_with_guard(&paths, "Public/all.base", &guard)
            .expect("guarded base should evaluate");

        let all = &report.views[0];
        let mut row_paths = all
            .rows
            .iter()
            .map(|row| row.document_path.as_str())
            .collect::<Vec<_>>();
        row_paths.sort_unstable();
        assert_eq!(row_paths, vec!["Public/Target.md", "Public/Visible.md"]);
        let visible = all
            .rows
            .iter()
            .find(|row| row.document_path == "Public/Visible.md")
            .unwrap();
        assert_eq!(visible.formulas.get("ref_secret"), Some(&Value::Null));
        // A hidden link target behaves like a missing one: the filter either
        // fails like a dangling link or matches nothing.
        assert!(
            report
                .views
                .iter()
                .find(|view| view.name.as_deref() == Some("Oracle"))
                .is_none_or(|view| view.rows.is_empty()),
            "expression filters must not observe policy-hidden notes"
        );

        // One policy decision per note per evaluation, plus the base source.
        let calls = guard.calls.lock().unwrap().clone();
        assert_eq!(
            calls
                .iter()
                .filter(|path| *path == "Public/Policy.md")
                .count(),
            1
        );
        assert!(!calls.iter().any(|path| path.starts_with("Private/")));

        let unguarded = evaluate_base_file(&paths, "Public/all.base").unwrap();
        assert_eq!(unguarded.views[0].rows.len(), 4);
        assert_eq!(
            unguarded.views[1]
                .rows
                .iter()
                .map(|row| row.document_path.as_str())
                .collect::<Vec<_>>(),
            vec!["Public/Visible.md"]
        );
    }

    #[test]
    fn guarded_bases_inlinks_exclude_policy_and_statically_hidden_sources() {
        let (_temp_dir, paths) = guarded_bases_vault();
        let guard = PolicyGuard::new(&paths, false);
        let universe =
            crate::properties::load_indexed_note_lookup(&paths, NoteIndexReadScope::Guard(&guard))
                .unwrap();
        let (rows, _) = query_source_notes_planned(
            &paths,
            &BasesSourceRequest {
                filters: Vec::new(),
                config: None,
                read_filter: Some(guard.read_filter()),
                stored_only: false,
                sources_read: None,
            },
            Some(&universe),
            None,
        )
        .unwrap();
        let target = rows
            .iter()
            .find(|row| row.document_path == "Public/Target.md")
            .unwrap();
        let mut inlinks = target.inlinks.clone();
        inlinks.sort();
        assert_eq!(inlinks, vec!["[[Public/Target]]", "[[Public/Visible]]"]);
    }

    #[test]
    fn guarded_bases_reject_unreadable_base_and_propagate_policy_failures() {
        let (_temp_dir, paths) = guarded_bases_vault();
        let guard = PolicyGuard::new(&paths, false);
        let error = evaluate_base_file_with_guard(&paths, "Private/private.base", &guard)
            .expect_err("unreadable base source must be rejected");
        assert!(matches!(
            error,
            BasesError::Property(PropertyError::Permission(
                PermissionError::PathDenied { .. }
            ))
        ));

        let failing = PolicyGuard::new(&paths, true);
        let error = evaluate_base_file_with_guard(&paths, "Public/all.base", &failing)
            .expect_err("broken policy must not become an empty result");
        assert!(error.to_string().contains("broken"), "{error}");
    }

    #[test]
    fn guarded_custom_sources_cannot_return_unauthorized_rows() {
        let (_temp_dir, paths) = guarded_bases_vault();
        fs::write(
            paths.vault_root().join("Public/custom.base"),
            "source:\n  type: custom\nviews:\n  - type: table\n    name: Custom\n",
        )
        .unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut evaluator = BasesEvaluator::new();
        evaluator.register_source(
            "custom",
            CapturingSource {
                requests: Arc::clone(&requests),
                rows: vec![
                    source_note("Private/Hidden.md", json!({"secret": "hidden"})),
                    source_note("Public/Policy.md", json!({"secret": "sentinel"})),
                    source_note("Public/Synthetic.md", json!({"secret": "synthetic"})),
                    source_note("Public/Generated.md", json!({"title": "generated"})),
                    source_note("Public/Target.md", json!({"title": "Target"})),
                ],
            },
        );
        let guard = PolicyGuard::new(&paths, false);

        let report = evaluator
            .evaluate_file_with_guard(&paths, "Public/custom.base", &guard)
            .expect("custom guarded base should evaluate");

        let mut row_paths = report.views[0]
            .rows
            .iter()
            .map(|row| row.document_path.as_str())
            .collect::<Vec<_>>();
        row_paths.sort_unstable();
        assert_eq!(row_paths, vec!["Public/Generated.md", "Public/Target.md"]);
        assert!(requests.lock().unwrap()[0].read_filter.is_some());
        // Unauthorized existing notes are not re-offered to the policy hook.
        let calls = guard.calls.lock().unwrap().clone();
        assert_eq!(
            calls
                .iter()
                .filter(|path| *path == "Public/Policy.md")
                .count(),
            1
        );
    }

    #[test]
    fn bases_and_dql_equivalent_filters_produce_matching_rows() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        fs::write(
            vault_root.join("parity.base"),
            concat!(
                "views:\n",
                "  - name: Parity\n",
                "    type: table\n",
                "    filters:\n",
                "      - 'reviewed = true'\n",
                "      - 'file.folder = \"Projects\"'\n",
                "    order:\n",
                "      - file.path\n",
                "      - status\n",
                "      - priority\n",
                "    sort: file.path\n",
            ),
        )
        .expect("parity base should be written");

        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let base = evaluate_base_file(&paths, "parity.base").expect("base eval should succeed");
        let dql = crate::evaluate_dql(
            &paths,
            r#"TABLE WITHOUT ID file.path AS path, status, priority
FROM "Projects"
WHERE reviewed = true
SORT file.path ASC"#,
            None,
        )
        .expect("dql should evaluate");

        assert!(base.diagnostics.is_empty());
        assert_eq!(base.views.len(), 1);
        assert_eq!(base.views[0].rows.len(), 1);
        assert_eq!(dql.rows.len(), 1);

        assert_eq!(
            base.views[0].rows[0].cells.get("file.path"),
            Some(&Value::String("Projects/Alpha.md".to_string()))
        );
        assert_eq!(
            base.views[0].rows[0].cells.get("status"),
            Some(&Value::String("active".to_string()))
        );
        assert_eq!(
            base.views[0].rows[0].cells.get("priority"),
            Some(&serde_json::json!(1.0))
        );

        assert_eq!(
            dql.rows[0]["path"],
            Value::String("Projects/Alpha.md".to_string())
        );
        assert_eq!(dql.rows[0]["status"], Value::String("active".to_string()));
        assert_eq!(dql.rows[0]["priority"], serde_json::json!(1.0));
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
    fn serialize_and_round_trip_empty_file() {
        let minimal = "views:\n  - name: Simple\n    type: table\n";
        let parsed = parse_base_file(minimal).expect("parse should succeed");
        let yaml = serialize_base_file(&parsed).expect("serialize should succeed");
        let re_parsed = parse_base_file(&yaml).expect("re-parse should succeed");

        assert_eq!(parsed.source, re_parsed.source);
        assert_eq!(parsed.create_template, re_parsed.create_template);
        assert_eq!(parsed.filters, re_parsed.filters);
        assert_eq!(parsed.views.len(), re_parsed.views.len());
        assert_eq!(parsed.views[0].name, re_parsed.views[0].name);
        assert_eq!(parsed.views[0].view_type, re_parsed.views[0].view_type);
    }

    #[test]
    fn serialize_and_round_trip_full_file() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults/bases/release.base");
        let source = fs::read_to_string(&fixture).expect("fixture should be readable");
        let parsed = parse_base_file(&source).expect("parse should succeed");
        let yaml = serialize_base_file(&parsed).expect("serialize should succeed");
        let re_parsed = parse_base_file(&yaml).expect("re-parse should succeed");

        assert_eq!(parsed.views.len(), re_parsed.views.len());
        for (original, roundtripped) in parsed.views.iter().zip(re_parsed.views.iter()) {
            assert_eq!(original.name, roundtripped.name);
            assert_eq!(original.filters, roundtripped.filters);
            assert_eq!(original.columns, roundtripped.columns);
            assert_eq!(original.group_by, roundtripped.group_by);
        }
        assert_eq!(parsed.create_template, re_parsed.create_template);
        assert_eq!(parsed.filters, re_parsed.filters);
    }

    #[test]
    fn parser_accepts_structured_source_type_and_config() {
        let parsed = parse_base_file(
            "
            source:
              type: tasknotes
              config:
                type: tasknotesTaskList
                includeArchived: false
            views:
              - type: table
            ",
        )
        .expect("parse should succeed");

        assert_eq!(parsed.source.source_type, "tasknotes");
        assert_eq!(
            parsed.source.config,
            Some(serde_json::json!({
                "type": "tasknotesTaskList",
                "includeArchived": false
            }))
        );

        let yaml = serialize_base_file(&parsed).expect("serialize should succeed");
        let roundtripped = parse_base_file(&yaml).expect("re-parse should succeed");
        assert_eq!(parsed.source, roundtripped.source);
    }

    #[test]
    fn parser_accepts_create_template_field() {
        let parsed = parse_base_file(
            "
            create_template: Project
            views:
              - type: table
            ",
        )
        .expect("parse should succeed");

        assert_eq!(parsed.create_template.as_deref(), Some("Project"));

        let yaml = serialize_base_file(&parsed).expect("serialize should succeed");
        let roundtripped = parse_base_file(&yaml).expect("re-parse should succeed");
        assert_eq!(roundtripped.create_template.as_deref(), Some("Project"));
    }

    #[test]
    fn parser_normalizes_legacy_notes_source_alias() {
        let parsed = parse_base_file(
            "
            source: notes
            views:
              - type: table
            ",
        )
        .expect("parse should succeed");

        assert_eq!(
            parsed.source,
            ParsedBaseSource {
                source_type: "file".to_string(),
                config: None,
            }
        );
    }

    #[test]
    fn base_create_context_derives_folder_properties_and_template() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault should be created");
        fs::write(
            vault_root.join("release.base"),
            concat!(
                "create_template: Project\n",
                "filters:\n",
                "  - 'file.folder = \"Projects\"'\n",
                "  - 'team = core'\n",
                "views:\n",
                "  - name: Inbox\n",
                "    type: table\n",
                "    filters:\n",
                "      - 'file.inFolder(\"Projects/Alpha\")'\n",
                "      - 'status is \"todo\"'\n",
                "      - 'estimate > 2'\n",
            ),
        )
        .expect("base file should be written");

        let paths = VaultPaths::new(&vault_root);
        let plan =
            plan_base_note_create(&paths, "release.base", 0).expect("create plan should succeed");

        assert_eq!(plan.file, "release.base");
        assert_eq!(plan.view_name.as_deref(), Some("Inbox"));
        assert_eq!(plan.folder.as_deref(), Some("Projects/Alpha"));
        assert_eq!(plan.template.as_deref(), Some("Project"));
        assert_eq!(
            plan.properties,
            BTreeMap::from([
                ("status".to_string(), json!("todo")),
                ("team".to_string(), json!("core")),
            ])
        );
        assert_eq!(
            plan.filters,
            vec![
                "file.folder = \"Projects\"".to_string(),
                "team = core".to_string(),
                "file.path starts_with \"Projects/Alpha/\"".to_string(),
                "status = \"todo\"".to_string(),
                "estimate > 2".to_string(),
            ]
        );
    }

    #[test]
    fn base_create_context_ignores_non_equality_filters_and_null_values() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault should be created");
        fs::write(
            vault_root.join("release.base"),
            concat!(
                "views:\n",
                "  - type: table\n",
                "    filters:\n",
                "      - 'status = null'\n",
                "      - 'reviewed = true'\n",
                "      - 'priority = 2'\n",
                "      - 'tags contains sprint'\n",
                "      - 'estimate >= 3'\n",
            ),
        )
        .expect("base file should be written");

        let paths = VaultPaths::new(&vault_root);
        let plan =
            plan_base_note_create(&paths, "release.base", 0).expect("create plan should succeed");

        assert_eq!(plan.folder, None);
        assert_eq!(
            plan.properties,
            BTreeMap::from([
                ("priority".to_string(), json!(2)),
                ("reviewed".to_string(), json!(true)),
            ])
        );
    }

    #[derive(Clone)]
    struct CapturingSource {
        requests: Arc<Mutex<Vec<BasesSourceRequest>>>,
        rows: Vec<NoteRecord>,
    }

    impl BasesSource for CapturingSource {
        fn rows(
            &self,
            _paths: &VaultPaths,
            request: &BasesSourceRequest,
        ) -> Result<Vec<NoteRecord>, BasesError> {
            self.requests
                .lock()
                .expect("requests lock should succeed")
                .push(request.clone());
            Ok(self.rows.clone())
        }
    }

    fn source_note(path: &str, properties: Value) -> NoteRecord {
        let file_name = Path::new(path)
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or(path)
            .to_string();
        let file_ext = Path::new(path)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_string();

        NoteRecord {
            document_id: format!("doc-{file_name}"),
            document_path: path.to_string(),
            file_name,
            file_ext,
            file_mtime: 0,
            file_ctime: 0,
            file_size: 0,
            properties,
            tags: vec![],
            links: vec![],
            starred: false,
            inlinks: vec![],
            aliases: vec![],
            frontmatter: Value::Null,
            periodic_type: None,
            periodic_date: None,
            list_items: vec![],
            tasks: vec![],
            raw_inline_expressions: vec![],
            inline_expressions: vec![],
            property_order: Vec::new(),
        }
    }

    #[test]
    fn custom_sources_receive_config_and_use_shared_formula_sort_pipeline() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should be created");
        fs::write(
            vault_root.join("custom.base"),
            concat!(
                "source:\n",
                "  type: tasknotes\n",
                "  config:\n",
                "    type: tasknotesTaskList\n",
                "    includeArchived: false\n",
                "views:\n",
                "  - name: Custom\n",
                "    type: table\n",
                "    filters:\n",
                "      - 'status = \"open\"'\n",
                "    order:\n",
                "      - title\n",
                "      - urgency_score\n",
                "    sort:\n",
                "      by: urgency_score\n",
                "      desc: true\n",
                "    groupBy:\n",
                "      property: status\n",
                "    formulas:\n",
                "      urgency_score: priority * 2\n",
            ),
        )
        .expect("base file should be written");

        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut evaluator = BasesEvaluator::new();
        evaluator.register_source(
            "tasknotes",
            CapturingSource {
                requests: Arc::clone(&requests),
                rows: vec![
                    source_note(
                        "Tasks/Beta.md",
                        serde_json::json!({
                            "title": "Beta",
                            "status": "open",
                            "priority": 3
                        }),
                    ),
                    source_note(
                        "Tasks/Alpha.md",
                        serde_json::json!({
                            "title": "Alpha",
                            "status": "open",
                            "priority": 5
                        }),
                    ),
                ],
            },
        );

        let paths = VaultPaths::new(&vault_root);
        let report = evaluator
            .evaluate_file(&paths, "custom.base")
            .expect("custom base should evaluate");

        let requests = requests.lock().expect("requests lock should succeed");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].filters, vec!["status = \"open\"".to_string()]);
        assert_eq!(
            requests[0].config,
            Some(serde_json::json!({
                "type": "tasknotesTaskList",
                "includeArchived": false
            }))
        );

        assert!(report.diagnostics.is_empty());
        assert_eq!(report.views.len(), 1);
        assert_eq!(report.views[0].rows.len(), 2);
        assert_eq!(report.views[0].rows[0].document_path, "Tasks/Alpha.md");
        assert_eq!(
            report.views[0].rows[0]
                .formulas
                .get("urgency_score")
                .and_then(Value::as_i64),
            Some(10)
        );
        assert_eq!(
            report.views[0].rows[0].cells.get("title"),
            Some(&Value::String("Alpha".to_string()))
        );
        assert_eq!(
            report.views[0].group_by,
            Some(BasesGroupBy {
                property: "status".to_string(),
                display_name: "status".to_string(),
                descending: false,
            })
        );
    }

    #[test]
    fn tasknotes_source_filters_archived_notes_and_exposes_builtin_formulas() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("tasknotes", &vault_root);
        fs::create_dir_all(vault_root.join("TaskNotes/Views"))
            .expect("tasknotes views dir should be created");
        fs::write(
            vault_root.join("TaskNotes/Views/tasks-default.base"),
            concat!(
                "source:\n",
                "  type: tasknotes\n",
                "  config:\n",
                "    type: tasknotesTaskList\n",
                "    includeArchived: false\n",
                "views:\n",
                "  - name: Tasks\n",
                "    type: tasknotesTaskList\n",
                "    order:\n",
                "      - file.name\n",
                "      - priorityWeight\n",
                "      - efficiencyRatio\n",
                "      - urgencyScore\n",
                "    sort:\n",
                "      - column: file.name\n",
                "        direction: ASC\n",
            ),
        )
        .expect("tasknotes base file should be written");

        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = evaluate_base_file(&paths, "TaskNotes/Views/tasks-default.base")
            .expect("tasknotes base eval should succeed");

        assert!(report.diagnostics.is_empty());
        assert_eq!(report.views.len(), 1);
        assert_eq!(report.views[0].view_type, "tasknotesTaskList");
        assert_eq!(
            report.views[0]
                .rows
                .iter()
                .map(|row| row.document_path.as_str())
                .collect::<Vec<_>>(),
            vec![
                "TaskNotes/Tasks/Prep Outline.md",
                "TaskNotes/Tasks/Write Docs.md",
            ]
        );

        let write_docs = report.views[0]
            .rows
            .iter()
            .find(|row| row.file_name == "Write Docs")
            .expect("write docs row should exist");
        assert_eq!(
            write_docs
                .cells
                .get("priorityWeight")
                .and_then(Value::as_i64),
            Some(3)
        );
        assert_eq!(
            write_docs
                .cells
                .get("efficiencyRatio")
                .and_then(Value::as_i64),
            Some(67)
        );
        assert!(write_docs
            .cells
            .get("urgencyScore")
            .is_some_and(|value| !value.is_null()));
    }

    #[test]
    fn unsupported_custom_source_reports_diagnostic() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault root should be created");
        fs::write(
            vault_root.join("unsupported.base"),
            "source:\n  type: missing\nviews:\n  - type: table\n",
        )
        .expect("base file should be written");

        let report = evaluate_base_file(&VaultPaths::new(&vault_root), "unsupported.base")
            .expect("base eval should succeed");

        assert!(report.views.is_empty());
        assert!(report.diagnostics.iter().any(|diagnostic| diagnostic
            .message
            .contains("unsupported base source type `missing`")));
    }

    #[test]
    fn bases_view_add_creates_new_view() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("bases", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let spec = BaseViewSpec {
            name: Some("Sprint".to_string()),
            view_type: "table".to_string(),
            filters: vec!["status = backlog".to_string()],
            ..Default::default()
        };
        let report =
            bases_view_add(&paths, "release.base", spec, false).expect("view add should succeed");

        // The new view is evaluated
        assert!(report
            .eval
            .views
            .iter()
            .any(|v| v.name.as_deref() == Some("Sprint")));

        // The file on disk was written
        let on_disk =
            fs::read_to_string(vault_root.join("release.base")).expect("file should be readable");
        assert!(on_disk.contains("Sprint"));
    }

    #[test]
    fn bases_view_delete_removes_named_view() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("bases", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let report = bases_view_delete(&paths, "release.base", "Board", false)
            .expect("view delete should succeed");

        let on_disk =
            fs::read_to_string(vault_root.join("release.base")).expect("file should be readable");
        assert!(
            !on_disk.contains("Board"),
            "Board view should be removed from the file"
        );
        // Release Table view should still be in the eval (it's valid table type)
        assert!(
            report
                .eval
                .views
                .iter()
                .any(|v| v.name.as_deref() == Some("Release Table")),
            "Release Table should still exist"
        );
    }

    #[test]
    fn bases_view_rename_changes_view_name() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("bases", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let report = bases_view_rename(&paths, "release.base", "Release Table", "New Name", false)
            .expect("view rename should succeed");

        let on_disk =
            fs::read_to_string(vault_root.join("release.base")).expect("file should be readable");
        assert!(
            on_disk.contains("New Name"),
            "new name should appear in file"
        );
        assert!(
            !on_disk.contains("Release Table"),
            "old name should be gone"
        );
        assert!(
            report
                .eval
                .views
                .iter()
                .any(|v| v.name.as_deref() == Some("New Name")),
            "renamed view should appear in eval"
        );
    }

    #[test]
    fn bases_view_edit_patches_view_filters() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("bases", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let patch = BaseViewPatch {
            add_filters: vec!["reviewed = true".to_string()],
            ..Default::default()
        };
        let _report = bases_view_edit(&paths, "release.base", "Release Table", patch, false)
            .expect("view edit should succeed");

        let on_disk =
            fs::read_to_string(vault_root.join("release.base")).expect("file should be readable");
        assert!(
            on_disk.contains("reviewed = true"),
            "added filter should appear in file"
        );
    }
}
