use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::{Display, Formatter};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::cache::CacheDatabase;
use crate::config::{load_vault_config, VaultConfig};
use crate::expression::ast::Expr;
use crate::expression::eval::{
    compare_values, evaluate, is_truthy, parse_wikilink_target,
    resolve_note_reference as resolve_lookup_note_reference, value_to_display, EvalContext,
    LinkTargets,
};
use crate::expression::value::DataviewTimeZone;
use crate::file_metadata::FileMetadataResolver;
use crate::paths::VaultPaths;
use crate::permissions::{PermissionFilter, PermissionGuard};
use crate::predicate::{Decision, Dialect, Predicate, RecordValues};
use crate::properties::{
    load_note_index_with_filter, NoteIndexReadScope, NoteRecord, PropertyError,
};
use crate::resolve_note_reference as resolve_vault_note_reference;
use crate::source::SourceExpr;

use super::ast::{DqlDataCommand, DqlLinkTarget, DqlNamedExpr, DqlProjection, DqlQuery};
use super::compile::{compile_dql, CompiledDqlCommand, CompiledDqlSourceExpr, CompiledWhereClause};
use super::{parse_dql, DqlDiagnostic};
use crate::expression::eval::{canonical_file_field_name, normalize_field_name};
use crate::note_lookup::{IndexedNoteLookup, NoteLookup};
use std::borrow::Cow;

#[derive(Debug)]
pub enum DqlEvalError {
    Parse(String),
    Property(PropertyError),
    Message(String),
}

impl Display for DqlEvalError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(error) | Self::Message(error) => f.write_str(error),
            Self::Property(error) => Display::fmt(error, f),
        }
    }
}

impl std::error::Error for DqlEvalError {}

impl From<PropertyError> for DqlEvalError {
    fn from(error: PropertyError) -> Self {
        Self::Property(error)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DqlQueryResult {
    pub query_type: super::DqlQueryType,
    pub columns: Vec<String>,
    pub rows: Vec<Value>,
    pub result_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<DqlDiagnostic>,
    /// The note plan, when explaining (QRY.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<crate::plan::QueryPlanExplain>,
    /// For grouped results, the column that holds the group keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_column: Option<String>,
}

/// A TASK result laid out as Dataview's task view shows it: grouped by
/// each GROUP BY key in turn, and otherwise one list of tasks in which a
/// task shows only under its parent when that parent is listed too.
#[derive(Debug, Clone, PartialEq)]
pub enum DqlTaskLayout<'a> {
    Tasks(Vec<&'a Value>),
    Groups(Vec<(&'a Value, DqlTaskLayout<'a>)>),
}

impl DqlQueryResult {
    /// The rows of a TASK result as Dataview's task view lays them out.
    #[must_use]
    pub fn task_layout(&self) -> DqlTaskLayout<'_> {
        task_layout(self.rows.iter().collect())
    }

    /// How many tasks a TASK result lists, counting the tasks inside
    /// groups rather than the groups, as Dataview's `Groupings.count` does.
    #[must_use]
    pub fn task_count(&self) -> usize {
        fn count(rows: &[Value]) -> usize {
            let grouped = !rows.is_empty() && rows.iter().all(is_task_group);
            if grouped {
                rows.iter()
                    .filter_map(|group| group["rows"].as_array())
                    .map(|members| count(members))
                    .sum()
            } else {
                rows.len()
            }
        }
        count(&self.rows)
    }
}

fn is_task_group(row: &Value) -> bool {
    row.get("key").is_some() && row.get("rows").is_some_and(Value::is_array)
}

/// A task's place as Dataview identifies list items: its path and a line.
fn task_list_id(task: &Value, line: Option<i64>) -> Option<(String, i64)> {
    Some((task.get("path")?.as_str()?.to_string(), line?))
}

fn collect_task_list_ids(task: &Value, ids: &mut HashSet<(String, i64)>) {
    if let Some(id) = task_list_id(task, task.get("line").and_then(Value::as_i64)) {
        ids.insert(id);
    }
    for child in task
        .get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        collect_task_list_ids(child, ids);
    }
}

fn task_layout(rows: Vec<&Value>) -> DqlTaskLayout<'_> {
    if !rows.is_empty() && rows.iter().all(|row| is_task_group(row)) {
        return DqlTaskLayout::Groups(
            rows.into_iter()
                .map(|group| {
                    let members = group["rows"]
                        .as_array()
                        .map_or_else(Vec::new, |rows| rows.iter().collect());
                    (&group["key"], task_layout(members))
                })
                .collect(),
        );
    }
    // Dataview's nestItems: every listed task and its descendants, then the
    // tasks whose parent is not among them.
    let mut ids = HashSet::new();
    for task in &rows {
        collect_task_list_ids(task, &mut ids);
    }
    DqlTaskLayout::Tasks(
        rows.into_iter()
            .filter(|task| {
                task_list_id(task, task.get("parent").and_then(Value::as_i64))
                    .is_none_or(|parent| !ids.contains(&parent))
            })
            .collect(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DataviewBlockRecord {
    pub file: String,
    pub language: String,
    pub block_index: usize,
    pub line_number: i64,
    pub source: String,
}

#[derive(Debug, Default)]
struct DqlDiagnosticCollector {
    messages: BTreeSet<String>,
}

impl DqlDiagnosticCollector {
    fn push(&mut self, message: impl Into<String>) {
        self.messages.insert(message.into());
    }

    fn into_vec(self) -> Vec<DqlDiagnostic> {
        self.messages
            .into_iter()
            .map(|message| DqlDiagnostic { message })
            .collect()
    }
}

fn is_unsupported_dql_feature(error: &str) -> bool {
    error.starts_with("unknown function `")
        || error.starts_with("unknown method `")
        || error.starts_with("unknown file method `")
}

fn recover_unsupported_feature<T>(
    diagnostics: &mut DqlDiagnosticCollector,
    error: &str,
    diagnostic_message: impl FnOnce(&str) -> String,
    error_message: impl FnOnce(&str) -> String,
    fallback: T,
) -> Result<T, DqlEvalError> {
    if is_unsupported_dql_feature(error) {
        diagnostics.push(diagnostic_message(error));
        Ok(fallback)
    } else {
        Err(DqlEvalError::Message(error_message(error)))
    }
}

pub fn evaluate_dql(
    paths: &VaultPaths,
    source: &str,
    current_file: Option<&str>,
) -> Result<DqlQueryResult, DqlEvalError> {
    evaluate_dql_with_filter(paths, source, current_file, None)
}

pub fn evaluate_dql_with_filter(
    paths: &VaultPaths,
    source: &str,
    current_file: Option<&str>,
    filter: Option<&PermissionFilter>,
) -> Result<DqlQueryResult, DqlEvalError> {
    let query = parse_dql(source).map_err(DqlEvalError::Parse)?;
    evaluate_parsed_dql_with_filter(paths, &query, current_file, filter)
}

#[allow(clippy::too_many_lines)]
pub fn evaluate_parsed_dql(
    paths: &VaultPaths,
    query: &DqlQuery,
    current_file: Option<&str>,
) -> Result<DqlQueryResult, DqlEvalError> {
    evaluate_parsed_dql_with_filter(paths, query, current_file, None)
}

#[allow(clippy::too_many_lines)]
pub fn evaluate_parsed_dql_with_filter(
    paths: &VaultPaths,
    query: &DqlQuery,
    current_file: Option<&str>,
    filter: Option<&PermissionFilter>,
) -> Result<DqlQueryResult, DqlEvalError> {
    let config = load_vault_config(paths).config;
    let note_lookup = load_note_index_with_filter(paths, filter)?;
    evaluate_parsed_dql_with_note_index_and_config(
        paths,
        query,
        current_file,
        filter,
        &config,
        &DqlNotes::Authorized(&note_lookup),
    )
}

/// Evaluate DQL inside the caller's complete read authority. Path/tag grants
/// and policy decisions select one note universe before hydration, so rows,
/// `file.inlinks`, and linked-note lookups never include hidden notes. Policy
/// failures are errors, not empty results.
pub fn evaluate_dql_with_guard(
    paths: &VaultPaths,
    source: &str,
    current_file: Option<&str>,
    guard: &dyn PermissionGuard,
) -> Result<DqlQueryResult, DqlEvalError> {
    evaluate_dql_with_guard_and_plan(paths, source, current_file, guard, false)
}

/// [`evaluate_dql_with_guard`], reporting the note plan in
/// [`DqlQueryResult::plan`] when `explain` is set (QRY.5).
pub fn evaluate_dql_with_guard_and_plan(
    paths: &VaultPaths,
    source: &str,
    current_file: Option<&str>,
    guard: &dyn PermissionGuard,
    explain: bool,
) -> Result<DqlQueryResult, DqlEvalError> {
    evaluate_dql_in(
        &crate::note_store::DirectNoteStore::new(paths),
        paths,
        source,
        current_file,
        guard,
        explain,
    )
}

/// [`evaluate_dql_with_guard_and_plan`] reading notes from `store` (QRY.6).
pub fn evaluate_dql_in(
    store: &dyn crate::note_store::NoteStore,
    paths: &VaultPaths,
    source: &str,
    current_file: Option<&str>,
    guard: &dyn PermissionGuard,
    explain: bool,
) -> Result<DqlQueryResult, DqlEvalError> {
    let config = load_vault_config(paths).config;
    let query = parse_dql(source).map_err(DqlEvalError::Parse)?;
    let filter = guard.read_filter();
    // Identity facts only (QRY.4): candidates load their stored fields, the
    // rows a leading `WHERE` keeps and `this` hydrate, and other notes load
    // only when an expression reads or dereferences them.
    let lookup = store.lookup(NoteIndexReadScope::Guard(guard), None)?;
    let planned = select_candidate_rows(paths, &query, current_file, &lookup)?;
    let result = evaluate_parsed_dql_with_note_index_and_config(
        paths,
        &query,
        current_file,
        Some(&filter),
        &config,
        &DqlNotes::Indexed {
            lookup: &lookup,
            hydrated: planned.rows_hydrated,
            rows: planned.rows,
        },
    );
    if let Some(error) = lookup.take_error() {
        return Err(error.into());
    }
    let mut result = result?;
    if explain {
        result.plan = Some(planned.explain);
    }
    Ok(result)
}

/// The page rows of `query` as a [`crate::plan::NotePlan`]: its `FROM`
/// source (every readable document without `FROM`), a leading `WHERE`
/// decided on stored fields, and hydration of the remaining rows and
/// `this`. With several `FROM` clauses evaluation reports the error.
#[allow(clippy::too_many_lines)]
fn select_candidate_rows(
    paths: &VaultPaths,
    query: &DqlQuery,
    current_file: Option<&str>,
    lookup: &IndexedNoteLookup<'_>,
) -> Result<crate::plan::PlannedRows, DqlEvalError> {
    let compiled = compile_dql(query);
    let mut sources = compiled
        .commands
        .iter()
        .filter_map(|command| match command {
            CompiledDqlCommand::From(source) => Some(source),
            _ => None,
        });
    let (source, None) = (sources.next(), sources.next()) else {
        return Ok(crate::plan::PlannedRows {
            rows: Vec::new(),
            undecided: HashSet::new(),
            rows_hydrated: true,
            explain: crate::plan::QueryPlanExplain {
                frontend: "dql".to_string(),
                candidate_path: "none: several FROM clauses".to_string(),
                candidates: 0,
                decided_matches: 0,
                decided_out: 0,
                residual: 0,
                stored: 0,
                hydrated: 0,
                stages: Vec::new(),
            },
        });
    };
    let source = source
        .map(|source| resolve_source(source, current_file, lookup))
        .transpose()?;
    let shape = top_shape(query, &compiled);
    let predicate = match leading_page_where(query.query_type, &compiled) {
        Some(where_clause) => {
            let this = current_file.and_then(|path| lookup.note_at(path));
            where_predicate_with_this(where_clause, this).into_owned()
        }
        // Without a WHERE every row matches.
        None if shape.is_some_and(|(has_where, _, _)| !has_where) => Predicate::All(Vec::new()),
        None => Predicate::Unknown,
    };
    let sort_keys = shape.and_then(|(_, keys, _)| keys);
    let time_zone = sort_keys.map(|_| {
        DataviewTimeZone::parse(load_vault_config(paths).config.dataview.timezone.as_deref())
    });
    // Keys of one plain kind besides nulls: the Dataview comparison is then
    // a total order, so sorting a subset agrees with sorting everything.
    let planner_links = Rc::<LinkTargets>::default();
    let ordering = crate::plan::KeyedOrdering::new(
        |record: &Arc<NoteRecord>| {
            let row = ExecutionRow::page(record);
            let value = row
                .evaluate_with_source(
                    &sort_keys?[0].expr,
                    lookup,
                    DqlEnv {
                        time_zone: time_zone?,
                        functions: None,
                        link_targets: &planner_links,
                        this_note: None,
                    },
                    None,
                )
                .ok()?;
            let class = sort_key_class(&value)?;
            Some((value, class))
        },
        |left: &Value, right: &Value| {
            sort_keys.map_or(Ordering::Equal, |keys| {
                compare_sort_key_lists(
                    std::slice::from_ref(left),
                    std::slice::from_ref(right),
                    keys,
                )
            })
        },
    );
    let order_key = sort_keys.map(|keys| {
        format!(
            "dql:{:?}:{:?}:{:?}",
            keys[0].expr,
            keys[0].direction,
            config_time_zone_key(time_zone)
        )
    });
    let top = shape.map(|(_, _, limit)| crate::plan::PlanTop {
        take: limit,
        order: order_key.map(|key| crate::plan::PlanOrder {
            key,
            ordering: &ordering,
        }),
    });
    let plan = crate::plan::NotePlan {
        frontend: "dql",
        markdown_only: source.is_some(),
        source,
        predicate,
        hydration: if reads_row_file_objects(query) {
            crate::plan::Hydration::Rows
        } else {
            crate::plan::Hydration::Stored
        },
        also_hydrate: current_file.map(ToString::to_string).into_iter().collect(),
        top,
    };
    Ok(crate::plan::execute_note_plan(paths, lookup, &plan)?)
}

/// `[FROM] [WHERE] [SORT key] LIMIT n` keeps its first n rows in sort
/// order; with the WHERE decided for every row and one sort key read from
/// the row alone, the plan may return just those rows. The shape: whether
/// there is a `WHERE`, the sort keys, and the limit.
fn top_shape<'q>(
    query: &DqlQuery,
    compiled: &'q super::compile::CompiledDqlQuery,
) -> Option<(bool, Option<&'q Vec<super::DqlSortKey>>, usize)> {
    if !matches!(
        query.query_type,
        super::DqlQueryType::Table | super::DqlQueryType::List
    ) {
        return None;
    }
    let data_commands = compiled
        .commands
        .iter()
        .filter(|command| !matches!(command, CompiledDqlCommand::From(_)))
        .collect::<Vec<_>>();
    let shape = match data_commands.as_slice() {
        [CompiledDqlCommand::Where(_), CompiledDqlCommand::Sort(keys), CompiledDqlCommand::Limit(limit)] => {
            (true, Some(keys), *limit)
        }
        [CompiledDqlCommand::Sort(keys), CompiledDqlCommand::Limit(limit)] => {
            (false, Some(keys), *limit)
        }
        [CompiledDqlCommand::Where(_), CompiledDqlCommand::Limit(limit)] => (true, None, *limit),
        [CompiledDqlCommand::Limit(limit)] => (false, None, *limit),
        _ => return None,
    };
    let plain_key = shape
        .1
        .is_none_or(|keys| matches!(keys.as_slice(), [key] if stored_sort_key(&key.expr)));
    plain_key.then_some(shape)
}

/// Whether a sort key reads only the row's stored fields: a property, or a
/// file field held on the stored record.
fn stored_sort_key(expr: &Expr) -> bool {
    match expr {
        Expr::Identifier(name) => normalize_field_name(name) != "this",
        Expr::FieldAccess(object, field) => {
            matches!(object.as_ref(), Expr::Identifier(name) if normalize_field_name(name) == "file")
                && matches!(
                    canonical_file_field_name(field).as_str(),
                    "path"
                        | "name"
                        | "basename"
                        | "ext"
                        | "folder"
                        | "size"
                        | "mtime"
                        | "ctime"
                        | "mday"
                        | "cday"
                )
        }
        _ => false,
    }
}

/// A sort key's class for [`crate::plan::KeyedOrdering`]: its comparison
/// kind, so an order exists only over nulls and one kind, where the
/// Dataview comparison is a total order. Mixed kinds compare through display
/// text, which is not transitive, so no order (not even a full sort) can
/// be reproduced from a subset.
fn sort_key_class(value: &Value) -> Option<u8> {
    crate::expression::eval::comparison_kind(value)
}

/// The cache-key spelling of a time zone.
fn config_time_zone_key(time_zone: Option<DataviewTimeZone>) -> String {
    time_zone.map_or_else(String::new, |time_zone| format!("{time_zone:?}"))
}

/// Whether evaluating `query` may read a page row's hydrated file-object
/// fields; when not, rows load their stored fields only. Task queries
/// always do. `this` and notes reached through links hydrate on demand
/// through the lookup, so only the row's own file object (`file`,
/// `row.file`, `rows.file`, or any other base that could be a row) and
/// whole rows count. Anything not recognized as stored counts.
fn reads_row_file_objects(query: &DqlQuery) -> bool {
    if query.query_type == super::DqlQueryType::Task {
        return true;
    }
    let commands = query.commands.iter().flat_map(|command| match command {
        DqlDataCommand::Where(expr) => vec![expr],
        DqlDataCommand::Sort(keys) => keys.iter().map(|key| &key.expr).collect(),
        DqlDataCommand::GroupBy(named) | DqlDataCommand::Flatten(named) => vec![&named.expr],
        DqlDataCommand::From(_) | DqlDataCommand::Limit(_) => Vec::new(),
    });
    query
        .table_columns
        .iter()
        .map(|column| &column.expr)
        .chain(&query.list_expression)
        .chain(&query.calendar_expression)
        .chain(commands)
        .any(|expr| {
            crate::expression::analysis::reads_row_file_fields(
                expr,
                crate::expression::analysis::RowBindings {
                    whole_rows: &["row", "rows"],
                    this_is_row: false,
                },
            )
        })
}

/// The predicate of a `WHERE` that sees the page rows exactly as `FROM`
/// produced them: the first data command, in a page (non-task) query.
fn leading_page_where(
    query_type: super::DqlQueryType,
    compiled: &super::compile::CompiledDqlQuery,
) -> Option<&CompiledWhereClause> {
    if query_type == super::DqlQueryType::Task {
        return None;
    }
    match compiled
        .commands
        .iter()
        .find(|command| !matches!(command, CompiledDqlCommand::From(_)))?
    {
        CompiledDqlCommand::Where(where_clause) => Some(where_clause),
        _ => None,
    }
}

/// `where_clause`'s predicate with `this` bound to what the evaluator reads
/// for it: the file path, name, and extension of the note containing the
/// query, or null when there is none. Conditions comparing rows with
/// `this`, such as `file.name != this.file.name`, then lower too; the
/// original expression is still what undecided rows evaluate.
fn where_predicate_with_this<'a>(
    where_clause: &'a CompiledWhereClause,
    this: Option<&NoteRecord>,
) -> Cow<'a, Predicate> {
    if !mentions_this(&where_clause.expr) {
        return Cow::Borrowed(&where_clause.predicate);
    }
    Cow::Owned(Predicate::lower_dataview(&bind_this(
        &where_clause.expr,
        this,
    )))
}

fn is_this(expr: &Expr) -> bool {
    matches!(expr, Expr::Identifier(name) if normalize_field_name(name) == "this")
}

fn mentions_this(expr: &Expr) -> bool {
    let mut found = false;
    let _ = map_expr(expr, &mut |expr| {
        found |= is_this(expr);
        None
    });
    found
}

fn bind_this(expr: &Expr, this: Option<&NoteRecord>) -> Expr {
    map_expr(expr, &mut |expr| {
        let Expr::FieldAccess(base, field) = expr else {
            return is_this(expr)
                .then_some(this.is_none())
                .and_then(|missing| missing.then_some(Expr::Null));
        };
        match (base.as_ref(), this) {
            // A missing `this` is null, and so is every field of it.
            (base, None) if is_this(base) => Some(Expr::Null),
            (Expr::FieldAccess(inner, file), None)
                if is_this(inner) && normalize_field_name(file) == "file" =>
            {
                Some(Expr::Null)
            }
            (Expr::FieldAccess(inner, file), Some(note))
                if is_this(inner) && normalize_field_name(file) == "file" =>
            {
                match canonical_file_field_name(field).as_str() {
                    "path" => Some(Expr::Str(note.document_path.clone())),
                    "name" | "basename" => Some(Expr::Str(note.file_name.clone())),
                    "ext" => Some(Expr::Str(note.file_ext.clone())),
                    _ => None,
                }
            }
            _ => None,
        }
    })
}

/// Rebuild `expr`, replacing each subexpression for which `replace` returns
/// a value; lambda bodies are kept as written, since they bind names.
fn map_expr(expr: &Expr, replace: &mut impl FnMut(&Expr) -> Option<Expr>) -> Expr {
    if let Some(replacement) = replace(expr) {
        return replacement;
    }
    let mut map = |expr: &Expr| Box::new(map_expr(expr, replace));
    match expr {
        Expr::Array(items) => Expr::Array(items.iter().map(|item| *map(item)).collect()),
        Expr::Object(fields) => Expr::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), *map(value)))
                .collect(),
        ),
        Expr::FieldAccess(base, field) => Expr::FieldAccess(map(base), field.clone()),
        Expr::IndexAccess(base, index) => Expr::IndexAccess(map(base), map(index)),
        Expr::BinaryOp(left, operator, right) => Expr::BinaryOp(map(left), *operator, map(right)),
        Expr::UnaryOp(operator, operand) => Expr::UnaryOp(*operator, map(operand)),
        Expr::FunctionCall(name, args) => {
            Expr::FunctionCall(name.clone(), args.iter().map(|arg| *map(arg)).collect())
        }
        Expr::MethodCall(base, method, args) => Expr::MethodCall(
            map(base),
            method.clone(),
            args.iter().map(|arg| *map(arg)).collect(),
        ),
        Expr::Lambda(..)
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number(_)
        | Expr::Str(_)
        | Expr::Regex { .. }
        | Expr::Identifier(_)
        | Expr::FormulaRef(_) => expr.clone(),
    }
}

pub(crate) fn evaluate_dql_with_note_index_and_config(
    paths: &VaultPaths,
    source: &str,
    current_file: Option<&str>,
    filter: Option<&PermissionFilter>,
    config: &VaultConfig,
    note_lookup: &HashMap<String, NoteRecord>,
) -> Result<DqlQueryResult, DqlEvalError> {
    let query = parse_dql(source).map_err(DqlEvalError::Parse)?;
    evaluate_parsed_dql_with_note_index_and_config(
        paths,
        &query,
        current_file,
        filter,
        config,
        &DqlNotes::Unchecked(note_lookup),
    )
}

/// The notes a DQL evaluation reads.
pub(crate) enum DqlNotes<'a> {
    /// A note map loaded through the query's own read scope; not checked
    /// again.
    Authorized(&'a HashMap<String, NoteRecord>),
    /// A caller-supplied map; notes outside the read filter are dropped,
    /// which needs their tags.
    Unchecked(&'a HashMap<String, NoteRecord>),
    /// Identity facts with notes loaded on demand (QRY.4); `rows` are the
    /// page rows in path order, already hydrated.
    Indexed {
        lookup: &'a IndexedNoteLookup<'a>,
        rows: Vec<String>,
        /// Whether `rows` are hydrated, or carry stored fields only.
        hydrated: bool,
    },
}

/// A copy of `note_lookup` without the notes outside `filter`, or `None`
/// when nothing needs removing. Tag-aware, matching the SQL scope; a
/// path-only check would drop notes granted by tag.
fn notes_outside_scope_removed(
    note_lookup: &HashMap<String, NoteRecord>,
    filter: Option<&PermissionFilter>,
) -> Option<HashMap<String, NoteRecord>> {
    let allowed = |note: &NoteRecord| {
        filter.is_none_or(|filter| {
            filter
                .path_permission()
                .is_allowed_with_tags(&note.document_path, &note.tags)
        })
    };
    note_lookup.values().any(|note| !allowed(note)).then(|| {
        note_lookup
            .iter()
            .filter(|(_, note)| allowed(note))
            .map(|(path, note)| (path.clone(), note.clone()))
            .collect()
    })
}

/// What expression evaluation needs besides the row: the Dataview time
/// zone and the `CustomJS` DQL bridge, when the vault maps functions.
#[derive(Clone, Copy)]
pub(crate) struct DqlEnv<'a> {
    time_zone: DataviewTimeZone,
    functions: Option<&'a dyn crate::expression::eval::ExternalFunctions>,
    /// Link targets the query has resolved, shared by its rows.
    link_targets: &'a Rc<LinkTargets>,
    /// The note containing the query: `this`, and where links written in the
    /// query resolve from, in every clause.
    this_note: Option<&'a NoteRecord>,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn evaluate_parsed_dql_with_note_index_and_config(
    paths: &VaultPaths,
    query: &DqlQuery,
    current_file: Option<&str>,
    filter: Option<&PermissionFilter>,
    config: &VaultConfig,
    notes: &DqlNotes<'_>,
) -> Result<DqlQueryResult, DqlEvalError> {
    let bridge = crate::customjs::DqlBridge::new(paths, config, filter);
    let link_targets = Rc::<LinkTargets>::default();
    let env = DqlEnv {
        time_zone: DataviewTimeZone::parse(config.dataview.timezone.as_deref()),
        functions: bridge
            .as_ref()
            .map(|bridge| bridge as &dyn crate::expression::eval::ExternalFunctions),
        link_targets: &link_targets,
        this_note: None,
    };
    let compiled = compile_dql(query);
    let mut diagnostics = DqlDiagnosticCollector::default();
    let filtered_note_lookup = match notes {
        DqlNotes::Unchecked(map) => notes_outside_scope_removed(map, filter),
        _ => None,
    };
    let note_map = match notes {
        DqlNotes::Authorized(map) | DqlNotes::Unchecked(map) => {
            Some(filtered_note_lookup.as_ref().unwrap_or(map))
        }
        DqlNotes::Indexed { .. } => None,
    };
    let plain: &dyn NoteLookup = match (notes, note_map) {
        (DqlNotes::Indexed { lookup, .. }, _) => *lookup,
        (_, Some(map)) => map,
        (_, None) => unreachable!("maps are kept above"),
    };
    // The eager map has no configuration: links written in SilverBullet
    // space folders resolve through an adapter that has.
    let spaced = match notes {
        DqlNotes::Indexed { .. } => None,
        _ => crate::note_lookup::SpaceAwareLookup::wrap(plain, config, paths),
    };
    let lookup: &dyn NoteLookup = spaced
        .as_ref()
        .map_or(plain, |spaced| spaced as &dyn NoteLookup);
    let from_sources = compiled
        .commands
        .iter()
        .filter_map(|command| match command {
            CompiledDqlCommand::From(source) => Some(source),
            _ => None,
        })
        .collect::<Vec<_>>();

    if from_sources.len() > 1 {
        return Err(DqlEvalError::Message(
            "DQL queries may contain at most one FROM clause".to_string(),
        ));
    }

    // Resolve the note that contains the query, used as the `this` reference in expressions.
    // When the query is embedded in a note (e.g. a Dataview code block), `current_file` names
    // that note so `WHERE file.name != this.file.name` can filter it out.
    let (mut rows, source_note) = match (notes, note_map) {
        (
            DqlNotes::Indexed {
                lookup,
                rows,
                hydrated,
            },
            _,
        ) => {
            let notes = rows
                .iter()
                .filter_map(|path| {
                    if *hydrated {
                        lookup.hydrated_arc_at(path)
                    } else {
                        lookup.note_arc_at(path)
                    }
                })
                .collect::<Vec<_>>();
            (
                default_rows(query, &notes),
                current_file.and_then(|path| lookup.hydrated_at(path)),
            )
        }
        (_, Some(map)) => {
            let all_notes = sorted_notes(map);
            let rows = if let Some(source) = from_sources.first() {
                rows_for_source(paths, query, source, current_file, map, &all_notes, filter)?
            } else {
                default_rows(query, &shared_copies(&all_notes))
            };
            (
                rows,
                current_file.and_then(|path| map.values().find(|n| n.document_path == path)),
            )
        }
        (_, None) => unreachable!("maps are kept above"),
    };
    let env = DqlEnv {
        this_note: source_note,
        ..env
    };
    let mut page_rows_are_pristine = query.query_type != super::DqlQueryType::Task;

    for command in &compiled.commands {
        match command {
            CompiledDqlCommand::From(_) => {}
            CompiledDqlCommand::Where(where_clause) => {
                // Page rows still hold exactly their note's properties, so the
                // shared Dataview predicate decides what it can; every other
                // row is evaluated (QRY.1).
                let bound = where_predicate_with_this(where_clause, source_note);
                let predicate = (page_rows_are_pristine && bound.is_useful()).then_some(&*bound);
                rows = apply_where_expression(
                    rows,
                    &where_clause.expr,
                    predicate,
                    lookup,
                    source_note,
                    env,
                    &mut diagnostics,
                )?;
            }
            CompiledDqlCommand::Sort(keys) => {
                let mut decorated = Vec::with_capacity(rows.len());
                for row in rows {
                    let mut values = Vec::with_capacity(keys.len());
                    for key in keys {
                        let value = match row.evaluate_with_source(
                            &key.expr,
                            lookup,
                            env,
                            source_note,
                        ) {
                            Ok(value) => value,
                            Err(error) => recover_unsupported_feature(
                                &mut diagnostics,
                                &error,
                                |error| {
                                    format!(
                                        "unsupported DQL feature in SORT for {}: {error}; using null sort key",
                                        row.note.document_path
                                    )
                                },
                                |error| {
                                    format!(
                                        "failed to evaluate SORT key for {}: {error}",
                                        row.note.document_path
                                    )
                                },
                                Value::Null,
                            )?,
                        };
                        values.push(value);
                    }
                    decorated.push((values, row));
                }

                decorated.sort_by(|left, right| {
                    compare_sort_key_lists(&left.0, &right.0, keys)
                        .then_with(|| left.1.identity().cmp(&right.1.identity()))
                });
                rows = decorated.into_iter().map(|(_, row)| row).collect();
            }
            CompiledDqlCommand::Limit(limit) => rows.truncate(*limit),
            CompiledDqlCommand::GroupBy(named_expr) => {
                rows = apply_group_by(rows, named_expr, lookup, env, &mut diagnostics)?;
                page_rows_are_pristine = false;
            }
            CompiledDqlCommand::Flatten(named_expr) => {
                rows = apply_flatten(rows, named_expr, lookup, env, &mut diagnostics)?;
                page_rows_are_pristine = false;
            }
        }
    }

    let mut result = render_result(
        query,
        &config.dataview.primary_column_name,
        rows,
        lookup,
        env,
        &mut diagnostics,
    )?;
    result.diagnostics = diagnostics.into_vec();
    Ok(result)
}

pub fn load_dataview_blocks(
    paths: &VaultPaths,
    file: &str,
    block: Option<usize>,
) -> Result<Vec<DataviewBlockRecord>, DqlEvalError> {
    let resolved = resolve_vault_note_reference(paths, file)
        .map_err(|error| DqlEvalError::Message(error.to_string()))?;
    let database =
        CacheDatabase::open(paths).map_err(|error| DqlEvalError::Message(error.to_string()))?;
    let connection = database.connection();
    let mut statement = connection
        .prepare(
            "SELECT dataview_blocks.language, dataview_blocks.block_index, \
             dataview_blocks.line_number, dataview_blocks.raw_text
             FROM dataview_blocks
             JOIN documents ON documents.id = dataview_blocks.document_id
             WHERE documents.path = ?1
             ORDER BY dataview_blocks.block_index",
        )
        .map_err(|error| DqlEvalError::Message(error.to_string()))?;
    let rows = statement
        .query_map([resolved.path.as_str()], |row| {
            let block_index = row.get::<_, i64>(1)?;
            Ok(DataviewBlockRecord {
                file: resolved.path.clone(),
                language: row.get(0)?,
                block_index: usize::try_from(block_index).unwrap_or_default(),
                line_number: row.get(2)?,
                source: row.get(3)?,
            })
        })
        .map_err(|error| DqlEvalError::Message(error.to_string()))?;

    let mut blocks = Vec::new();
    for row in rows {
        blocks.push(row.map_err(|error| DqlEvalError::Message(error.to_string()))?);
    }

    if let Some(requested_block) = block {
        return blocks
            .into_iter()
            .find(|candidate| candidate.block_index == requested_block)
            .map(|candidate| vec![candidate])
            .ok_or_else(|| {
                DqlEvalError::Message(format!(
                    "no Dataview block {requested_block} found in {}",
                    resolved.path
                ))
            });
    }

    if blocks.is_empty() {
        return Err(DqlEvalError::Message(format!(
            "no Dataview blocks found in {}",
            resolved.path
        )));
    }

    Ok(blocks)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Page,
    Task,
    Group,
}

#[derive(Debug, Clone)]
struct ExecutionRow {
    /// Shared with the note lookup and every other row of the note.
    note: Arc<NoteRecord>,
    /// The row's fields, always an object; `None` while they are exactly
    /// the note's properties, so page rows copy nothing until a command
    /// changes them.
    fields: Option<Value>,
    /// A task row's fields while unchanged: the note record's task objects
    /// and this task's position among them, shared rather than copied.
    task: Option<(Arc<Vec<Value>>, usize)>,
    ordinal: i64,
    kind: RowKind,
}

impl ExecutionRow {
    fn page(note: &Arc<NoteRecord>) -> Self {
        Self {
            note: Arc::clone(note),
            fields: None,
            task: None,
            ordinal: 0,
            kind: RowKind::Page,
        }
    }

    /// The row of `tasks[index]`, an object.
    fn task(note: &Arc<NoteRecord>, tasks: &Arc<Vec<Value>>, index: usize) -> Self {
        let ordinal = tasks[index]
            .get("line")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        Self {
            note: Arc::clone(note),
            fields: None,
            task: Some((Arc::clone(tasks), index)),
            ordinal,
            kind: RowKind::Task,
        }
    }

    fn group(fields: Map<String, Value>, ordinal: i64) -> Self {
        Self {
            note: Arc::new(synthetic_group_note(&fields)),
            fields: Some(Value::Object(fields)),
            task: None,
            ordinal,
            kind: RowKind::Group,
        }
    }

    fn fields(&self) -> &Map<String, Value> {
        self.fields_value()
            .as_object()
            .expect("row fields are an object")
    }

    /// [`Self::fields`] as the object value expressions read.
    fn fields_value(&self) -> &Value {
        static EMPTY: std::sync::LazyLock<Value> =
            std::sync::LazyLock::new(|| Value::Object(Map::new()));
        match (&self.fields, &self.task) {
            (Some(fields), _) => fields,
            (None, Some((tasks, index))) => &tasks[*index],
            (None, None) if self.note.properties.is_object() => &self.note.properties,
            (None, None) => &EMPTY,
        }
    }

    fn fields_mut(&mut self) -> &mut Map<String, Value> {
        let note = &self.note;
        let task = &self.task;
        self.fields
            .get_or_insert_with(|| match task {
                Some((tasks, index)) => tasks[*index].clone(),
                None => Value::Object(note.properties.as_object().cloned().unwrap_or_default()),
            })
            .as_object_mut()
            .expect("row fields are an object")
    }

    fn evaluate(
        &self,
        expr: &crate::expression::ast::Expr,
        note_lookup: &dyn NoteLookup,
        env: DqlEnv<'_>,
    ) -> Result<Value, String> {
        self.evaluate_with_source(expr, note_lookup, env, None)
    }

    fn evaluate_with_source(
        &self,
        expr: &crate::expression::ast::Expr,
        note_lookup: &dyn NoteLookup,
        env: DqlEnv<'_>,
        source_note: Option<&NoteRecord>,
    ) -> Result<Value, String> {
        // Expressions read the row's fields as the note's properties.
        let formulas = BTreeMap::new();
        let mut ctx = EvalContext::new(&self.note, &formulas)
            .with_properties(self.fields_value())
            .with_note_lookup(note_lookup)
            .with_time_zone(env.time_zone)
            .with_external_functions(env.functions)
            .with_link_targets(Rc::clone(env.link_targets));
        if let Some(sn) = source_note.or(env.this_note) {
            ctx = ctx.with_this_note(sn);
        } else {
            // No source note (e.g. CLI invocation) — `this` should resolve to null so that
            // `file.name != this.file.name` is vacuously true rather than always false.
            ctx = ctx.with_this_null_when_missing();
        }
        evaluate(expr, &ctx)
    }

    fn identity(&self) -> (&str, i64) {
        (self.note.document_path.as_str(), self.ordinal)
    }

    fn data_object(&self) -> Value {
        let mut object = self.fields().clone();
        if self.kind != RowKind::Group {
            object.insert("file".to_string(), FileMetadataResolver::object(&self.note));
        }
        Value::Object(object)
    }

    fn primary_value(&self) -> Value {
        match self.kind {
            RowKind::Group => self.fields().get("key").cloned().unwrap_or(Value::Null),
            RowKind::Page | RowKind::Task => FileMetadataResolver::field(&self.note, "link"),
        }
    }
}

fn sorted_notes(note_lookup: &HashMap<String, NoteRecord>) -> Vec<&NoteRecord> {
    let mut notes = note_lookup.values().collect::<Vec<_>>();
    notes.sort_by(|left, right| left.document_path.cmp(&right.document_path));
    notes
}

fn default_rows(query: &DqlQuery, notes: &[Arc<NoteRecord>]) -> Vec<ExecutionRow> {
    match query.query_type {
        super::DqlQueryType::Task => notes.iter().flat_map(task_rows_for_note).collect(),
        _ => notes.iter().map(ExecutionRow::page).collect(),
    }
}

fn rows_for_source(
    paths: &VaultPaths,
    query: &DqlQuery,
    source: &CompiledDqlSourceExpr,
    current_file: Option<&str>,
    note_lookup: &HashMap<String, NoteRecord>,
    all_notes: &[&NoteRecord],
    filter: Option<&PermissionFilter>,
) -> Result<Vec<ExecutionRow>, DqlEvalError> {
    let source_paths = source_paths(paths, source, current_file, note_lookup, filter)?;
    // `all_notes` is already sorted by path.
    let notes = all_notes
        .iter()
        .copied()
        .filter(|note| source_paths.contains(note.document_path.as_str()))
        .collect::<Vec<_>>();
    Ok(default_rows(query, &shared_copies(&notes)))
}

/// Rows of an eager note map own copies of their notes.
fn shared_copies(notes: &[&NoteRecord]) -> Vec<Arc<NoteRecord>> {
    notes.iter().map(|note| Arc::new((*note).clone())).collect()
}

/// A note's task rows over the task objects its record keeps.
fn task_rows_for_note(note: &Arc<NoteRecord>) -> Vec<ExecutionRow> {
    let tasks = FileMetadataResolver::tasks(note);
    (0..tasks.len())
        .filter(|index| tasks[*index].is_object())
        .map(|index| ExecutionRow::task(note, &tasks, index))
        .collect()
}

/// Returns true if the expression tree contains a reference to `this` (the Dataview identifier
/// for the note that contains the query).  Used to decide whether to fall back from the fast SQL
/// filter path to the full expression evaluator, which can properly resolve `this.*`.
#[allow(clippy::too_many_arguments)]
fn apply_where_expression(
    rows: Vec<ExecutionRow>,
    expr: &crate::expression::ast::Expr,
    predicate: Option<&Predicate>,
    note_lookup: &dyn NoteLookup,
    source_note: Option<&NoteRecord>,
    env: DqlEnv<'_>,
    diagnostics: &mut DqlDiagnosticCollector,
) -> Result<Vec<ExecutionRow>, DqlEvalError> {
    let mut decorated = Vec::with_capacity(rows.len());

    for row in rows {
        // A decided row is exact: deciding evaluates nothing that could
        // report a diagnostic.
        let decision = predicate.map_or(Decision::Undecided, |predicate| {
            predicate.decide(
                Dialect::Dataview,
                &RecordValues {
                    properties: &row.note.properties,
                    path: &row.note.document_path,
                    name: &row.note.file_name,
                    ext: &row.note.file_ext,
                },
            )
        });
        if decision != Decision::Undecided {
            decorated.push((decision == Decision::Match, row));
            continue;
        }
        let value = match row.evaluate_with_source(expr, note_lookup, env, source_note) {
            Ok(value) => value,
            Err(error) => recover_unsupported_feature(
                diagnostics,
                &error,
                |error| {
                    format!(
                        "unsupported DQL feature in WHERE for {}: {error}; treating the row as non-matching",
                        row.note.document_path
                    )
                },
                |error| {
                    format!(
                        "failed to evaluate WHERE for {}: {error}",
                        row.note.document_path
                    )
                },
                Value::Bool(false),
            )?,
        };
        // As in Dataview, each task matches on its own; a matching task's
        // subtasks still show beneath it through its `children`.
        decorated.push((is_truthy(&value), row));
    }

    Ok(decorated
        .into_iter()
        .filter_map(|(matched, row)| matched.then_some(row))
        .collect())
}

/// The notes a Dataview source string (what follows `FROM`) selects within
/// `note_lookup`, the caller's readable universe, in one query (QRY.2). Used
/// by `DataviewJS` `dv.pages(source)`.
pub(crate) fn select_source_paths(
    paths: &VaultPaths,
    source: &str,
    current_file: Option<&str>,
    note_lookup: &dyn NoteLookup,
    permission_filter: Option<&PermissionFilter>,
) -> Result<HashSet<String>, DqlEvalError> {
    let query = parse_dql(&format!("LIST FROM {source}")).map_err(DqlEvalError::Parse)?;
    let compiled = compile_dql(&query);
    let Some(CompiledDqlCommand::From(source)) = compiled
        .commands
        .iter()
        .find(|command| matches!(command, CompiledDqlCommand::From(_)))
    else {
        return Err(DqlEvalError::Message(
            "expected a Dataview source".to_string(),
        ));
    };
    let mut selected = source_paths(paths, source, current_file, note_lookup, permission_filter)?;
    let readable = note_lookup.paths().collect::<HashSet<_>>();
    selected.retain(|path| readable.contains(path.as_str()));
    Ok(selected)
}

/// The readable notes a `FROM` clause selects, in one query.
fn source_paths(
    paths: &VaultPaths,
    source: &CompiledDqlSourceExpr,
    current_file: Option<&str>,
    note_lookup: &dyn NoteLookup,
    permission_filter: Option<&PermissionFilter>,
) -> Result<HashSet<String>, DqlEvalError> {
    let source = resolve_source(source, current_file, note_lookup)?;
    Ok(crate::plan::source_candidates(
        paths,
        &source,
        true,
        permission_filter,
    )?)
}

/// Resolve DQL's vault-dependent sources: a path names a folder or a file
/// depending on what exists, and link sources name resolved notes.
fn resolve_source(
    source: &CompiledDqlSourceExpr,
    current_file: Option<&str>,
    note_lookup: &dyn NoteLookup,
) -> Result<SourceExpr, DqlEvalError> {
    let resolve = |inner| resolve_source(inner, current_file, note_lookup);
    Ok(match source {
        CompiledDqlSourceExpr::Tag(tag) => SourceExpr::Tag(tag.clone()),
        CompiledDqlSourceExpr::Path(path) => path_source(path, note_lookup),
        CompiledDqlSourceExpr::IncomingLink(target) => SourceExpr::LinksTo(
            resolve_source_target(target, current_file, note_lookup)?
                .document_id
                .clone(),
        ),
        CompiledDqlSourceExpr::OutgoingLink(target) => SourceExpr::LinkedFrom(
            resolve_source_target(target, current_file, note_lookup)?
                .document_id
                .clone(),
        ),
        CompiledDqlSourceExpr::Not(inner) => SourceExpr::Not(Box::new(resolve(inner)?)),
        CompiledDqlSourceExpr::And(left, right) => {
            SourceExpr::And(vec![resolve(left)?, resolve(right)?])
        }
        CompiledDqlSourceExpr::Or(left, right) => {
            SourceExpr::Or(vec![resolve(left)?, resolve(right)?])
        }
    })
}

fn path_source(path: &str, note_lookup: &dyn NoteLookup) -> SourceExpr {
    if Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    {
        return SourceExpr::Path(path.to_string());
    }

    let normalized = path.trim_end_matches('/');
    // As in Dataview, `FROM ""` (or `"/"`) is the whole vault.
    if normalized.is_empty() {
        return SourceExpr::Folder(String::new());
    }
    let folder_prefix = format!("{normalized}/");
    let exact_file = format!("{normalized}.md");
    let folder_exists = note_lookup
        .paths()
        .any(|candidate| candidate.starts_with(&folder_prefix));
    let file_exists = note_lookup
        .paths()
        .any(|candidate| candidate == normalized || candidate == exact_file);

    if (path.contains('/') && file_exists) || !folder_exists {
        SourceExpr::Or(vec![
            SourceExpr::Path(normalized.to_string()),
            SourceExpr::Path(exact_file),
        ])
    } else {
        SourceExpr::Folder(normalized.to_string())
    }
}

fn resolve_source_target<'a>(
    target: &DqlLinkTarget,
    current_file: Option<&str>,
    note_lookup: &'a dyn NoteLookup,
) -> Result<&'a NoteRecord, DqlEvalError> {
    match target {
        DqlLinkTarget::SelfReference => {
            let current_file = current_file.ok_or_else(|| {
                DqlEvalError::Message(
                    "self-referential FROM sources require a current note context".to_string(),
                )
            })?;
            note_lookup.note_at(current_file).ok_or_else(|| {
                DqlEvalError::Message(format!("current note is not indexed: {current_file}"))
            })
        }
        DqlLinkTarget::Wikilink(raw) => {
            let source_path = current_file.unwrap_or_default();
            let target = parse_wikilink_target(raw);
            resolve_lookup_note_reference(note_lookup, source_path, &target).ok_or_else(|| {
                DqlEvalError::Message(format!("could not resolve DQL source target {raw}"))
            })
        }
    }
}

fn compare_sort_key_lists(left: &[Value], right: &[Value], keys: &[super::DqlSortKey]) -> Ordering {
    for (index, key) in keys.iter().enumerate() {
        let ordering = compare_sort_values(&left[index], &right[index]);
        let ordering = match key.direction {
            super::DqlSortDirection::Asc => ordering,
            super::DqlSortDirection::Desc => ordering.reverse(),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

fn compare_sort_values(left: &Value, right: &Value) -> Ordering {
    compare_values(left, right)
        .unwrap_or_else(|| value_to_display(left).cmp(&value_to_display(right)))
}

fn apply_group_by(
    rows: Vec<ExecutionRow>,
    named_expr: &DqlNamedExpr,
    note_lookup: &dyn NoteLookup,
    env: DqlEnv<'_>,
    diagnostics: &mut DqlDiagnosticCollector,
) -> Result<Vec<ExecutionRow>, DqlEvalError> {
    let group_name = named_expr
        .alias
        .clone()
        .unwrap_or_else(|| expression_label(&named_expr.expr));
    let mut decorated = Vec::with_capacity(rows.len());

    for row in rows {
        let source_path = row.note.document_path.clone();
        let key = match row.evaluate(&named_expr.expr, note_lookup, env) {
            Ok(value) => value,
            Err(error) => recover_unsupported_feature(
                diagnostics,
                &error,
                |error| {
                    format!(
                        "unsupported DQL feature in GROUP BY for {}: {error}; grouping under null",
                        row.note.document_path
                    )
                },
                |error| {
                    format!(
                        "failed to evaluate GROUP BY key for {}: {error}",
                        row.note.document_path
                    )
                },
                Value::Null,
            )?,
        };
        // A group's rows come from different notes, so a link resolves now,
        // against the note it was written in: links to one note group
        // together however they are written, as in Dataview.
        decorated.push((
            resolve_projected_links(key, &source_path, note_lookup, env.link_targets),
            row,
        ));
    }

    decorated.sort_by(|left, right| {
        compare_sort_values(&left.0, &right.0)
            .then_with(|| left.1.identity().cmp(&right.1.identity()))
    });

    let mut grouped_rows: Vec<ExecutionRow> = Vec::new();
    let mut group_index = 0_i64;
    for (key, row) in decorated {
        // Expressions over a group read its rows' links resolved from the
        // notes that wrote them, since the group itself has no path.
        let row_data = resolve_projected_links(
            row.data_object(),
            &row.note.document_path,
            note_lookup,
            env.link_targets,
        );
        if let Some(last_group) = grouped_rows.last_mut() {
            let last_key = last_group.fields().get("key").cloned();
            if last_key
                .as_ref()
                .is_some_and(|last_key| group_keys_equal(last_key, &key))
            {
                // Links written differently (`[[a|A]]`, `[[Folder/a]]`) merged:
                // label the group with the note, not one row's display text.
                if last_key.as_ref() != Some(&key) {
                    if let Some(label) = last_key.as_ref().and_then(bare_link) {
                        let fields = last_group.fields_mut();
                        fields.insert("key".to_string(), label.clone());
                        fields.insert(group_name.clone(), label);
                    }
                }
                if let Some(Value::Array(items)) = last_group.fields_mut().get_mut("rows") {
                    items.push(row_data);
                    continue;
                }
            }
        }

        let mut fields = Map::new();
        fields.insert("key".to_string(), key.clone());
        fields.insert(group_name.clone(), key);
        fields.insert("rows".to_string(), Value::Array(vec![row_data]));
        grouped_rows.push(ExecutionRow::group(fields, group_index));
        group_index += 1;
    }

    Ok(grouped_rows)
}

fn apply_flatten(
    rows: Vec<ExecutionRow>,
    named_expr: &DqlNamedExpr,
    note_lookup: &dyn NoteLookup,
    env: DqlEnv<'_>,
    diagnostics: &mut DqlDiagnosticCollector,
) -> Result<Vec<ExecutionRow>, DqlEvalError> {
    let field_name = named_expr
        .alias
        .clone()
        .unwrap_or_else(|| expression_label(&named_expr.expr));
    let mut flattened_rows = Vec::new();

    for row in rows {
        let value = match row.evaluate(&named_expr.expr, note_lookup, env) {
            Ok(value) => value,
            Err(error) => recover_unsupported_feature(
                diagnostics,
                &error,
                |error| {
                    format!(
                        "unsupported DQL feature in FLATTEN for {}: {error}; flattening a single null value",
                        row.note.document_path
                    )
                },
                |error| {
                    format!(
                        "failed to evaluate FLATTEN expression for {}: {error}",
                        row.note.document_path
                    )
                },
                Value::Null,
            )?,
        };

        let datapoints = match value {
            Value::Array(values) => values,
            other => vec![other],
        };

        for datapoint in datapoints {
            let mut flattened = row.clone();
            flattened.fields_mut().insert(field_name.clone(), datapoint);
            flattened_rows.push(flattened);
        }
    }

    Ok(flattened_rows)
}

/// `value`, a link, without display text or embedding.
fn bare_link(value: &Value) -> Option<Value> {
    let mut link = crate::expression::functions::parse_wikilink(value.as_str()?)?;
    link.display = None;
    link.embed = false;
    let target = link.path.clone();
    Some(Value::String(
        crate::expression::functions::render_wikilink(&link, &target),
    ))
}

fn group_keys_equal(left: &Value, right: &Value) -> bool {
    compare_values(left, right) == Some(Ordering::Equal) || left == right
}

pub(crate) fn synthetic_group_note(fields: &Map<String, Value>) -> NoteRecord {
    NoteRecord {
        bindings: Vec::new(),
        relationships: Vec::new(),
        derived: crate::properties::NoteDerived::default(),
        document_id: String::new(),
        document_path: String::new(),
        file_name: String::new(),
        file_ext: "md".to_string(),
        file_mtime: 0,
        file_ctime: 0,
        file_size: 0,
        properties: Value::Object(fields.clone()),
        tags: Vec::new(),
        links: Vec::new(),
        body_links: Vec::new(),
        starred: false,
        inlinks: Vec::new(),
        aliases: Vec::new(),
        frontmatter: Value::Object(Map::new()),
        periodic_type: None,
        periodic_date: None,
        list_items: Vec::new(),
        tasks: Vec::new(),
        raw_inline_expressions: Vec::new(),
        inline_expressions: Vec::new(),
        property_order: Vec::new(),
    }
}

fn render_result(
    query: &DqlQuery,
    primary_column_name: &str,
    rows: Vec<ExecutionRow>,
    note_lookup: &dyn NoteLookup,
    env: DqlEnv<'_>,
    diagnostics: &mut DqlDiagnosticCollector,
) -> Result<DqlQueryResult, DqlEvalError> {
    let group_column = group_column_name(query);
    let first_column_name = group_column.as_deref().unwrap_or(primary_column_name);
    let mut result = match query.query_type {
        super::DqlQueryType::Table => render_table_result(
            query,
            first_column_name,
            rows,
            note_lookup,
            env,
            diagnostics,
        ),
        super::DqlQueryType::List => render_list_result(
            query,
            first_column_name,
            rows,
            note_lookup,
            env,
            diagnostics,
        ),
        super::DqlQueryType::Task => Ok(render_task_result(query, first_column_name, rows)),
        super::DqlQueryType::Calendar => render_calendar_result(
            query,
            first_column_name,
            rows,
            note_lookup,
            env,
            diagnostics,
        ),
    }?;
    result.group_column = group_column;
    Ok(result)
}

/// The name of the column that holds group keys, as Dataview names it: the
/// last `GROUP BY` field's alias or text, unless a later `FLATTEN` of the
/// same name took the grouping back.
fn group_column_name(query: &DqlQuery) -> Option<String> {
    let mut groups = Vec::<String>::new();
    for command in &query.commands {
        match command {
            DqlDataCommand::GroupBy(named) => groups.push(named_expr_label(named)),
            DqlDataCommand::Flatten(named) if groups.last() == Some(&named_expr_label(named)) => {
                groups.pop();
            }
            _ => {}
        }
    }
    groups.pop()
}

fn named_expr_label(named: &DqlNamedExpr) -> String {
    named
        .alias
        .clone()
        .unwrap_or_else(|| expression_label(&named.expr))
}

fn render_table_result(
    query: &DqlQuery,
    primary_column_name: &str,
    rows: Vec<ExecutionRow>,
    note_lookup: &dyn NoteLookup,
    env: DqlEnv<'_>,
    diagnostics: &mut DqlDiagnosticCollector,
) -> Result<DqlQueryResult, DqlEvalError> {
    let mut columns = Vec::new();
    if !query.without_id {
        columns.push(primary_column_name.to_string());
    }
    columns.extend(query.table_columns.iter().map(projection_label));

    let rendered_rows = rows
        .into_iter()
        .map(|row| {
            render_table_row(
                &row,
                query,
                primary_column_name,
                note_lookup,
                env,
                diagnostics,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    Ok(DqlQueryResult {
        query_type: query.query_type,
        result_count: rendered_rows.len(),
        columns,
        rows: rendered_rows,
        diagnostics: Vec::new(),
        plan: None,
        group_column: None,
    })
}

fn render_table_row(
    row: &ExecutionRow,
    query: &DqlQuery,
    primary_column_name: &str,
    note_lookup: &dyn NoteLookup,
    env: DqlEnv<'_>,
    diagnostics: &mut DqlDiagnosticCollector,
) -> Result<Value, DqlEvalError> {
    let mut object = Map::new();
    if !query.without_id {
        object.insert(primary_column_name.to_string(), row.primary_value());
    }

    for projection in &query.table_columns {
        let label = projection_label(projection);
        let value = match row.evaluate(&projection.expr, note_lookup, env) {
            Ok(value) => value,
            Err(error) => recover_unsupported_feature(
                diagnostics,
                &error,
                |error| {
                    format!(
                        "unsupported DQL feature in TABLE column `{label}` for {}: {error}; rendered as null",
                        row.note.document_path
                    )
                },
                |error| {
                    format!(
                        "failed to evaluate TABLE column `{label}` for {}: {error}",
                        row.note.document_path
                    )
                },
                Value::Null,
            )?,
        };
        object.insert(
            label,
            resolve_projected_links(
                value,
                &row.note.document_path,
                note_lookup,
                env.link_targets,
            ),
        );
    }

    Ok(Value::Object(object))
}

/// A projected value with each wikilink pointed at the note it resolves to
/// from `source_path`, as Dataview stores links when it indexes a page: the
/// target's vault path, keeping the subpath, display text, and embedding.
/// Links that resolve to no note stay as written.
fn resolve_projected_links(
    value: Value,
    source_path: &str,
    lookup: &dyn NoteLookup,
    links: &LinkTargets,
) -> Value {
    match value {
        Value::String(text) => {
            Value::String(resolve_link_text(&text, source_path, lookup, links).unwrap_or(text))
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| resolve_projected_links(item, source_path, lookup, links))
                .collect(),
        ),
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, item)| {
                    (
                        key,
                        resolve_projected_links(item, source_path, lookup, links),
                    )
                })
                .collect(),
        ),
        other => other,
    }
}

fn resolve_link_text(
    text: &str,
    source_path: &str,
    lookup: &dyn NoteLookup,
    links: &LinkTargets,
) -> Option<String> {
    let link = crate::expression::functions::parse_wikilink(text)?;
    if link.path.is_empty() {
        return None;
    }
    let target = links.resolve(lookup, source_path, &link.path)?;
    Some(crate::expression::functions::render_wikilink(
        &link, &target,
    ))
}

fn render_list_result(
    query: &DqlQuery,
    primary_column_name: &str,
    rows: Vec<ExecutionRow>,
    note_lookup: &dyn NoteLookup,
    env: DqlEnv<'_>,
    diagnostics: &mut DqlDiagnosticCollector,
) -> Result<DqlQueryResult, DqlEvalError> {
    let mut columns = Vec::new();
    if !query.without_id {
        columns.push(primary_column_name.to_string());
    }
    if query.list_expression.is_some() || query.without_id {
        columns.push("value".to_string());
    }

    let rendered_rows = rows
        .into_iter()
        .map(|row| {
            let mut object = Map::new();
            if !query.without_id {
                object.insert(primary_column_name.to_string(), row.primary_value());
            }
            if let Some(expr) = &query.list_expression {
                let value = match row.evaluate(expr, note_lookup, env) {
                    Ok(value) => value,
                    Err(error) => recover_unsupported_feature(
                        diagnostics,
                        &error,
                        |error| {
                            format!(
                                "unsupported DQL feature in LIST for {}: {error}; rendered as null",
                                row.note.document_path
                            )
                        },
                        |error| {
                            format!(
                                "failed to evaluate LIST expression for {}: {error}",
                                row.note.document_path
                            )
                        },
                        Value::Null,
                    )?,
                };
                object.insert(
                    "value".to_string(),
                    resolve_projected_links(
                        value,
                        &row.note.document_path,
                        note_lookup,
                        env.link_targets,
                    ),
                );
            } else if query.without_id {
                object.insert(
                    "value".to_string(),
                    FileMetadataResolver::field(&row.note, "link"),
                );
            }
            Ok(Value::Object(object))
        })
        .collect::<Result<Vec<_>, DqlEvalError>>()?;

    Ok(DqlQueryResult {
        query_type: query.query_type,
        result_count: rendered_rows.len(),
        columns,
        rows: rendered_rows,
        diagnostics: Vec::new(),
        plan: None,
        group_column: None,
    })
}

fn render_task_result(
    query: &DqlQuery,
    primary_column_name: &str,
    rows: Vec<ExecutionRow>,
) -> DqlQueryResult {
    let mut columns = vec![primary_column_name.to_string()];
    columns.extend(
        [
            "status",
            "text",
            "visual",
            "checked",
            "completed",
            "fullyCompleted",
        ]
        .into_iter()
        .map(ToOwned::to_owned),
    );

    let rendered_rows = rows
        .into_iter()
        .map(|row| {
            let mut object = row.fields().clone();
            object.insert(primary_column_name.to_string(), row.primary_value());
            Value::Object(object)
        })
        .collect::<Vec<_>>();

    DqlQueryResult {
        query_type: query.query_type,
        result_count: rendered_rows.len(),
        columns,
        rows: rendered_rows,
        diagnostics: Vec::new(),
        plan: None,
        group_column: None,
    }
}

fn render_calendar_result(
    query: &DqlQuery,
    primary_column_name: &str,
    rows: Vec<ExecutionRow>,
    note_lookup: &dyn NoteLookup,
    env: DqlEnv<'_>,
    diagnostics: &mut DqlDiagnosticCollector,
) -> Result<DqlQueryResult, DqlEvalError> {
    let expr = query.calendar_expression.as_ref().ok_or_else(|| {
        DqlEvalError::Message("CALENDAR queries require a date expression".to_string())
    })?;
    let mut rendered_rows = Vec::new();

    for row in rows {
        let value = match row.evaluate(expr, note_lookup, env) {
            Ok(value) => value,
            Err(error) => recover_unsupported_feature(
                diagnostics,
                &error,
                |error| {
                    format!(
                        "unsupported DQL feature in CALENDAR for {}: {error}; skipping the row",
                        row.note.document_path
                    )
                },
                |error| {
                    format!(
                        "failed to evaluate CALENDAR expression for {}: {error}",
                        row.note.document_path
                    )
                },
                Value::Null,
            )?,
        };
        if value.is_null() {
            continue;
        }

        let mut object = Map::new();
        object.insert("date".to_string(), value);
        object.insert(primary_column_name.to_string(), row.primary_value());
        rendered_rows.push(Value::Object(object));
    }

    Ok(DqlQueryResult {
        query_type: query.query_type,
        result_count: rendered_rows.len(),
        columns: vec!["date".to_string(), primary_column_name.to_string()],
        rows: rendered_rows,
        diagnostics: Vec::new(),
        plan: None,
        group_column: None,
    })
}

fn projection_label(projection: &DqlProjection) -> String {
    projection
        .alias
        .clone()
        .unwrap_or_else(|| expression_label(&projection.expr))
}

fn expression_label(expr: &crate::expression::ast::Expr) -> String {
    use crate::expression::ast::{BinOp, Expr, UnOp};

    match expr {
        Expr::Identifier(name) | Expr::FunctionCall(name, _) => name.clone(),
        Expr::FieldAccess(receiver, field) => format!("{}.{}", expression_label(receiver), field),
        Expr::IndexAccess(receiver, index) => {
            format!(
                "{}[{}]",
                expression_label(receiver),
                expression_label(index)
            )
        }
        Expr::FormulaRef(name) => format!("${name}"),
        Expr::Str(text) => text.clone(),
        Expr::Number(number) => value_to_display(&Value::from(*number)),
        Expr::Bool(value) => value.to_string(),
        Expr::Null => "null".to_string(),
        Expr::Array(_) | Expr::Object(_) | Expr::Regex { .. } => format!("{expr:?}"),
        Expr::Lambda(_, _) => "lambda".to_string(),
        Expr::MethodCall(receiver, method, _) => {
            format!("{}.{}", expression_label(receiver), method)
        }
        Expr::UnaryOp(UnOp::Not, operand) => format!("!{}", expression_label(operand)),
        Expr::UnaryOp(UnOp::Neg, operand) => format!("-{}", expression_label(operand)),
        Expr::BinaryOp(left, op, right) => {
            format!(
                "{} {} {}",
                expression_label(left),
                match op {
                    BinOp::And => "&&",
                    BinOp::Or => "||",
                    BinOp::Eq => "=",
                    BinOp::Ne => "!=",
                    BinOp::Gt => ">",
                    BinOp::Lt => "<",
                    BinOp::Ge => ">=",
                    BinOp::Le => "<=",
                    BinOp::Add => "+",
                    BinOp::Sub => "-",
                    BinOp::Mul => "*",
                    BinOp::Div => "/",
                    BinOp::Mod => "%",
                },
                expression_label(right)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::tempdir;

    use crate::config::load_vault_config;
    use crate::permissions::{PathPermission, PermissionFilter, ResourceSpecifier};
    use crate::properties::load_note_index;
    use crate::{scan_vault, ScanMode, VaultPaths};

    use super::*;

    #[test]
    fn evaluates_table_queries_against_dataview_fixture() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            r#"TABLE status, priority
FROM "Projects"
WHERE priority >= 1
SORT file.name DESC
LIMIT 1"#,
            None,
        )
        .expect("DQL should evaluate");

        assert_eq!(result.query_type, super::super::DqlQueryType::Table);
        assert_eq!(result.columns, vec!["File", "status", "priority"]);
        assert_eq!(result.result_count, 1);
        assert_eq!(
            result.rows[0]["File"],
            Value::String("[[Projects/Beta]]".to_string())
        );
        assert_eq!(
            result.rows[0]["status"],
            Value::String("backlog".to_string())
        );
        assert_eq!(result.rows[0]["priority"].as_f64(), Some(5.0));
    }

    #[test]
    fn links_in_silverbullet_spaces_resolve_by_silverbullet_rules() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let root = temp_dir.path();
        for (path, text) in [
            (
                ".vulcan/config.toml",
                "[silverbullet]\nspaces = [\"Space\"]\n",
            ),
            ("Space/Notes.md", "---\nstatus: root\n---\n"),
            ("Space/docs/Notes.md", "---\nstatus: near\n---\n"),
            ("Space/docs/Page.md", "---\nup: \"[[Notes]]\"\n---\n"),
            ("Other/Notes.md", "---\nstatus: other\n---\n"),
            ("Other/docs/Notes.md", "---\nstatus: other-near\n---\n"),
            ("Other/docs/Page.md", "---\nup: \"[[Notes]]\"\n---\n"),
        ] {
            let target = root.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, text).unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let column = |folder: &str, expression: &str| {
            let source =
                format!("TABLE {expression} AS v FROM \"{folder}\" WHERE file.name = \"Page\"");
            let result = evaluate_dql(&paths, &source, None).expect("DQL should evaluate");
            result.rows[0]["v"].clone()
        };
        // The exact path from the space root wins in a space; Obsidian's
        // nearest match elsewhere. Comparisons agree with dereferences.
        assert_eq!(
            column("Space/docs", "up.status"),
            Value::String("root".into())
        );
        assert_eq!(
            column("Other/docs", "up.status"),
            Value::String("other-near".into())
        );
        assert_eq!(
            column("Space/docs", "up = [[Space/Notes]]"),
            Value::Bool(true)
        );
    }

    /// Links compare by the note they resolve to, then by subpath, as in
    /// Dataview: `[[obsidian-plugins|Obsidian plugins in Mimir]]` written in
    /// another folder equals `this.file.link`, the folder-qualified form.
    #[test]
    fn link_comparisons_resolve_both_sides_against_the_dataview_links_fixture() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("dataview-links", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let here = "00-09 Management & Meta/obsidian-plugins.md";
        let files = |where_clause: &str| -> Vec<String> {
            let source = format!("LIST FROM \"Tasks\" WHERE {where_clause} SORT file.name");
            let result = evaluate_dql(&paths, &source, Some(here)).expect("DQL should evaluate");
            result
                .rows
                .iter()
                .map(|row| row["File"].as_str().unwrap().to_string())
                .collect()
        };

        // The reported query: an aliased bare link and a folder-qualified
        // link both name this note; a heading link and a link to another
        // note do not.
        assert_eq!(
            files("contains(file.outlinks, this.file.link)"),
            [
                "[[Tasks/Configure Templater]]",
                "[[Tasks/Install Dataview]]"
            ]
        );
        assert_eq!(
            files("file.outlinks.contains(this.file.link)"),
            [
                "[[Tasks/Configure Templater]]",
                "[[Tasks/Install Dataview]]"
            ]
        );
        assert_eq!(
            files("contains(file.outlinks, [[obsidian-plugins]])"),
            [
                "[[Tasks/Configure Templater]]",
                "[[Tasks/Install Dataview]]"
            ]
        );
        // The subpath counts.
        assert_eq!(
            files("contains(file.outlinks, [[00-09 Management & Meta/obsidian-plugins#Setup]])"),
            ["[[Tasks/Review setup]]"]
        );
        assert_eq!(
            files("contains(file.outlinks, [[obsidian-plugins#Elsewhere]])"),
            Vec::<String>::new()
        );
        assert_eq!(
            files("contains(file.outlinks, [[obsidian-themes]])"),
            ["[[Tasks/Unrelated]]"]
        );
        // `=`, `!=`, and `contains` on a property, which the planner must
        // not decide from the link text alone.
        let both = [
            "[[Tasks/Configure Templater]]",
            "[[Tasks/Install Dataview]]",
        ];
        assert_eq!(files("related = this.file.link"), both);
        assert_eq!(files("related = [[obsidian-plugins]]"), both);
        assert_eq!(
            files("contains(related, [[00-09 Management & Meta/obsidian-plugins|x]])"),
            both
        );
        assert_eq!(
            files("related != [[obsidian-plugins#Setup]] AND related"),
            both
        );
        assert_eq!(files("related = [[obsidian-themes]]"), Vec::<String>::new());
        // Plain text still matches as text.
        assert_eq!(
            files("contains(related, \"Mimir\")"),
            ["[[Tasks/Install Dataview]]"]
        );

        // Links to one note form one group, keyed by the resolved link.
        let grouped = evaluate_dql(
            &paths,
            "TABLE length(rows) AS n FROM \"Tasks\" WHERE related GROUP BY related",
            Some(here),
        )
        .expect("DQL should evaluate");
        assert_eq!(grouped.result_count, 1, "{:?}", grouped.rows);
        assert_eq!(
            meta_path(&grouped.rows[0]["related"]),
            "00-09 Management & Meta/obsidian-plugins"
        );
        assert_eq!(grouped.rows[0]["n"], serde_json::json!(2));

        // A link in text mentions the note it names.
        let mentions = evaluate_dql(
            &paths,
            "LIST FROM \"Notes\" WHERE contains(notes, this.file.link)",
            Some(here),
        )
        .expect("DQL should evaluate");
        assert_eq!(mentions.result_count, 1, "{:?}", mentions.rows);
    }

    /// Links resolve from the note that wrote them: the row's own fields from
    /// the row, `this` and links written in the query from the query's note,
    /// a linked note's fields from that note, a group's rows from theirs.
    /// From `Hub/hub.md`, `[[x]]` names `Hub/x`; from `Other/`, `Other/x`.
    #[test]
    fn links_resolve_from_the_note_that_wrote_them() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("dataview-links", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let query = |source: &str| {
            evaluate_dql(&paths, source, Some("Hub/hub.md")).expect("DQL should evaluate")
        };
        let files = |where_clause: &str| -> Vec<String> {
            query(&format!(
                "LIST FROM \"Hub\" OR \"Other\" OR \"Deep\" WHERE {where_clause} SORT file.path"
            ))
            .rows
            .iter()
            .map(|row| row["File"].as_str().unwrap().to_string())
            .collect()
        };

        let names_hub_x = ["[[Deep/A/target]]", "[[Hub/hub]]", "[[Other/row-hubx]]"];
        assert_eq!(files("topic = this.topic"), names_hub_x);
        assert_eq!(files("topic = [[x]]"), names_hub_x);
        assert_eq!(files("contains(list(this.topic), topic)"), names_hub_x);
        assert_eq!(
            files("contains(this.file.outlinks, file.link)"),
            ["[[Deep/A/target]]", "[[Hub/x]]"]
        );
        assert_eq!(files("rel = this.rel"), ["[[Deep/A/sib]]", "[[Hub/hub]]"]);
        assert_eq!(
            files("contains(file.outlinks, this.rel)"),
            ["[[Deep/A/sib]]", "[[Hub/hub]]"]
        );
        // `[[row-otherx]].topic` is `[[x]]` written in `Other/`.
        assert_eq!(
            files("topic = [[row-otherx]].topic"),
            ["[[Other/row-otherx]]"]
        );

        // A group's rows keep the notes their links name; the merged group is
        // labelled with the note, not one row's display text.
        let grouped = query(
            "TABLE rows.file.name AS names FROM \"Hub\" OR \"Other\" OR \"Deep\" \
             WHERE topic GROUP BY topic",
        );
        let groups = grouped
            .rows
            .iter()
            .map(|row| (row["topic"].clone(), row["names"].clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            groups,
            [
                (
                    serde_json::json!("[[Hub/x]]"),
                    serde_json::json!(["target", "hub", "row-hubx"])
                ),
                (
                    serde_json::json!("[[Other/x]]"),
                    serde_json::json!(["row-otherx"])
                ),
            ]
        );
        let kept = query(
            "LIST rows.file.name FROM \"Other\" WHERE topic GROUP BY \"g\" \
             WHERE contains(rows.topic, [[Other/x]])",
        );
        assert_eq!(kept.result_count, 1, "{:?}", kept.rows);

        // A relative link to no note names a place from where it was written,
        // so `[[./sib]]` from `Hub/hub2.md` is not `Deep/A/sib`.
        let from_hub2 = |where_clause: &str| {
            evaluate_dql(
                &paths,
                &format!("LIST FROM \"Hub\" OR \"Other\" OR \"Deep\" WHERE {where_clause}"),
                Some("Hub/hub2.md"),
            )
            .expect("DQL should evaluate")
            .result_count
        };
        assert_eq!(from_hub2("this.broken = file.link"), 0);
        assert_eq!(from_hub2("contains(this.file.outlinks, file.link)"), 0);
    }

    /// Resolving the links a `WHERE` compares looks at candidate notes only,
    /// not at every note per link: on a few thousand notes, comparing each
    /// row's outlinks with `this.file.link` stays within a small multiple of
    /// matching them as text (it was about 80 times slower with a scan).
    #[test]
    fn link_comparisons_in_where_scale_with_the_links_not_the_vault() {
        use std::fmt::Write as _;
        const NOTES: usize = 2_000;
        let temp_dir = tempdir().expect("temp dir should be created");
        let root = temp_dir.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        fs::create_dir_all(root.join("hub")).unwrap();
        fs::write(root.join("hub/hub.md"), "# Hub\n").unwrap();
        // Basenames repeat in every folder, so links resolve to the nearest
        // note of that name rather than through a unique lookup key.
        for index in 0..NOTES {
            let folder = root.join(format!("f{}", index / 20));
            fs::create_dir_all(&folder).unwrap();
            let mut body = String::new();
            for step in 1..=8 {
                let _ = write!(body, "[[n{}|link {step}]] ", (index + step * 3) % 20);
            }
            if index % 10 == 0 {
                body.push_str("[[hub]]");
            }
            fs::write(folder.join(format!("n{}.md", index % 20)), body).unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let guard = crate::permissions::ProfilePermissionGuard::new(
            &paths,
            crate::permissions::resolve_permission_profile(&paths, None).unwrap(),
        );
        // Both note lookups: the indexed one queries use under a profile,
        // and the eager note map.
        for indexed in [true, false] {
            let timed = |source: &str| {
                let started = std::time::Instant::now();
                let result = if indexed {
                    evaluate_dql_with_guard(&paths, source, Some("hub/hub.md"), &guard)
                } else {
                    evaluate_dql(&paths, source, Some("hub/hub.md"))
                }
                .expect("DQL should evaluate");
                (result.result_count, started.elapsed())
            };
            let (text_count, text_time) = timed("LIST WHERE contains(file.outlinks, \"hub\")");
            assert_eq!(text_count, NOTES / 10);
            // Generous enough for slow shared CI runners (a GROUP BY took
            // 9 times the text match once on macOS), still far below the
            // 80 times a scan took.
            let bound = text_time * 12 + std::time::Duration::from_secs(2);
            // A link comparison, links in a TABLE column, and a GROUP BY,
            // which resolves every row's links.
            for (source, count) in [
                (
                    "LIST WHERE contains(file.outlinks, this.file.link)",
                    NOTES / 10,
                ),
                (
                    "TABLE file.outlinks WHERE contains(file.outlinks, \"hub\")",
                    NOTES / 10,
                ),
                ("TABLE length(rows) GROUP BY file.name", 21),
            ] {
                let (rows, time) = timed(source);
                eprintln!("indexed {indexed}: {source}: {time:?} (text {text_time:?})");
                assert_eq!(rows, count, "{source}");
                assert!(
                    time <= bound,
                    "indexed lookup {indexed}: `{source}` took {time:?}, \
                     text matching {text_time:?}"
                );
            }
        }
    }

    fn meta_path(value: &Value) -> String {
        crate::expression::functions::parse_wikilink(value.as_str().unwrap())
            .unwrap()
            .path
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn where_predicates_match_full_evaluation() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let root = temp_dir.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        for (path, contents) in [
            ("A.md", "---\nstatus: done\npriority: 3\n---\n"),
            ("B.md", "---\nstatus: open\npriority: \"3\"\n---\n"),
            ("C.md", "no frontmatter\n"),
            ("D.md", "---\nstatus:\npriority: 1\n---\n"),
            ("E.md", "---\nstatus: [done]\nflag: true\n---\n"),
            ("Daily/2026-01-01.md", "---\nstatus: 2026-01-02\n---\n"),
        ] {
            let target = root.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, contents).unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let names = |source: &str| {
            let mut names = evaluate_dql(&paths, source, None)
                .expect("query should evaluate")
                .rows
                .into_iter()
                .map(|row| row["File"].as_str().unwrap_or_default().to_string())
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        // Cases the former exact SQL path got wrong, against the evaluator.
        for (clause, expected) in [
            (
                "status != \"done\"",
                vec!["B", "C", "D", "E", "Daily/2026-01-01"],
            ),
            ("status != null", vec!["A", "B", "E", "Daily/2026-01-01"]),
            ("status = null", vec!["C", "D"]),
            ("priority > 2", vec!["A"]),
        ] {
            let source = format!("TABLE WITHOUT ID file.path AS File WHERE {clause}");
            let mut expected = expected
                .into_iter()
                .map(|name| format!("{name}.md"))
                .collect::<Vec<_>>();
            expected.sort();
            let table = |source: &str| {
                let mut paths = evaluate_dql(&paths, source, None)
                    .unwrap()
                    .rows
                    .into_iter()
                    .map(|row| row["File"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>();
                paths.sort();
                paths
            };
            assert_eq!(table(&source), expected, "{clause}");
        }
        // Lowered and fully evaluated forms agree on every shape.
        for clause in [
            "status = \"done\"",
            "status != \"done\"",
            "status < \"p\"",
            "status >= \"done\"",
            "priority = 3",
            "priority != 3",
            "priority <= 1",
            "flag = true",
            "status = null OR priority > 2",
            "status = \"open\" AND priority = \"3\"",
            "file.name = \"2026-01-01\"",
            "file.path != \"A.md\" AND missing = 1",
            "status = \"done\" AND length(file.name) > 0",
        ] {
            let lowered = format!("TABLE WITHOUT ID file.path AS File WHERE {clause}");
            let evaluated = format!("TABLE WITHOUT ID file.path AS File WHERE true AND ({clause})");
            assert_eq!(names(&lowered), names(&evaluated), "{clause}");
        }
        // `this` binds to the note containing the query, or null without one.
        let with_this = |source: &str, this: Option<&str>| {
            let mut names = evaluate_dql(&paths, source, this)
                .expect("query should evaluate")
                .rows
                .into_iter()
                .map(|row| row["File"].as_str().unwrap_or_default().to_string())
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        for clause in [
            "file.name != this.file.name",
            "file.name = this.file.name",
            "file.path != this.file.path AND status = \"done\"",
            "file.ext = this.file.ext AND priority > 2",
            "this.status = null AND status = \"open\"",
            "this = null OR status = \"open\"",
            "file.name != this.file.name AND this.file.mtime > 0",
        ] {
            for this in [None, Some("B.md"), Some("Daily/2026-01-01.md")] {
                let lowered = format!("TABLE WITHOUT ID file.path AS File WHERE {clause}");
                let evaluated =
                    format!("TABLE WITHOUT ID file.path AS File WHERE true AND ({clause})");
                assert_eq!(
                    with_this(&lowered, this),
                    with_this(&evaluated, this),
                    "{clause} in {this:?}"
                );
            }
        }
        // The bound condition decides rows without evaluation.
        let compiled = compile_dql(&parse_dql("LIST WHERE file.name != this.file.name").unwrap());
        let Some(CompiledDqlCommand::Where(where_clause)) = compiled.commands.first() else {
            panic!("expected WHERE");
        };
        assert!(!where_clause.predicate.is_useful());
        assert!(where_predicate_with_this(where_clause, None).is_useful());

        // Link literals: from `Hub/hub.md`, `[[x]]` names `Hub/x`; `k` is
        // `[[x]]` written in `Hub/` and in `Other/`. String functions see the
        // literal as written; comparisons see the note it names.
        for (path, contents) in [
            ("Hub/hub.md", "# Hub\n"),
            ("Hub/x.md", "# x\n"),
            ("Other/x.md", "# x\n"),
            ("Hub/pfx.md", "---\nk: \"[[x]]\"\n---\n"),
            ("Other/pfx.md", "---\nk: \"[[x]]\"\n---\n"),
        ] {
            let target = root.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, contents).unwrap();
        }
        scan_vault(&paths, ScanMode::Full).expect("vault should rescan");
        let hub = Some("Hub/hub.md");
        for (clause, expected) in [
            ("startswith(k, [[x]])", vec!["Hub/pfx.md", "Other/pfx.md"]),
            ("k = [[x]]", vec!["Hub/pfx.md"]),
            ("contains(k, [[x]])", vec!["Hub/pfx.md"]),
            ("[[x]] = k", vec!["Hub/pfx.md"]),
        ] {
            let lowered = format!("TABLE WITHOUT ID file.path AS File WHERE {clause}");
            let evaluated = format!(
                "TABLE WITHOUT ID file.path AS File WHERE {clause} OR length(file.name) < 0"
            );
            assert_eq!(with_this(&lowered, hub), expected, "{clause}");
            assert_eq!(with_this(&evaluated, hub), expected, "{clause} evaluated");
        }
        // WHERE and a TABLE column agree on the same comparison.
        let compared = evaluate_dql(
            &paths,
            "TABLE WITHOUT ID file.path AS File, (k = [[x]]) AS same, meta([[x]]).path AS p \
             FROM \"Hub\" OR \"Other\" WHERE k SORT file.path",
            hub,
        )
        .expect("query should evaluate");
        let rows = compared
            .rows
            .iter()
            .map(|row| (row["File"].clone(), row["same"].clone(), row["p"].clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                (
                    serde_json::json!("Hub/pfx.md"),
                    serde_json::json!(true),
                    serde_json::json!("x")
                ),
                (
                    serde_json::json!("Other/pfx.md"),
                    serde_json::json!(false),
                    serde_json::json!("x")
                ),
            ]
        );
    }

    #[test]
    fn non_ascii_sources_and_literals_select_their_notes() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let root = temp_dir.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        fs::create_dir_all(root.join("Café")).unwrap();
        fs::write(root.join("Café/Crème.md"), "---\nstatus: brûlée\n---\n").unwrap();
        fs::write(root.join("Other.md"), "---\nstatus: brûlée\n---\n").unwrap();
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        for source in [
            "LIST FROM \"Café\"",
            "LIST FROM \"Café\" WHERE status = \"brûlée\"",
            "LIST WHERE file.folder = \"Café\"",
        ] {
            let result = evaluate_dql(&paths, source, None).expect("query should evaluate");
            assert_eq!(result.result_count, 1, "{source}");
        }
    }

    #[test]
    fn from_sources_select_byte_exact_folders_and_nested_tags() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let root = temp_dir.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        for (path, contents) in [
            ("Projects/A.md", "#project\n[[B]]\n"),
            ("projects/B.md", "#project/sub\n"),
            ("A_b/C.md", "#projects\n[[A]]\n"),
            ("Axb/D.md", "[[A]]\n"),
        ] {
            let target = root.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, contents).unwrap();
        }
        // On a case-insensitive filesystem (macOS, Windows) both notes land
        // in the first-created `Projects` folder.
        let case_sensitive = !root.join("PROJECTS").exists();
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let count = |source: &str| {
            evaluate_dql(&paths, source, None)
                .expect("query should evaluate")
                .result_count
        };
        // Folders are byte-exact: no case folding, and `_` is not a wildcard.
        let (lower, upper) = if case_sensitive { (1, 1) } else { (0, 2) };
        assert_eq!(count("LIST FROM \"projects\""), lower);
        assert_eq!(count("LIST FROM \"Projects\""), upper);
        assert_eq!(count("LIST FROM \"A_b\""), 1);
        // The empty folder is the whole vault.
        assert_eq!(count("LIST FROM \"\""), 4);
        assert_eq!(count("LIST FROM \"/\""), 4);
        assert_eq!(count("LIST FROM \"\" AND -#project"), 2);
        // Tags include nested tags but not tags sharing a prefix.
        assert_eq!(count("LIST FROM #project"), 2);
        // Combinations and link sources resolve in one query.
        assert_eq!(count("LIST FROM #project AND -\"projects\""), 2 - lower);
        assert_eq!(count("LIST FROM [[A]]"), 2);
        assert_eq!(count("LIST FROM outgoing([[A]])"), 1);
        assert_eq!(count("LIST FROM [[A]] AND -#projects"), 1);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn scoped_hydration_equals_full_hydration() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let root = temp_dir.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        for (path, contents) in [
            (
                "A/One.md",
                "---\ntags: [t]\nstatus: open\nparent: '[[Two]]'\n---\n- item [[Two]]\n- [ ] task one\n  - child\n",
            ),
            ("A/Three.md", "---\nstatus: open\n---\n- a\n- [x] done\n"),
            (
                "B/Two.md",
                "---\ntags: [t]\naliases: [Deux]\nstatus: closed\nup: '[[One]]'\n---\n- b item\n- [ ] task two\nx:: `= this.status`\n",
            ),
            ("Here.md", "---\ntags: [here]\n---\n- here\n- [ ] here task\n[[One]]\n"),
        ] {
            let target = root.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, contents).unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let guard = crate::permissions::ProfilePermissionGuard::new(
            &paths,
            crate::permissions::resolve_permission_profile(&paths, None).unwrap(),
        );
        let filter = guard.read_filter();
        let config = load_vault_config(&paths).config;
        let full = crate::properties::load_note_index_with_guard(&paths, &guard).unwrap();
        for (source, reaches) in [
            (
                "TABLE length(file.lists) AS lists, length(file.tasks) AS tasks FROM \"A\"",
                false,
            ),
            ("TASK FROM \"A\"", false),
            ("LIST length(file.lists) FROM #t", false),
            ("TABLE length(this.file.lists) AS here FROM \"A\"", false),
            ("TABLE length(parent.file.lists) AS parent FROM \"A\"", true),
            (
                "TABLE map(file.outlinks, (l) => length(l.file.lists)) AS out FROM \"A\"",
                true,
            ),
            (
                "TABLE rows.file.lists AS lists FROM \"A\" GROUP BY status",
                true,
            ),
            ("TABLE length(file.lists) AS lists", false),
            (
                "TABLE file.tags AS tags, file.inlinks AS inlinks, file.outlinks AS out, \
                 file.etags AS etags, file.aliases AS aliases FROM \"A\" OR \"B\"",
                false,
            ),
            (
                "TABLE this.file.tags AS here, this.file.inlinks AS inl FROM \"A\"",
                false,
            ),
            (
                "TABLE parent.status AS ps, [[Deux]].status AS alias FROM \"A\"",
                false,
            ),
            ("LIST FROM [[Deux]]", false),
            ("LIST FROM outgoing([[Deux]])", false),
            (
                "TABLE file.tasks.text AS tasks FROM #t WHERE file.hasTag(\"t\")",
                false,
            ),
            ("TABLE parent.file.tags AS ptags FROM \"A\"", true),
            // Without FROM, a leading WHERE bounds what is hydrated.
            (
                "TABLE file.tags AS tags, file.inlinks AS inl WHERE status = \"open\"",
                false,
            ),
            ("TABLE file.lists AS lists WHERE status != \"open\"", false),
            ("LIST WHERE contains(file.tags, \"#t\")", false),
            (
                "TABLE file.tasks.text AS tasks FROM #t WHERE status = \"closed\" GROUP BY status",
                false,
            ),
            // A WHERE after SORT/LIMIT or FLATTEN, and task queries, do not.
            (
                "TABLE file.tags AS tags SORT file.name DESC LIMIT 2 WHERE status = \"open\"",
                false,
            ),
            (
                "TABLE x FLATTEN file.tags AS x WHERE status = \"open\"",
                false,
            ),
            ("TASK WHERE status = \"open\"", false),
            // `linksTo` reads the outgoing links of the note a link names.
            ("TABLE up.linksTo(\"[[Two]]\") AS l FROM \"B\"", true),
            (
                "TABLE file.tags AS tags WHERE file.name != this.file.name AND status = \"open\"",
                false,
            ),
            // Stored fields only; rows are not hydrated.
            (
                "TABLE status, file.name, file.size, file.link, file.day FROM \"A\" SORT file.mtime",
                false,
            ),
            ("LIST FROM #t", false),
            (
                "TABLE file.frontmatter.status AS fm, file.aliases AS al FROM \"B\"",
                false,
            ),
            ("LIST WHERE file.hasProperty(\"status\")", false),
            (
                "TABLE rows.file.link AS links FROM \"A\" GROUP BY status",
                false,
            ),
            ("TABLE this.file.tasks.text AS here FROM \"A\"", false),
            // Whole rows and file objects, or hydrated fields reached any
            // other way, hydrate.
            ("TABLE file FROM \"A\"", false),
            ("TABLE rows FROM \"A\" GROUP BY status", false),
            (
                "TABLE map(rows, (r) => r.file.tags) AS t FROM \"A\" GROUP BY status",
                false,
            ),
            ("TABLE row.file.tags AS t FROM \"A\"", false),
            ("TABLE file[\"tags\"] AS t FROM \"A\"", false),
            ("TABLE rows.file.tags AS t FROM \"A\" GROUP BY status", false),
            ("TABLE file.etags AS t FROM \"B\"", false),
            ("LIST WHERE file.hasTag(\"t\")", false),
        ] {
            let query = parse_dql(source).unwrap();
            // Reaching another note's file object used to force full
            // hydration; it now dereferences lazily (QRY.3).
            let _ = reaches;
            let scoped = evaluate_dql_with_guard(&paths, source, Some("Here.md"), &guard).unwrap();
            let expected = evaluate_parsed_dql_with_note_index_and_config(
                &paths,
                &query,
                Some("Here.md"),
                Some(&filter),
                &config,
                &DqlNotes::Unchecked(&full),
            )
            .unwrap();
            assert_eq!(
                serde_json::to_value(&scoped).unwrap(),
                serde_json::to_value(&expected).unwrap(),
                "{source}"
            );
        }
        // Only the FROM selection and `this` load and hydrate.
        let query = parse_dql("LIST FROM \"A\"").unwrap();
        let lookup =
            crate::properties::load_indexed_note_lookup(&paths, NoteIndexReadScope::Guard(&guard))
                .unwrap();
        let planned = select_candidate_rows(&paths, &query, Some("Here.md"), &lookup).unwrap();
        assert_eq!(planned.rows, ["A/One.md", "A/Three.md"]);
        // `LIST` reads no file object: rows load stored fields only.
        assert_eq!(
            (
                planned.explain.candidates,
                planned.explain.stored,
                planned.explain.hydrated
            ),
            (2, 2, 0)
        );
        assert!(!planned.rows_hydrated);
        assert!(!lookup.is_hydrated("A/One.md") && lookup.is_hydrated("Here.md"));
        assert!(!lookup.is_hydrated("B/Two.md"));
        let query = parse_dql("TABLE length(file.lists) FROM \"A\"").unwrap();
        let planned = select_candidate_rows(&paths, &query, Some("Here.md"), &lookup).unwrap();
        assert_eq!((planned.explain.stored, planned.explain.hydrated), (0, 2));
        assert_eq!(lookup.hydrated_at("A/One.md").unwrap().list_items.len(), 3);
    }

    #[test]
    fn row_file_object_reads_are_recognized() {
        let reads = |source: &str| reads_row_file_objects(&parse_dql(source).unwrap());
        for source in [
            "LIST",
            "TABLE status, file.name, file.mtime FROM \"A\" SORT file.path",
            "TABLE this.file.tags, parent.status FROM \"A\"",
            "TABLE rows.file.link, rows.status GROUP BY status",
            "LIST WHERE file.inFolder(\"A\") AND file.hasProperty(\"x\")",
            "TABLE row.status, file.frontmatter.x",
            "CALENDAR file.day",
        ] {
            assert!(!reads(source), "{source}");
        }
        for source in [
            "TASK",
            "TABLE file",
            "TABLE file.tags",
            "TABLE file.outlinks",
            "TABLE file.in-links",
            "TABLE row",
            "TABLE rows GROUP BY status",
            "TABLE rows.file GROUP BY status",
            "TABLE row.file.lists",
            "TABLE map(rows, (r) => r.file.tasks) GROUP BY status",
            "TABLE file[\"tags\"]",
            "TABLE file[x]",
            "LIST WHERE file.hasTag(\"t\")",
            "TABLE x FLATTEN file.tags AS x",
            "LIST SORT length(file.inlinks)",
            "TABLE link(file.path).file.tags",
        ] {
            assert!(reads(source), "{source}");
        }
    }

    #[test]
    fn guarded_dql_applies_tag_grants_policy_and_hidden_backlinks() {
        struct Guard {
            grant: crate::permissions::PermissionGrant,
            fail: bool,
        }
        impl PermissionGuard for Guard {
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
            ) -> Result<(), crate::permissions::PermissionError> {
                let resource = resource.map(ToOwned::to_owned);
                if resource.as_deref() != Some("Policy.md") {
                    return Ok(());
                }
                Err(if self.fail {
                    crate::permissions::PermissionError::PolicyHookFailed {
                        profile: "test".into(),
                        action,
                        resource,
                        reason: "broken".into(),
                    }
                } else {
                    crate::permissions::PermissionError::PolicyHookDenied {
                        profile: "test".into(),
                        action,
                        resource,
                        reason: "denied".into(),
                    }
                })
            }
        }
        let temp_dir = tempdir().expect("temp dir should be created");
        let root = temp_dir.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        for (path, contents) in [
            ("Target.md", "---\ntags: [visible]\n---\n"),
            ("Linker.md", "---\ntags: [visible]\n---\n[[Target]]\n"),
            ("Policy.md", "---\ntags: [visible]\n---\n[[Target]]\n"),
            (
                "Secret.md",
                "---\ntags: [visible, secret]\n---\n[[Target]]\n",
            ),
            ("Untagged.md", "[[Target]]\n"),
        ] {
            fs::write(root.join(path), contents).unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let mut grant = crate::permissions::resolve_permission_profile(&paths, None)
            .unwrap()
            .grant;
        grant.read = PathPermission {
            allow: vec![ResourceSpecifier::Tag("visible".into())],
            deny: vec![ResourceSpecifier::Tag("secret".into())],
        };
        let guard = Guard { grant, fail: false };

        let result = evaluate_dql_with_guard(
            &paths,
            "TABLE length(file.inlinks) AS inlinks SORT file.name ASC",
            None,
            &guard,
        )
        .expect("guarded DQL should evaluate");
        let rows = result
            .rows
            .iter()
            .map(|row| (row["File"].clone(), row["inlinks"].clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            vec![
                (Value::String("[[Linker]]".into()), Value::from(0)),
                (Value::String("[[Target]]".into()), Value::from(1)),
            ]
        );

        let failing = Guard {
            grant: guard.grant.clone(),
            fail: true,
        };
        let error = evaluate_dql_with_guard(&paths, "LIST", None, &failing)
            .expect_err("a broken policy must fail");
        assert!(error.to_string().contains("broken"), "{error}");
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn guarded_from_sources_select_the_readable_part_of_their_notes() {
        struct Guard {
            grant: crate::permissions::PermissionGrant,
        }
        impl PermissionGuard for Guard {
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
            ) -> Result<(), crate::permissions::PermissionError> {
                if resource != Some("Folder/Policy.md") {
                    return Ok(());
                }
                Err(crate::permissions::PermissionError::PolicyHookDenied {
                    profile: "test".into(),
                    action,
                    resource: resource.map(ToOwned::to_owned),
                    reason: "denied".into(),
                })
            }
        }
        let temp_dir = tempdir().expect("temp dir should be created");
        let root = temp_dir.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        for (path, contents) in [
            ("Target.md", "---\ntags: [visible]\n---\n[[Folder/A]]\n"),
            (
                "Linker.md",
                "---\ntags: [visible]\n---\n[[Target]] [[Folder/A]] [[Secret]]\n",
            ),
            (
                "Secret.md",
                "---\ntags: [visible, secret]\n---\n[[Target]]\n",
            ),
            ("Untagged.md", "[[Target]]\n"),
            (
                "Folder/A.md",
                "---\ntags: [visible, project/x]\n---\n[[Linker]]\n",
            ),
            (
                "Folder/B.md",
                "---\ntags: [visible, secret, project]\n---\n",
            ),
            (
                "Folder/Policy.md",
                "---\ntags: [visible, project]\n---\n[[Target]]\n",
            ),
            ("Folder/C.md", "---\ntags: [visible]\n---\n[[Target]]\n"),
        ] {
            let target = root.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, contents).unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let mut grant = crate::permissions::resolve_permission_profile(&paths, None)
            .unwrap()
            .grant;
        grant.read = PathPermission {
            allow: vec![ResourceSpecifier::Tag("visible".into())],
            deny: vec![ResourceSpecifier::Tag("secret".into())],
        };
        let guard = Guard { grant };
        let selected = |source: &str, guarded: bool| {
            let query = format!("TABLE WITHOUT ID file.path AS p FROM {source}");
            let result = if guarded {
                evaluate_dql_with_guard(&paths, &query, Some("Target.md"), &guard)
            } else {
                evaluate_dql(&paths, &query, Some("Target.md"))
            }
            .unwrap_or_else(|error| panic!("{source}: {error}"));
            result
                .rows
                .iter()
                .map(|row| row["p"].as_str().unwrap().to_string())
                .collect::<BTreeSet<_>>()
        };
        let readable = selected("\"\" OR -\"\"", true);
        assert_eq!(
            readable,
            ["Folder/A.md", "Folder/C.md", "Linker.md", "Target.md"]
                .map(String::from)
                .into()
        );
        for source in [
            "\"Folder\"",
            "#project",
            "#visible",
            "[[Target]]",
            "[[]]",
            "outgoing([[Linker]])",
            "outgoing([[]])",
            "-\"Folder\"",
            "-[[Target]]",
            "[[Target]] OR #project",
            "\"Folder\" AND -#project",
            "-(#project OR [[Linker]])",
        ] {
            let unrestricted = selected(source, false);
            let expected = unrestricted
                .intersection(&readable)
                .cloned()
                .collect::<BTreeSet<_>>();
            assert_eq!(selected(source, true), expected, "{source}");
        }
        // A hidden target cannot be named as a link source.
        let error = evaluate_dql_with_guard(&paths, "LIST FROM [[Secret]]", None, &guard)
            .expect_err("a hidden link target must not resolve");
        assert!(error.to_string().contains("could not resolve"), "{error}");
    }

    #[test]
    fn evaluate_dql_with_filter_restricts_visible_notes() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let filter = PermissionFilter::new(PathPermission {
            allow: vec![ResourceSpecifier::Note("Projects/Alpha.md".to_string())],
            deny: Vec::new(),
        });
        let result = evaluate_dql_with_filter(
            &paths,
            r"LIST file.name SORT file.name ASC",
            None,
            Some(&filter),
        )
        .expect("filtered DQL should evaluate");

        assert_eq!(result.result_count, 1);
        assert_eq!(
            result.rows[0]["File"],
            Value::String("[[Projects/Alpha]]".to_string())
        );
    }

    #[test]
    fn projected_links_point_at_the_notes_they_resolve_to() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        std::fs::create_dir_all(vault_root.join("People")).expect("people directory");
        std::fs::create_dir_all(vault_root.join("a/b")).expect("nested directory");
        std::fs::write(vault_root.join("People/Sven.md"), "role:: dev\n").expect("person");
        std::fs::write(
            vault_root.join("a/b/Debt.md"),
            "---\nboth: [\"[[Sven]]\", \"[[Nope]]\"]\n---\n\
             who:: [[../../People/Sven]]\nalso:: [[Sven]]\nsec:: [[Sven#Role|role]]\n\
             nope:: [[Nope]]\n",
        )
        .expect("debt");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let table = evaluate_dql(
            &paths,
            r#"TABLE who, also, sec, nope, both, who.role FROM "a""#,
            None,
        )
        .expect("DQL should evaluate");
        assert_eq!(
            table.rows[0],
            serde_json::json!({
                "File": "[[a/b/Debt]]",
                "who": "[[People/Sven]]",
                "also": "[[People/Sven]]",
                "sec": "[[People/Sven#Role|role]]",
                "nope": "[[Nope]]",
                "both": ["[[People/Sven]]", "[[Nope]]"],
                "who.role": "dev",
            })
        );

        let list = evaluate_dql(&paths, r#"LIST who FROM "a""#, None).expect("DQL should evaluate");
        assert_eq!(list.rows[0]["value"], "[[People/Sven]]");
    }

    #[test]
    fn grouped_rows_resolve_relative_links_from_their_own_notes() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        for dir in ["People", "a/b", "c"] {
            std::fs::create_dir_all(vault_root.join(dir)).expect("directory");
        }
        std::fs::write(vault_root.join("People/Sven.md"), "role:: dev\n").expect("person");
        // The same person, written relative to two different folders.
        std::fs::write(
            vault_root.join("a/b/One.md"),
            "kind:: debt\nwho:: [[../../People/Sven]]\n",
        )
        .expect("first note");
        std::fs::write(
            vault_root.join("c/Two.md"),
            "kind:: debt\nwho:: [[../People/Sven|Sven]]\n",
        )
        .expect("second note");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let grouped = evaluate_dql(
            &paths,
            "TABLE rows.who AS who, rows.who.role AS role WHERE kind GROUP BY kind",
            None,
        )
        .expect("DQL should evaluate");
        assert_eq!(grouped.rows.len(), 1);
        assert_eq!(
            grouped.rows[0]["who"],
            serde_json::json!(["[[People/Sven]]", "[[People/Sven|Sven]]"])
        );
        assert_eq!(grouped.rows[0]["role"], serde_json::json!(["dev", "dev"]));

        // Both point at one note, so they make one group, as in Dataview.
        let by_person = evaluate_dql(
            &paths,
            "TABLE length(rows) AS n WHERE who GROUP BY who",
            None,
        )
        .expect("DQL should evaluate");
        assert_eq!(by_person.rows.len(), 1);
        assert_eq!(by_person.rows[0]["n"], 2);
    }

    #[test]
    fn evaluate_dql_with_filter_denies_linked_note_property_lookups() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        std::fs::create_dir_all(vault_root.join("Public")).expect("public directory");
        std::fs::create_dir_all(vault_root.join("Private")).expect("private directory");
        std::fs::write(
            vault_root.join("Public/Dashboard.md"),
            "---\ntarget: \"[[Private/Secret]]\"\n---\n# Dashboard\n",
        )
        .expect("public note");
        std::fs::write(
            vault_root.join("Private/Secret.md"),
            "---\nsecret: classified\n---\n# Secret\n",
        )
        .expect("private note");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let filter = PermissionFilter::new(PathPermission {
            allow: vec![ResourceSpecifier::Folder("Public/**".to_string())],
            deny: Vec::new(),
        });

        let result = evaluate_dql_with_filter(
            &paths,
            "LIST file.name WHERE target.secret = \"classified\"",
            None,
            Some(&filter),
        )
        .expect("filtered DQL should evaluate");

        assert_eq!(result.result_count, 0);
    }

    #[test]
    fn cached_dql_context_matches_one_shot_evaluation() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let source = r"LIST file.name
WHERE file.name != this.file.name
SORT file.name ASC";
        let config = load_vault_config(&paths).config;
        let note_index = load_note_index(&paths).expect("note index should load");

        let one_shot =
            evaluate_dql(&paths, source, Some("Dashboard.md")).expect("DQL should evaluate");
        let cached = evaluate_dql_with_note_index_and_config(
            &paths,
            source,
            Some("Dashboard.md"),
            None,
            &config,
            &note_index,
        )
        .expect("cached DQL should evaluate");

        assert_eq!(cached, one_shot);
    }

    #[test]
    fn evaluates_list_queries_with_expression_values() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            r#"LIST choice(reviewed, status, "skip")
FROM "Projects"
SORT file.name ASC"#,
            None,
        )
        .expect("DQL should evaluate");

        assert_eq!(result.query_type, super::super::DqlQueryType::List);
        assert_eq!(result.columns, vec!["File", "value"]);
        assert_eq!(result.result_count, 2);
        assert_eq!(
            result.rows[0]["File"],
            Value::String("[[Projects/Alpha]]".to_string())
        );
        assert_eq!(result.rows[0]["value"], Value::String("active".to_string()));
        assert_eq!(
            result.rows[1]["File"],
            Value::String("[[Projects/Beta]]".to_string())
        );
        assert_eq!(result.rows[1]["value"], Value::String("skip".to_string()));
    }

    #[test]
    fn evaluates_link_indexing_inside_dql_expressions() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            r#"TABLE [[People/Bob]].role AS editor_role
FROM "Dashboard"
WHERE [[People/Bob]].role = "editor""#,
            None,
        )
        .expect("DQL should evaluate");

        assert_eq!(result.query_type, super::super::DqlQueryType::Table);
        assert_eq!(result.result_count, 1);
        assert_eq!(
            result.rows[0]["editor_role"],
            Value::String("editor".to_string())
        );
    }

    #[test]
    fn from_tag_sources_include_subtags() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join("Projects")).expect("projects dir should be created");
        fs::write(
            vault_root.join("Projects/Alpha.md"),
            "Tag #project/subtag\n",
        )
        .expect("alpha note should be written");
        fs::write(vault_root.join("Projects/Beta.md"), "Tag #project\n")
            .expect("beta note should be written");

        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            r"TABLE WITHOUT ID file.path AS path
FROM #project
SORT path ASC",
            None,
        )
        .expect("DQL should evaluate");

        assert_eq!(
            result.rows,
            vec![
                serde_json::json!({ "path": "Projects/Alpha.md" }),
                serde_json::json!({ "path": "Projects/Beta.md" }),
            ]
        );
    }

    #[test]
    fn evaluates_task_queries_using_inherited_page_fields() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            r#"TASK
FROM "Projects"
WHERE !completed AND file.name = "Alpha"
SORT due ASC"#,
            None,
        )
        .expect("DQL should evaluate");

        assert_eq!(result.query_type, super::super::DqlQueryType::Task);
        assert_eq!(result.result_count, 1);
        assert_eq!(
            result.rows[0]["File"],
            Value::String("[[Projects/Alpha]]".to_string())
        );
        assert_eq!(
            result.rows[0]["text"],
            Value::String("Follow up [due:: 2026-04-02]".to_string())
        );
        assert_eq!(
            result.rows[0]["due"],
            Value::String("2026-04-02".to_string())
        );
        assert_eq!(
            result.rows[0]["visual"],
            Value::String("Follow up [due:: 2026-04-02]".to_string())
        );
        assert_eq!(
            result.rows[0]["path"],
            Value::String("Projects/Alpha.md".to_string())
        );
    }

    #[test]
    fn task_rows_read_their_own_fields_over_the_pages_and_file_as_the_page() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let paths = VaultPaths::new(temp_dir.path());
        std::fs::create_dir_all(temp_dir.path().join(".vulcan")).expect(".vulcan dir");
        std::fs::write(
            temp_dir.path().join("Page.md"),
            "---\nowner: page\ndue: 2030-01-01\n---\n\
             - [ ] Own due [due:: 2026-04-02]\n- [ ] Page due\n",
        )
        .expect("note should be written");
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let texts = |query: &str| -> Vec<Value> {
            evaluate_dql(&paths, query, None)
                .expect("DQL should evaluate")
                .rows
                .iter()
                .map(|row| row["text"].clone())
                .collect()
        };

        // A task's own field shadows the page's; others are inherited.
        assert_eq!(
            texts("TASK WHERE due = date(2026-04-02)"),
            vec![Value::String("Own due [due:: 2026-04-02]".to_string())]
        );
        assert_eq!(
            texts("TASK WHERE due = date(2030-01-01) AND owner = \"page\""),
            vec![Value::String("Page due".to_string())]
        );
        // `file` is the page's, whatever the task's fields.
        assert_eq!(
            texts(
                "TASK WHERE string(file.properties.due) = \"2030-01-01\" \
                 AND length(file.tasks) = 2 AND file.name = \"Page\""
            )
            .len(),
            2
        );
    }

    #[test]
    fn task_queries_keep_child_tasks_beneath_a_matching_parent() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            r#"TASK
FROM "Dashboard"
WHERE text = "Write docs [due:: 2026-04-01]""#,
            None,
        )
        .expect("DQL should evaluate");

        // As in Dataview, only the matching task is a row; its subtask
        // stays in its children and shows beneath it.
        assert_eq!(result.query_type, super::super::DqlQueryType::Task);
        assert_eq!(result.result_count, 1);
        assert_eq!(
            result.rows[0]["text"],
            Value::String("Write docs [due:: 2026-04-01]".to_string())
        );
        assert_eq!(
            result.rows[0]["children"][0]["text"],
            Value::String("Ship release [owner:: [[People/Bob]]]".to_string())
        );
        let markdown = crate::dynamic_content::dql_result_markdown(
            &result,
            crate::dynamic_content::DataviewMarkdownOptions {
                show_result_count: false,
                empty_placeholder: false,
            },
        );
        assert!(markdown.contains("- [ ] Write docs"), "{markdown}");
        assert!(
            markdown.contains("\n  - [x] Ship release")
                || markdown.contains("\n  - [ ] Ship release"),
            "{markdown}"
        );
    }

    #[test]
    fn bare_tables_list_files_and_logic_gives_booleans() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(vault_root.join("A.md"), "name:: \"\"\nalias:: yes\n").expect("note");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let bare = evaluate_dql(&paths, "TABLE FROM \"\"", None).expect("DQL should evaluate");
        assert_eq!(bare.columns, vec!["File".to_string()]);
        assert_eq!(bare.result_count, 1);

        let logic = evaluate_dql(
            &paths,
            "TABLE WITHOUT ID name or alias AS o, name and alias AS a",
            None,
        )
        .expect("DQL should evaluate");
        assert_eq!(logic.rows[0]["o"], Value::Bool(true));
        assert_eq!(logic.rows[0]["a"], Value::Bool(false));
    }

    #[test]
    fn task_results_nest_subtasks_and_group_as_dataview_shows_them() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(
            vault_root.join("A.md"),
            "- [ ] parent\n    - [x] child done\n    - [ ] child open\n- [ ] other\n",
        )
        .expect("first note");
        fs::write(vault_root.join("B.md"), "- [ ] in b\n").expect("second note");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");
        let markdown = |query: &str| {
            let result = evaluate_dql(&paths, query, None).expect("DQL should evaluate");
            (
                crate::dynamic_content::dql_result_markdown(
                    &result,
                    crate::dynamic_content::DataviewMarkdownOptions {
                        show_result_count: false,
                        empty_placeholder: false,
                    },
                ),
                result.task_count(),
            )
        };

        // A subtask whose parent is listed shows only beneath it, and there
        // are no per-file headings.
        let (flat, count) = markdown("TASK SORT file.name");
        assert_eq!(
            flat,
            "- [ ] parent\n  - [x] child done\n  - [ ] child open\n- [ ] other\n- [ ] in b"
        );
        assert_eq!(count, 5);

        // Each group key heads its tasks; the done child is not a row but
        // still shows under its parent.
        let (grouped, count) = markdown("TASK WHERE !completed GROUP BY file.name");
        assert_eq!(
            grouped,
            "#### A\n\n- [ ] parent\n  - [x] child done\n  - [ ] child open\n- [ ] other\n\n#### B\n\n- [ ] in b"
        );
        assert_eq!(count, 4);
    }

    #[test]
    fn evaluates_calendar_queries_from_expression_values() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join("Daily")).expect("daily dir should be created");
        fs::write(
            vault_root.join("Daily/2026-04-01.md"),
            "kind:: daily\nstatus:: planned\n",
        )
        .expect("first note should be written");
        fs::write(
            vault_root.join("Daily/2026-04-03.md"),
            "kind:: daily\nstatus:: shipped\n",
        )
        .expect("second note should be written");

        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            r#"CALENDAR file.day
FROM "Daily"
SORT file.name ASC"#,
            None,
        )
        .expect("DQL should evaluate");

        assert_eq!(result.query_type, super::super::DqlQueryType::Calendar);
        assert_eq!(result.columns, vec!["date", "File"]);
        assert_eq!(result.result_count, 2);
        assert_eq!(
            result.rows[0]["date"],
            Value::String("2026-04-01".to_string())
        );
        assert_eq!(
            result.rows[0]["File"],
            Value::String("[[Daily/2026-04-01]]".to_string())
        );
        assert_eq!(
            result.rows[1]["date"],
            Value::String("2026-04-03".to_string())
        );
    }

    #[test]
    fn evaluates_group_by_queries_with_null_keys_and_row_swizzling() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join("Notes")).expect("notes dir should be created");
        fs::write(vault_root.join("Notes/A.md"), "category:: alpha\n")
            .expect("first note should be written");
        fs::write(vault_root.join("Notes/B.md"), "category:: alpha\n")
            .expect("second note should be written");
        fs::write(vault_root.join("Notes/C.md"), "reviewed:: true\n")
            .expect("third note should be written");

        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            r#"TABLE rows.file.link AS pages, length(rows) AS count
FROM "Notes"
GROUP BY category
SORT key ASC"#,
            None,
        )
        .expect("DQL should evaluate");

        assert_eq!(result.query_type, super::super::DqlQueryType::Table);
        assert_eq!(result.columns, vec!["category", "pages", "count"]);
        assert_eq!(result.result_count, 2);
        assert_eq!(result.rows[0]["category"], Value::Null);
        assert_eq!(
            result.rows[0]["pages"],
            Value::Array(vec![Value::String("[[Notes/C]]".to_string())])
        );
        assert_eq!(result.rows[0]["count"].as_f64(), Some(1.0));
        assert_eq!(
            result.rows[1]["category"],
            Value::String("alpha".to_string())
        );
        assert_eq!(
            result.rows[1]["pages"],
            Value::Array(vec![
                Value::String("[[Notes/A]]".to_string()),
                Value::String("[[Notes/B]]".to_string()),
            ])
        );
        assert_eq!(result.rows[1]["count"].as_f64(), Some(2.0));
    }

    #[test]
    fn evaluates_flatten_queries_for_arrays_scalars_and_sequential_composition() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let flattened_choices = evaluate_dql(
            &paths,
            r#"TABLE WITHOUT ID variant
FROM "Dashboard"
FLATTEN choices AS choice
FLATTEN list(choice, upper(choice)) AS variant
SORT variant ASC"#,
            None,
        )
        .expect("array flatten should evaluate");

        assert_eq!(flattened_choices.columns, vec!["variant"]);
        assert_eq!(flattened_choices.result_count, 4);
        assert_eq!(
            flattened_choices.rows,
            vec![
                serde_json::json!({ "variant": "ALPHA" }),
                serde_json::json!({ "variant": "BETA" }),
                serde_json::json!({ "variant": "alpha" }),
                serde_json::json!({ "variant": "beta" }),
            ]
        );

        let flattened_scalar = evaluate_dql(
            &paths,
            r#"TABLE WITHOUT ID plain
FROM "Dashboard"
FLATTEN plain"#,
            None,
        )
        .expect("scalar flatten should evaluate");

        assert_eq!(flattened_scalar.columns, vec!["plain"]);
        assert_eq!(flattened_scalar.result_count, 1);
        assert_eq!(
            flattened_scalar.rows,
            vec![serde_json::json!({ "plain": "alpha, beta" })]
        );
    }

    #[test]
    fn reports_unsupported_function_and_method_diagnostics_without_aborting_query() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            r#"TABLE status.slugify() AS slug, mystery(status) AS surprise
FROM "Projects"
SORT file.name ASC"#,
            None,
        )
        .expect("unsupported features should surface as diagnostics");

        assert_eq!(result.result_count, 2);
        assert_eq!(result.rows[0]["slug"], Value::Null);
        assert_eq!(result.rows[0]["surprise"], Value::Null);
        assert_eq!(result.rows[1]["slug"], Value::Null);
        assert_eq!(result.rows[1]["surprise"], Value::Null);
        assert!(result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("unknown method `slugify`")));
        assert!(result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("unknown function `mystery`")));
    }

    #[test]
    fn fixture_queries_cover_tags_regex_date_math_and_missing_links() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let tags = evaluate_dql(
            &paths,
            r"TABLE WITHOUT ID file.name AS page
FROM #project/list",
            None,
        )
        .expect("tag expansion query should evaluate");

        assert_eq!(tags.rows, vec![serde_json::json!({ "page": "Dashboard" })]);

        let computed = evaluate_dql(
            &paths,
            r#"TABLE WITHOUT ID
regexreplace(owner, "\[\[(.+)\]\]", "$1") AS owner_path,
dateformat(date("2026-04-03") - dur("1d"), "yyyy-MM-dd") AS previous_day,
[[Missing Person]].role AS missing_role
FROM "Dashboard""#,
            None,
        )
        .expect("computed query should evaluate");

        assert_eq!(
            computed.rows,
            vec![serde_json::json!({
                "owner_path": "People/Bob",
                "previous_day": "2026-04-02",
                "missing_role": Value::Null,
            })]
        );
    }

    #[test]
    fn evaluates_incoming_and_outgoing_from_sources_via_link_joins() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join("Notes")).expect("notes dir should be created");
        fs::write(vault_root.join("Notes/A.md"), "[[Notes/B]]\n")
            .expect("note A should be written");
        fs::write(vault_root.join("Notes/B.md"), "[[Notes/C]]\n")
            .expect("note B should be written");
        fs::write(vault_root.join("Notes/C.md"), "done\n").expect("note C should be written");

        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let incoming = evaluate_dql(
            &paths,
            r"TABLE WITHOUT ID file.name AS page
FROM [[Notes/B]]
SORT page ASC",
            None,
        )
        .expect("incoming source query should evaluate");
        assert_eq!(incoming.rows, vec![serde_json::json!({ "page": "A" })]);

        let outgoing = evaluate_dql(
            &paths,
            r"TABLE WITHOUT ID file.name AS page
FROM outgoing([[Notes/B]])
SORT page ASC",
            None,
        )
        .expect("outgoing source query should evaluate");
        assert_eq!(outgoing.rows, vec![serde_json::json!({ "page": "C" })]);
    }

    #[test]
    fn names_the_group_column_after_the_group_by_field() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should be created");
        fs::create_dir_all(vault_root.join("Notes")).expect("notes dir should be created");
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            "[dataview]\nprimary_column_name = \"Document\"\ngroup_column_name = \"Bucket\"\n",
        )
        .expect("config should be written");
        fs::write(vault_root.join("Notes/A.md"), "category:: alpha\n")
            .expect("note should be written");

        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let plain = evaluate_dql(&paths, r#"TABLE category FROM "Notes""#, None)
            .expect("plain query should evaluate");
        assert_eq!(plain.columns, vec!["Document", "category"]);

        let grouped = evaluate_dql(
            &paths,
            r#"TABLE length(rows) AS count
FROM "Notes"
GROUP BY category"#,
            None,
        )
        .expect("grouped query should evaluate");
        // As in Dataview, the group column takes the field's name; the
        // imported `groupColumnName` setting is not used.
        assert_eq!(grouped.columns, vec!["category", "count"]);
        assert_eq!(grouped.group_column.as_deref(), Some("category"));

        let aliased = evaluate_dql(
            &paths,
            r#"TABLE length(rows) AS count
FROM "Notes"
GROUP BY lower(category) AS kind"#,
            None,
        )
        .expect("aliased query should evaluate");
        assert_eq!(aliased.columns, vec!["kind", "count"]);

        let regrouped = evaluate_dql(
            &paths,
            r#"LIST FROM "Notes" GROUP BY category FLATTEN rows AS category"#,
            None,
        )
        .expect("flattened query should evaluate");
        assert_eq!(regrouped.group_column, None);
        assert_eq!(regrouped.columns[0], "Document");
    }

    #[test]
    fn respects_configured_timezone_in_dql_expressions() {
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should be created");
        fs::create_dir_all(vault_root.join("Notes")).expect("notes dir should be created");
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            "[dataview]\ntimezone = \"+02:00\"\n",
        )
        .expect("config should be written");
        fs::write(vault_root.join("Notes/A.md"), "status:: draft\n")
            .expect("note should be written");

        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            r#"TABLE WITHOUT ID
dateformat(localtime(date("2026-04-17T22:00:00Z")), "yyyy-MM-dd HH:mm") AS local
FROM "Notes""#,
            None,
        )
        .expect("timezone query should evaluate");

        assert_eq!(
            result.rows,
            vec![serde_json::json!({ "local": "2026-04-18 00:00" })]
        );
    }

    #[test]
    fn this_file_name_resolves_to_source_note_not_current_row() {
        // `this.file.name` should reference the note *containing* the query, not each row being
        // evaluated.  `WHERE file.name != this.file.name` must exclude only the source note.
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir");
        // Three notes: the query lives in "Dashboard.md" (the source note).
        // The WHERE clause should return only the two non-Dashboard notes.
        fs::write(vault_root.join("Dashboard.md"), "# Dashboard\n").expect("Dashboard note");
        fs::write(vault_root.join("Alpha.md"), "# Alpha\n").expect("Alpha note");
        fs::write(vault_root.join("Beta.md"), "# Beta\n").expect("Beta note");

        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            "TABLE WITHOUT ID file.name AS Name\nWHERE file.name != this.file.name\nSORT file.name ASC",
            Some("Dashboard.md"),
        )
        .expect("DQL with this.file.name should evaluate");

        let names: Vec<&str> = result
            .rows
            .iter()
            .filter_map(|row| row["Name"].as_str())
            .collect();
        assert_eq!(names, vec!["Alpha", "Beta"], "Dashboard should be excluded");
    }

    #[test]
    fn this_file_name_without_current_file_resolves_to_null() {
        // When no current_file is provided (e.g. CLI invocation), `this` resolves to null so
        // that `file.name != this.file.name` is vacuously true — all notes pass the filter.
        let temp_dir = tempdir().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir");
        fs::write(vault_root.join("Alpha.md"), "# Alpha\n").expect("Alpha note");

        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("vault should scan");

        let result = evaluate_dql(
            &paths,
            "TABLE WITHOUT ID file.name AS Name\nWHERE file.name != this.file.name",
            None,
        )
        .expect("DQL should evaluate");

        assert_eq!(
            result.result_count, 1,
            "without source note, this resolves to null so all notes pass the filter"
        );
    }

    fn copy_fixture_vault(name: &str, destination: &Path) {
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults")
            .join(name);
        copy_dir_all(&source, destination);
        fs::create_dir_all(destination.join(".vulcan")).expect(".vulcan dir should be created");
    }

    fn copy_dir_all(source: &Path, destination: &Path) {
        fs::create_dir_all(destination).expect("destination should be created");
        for entry in fs::read_dir(source).expect("fixture dir should be readable") {
            let entry = entry.expect("fixture entry should load");
            let path = entry.path();
            let target = destination.join(entry.file_name());
            if path.is_dir() {
                copy_dir_all(&path, &target);
            } else {
                fs::copy(&path, &target).expect("fixture file should copy");
            }
        }
    }
}
