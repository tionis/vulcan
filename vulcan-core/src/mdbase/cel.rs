use super::{
    parse_mdbase_link_value, MdbaseDiagnostic, MdbaseDiagnosticLevel, MdbaseLink, MdbaseLinkFormat,
    MdbaseLinkResolution, MdbaseRecordDocument, MdbaseRecordSet,
};
use cel::common::ast::CallExpr;
use cel::common::ast::{EntryExpr, Expr, IdedEntryExpr, IdedExpr};
use cel::extractors::This;
use cel::parser::Macro;
use cel::{Context, Env, ExecutionError, Program, Value};
use jiff::tz::TimeZone;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Formatter};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, OnceLock};

mod value_limits;
use value_limits::{inspect_bindings, inspect_value, measure_bindings};

pub const MDBASE_CEL_RESERVED_BINDINGS: [&str; 16] = [
    "record",
    "raw",
    "present",
    "file",
    "note",
    "projection",
    "this",
    "values",
    "old",
    "operation",
    "event",
    "workflow",
    "trigger",
    "steps",
    "vars",
    "item",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbaseCelLimits {
    pub max_source_bytes: usize,
    pub max_lexical_tokens: usize,
    pub max_ast_depth: usize,
    pub max_ast_nodes: usize,
    pub max_evaluation_work: usize,
    pub max_value_bytes: usize,
    pub max_value_nodes: usize,
    pub max_collection_items: usize,
    pub max_link_traversal: usize,
}

impl Default for MdbaseCelLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 64 * 1024,
            max_lexical_tokens: 1_024,
            max_ast_depth: 100,
            max_ast_nodes: 1_024,
            max_evaluation_work: 100_000,
            max_value_bytes: 1024 * 1024,
            max_value_nodes: 50_000,
            max_collection_items: 2_048,
            max_link_traversal: 16,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MdbaseCelProgramStats {
    pub ast_depth: usize,
    pub ast_nodes: usize,
    pub estimated_work: usize,
}

#[derive(Debug, Default)]
struct ProjectionReads {
    names: BTreeSet<String>,
    dynamic: bool,
}

#[derive(Debug)]
pub struct MdbaseCelProgram {
    source: String,
    program: Program,
    stats: MdbaseCelProgramStats,
    projection_reads: ProjectionReads,
    uses_link_resolution: bool,
    sql_predicate: Option<super::MdbaseSqlPredicate>,
}

impl MdbaseCelProgram {
    /// Conservative scalar candidate predicate, not proof that CEL input checks
    /// or diagnostics may be skipped. Unsupported expressions remain residual.
    #[must_use]
    pub fn sql_predicate(&self) -> Option<&super::MdbaseSqlPredicate> {
        self.sql_predicate.as_ref()
    }

    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    #[must_use]
    pub const fn stats(&self) -> MdbaseCelProgramStats {
        self.stats
    }

    pub fn projection_dependencies(&self) -> impl Iterator<Item = &str> {
        self.projection_reads.names.iter().map(String::as_str)
    }

    /// Whether the expression indexes `projection` with a computed key, so
    /// its projection dependencies are not statically known.
    #[must_use]
    pub const fn reads_dynamic_projection(&self) -> bool {
        self.projection_reads.dynamic
    }

    /// Static dependency, including calls in branches that may not execute.
    #[must_use]
    pub fn requires_link_index(&self) -> bool {
        self.program.references().functions().contains(&"asFile")
    }

    /// Whether evaluation can consult collection link resolution, including
    /// `link()` without traversal. This is an execution dependency, not the
    /// lifecycle namespace-authorization classifier above.
    #[must_use]
    pub const fn uses_link_resolution(&self) -> bool {
        self.uses_link_resolution
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdbaseCelError {
    pub code: &'static str,
    pub message: String,
}

impl MdbaseCelError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn limit(name: &str, actual: usize, maximum: usize) -> Self {
        Self::new(
            "expression_limit_exceeded",
            format!("CEL {name} is {actual}, exceeding the limit of {maximum}"),
        )
    }
}

impl Display for MdbaseCelError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for MdbaseCelError {}

#[derive(Debug, Clone)]
pub struct MdbaseCelEngine {
    limits: MdbaseCelLimits,
}

impl Default for MdbaseCelEngine {
    fn default() -> Self {
        Self::new(MdbaseCelLimits::default())
    }
}

impl MdbaseCelEngine {
    #[must_use]
    pub const fn new(limits: MdbaseCelLimits) -> Self {
        Self { limits }
    }

    #[must_use]
    pub const fn limits(&self) -> MdbaseCelLimits {
        self.limits
    }

    pub fn compile(&self, source: &str) -> Result<MdbaseCelProgram, MdbaseCelError> {
        if source.len() > self.limits.max_source_bytes {
            return Err(MdbaseCelError::limit(
                "source size",
                source.len(),
                self.limits.max_source_bytes,
            ));
        }
        let lexical = inspect_source(source)?;
        if lexical.tokens > self.limits.max_lexical_tokens {
            return Err(MdbaseCelError::limit(
                "lexical token count",
                lexical.tokens,
                self.limits.max_lexical_tokens,
            ));
        }
        if lexical.depth > self.limits.max_ast_depth {
            return Err(MdbaseCelError::limit(
                "syntactic depth",
                lexical.depth,
                self.limits.max_ast_depth,
            ));
        }

        let expression = catch_unwind(AssertUnwindSafe(|| mdbase_cel_env().parser().parse(source)))
            .map_err(|_| {
                MdbaseCelError::new(
                    "expression_compile_error",
                    "CEL parser rejected malformed input",
                )
            })?
            .map_err(|error| MdbaseCelError::new("expression_compile_error", error.to_string()))?;
        let stats = inspect_ast(&expression, &self.limits)?;
        let mut projection_reads = ProjectionReads::default();
        collect_projection_dependencies(&expression, &mut projection_reads);
        let program = catch_unwind(AssertUnwindSafe(|| mdbase_cel_env().compile(source)))
            .map_err(|_| {
                MdbaseCelError::new(
                    "expression_compile_error",
                    "CEL compiler rejected malformed input",
                )
            })?
            .map_err(|error| MdbaseCelError::new("expression_compile_error", error.to_string()))?;
        let uses_link_resolution = {
            let references = program.references();
            let functions = references.functions();
            functions.contains(&"link") || functions.contains(&"asFile")
        };
        Ok(MdbaseCelProgram {
            sql_predicate: super::query_sql::prepare(&expression),
            source: source.to_string(),
            program,
            stats,
            projection_reads,
            uses_link_resolution,
        })
    }

    pub fn evaluate(
        &self,
        program: &MdbaseCelProgram,
        bindings: &BTreeMap<String, serde_json::Value>,
    ) -> Result<serde_json::Value, MdbaseCelError> {
        inspect_bindings(bindings, &self.limits)?;
        let mut context = mdbase_context();
        add_json_bindings(&mut context, bindings)?;
        let value = program.program.execute(&context).map_err(|error| {
            MdbaseCelError::new("expression_evaluation_error", error.to_string())
        })?;
        let value = value
            .json()
            .map_err(|error| MdbaseCelError::new("expression_result_error", error.to_string()))?;
        inspect_value(&value, &self.limits, "output")?;
        Ok(value)
    }

    pub fn evaluate_context(
        &self,
        program: &MdbaseCelProgram,
        evaluation: &MdbaseCelContext,
    ) -> Result<MdbaseCelEvaluation, MdbaseCelError> {
        let context = self.prepare_context_input(program, evaluation)?;

        self.execute_context(program, evaluation, context)
    }

    /// The same pre-execution checks used by ordinary CEL, including complete
    /// bindings unrelated to the predicate. SQL rejection cannot bypass these.
    pub(super) fn prepare_context_input(
        &self,
        program: &MdbaseCelProgram,
        evaluation: &MdbaseCelContext,
    ) -> Result<Context<'static, 'static>, MdbaseCelError> {
        evaluation.validate_program(program)?;
        inspect_bindings(&evaluation.bindings, &self.limits)?;
        let mut context = mdbase_context();
        add_json_bindings(&mut context, &evaluation.bindings)?;
        Ok(context)
    }

    fn execute_context(
        &self,
        program: &MdbaseCelProgram,
        evaluation: &MdbaseCelContext,
        mut context: Context<'_, '_>,
    ) -> Result<MdbaseCelEvaluation, MdbaseCelError> {
        add_mdbase_functions(
            &mut context,
            &evaluation.clock,
            evaluation.path.as_deref(),
            evaluation.link_index.as_ref(),
            self.link_budget(),
        );
        match program.program.execute(&context) {
            Ok(value) => {
                let value = value.json().map_err(|error| {
                    MdbaseCelError::new("expression_result_error", error.to_string())
                })?;
                inspect_value(&value, &self.limits, "output")?;
                Ok(MdbaseCelEvaluation {
                    value,
                    diagnostics: Vec::new(),
                })
            }
            Err(error) if evaluation.kind.yields_null_on_error() => Ok(MdbaseCelEvaluation {
                value: serde_json::Value::Null,
                diagnostics: vec![evaluation.diagnostic(
                    "expression_evaluation_error",
                    error.to_string(),
                    program.source(),
                )],
            }),
            Err(error) => Err(MdbaseCelError::new(
                evaluation.kind.failure_code(),
                format!("{} CEL expression failed: {error}", evaluation.kind.name()),
            )),
        }
    }

    pub fn evaluate_expression_value(
        &self,
        template: &serde_json::Value,
        evaluation: &MdbaseCelContext,
    ) -> Result<MdbaseCelEvaluation, MdbaseCelError> {
        let mut diagnostics = Vec::new();
        let value = self.evaluate_expression_value_inner(template, evaluation, &mut diagnostics)?;
        inspect_value(&value, &self.limits, "output")?;
        Ok(MdbaseCelEvaluation { value, diagnostics })
    }

    fn evaluate_expression_value_inner(
        &self,
        template: &serde_json::Value,
        evaluation: &MdbaseCelContext,
        diagnostics: &mut Vec<MdbaseDiagnostic>,
    ) -> Result<serde_json::Value, MdbaseCelError> {
        match template {
            serde_json::Value::Object(object)
                if object.len() == 1 && object.contains_key("$expr") =>
            {
                let source = object["$expr"].as_str().ok_or_else(|| {
                    MdbaseCelError::new(
                        "expression_compile_error",
                        "an expression object's `$expr` member must be a string",
                    )
                })?;
                let result = self.evaluate_context(&self.compile(source)?, evaluation)?;
                diagnostics.extend(result.diagnostics);
                Ok(result.value)
            }
            serde_json::Value::Object(object) => object
                .iter()
                .map(|(name, value)| {
                    self.evaluate_expression_value_inner(value, evaluation, diagnostics)
                        .map(|value| (name.clone(), value))
                })
                .collect::<Result<serde_json::Map<_, _>, _>>()
                .map(serde_json::Value::Object),
            serde_json::Value::Array(values) => values
                .iter()
                .map(|value| self.evaluate_expression_value_inner(value, evaluation, diagnostics))
                .collect::<Result<Vec<_>, _>>()
                .map(serde_json::Value::Array),
            value => Ok(value.clone()),
        }
    }

    #[must_use]
    pub const fn link_budget(&self) -> MdbaseCelLinkBudget {
        MdbaseCelLinkBudget {
            remaining: self.limits.max_link_traversal,
        }
    }
}

/// Named projections this expression reads: `projection.x` and
/// `projection["x"]` name `x`; `projection[key]` with any other key cannot be
/// resolved statically, so it is recorded as dynamic access.
fn collect_projection_dependencies(expression: &IdedExpr, dependencies: &mut ProjectionReads) {
    match &expression.expr {
        Expr::Select(select) => {
            if matches!(&select.operand.expr, Expr::Ident(name) if name == "projection") {
                dependencies.names.insert(select.field.clone());
            }
            collect_projection_dependencies(&select.operand, dependencies);
        }
        Expr::Call(call) => {
            if call.func_name == cel::common::ast::operators::INDEX
                && matches!(
                    call.args.first().map(|operand| &operand.expr),
                    Some(Expr::Ident(name)) if name == "projection"
                )
            {
                match call.args.get(1).map(|key| &key.expr) {
                    Some(Expr::Literal(cel::common::ast::LiteralValue::String(name))) => {
                        dependencies.names.insert(name.inner().to_string());
                    }
                    _ => dependencies.dynamic = true,
                }
            }
            if let Some(target) = &call.target {
                collect_projection_dependencies(target, dependencies);
            }
            for argument in &call.args {
                collect_projection_dependencies(argument, dependencies);
            }
        }
        Expr::Comprehension(comprehension) => {
            for child in [
                &comprehension.iter_range,
                &comprehension.accu_init,
                &comprehension.loop_cond,
                &comprehension.loop_step,
                &comprehension.result,
            ] {
                collect_projection_dependencies(child, dependencies);
            }
        }
        Expr::List(list) => {
            for child in &list.elements {
                collect_projection_dependencies(child, dependencies);
            }
        }
        Expr::Map(map) => {
            for child in entry_children(&map.entries) {
                collect_projection_dependencies(child, dependencies);
            }
        }
        Expr::Struct(map) => {
            for child in entry_children(&map.entries) {
                collect_projection_dependencies(child, dependencies);
            }
        }
        Expr::Ident(_) | Expr::Literal(_) | Expr::Unspecified => {}
    }
}

fn add_json_bindings(
    context: &mut Context<'_, '_>,
    bindings: &BTreeMap<String, serde_json::Value>,
) -> Result<(), MdbaseCelError> {
    for (name, value) in bindings {
        context
            .add_variable(name, CelJson(value))
            .map_err(|error| MdbaseCelError::new("expression_binding_error", error.to_string()))?;
    }
    Ok(())
}

/// JSON serialized for CEL with integral numbers as signed `int`.
///
/// `serde_json` emits every non-negative integer as `u64`, which CEL types as
/// `uint`, and CEL has no mixed `int`/`uint` arithmetic, so `priority * 2` or
/// `priority + 10` failed for every persisted number. YAML and JSON integers
/// are signed, so they bind as `int`; only values above `i64::MAX` stay
/// `uint`. Mixed comparisons and equality were already numeric.
struct CelJson<'a>(&'a serde_json::Value);

impl Serialize for CelJson<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            serde_json::Value::Number(number) => match number.as_i64() {
                Some(integer) => serializer.serialize_i64(integer),
                None => number.serialize(serializer),
            },
            serde_json::Value::Array(items) => serializer.collect_seq(items.iter().map(CelJson)),
            serde_json::Value::Object(members) => {
                serializer.collect_map(members.iter().map(|(name, value)| (name, CelJson(value))))
            }
            other => other.serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MdbaseCelContextKind {
    InferredMatch,
    QueryFilter,
    QueryProjection,
    QuerySummary,
    LifecycleGuard,
    WorkflowTrigger,
    WorkflowCondition,
    WorkflowStep,
    WorkflowRunPolicy,
}

impl MdbaseCelContextKind {
    const fn name(self) -> &'static str {
        match self {
            Self::InferredMatch => "inferred_match",
            Self::QueryFilter => "query_filter",
            Self::QueryProjection => "query_projection",
            Self::QuerySummary => "query_summary",
            Self::LifecycleGuard => "lifecycle_guard",
            Self::WorkflowTrigger => "workflow_trigger",
            Self::WorkflowCondition => "workflow_condition",
            Self::WorkflowStep => "workflow_step",
            Self::WorkflowRunPolicy => "workflow_run_policy",
        }
    }

    const fn yields_null_on_error(self) -> bool {
        matches!(
            self,
            Self::InferredMatch | Self::QueryFilter | Self::QueryProjection | Self::QuerySummary
        )
    }

    const fn failure_code(self) -> &'static str {
        match self {
            Self::LifecycleGuard => "lifecycle_expression_error",
            Self::WorkflowTrigger
            | Self::WorkflowCondition
            | Self::WorkflowStep
            | Self::WorkflowRunPolicy => "runtime_expression_error",
            Self::InferredMatch
            | Self::QueryFilter
            | Self::QueryProjection
            | Self::QuerySummary => "expression_evaluation_error",
        }
    }

    fn available_reserved(self) -> &'static [&'static str] {
        match self {
            Self::InferredMatch => &["record", "raw", "present", "file", "note"],
            Self::QueryFilter | Self::QueryProjection => &[
                "record",
                "raw",
                "present",
                "file",
                "note",
                "projection",
                "this",
            ],
            Self::QuerySummary => &["values"],
            Self::LifecycleGuard => &["record", "raw", "present", "old", "file", "operation"],
            Self::WorkflowTrigger | Self::WorkflowCondition | Self::WorkflowRunPolicy => {
                &["event", "workflow", "trigger", "vars"]
            }
            Self::WorkflowStep => &["event", "workflow", "trigger", "steps", "vars", "item"],
        }
    }
}

/// The timezone a collection uses when `mdbase.yaml` sets no
/// `settings.timezone`: the device's, from `TZ` when it names an IANA zone,
/// else the system setting, else UTC. Setting `settings.timezone` pins one
/// zone for every device that shares the collection.
#[must_use]
pub fn default_mdbase_timezone() -> String {
    let named = |name: &str| {
        let name = name.trim().trim_start_matches(':');
        crate::timefmt::time_zone(name).and_then(|zone| zone.iana_name().map(str::to_string))
    };
    std::env::var("TZ")
        .ok()
        .and_then(|value| named(&value))
        .or_else(|| {
            iana_time_zone::get_timezone()
                .ok()
                .and_then(|value| named(&value))
        })
        .unwrap_or_else(|| "UTC".to_string())
}

/// `configured`, or the device's timezone when the collection sets none.
#[must_use]
pub fn mdbase_timezone_or_default(configured: Option<&str>) -> String {
    configured.map_or_else(default_mdbase_timezone, str::to_string)
}

#[derive(Debug, Clone)]
pub struct MdbaseCelClock {
    now_utc: Timestamp,
    timezone: TimeZone,
}

impl MdbaseCelClock {
    pub fn new(now_utc: Timestamp, timezone: &str) -> Result<Self, MdbaseCelError> {
        let timezone = crate::timefmt::time_zone(timezone).ok_or_else(|| {
            MdbaseCelError::new(
                "expression_timezone_invalid",
                format!("`{timezone}` is not an IANA timezone identifier"),
            )
        })?;
        Ok(Self { now_utc, timezone })
    }

    #[must_use]
    pub const fn now_utc(&self) -> Timestamp {
        self.now_utc
    }

    #[must_use]
    pub fn timezone(&self) -> &str {
        self.timezone.iana_name().unwrap_or("UTC")
    }

    /// The clock's instant as RFC 3339 with milliseconds, in the
    /// collection's timezone: `Z` for UTC, a numeric offset otherwise.
    #[must_use]
    pub fn now_rfc3339(&self) -> String {
        if self.timezone() == "UTC" {
            return format!("{:.3}", self.now_utc);
        }
        self.now_utc
            .to_zoned(self.timezone.clone())
            .strftime("%Y-%m-%dT%H:%M:%S%.3f%:z")
            .to_string()
    }

    #[must_use]
    pub fn today(&self) -> String {
        self.now_utc
            .to_zoned(self.timezone.clone())
            .date()
            .strftime("%Y-%m-%d")
            .to_string()
    }
}

#[derive(Debug, Clone)]
pub struct MdbaseCelContext {
    kind: MdbaseCelContextKind,
    bindings: BTreeMap<String, serde_json::Value>,
    clock: MdbaseCelClock,
    path: Option<String>,
    link_index: Option<Arc<MdbaseCelLinkIndex>>,
}

#[derive(Debug, Clone)]
struct MdbaseCelLinkTarget {
    path: String,
    basename: String,
    id: Option<String>,
    file: serde_json::Value,
}

#[derive(Debug, Clone, Default)]
pub struct MdbaseCelLinkIndex {
    targets: Vec<MdbaseCelLinkTarget>,
}

impl MdbaseCelLinkIndex {
    #[must_use]
    pub fn new(records: &MdbaseRecordSet, id_field: &str) -> Self {
        Self {
            targets: records
                .records
                .iter()
                .map(|record| MdbaseCelLinkTarget {
                    path: record.path.clone(),
                    basename: record.file.basename.clone(),
                    id: record
                        .effective_frontmatter
                        .get(id_field)
                        .and_then(serde_json::Value::as_str)
                        .map(ToString::to_string),
                    file: file_value(record),
                })
                .collect(),
        }
    }
}

/// A query's invocation context record as bound to `this`.
///
/// Built once per execution, before any candidate is evaluated, from the
/// context record's own type fields: `this.missing` and `this.present.raw.x`
/// follow the context's schema, not each candidate's.
#[derive(Debug, Clone, PartialEq)]
pub struct MdbaseCelInvocationContext {
    value: serde_json::Value,
}

impl MdbaseCelInvocationContext {
    #[must_use]
    pub fn new(
        record: &MdbaseRecordDocument,
        known_fields: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            value: invocation_context_value(
                record,
                &known_fields.into_iter().collect::<BTreeSet<_>>(),
            ),
        }
    }
}

impl MdbaseCelContext {
    pub fn query(
        kind: MdbaseCelContextKind,
        record: &MdbaseRecordDocument,
        known_fields: impl IntoIterator<Item = String>,
        projection: serde_json::Value,
        invocation_context: Option<&MdbaseCelInvocationContext>,
        clock: MdbaseCelClock,
    ) -> Result<Self, MdbaseCelError> {
        if !matches!(
            kind,
            MdbaseCelContextKind::QueryFilter | MdbaseCelContextKind::QueryProjection
        ) {
            return Err(MdbaseCelError::new(
                "expression_context_invalid",
                "query bindings require a query filter or projection context",
            ));
        }
        let known_fields = known_fields.into_iter().collect::<BTreeSet<_>>();
        let mut bindings = record_bindings(record, &known_fields, false);
        bindings.insert("projection".to_string(), projection);
        bindings.insert(
            "this".to_string(),
            invocation_context.map_or(serde_json::Value::Null, |context| context.value.clone()),
        );
        Ok(Self {
            kind,
            bindings,
            clock,
            path: Some(record.path.clone()),
            link_index: None,
        })
    }

    pub fn inferred_match(
        record: &MdbaseRecordDocument,
        known_fields: impl IntoIterator<Item = String>,
        clock: MdbaseCelClock,
    ) -> Self {
        let known_fields = known_fields.into_iter().collect::<BTreeSet<_>>();
        Self {
            kind: MdbaseCelContextKind::InferredMatch,
            bindings: record_bindings(record, &known_fields, true),
            clock,
            path: Some(record.path.clone()),
            link_index: None,
        }
    }

    pub fn inferred_candidate(
        path: &str,
        frontmatter: &serde_json::Value,
        body: &str,
        known_fields: impl IntoIterator<Item = String>,
        clock: MdbaseCelClock,
    ) -> Self {
        let known_fields = known_fields.into_iter().collect::<BTreeSet<_>>();
        let raw = materialize_record_fields(frontmatter, &known_fields);
        let present = presence_map(frontmatter, &known_fields);
        let file = candidate_file_value(path, frontmatter, body);
        let mut bindings = BTreeMap::from([
            ("record".to_string(), raw.clone()),
            ("note".to_string(), raw.clone()),
            ("raw".to_string(), raw.clone()),
            (
                "present".to_string(),
                serde_json::json!({"raw": present.clone(), "record": present}),
            ),
            ("file".to_string(), file),
        ]);
        if let Some(fields) = raw.as_object() {
            for (name, value) in fields {
                if !MDBASE_CEL_RESERVED_BINDINGS.contains(&name.as_str()) {
                    bindings.insert(name.clone(), value.clone());
                }
            }
        }
        Self {
            kind: MdbaseCelContextKind::InferredMatch,
            bindings,
            clock,
            path: Some(path.to_string()),
            link_index: None,
        }
    }

    /// Bind a lifecycle guard to persisted draft/old fields. Read defaults must
    /// not become lifecycle input, and reserved names cannot be shadowed by
    /// user frontmatter. Known-but-missing fields evaluate as null while the
    /// presence maps retain the distinction from explicitly persisted null.
    pub fn lifecycle_guard(
        draft: &serde_json::Value,
        old: Option<&serde_json::Value>,
        file: serde_json::Value,
        operation: serde_json::Value,
        known_fields: impl IntoIterator<Item = String>,
        clock: MdbaseCelClock,
    ) -> Self {
        let known_fields = known_fields.into_iter().collect::<BTreeSet<_>>();
        let raw = materialize_record_fields(draft, &known_fields);
        let present = presence_map(draft, &known_fields);
        let path = file
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let mut bindings = BTreeMap::from([
            ("record".to_string(), raw.clone()),
            ("raw".to_string(), raw.clone()),
            (
                "present".to_string(),
                serde_json::json!({"raw": present.clone(), "record": present}),
            ),
            (
                "old".to_string(),
                old.map_or(serde_json::Value::Null, |old| {
                    materialize_record_fields(old, &known_fields)
                }),
            ),
            ("file".to_string(), file),
            ("operation".to_string(), operation),
        ]);
        if let Some(fields) = raw.as_object() {
            for (name, value) in fields {
                if !MDBASE_CEL_RESERVED_BINDINGS.contains(&name.as_str()) {
                    bindings.insert(name.clone(), value.clone());
                }
            }
        }
        Self {
            kind: MdbaseCelContextKind::LifecycleGuard,
            bindings,
            clock,
            path,
            link_index: None,
        }
    }

    pub fn system(
        kind: MdbaseCelContextKind,
        bindings: BTreeMap<String, serde_json::Value>,
        clock: MdbaseCelClock,
    ) -> Result<Self, MdbaseCelError> {
        for name in bindings.keys() {
            if MDBASE_CEL_RESERVED_BINDINGS.contains(&name.as_str())
                && !kind.available_reserved().contains(&name.as_str())
            {
                return Err(MdbaseCelError::new(
                    "expression_context_binding_unavailable",
                    format!("`{name}` is unavailable in the {} context", kind.name()),
                ));
            }
        }
        Ok(Self {
            kind,
            bindings,
            clock,
            path: None,
            link_index: None,
        })
    }

    #[must_use]
    pub fn with_link_index(mut self, link_index: Arc<MdbaseCelLinkIndex>) -> Self {
        self.link_index = Some(link_index);
        self
    }

    fn validate_program(&self, program: &MdbaseCelProgram) -> Result<(), MdbaseCelError> {
        let references = program.program.references();
        for name in MDBASE_CEL_RESERVED_BINDINGS {
            if references.has_variable(name) && !self.kind.available_reserved().contains(&name) {
                return Err(MdbaseCelError::new(
                    "expression_context_binding_unavailable",
                    format!(
                        "`{name}` is unavailable in the {} context",
                        self.kind.name()
                    ),
                ));
            }
        }
        Ok(())
    }

    fn diagnostic(&self, code: &str, message: String, source: &str) -> MdbaseDiagnostic {
        MdbaseDiagnostic {
            severity: MdbaseDiagnosticLevel::Error,
            code: code.to_string(),
            message,
            path: self.path.clone(),
            field: None,
            type_name: None,
            schema_location: None,
            details: Some(serde_json::json!({
                "context": self.kind.name(),
                "source": source,
            })),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MdbaseCelEvaluation {
    pub value: serde_json::Value,
    pub diagnostics: Vec<MdbaseDiagnostic>,
}

fn record_bindings(
    record: &MdbaseRecordDocument,
    known_fields: &BTreeSet<String>,
    raw_top_level: bool,
) -> BTreeMap<String, serde_json::Value> {
    let raw = materialize_record_fields(&record.frontmatter, known_fields);
    let effective = if raw_top_level {
        raw.clone()
    } else {
        materialize_record_fields(&record.effective_frontmatter, known_fields)
    };
    let present = serde_json::json!({
        "raw": presence_map(&record.frontmatter, known_fields),
        "record": if raw_top_level {
            presence_map(&record.frontmatter, known_fields)
        } else {
            presence_map(&record.effective_frontmatter, known_fields)
        },
    });
    let file = file_value(record);
    let mut bindings = BTreeMap::from([
        ("record".to_string(), effective.clone()),
        ("note".to_string(), effective.clone()),
        ("raw".to_string(), raw),
        ("present".to_string(), present),
        ("file".to_string(), file),
    ]);
    if let Some(fields) = effective.as_object() {
        for (name, value) in fields {
            if !MDBASE_CEL_RESERVED_BINDINGS.contains(&name.as_str()) {
                bindings.insert(name.clone(), value.clone());
            }
        }
    }
    bindings
}

fn invocation_context_value(
    record: &MdbaseRecordDocument,
    known_fields: &BTreeSet<String>,
) -> serde_json::Value {
    let mut value = materialize_record_fields(&record.effective_frontmatter, known_fields)
        .as_object()
        .cloned()
        .unwrap_or_default();
    let effective = materialize_record_fields(&record.effective_frontmatter, known_fields);
    value.insert("record".to_string(), effective.clone());
    value.insert("note".to_string(), effective);
    value.insert(
        "raw".to_string(),
        materialize_record_fields(&record.frontmatter, known_fields),
    );
    value.insert(
        "present".to_string(),
        serde_json::json!({
            "raw": presence_map(&record.frontmatter, known_fields),
            "record": presence_map(&record.effective_frontmatter, known_fields),
        }),
    );
    value.insert("file".to_string(), file_value(record));
    serde_json::Value::Object(value)
}

fn materialize_record_fields(
    value: &serde_json::Value,
    known_fields: &BTreeSet<String>,
) -> serde_json::Value {
    let mut fields = value.as_object().cloned().unwrap_or_default();
    for field in known_fields {
        fields
            .entry(field.clone())
            .or_insert(serde_json::Value::Null);
    }
    serde_json::Value::Object(fields)
}

fn presence_map(value: &serde_json::Value, known_fields: &BTreeSet<String>) -> serde_json::Value {
    let present = value.as_object();
    let mut fields = known_fields
        .iter()
        .map(|field| {
            (
                field.clone(),
                serde_json::Value::Bool(present.is_some_and(|value| value.contains_key(field))),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    if let Some(present) = present {
        for field in present.keys() {
            fields.insert(field.clone(), serde_json::Value::Bool(true));
        }
    }
    serde_json::Value::Object(fields)
}

/// Shared file binding for query and authorized mutation-time CEL contexts.
#[must_use]
/// Scope-independent evidence that a record's query filter input passes the
/// CEL input checks, computed from the unrestricted post-overlay record. Only
/// link resolution varies by scope; its bytes are bounded per link at use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbaseQueryInputEvidence {
    /// Binding conversion succeeded for these exact values.
    pub converted: bool,
    pub bytes: usize,
    pub nodes: usize,
    pub width: usize,
    pub links: usize,
}

impl MdbaseQueryInputEvidence {
    /// Whether every scope's filter input for this record passes `limits`,
    /// given the longest record path the collection could resolve a link to.
    #[must_use]
    pub fn passes(&self, limits: &MdbaseCelLimits, max_path_bytes: usize) -> bool {
        // JSON escaping expands a path at most sixfold; the resolution name and
        // quoting differ by a small constant.
        let per_link = max_path_bytes.saturating_mul(6).saturating_add(64);
        self.converted
            && self.nodes <= limits.max_value_nodes
            && self.width <= limits.max_collection_items
            && self
                .bytes
                .saturating_add(self.links.saturating_mul(per_link))
                <= limits.max_value_bytes
    }
}

/// Measure the exact query-filter bindings `record` produces (empty projection,
/// no invocation context) without evaluating any expression.
pub fn mdbase_query_input_evidence(
    record: &MdbaseRecordDocument,
    types: &super::MdbaseTypeRegistry,
) -> MdbaseQueryInputEvidence {
    let known_fields = record
        .types
        .iter()
        .filter_map(|name| types.get(name))
        .filter_map(|definition| definition.schema.get("properties")?.as_object())
        .flat_map(serde_json::Map::keys)
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut bindings = record_bindings(record, &known_fields, false);
    bindings.insert("projection".to_string(), serde_json::json!({}));
    bindings.insert("this".to_string(), serde_json::Value::Null);
    let converted = add_json_bindings(&mut mdbase_context(), &bindings).is_ok();
    let (bytes, nodes, width) = measure_bindings(&bindings).unwrap_or((usize::MAX, 0, 0));
    MdbaseQueryInputEvidence {
        converted,
        bytes,
        nodes,
        width,
        links: record.links.len(),
    }
}

#[must_use]
pub fn mdbase_cel_file_value(record: &MdbaseRecordDocument) -> serde_json::Value {
    let links = record
        .links
        .iter()
        .filter(|link| !link.embed)
        .collect::<Vec<_>>();
    let embeds = record
        .links
        .iter()
        .filter(|link| link.embed)
        .collect::<Vec<_>>();
    serde_json::json!({
        "path": record.path,
        "name": record.file.name,
        "basename": record.file.basename,
        "ext": record.file.ext,
        "folder": record.file.folder,
        "size": record.file.size,
        "mtime": record.file.mtime,
        "ctime": record.file.ctime,
        "body": record.body,
        "tags": record.tags,
        "links": links,
        "embeds": embeds,
    })
}

fn file_value(record: &MdbaseRecordDocument) -> serde_json::Value {
    mdbase_cel_file_value(record)
}

fn candidate_file_value(
    path: &str,
    frontmatter: &serde_json::Value,
    body: &str,
) -> serde_json::Value {
    let (folder, name) = path
        .rsplit_once('/')
        .map_or(("", path), |(folder, name)| (folder, name));
    let (basename, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    serde_json::json!({
        "path": path,
        "name": name,
        "basename": basename,
        "ext": ext,
        "folder": folder,
        "size": null,
        "mtime": null,
        "ctime": null,
        "body": body,
        "tags": collect_tags(frontmatter, body),
        "links": [],
        "embeds": [],
    })
}

fn collect_tags(frontmatter: &serde_json::Value, body: &str) -> BTreeSet<String> {
    let mut tags = BTreeSet::new();
    if let Some(value) = frontmatter.get("tags") {
        match value {
            serde_json::Value::String(value) => {
                tags.extend(value.split([',', ' ']).filter_map(normalize_tag));
            }
            serde_json::Value::Array(values) => {
                tags.extend(
                    values
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .filter_map(normalize_tag),
                );
            }
            _ => {}
        }
    }
    tags.extend(
        crate::parser::parse_document(body, &crate::config::VaultConfig::default())
            .tags
            .into_iter()
            .map(|tag| tag.tag_text),
    );
    tags
}

fn normalize_tag(value: &str) -> Option<String> {
    let value = value.trim().trim_start_matches('#');
    (!value.is_empty()).then(|| value.to_string())
}

/// The private function `duration(string)` calls after macro expansion.
const MDBASE_DURATION_FUNCTION: &str = "mdbaseDuration";

/// The environment shared by every mdbase program and evaluation: the CEL
/// standard library plus a `duration` macro. The standard `duration` parses
/// Go-style strings (`1h30m`); the mdbase profile requires ISO 8601 (`P1D`,
/// `PT30M`), so calls are rewritten to [`MDBASE_DURATION_FUNCTION`] at parse
/// time. Built once: a fresh standard environment per evaluation is costly.
fn mdbase_cel_env() -> Arc<Env> {
    static ENV: OnceLock<Arc<Env>> = OnceLock::new();
    Arc::clone(ENV.get_or_init(|| {
        let mut env = Env::stdlib();
        env.add_macro(Macro::global(
            "duration",
            1,
            |helper, _target, arguments| {
                Ok(Some(helper.next_expr(Expr::Call(CallExpr {
                    func_name: MDBASE_DURATION_FUNCTION.to_string(),
                    target: None,
                    args: std::mem::take(arguments),
                }))))
            },
        ))
        .expect("the standard library declares no duration macro");
        Arc::new(env)
    }))
}

/// A context on the shared environment. `duration` is part of the language,
/// so every context resolves it, not only those with mdbase host functions.
fn mdbase_context() -> Context<'static, 'static> {
    let mut context = Context::with_env(mdbase_cel_env());
    context
        .add_function(MDBASE_DURATION_FUNCTION, iso8601_duration)
        .expect("the duration implementation does not shadow a standard overload");
    context
}

fn add_mdbase_functions(
    context: &mut Context<'_, '_>,
    clock: &MdbaseCelClock,
    source_path: Option<&str>,
    link_index: Option<&Arc<MdbaseCelLinkIndex>>,
    link_budget: MdbaseCelLinkBudget,
) {
    // cel's timestamps are chrono values; this is the only place Vulcan's
    // clock crosses into them.
    let now = chrono::DateTime::from_timestamp(
        clock.now_utc.as_second(),
        u32::try_from(clock.now_utc.subsec_nanosecond()).unwrap_or(0),
    )
    .unwrap_or_default()
    .fixed_offset();
    let today = Arc::new(clock.today());
    // Names that clash with standard overloads are rejected; none of these
    // do, so a failure is a programming error caught by every evaluation test.
    let register = |result: Result<(), cel::DeclarationError>| {
        result.expect("mdbase functions do not shadow standard overloads");
    };
    register(context.add_function("now", move || now));
    register(context.add_function("today", move || Arc::clone(&today)));
    register(context.add_function("inFolder", file_in_folder));
    register(context.add_function("hasTag", file_has_tag));
    register(context.add_function("hasLink", file_has_link));
    register(context.add_function("asLink", file_as_link));

    let source_path = source_path.unwrap_or_default().to_string();
    // The index is an immutable, caller-authorized snapshot. Capturing its Arc
    // keeps each expression from copying every target's metadata and links.
    let index = link_index.cloned().unwrap_or_default();
    let link_index = Arc::clone(&index);
    let link_source = source_path.clone();
    register(context.add_function("link", move |value: Arc<String>| {
        cel_link_from_string(&value, &link_source, &link_index)
    }));
    let budget = Arc::new(Mutex::new(link_budget));
    register(
        context.add_function("asFile", move |This(link): This<Value>| {
            link_as_file(&link, &source_path, &index, &budget)
        }),
    );
}

fn file_in_folder(This(file): This<Value>, folder: Arc<String>) -> Result<bool, ExecutionError> {
    let path = file_member_string(&file, "path", "inFolder")?;
    let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
    let folder = take_arc_string(folder);
    let folder = folder.trim_matches('/');
    Ok(folder.is_empty() || parent == folder || parent.starts_with(&format!("{folder}/")))
}

fn file_has_tag(This(file): This<Value>, tag: Arc<String>) -> Result<bool, ExecutionError> {
    let Value::Map(file) = file else {
        return Err(ExecutionError::function_error(
            "hasTag",
            "target is not an mdbase file object",
        ));
    };
    let tag = take_arc_string(tag);
    let wanted = tag.trim().trim_start_matches('#');
    let Some(Value::List(tags)) = file.get(&cel::objects::Key::from("tags")) else {
        return Ok(false);
    };
    Ok(tags.iter().any(|value| {
        let Value::String(value) = value else {
            return false;
        };
        value.as_str() == wanted || value.starts_with(&format!("{wanted}/"))
    }))
}

#[allow(clippy::needless_pass_by_value)] // CEL's dynamic argument extractor yields owned Values.
fn file_has_link(This(file): This<Value>, wanted: Value) -> Result<bool, ExecutionError> {
    let Value::Map(file) = file else {
        return Err(ExecutionError::function_error(
            "hasLink",
            "target is not an mdbase file object",
        ));
    };
    let wanted = link_comparison_values(&wanted);
    let Some(Value::List(links)) = file.get(&cel::objects::Key::from("links")) else {
        return Ok(false);
    };
    Ok(links.iter().any(|link| {
        let candidates = link_comparison_values(link);
        wanted.iter().any(|wanted| candidates.contains(wanted))
    }))
}

fn file_as_link(This(file): This<Value>) -> Result<Value, ExecutionError> {
    let path = file_member_string(&file, "path", "asLink")?;
    cel_link_value(MdbaseLink {
        raw: path.to_string(),
        target: path.to_string(),
        alias: None,
        anchor: None,
        format: MdbaseLinkFormat::Path,
        is_relative: false,
        source: super::MdbaseLinkSource::Body,
        field: None,
        target_type: None,
        validate_exists: false,
        embed: false,
        resolved_path: Some(path.to_string()),
        resolution: MdbaseLinkResolution::Resolved,
    })
}

fn cel_link_from_string(
    value: &str,
    source_path: &str,
    index: &MdbaseCelLinkIndex,
) -> Result<Value, ExecutionError> {
    let mut link = parse_mdbase_link_value(value)
        .ok_or_else(|| ExecutionError::function_error("link", "link value must not be empty"))?;
    if let Some(path) = resolve_cel_link_path(&link, source_path, index) {
        link.resolved_path = Some(path);
        link.resolution = MdbaseLinkResolution::Resolved;
    }
    cel_link_value(link)
}

fn cel_link_value(link: MdbaseLink) -> Result<Value, ExecutionError> {
    cel::to_value(link).map_err(|error| ExecutionError::function_error("link", error.to_string()))
}

fn link_as_file(
    link: &Value,
    source_path: &str,
    index: &MdbaseCelLinkIndex,
    budget: &Mutex<MdbaseCelLinkBudget>,
) -> Result<Value, ExecutionError> {
    budget
        .lock()
        .map_err(|_| ExecutionError::function_error("asFile", "link budget lock failed"))?
        .consume()
        .map_err(|error| ExecutionError::function_error("asFile", error.message))?;
    let Some(path) = link_member_string(link, "resolved_path").or_else(|| {
        let target = link_member_string(link, "target")?;
        let parsed = parse_mdbase_link_value(&target)?;
        resolve_cel_link_path(&parsed, source_path, index)
    }) else {
        return Ok(Value::Null);
    };
    index
        .targets
        .iter()
        .find(|target| target.path == path)
        .map_or(Ok(Value::Null), |target| {
            cel::to_value(CelJson(&target.file))
                .map_err(|error| ExecutionError::function_error("asFile", error.to_string()))
        })
}

fn resolve_cel_link_path(
    link: &MdbaseLink,
    source_path: &str,
    index: &MdbaseCelLinkIndex,
) -> Option<String> {
    let simple_wikilink = link.format == MdbaseLinkFormat::Wikilink
        && !link.target.contains('/')
        && !link.target.starts_with('.');
    if simple_wikilink {
        let ids = index
            .targets
            .iter()
            .filter(|target| target.id.as_deref() == Some(link.target.as_str()))
            .collect::<Vec<_>>();
        if ids.len() == 1 {
            return Some(ids[0].path.clone());
        }
        if ids.len() > 1 {
            return None;
        }
        let source_folder = source_path
            .rsplit_once('/')
            .map_or("", |(folder, _)| folder);
        let wanted = link.target.strip_suffix(".md").unwrap_or(&link.target);
        let mut filenames = index
            .targets
            .iter()
            .filter(|target| target.basename == wanted)
            .collect::<Vec<_>>();
        filenames.sort_by(|left, right| {
            let left_folder = left.path.rsplit_once('/').map_or("", |(folder, _)| folder);
            let right_folder = right.path.rsplit_once('/').map_or("", |(folder, _)| folder);
            (left_folder != source_folder)
                .cmp(&(right_folder != source_folder))
                .then_with(|| left.path.len().cmp(&right.path.len()))
                .then_with(|| left.path.cmp(&right.path))
        });
        return filenames.first().map(|target| target.path.clone());
    }
    let candidate = normalize_cel_link_path(source_path, &link.target)?;
    let candidates = if std::path::Path::new(&candidate)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    {
        vec![candidate]
    } else {
        vec![candidate.clone(), format!("{candidate}.md")]
    };
    candidates
        .into_iter()
        .find(|candidate| index.targets.iter().any(|target| target.path == *candidate))
}

fn normalize_cel_link_path(source_path: &str, target: &str) -> Option<String> {
    let mut components = Vec::new();
    if !target.starts_with('/') {
        if let Some((folder, _)) = source_path.rsplit_once('/') {
            components.extend(folder.split('/').filter(|value| !value.is_empty()));
        }
    }
    for component in target.trim_start_matches('/').split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop()?;
            }
            value if value.contains(['\\', '\0']) => return None,
            value => components.push(value),
        }
    }
    (!components.is_empty()).then(|| components.join("/"))
}

fn link_comparison_values(value: &Value) -> Vec<String> {
    match value {
        Value::String(value) => vec![value.to_string()],
        Value::Map(_) => ["resolved_path", "target", "raw"]
            .into_iter()
            .filter_map(|member| link_member_string(value, member))
            .collect(),
        _ => Vec::new(),
    }
}

fn link_member_string(value: &Value, member: &str) -> Option<String> {
    let Value::Map(value) = value else {
        return None;
    };
    match value.get(&cel::objects::Key::from(member)) {
        Some(Value::String(value)) => Some(value.to_string()),
        _ => None,
    }
}

fn file_member_string(
    file: &Value,
    member: &str,
    function: &str,
) -> Result<Arc<String>, ExecutionError> {
    let Value::Map(file) = file else {
        return Err(ExecutionError::function_error(
            function,
            "target is not an mdbase file object",
        ));
    };
    match file.get(&cel::objects::Key::from(member)) {
        Some(Value::String(value)) => Ok(Arc::clone(value)),
        _ => Err(ExecutionError::function_error(
            function,
            format!("file.{member} is not a string"),
        )),
    }
}

fn iso8601_duration(value: Arc<String>) -> Result<chrono::Duration, ExecutionError> {
    let value = take_arc_string(value);
    parse_iso8601_duration(&value)
        .ok_or_else(|| ExecutionError::function_error("duration", "invalid ISO 8601 duration"))
}

fn take_arc_string(value: Arc<String>) -> String {
    Arc::try_unwrap(value).unwrap_or_else(|value| (*value).clone())
}

fn parse_iso8601_duration(source: &str) -> Option<chrono::Duration> {
    let (sign, source) = source
        .strip_prefix('-')
        .map_or((1_i64, source), |rest| (-1, rest));
    let source = source.strip_prefix('P')?;
    let mut in_time = false;
    let mut number_start = 0_usize;
    let mut total_nanos = 0_i128;
    let mut saw_component = false;
    let chars = source.char_indices().collect::<Vec<_>>();
    let mut index = 0_usize;
    while index < chars.len() {
        let (offset, character) = chars[index];
        if character == 'T' {
            if offset != number_start || in_time {
                return None;
            }
            in_time = true;
            number_start = offset + 1;
            index += 1;
            continue;
        }
        if character.is_ascii_digit() || character == '.' {
            index += 1;
            continue;
        }
        if offset == number_start {
            return None;
        }
        let number = &source[number_start..offset];
        let unit_nanos = match (in_time, character) {
            (false, 'W') => 7_i128 * 86_400 * 1_000_000_000,
            (false, 'D') => 86_400_i128 * 1_000_000_000,
            (true, 'H') => 3_600_i128 * 1_000_000_000,
            (true, 'M') => 60_i128 * 1_000_000_000,
            (true, 'S') => 1_000_000_000_i128,
            _ => return None,
        };
        let component = if character == 'S' {
            decimal_seconds_to_nanos(number)?
        } else {
            i128::from(number.parse::<u64>().ok()?).checked_mul(unit_nanos)?
        };
        total_nanos = total_nanos.checked_add(component)?;
        saw_component = true;
        number_start = offset + character.len_utf8();
        index += 1;
    }
    if !saw_component || number_start != source.len() {
        return None;
    }
    let total_nanos = i64::try_from(total_nanos).ok()?.checked_mul(sign)?;
    Some(chrono::Duration::nanoseconds(total_nanos))
}

fn decimal_seconds_to_nanos(source: &str) -> Option<i128> {
    let (seconds, fraction) = source.split_once('.').unwrap_or((source, ""));
    if seconds.is_empty() || fraction.len() > 9 || !fraction.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let seconds = i128::from(seconds.parse::<u64>().ok()?).checked_mul(1_000_000_000)?;
    let fraction = if fraction.is_empty() {
        0
    } else {
        let value = fraction.parse::<u64>().ok()?;
        i128::from(value).checked_mul(10_i128.pow(u32::try_from(9 - fraction.len()).ok()?))?
    };
    seconds.checked_add(fraction)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MdbaseCelLinkBudget {
    remaining: usize,
}

impl MdbaseCelLinkBudget {
    pub fn consume(&mut self) -> Result<(), MdbaseCelError> {
        self.remaining = self.remaining.checked_sub(1).ok_or_else(|| {
            MdbaseCelError::new(
                "expression_link_traversal_limit",
                "CEL link traversal budget is exhausted",
            )
        })?;
        Ok(())
    }

    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.remaining
    }
}

#[derive(Debug, Default)]
struct LexicalStats {
    tokens: usize,
    depth: usize,
}

fn inspect_source(source: &str) -> Result<LexicalStats, MdbaseCelError> {
    let mut stats = LexicalStats::default();
    let mut current_depth = 0_usize;
    let mut identifier = false;
    let mut quote = None;
    let mut escaped = false;
    for character in source.chars() {
        if let Some(delimiter) = quote {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == delimiter {
                quote = None;
            }
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
            stats.tokens = stats.tokens.saturating_add(1);
            identifier = false;
        } else if character.is_alphanumeric() || character == '_' {
            if !identifier {
                stats.tokens = stats.tokens.saturating_add(1);
                identifier = true;
            }
        } else {
            identifier = false;
            if matches!(character, '(' | '[' | '{') {
                current_depth = current_depth.saturating_add(1);
                stats.depth = stats.depth.max(current_depth);
                stats.tokens = stats.tokens.saturating_add(1);
            } else if matches!(character, ')' | ']' | '}') {
                current_depth = current_depth.saturating_sub(1);
                stats.tokens = stats.tokens.saturating_add(1);
            } else if !character.is_whitespace() {
                stats.tokens = stats.tokens.saturating_add(1);
            }
        }
    }
    if quote.is_some() {
        return Err(MdbaseCelError::new(
            "expression_compile_error",
            "unterminated string literal",
        ));
    }
    Ok(stats)
}

fn inspect_ast(
    expression: &IdedExpr,
    limits: &MdbaseCelLimits,
) -> Result<MdbaseCelProgramStats, MdbaseCelError> {
    let (nodes, depth, work) = ast_cost(expression, 1, limits)?;
    if nodes > limits.max_ast_nodes {
        return Err(MdbaseCelError::limit(
            "AST node count",
            nodes,
            limits.max_ast_nodes,
        ));
    }
    if depth > limits.max_ast_depth {
        return Err(MdbaseCelError::limit(
            "AST depth",
            depth,
            limits.max_ast_depth,
        ));
    }
    if work > limits.max_evaluation_work {
        return Err(MdbaseCelError::limit(
            "estimated evaluation work",
            work,
            limits.max_evaluation_work,
        ));
    }
    Ok(MdbaseCelProgramStats {
        ast_depth: depth,
        ast_nodes: nodes,
        estimated_work: work,
    })
}

fn ast_cost(
    expression: &IdedExpr,
    depth: usize,
    limits: &MdbaseCelLimits,
) -> Result<(usize, usize, usize), MdbaseCelError> {
    if depth > limits.max_ast_depth {
        return Err(MdbaseCelError::limit(
            "AST depth",
            depth,
            limits.max_ast_depth,
        ));
    }
    let children = match &expression.expr {
        Expr::Call(call) => call
            .target
            .iter()
            .map(AsRef::as_ref)
            .chain(call.args.iter())
            .collect(),
        Expr::Comprehension(comprehension) => {
            let range = ast_cost(&comprehension.iter_range, depth + 1, limits)?;
            let init = ast_cost(&comprehension.accu_init, depth + 1, limits)?;
            let condition = ast_cost(&comprehension.loop_cond, depth + 1, limits)?;
            let step = ast_cost(&comprehension.loop_step, depth + 1, limits)?;
            let result = ast_cost(&comprehension.result, depth + 1, limits)?;
            let nodes = 1_usize
                .saturating_add(range.0)
                .saturating_add(init.0)
                .saturating_add(condition.0)
                .saturating_add(step.0)
                .saturating_add(result.0);
            let iteration = condition.2.saturating_add(step.2);
            let work = 1_usize
                .saturating_add(range.2)
                .saturating_add(init.2)
                .saturating_add(iteration.saturating_mul(limits.max_collection_items))
                .saturating_add(result.2);
            return Ok((
                nodes,
                [range.1, init.1, condition.1, step.1, result.1]
                    .into_iter()
                    .max()
                    .unwrap_or(depth),
                work,
            ));
        }
        Expr::List(list) => list.elements.iter().collect(),
        Expr::Map(map) => entry_children(&map.entries),
        Expr::Select(select) => vec![select.operand.as_ref()],
        Expr::Struct(structure) => entry_children(&structure.entries),
        Expr::Ident(_) | Expr::Literal(_) | Expr::Unspecified => Vec::new(),
    };
    let mut nodes = 1_usize;
    let mut maximum_depth = depth;
    let mut work = 1_usize;
    for child in children {
        let child = ast_cost(child, depth + 1, limits)?;
        nodes = nodes.saturating_add(child.0);
        maximum_depth = maximum_depth.max(child.1);
        work = work.saturating_add(child.2);
    }
    Ok((nodes, maximum_depth, work))
}

fn entry_children(entries: &[IdedEntryExpr]) -> Vec<&IdedExpr> {
    entries
        .iter()
        .flat_map(|entry| match &entry.expr {
            EntryExpr::StructField(field) => vec![&field.value],
            EntryExpr::MapEntry(entry) => vec![&entry.key, &entry.value],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_dependency_includes_link_without_changing_traversal_scope() {
        let engine = MdbaseCelEngine::default();
        for (source, expected) in [
            ("'link' == 'asFile'", false),
            ("file.basename == 'link'", false),
            ("file.asLink()", false),
            ("link('target')", true),
            ("false && link('target') != null", true),
            ("record.target.asFile()", true),
            ("[1].map(i, link('target'))", true),
        ] {
            assert_eq!(
                engine.compile(source).unwrap().uses_link_resolution(),
                expected,
                "{source}"
            );
        }
        // Do not silently widen the separately reviewed lifecycle scope rule.
        assert!(!engine
            .compile("link('target')")
            .unwrap()
            .requires_link_index());
    }

    #[test]
    fn duration_is_iso_8601_everywhere_including_nested_calls() {
        let engine = MdbaseCelEngine::default();
        let evaluate = |source: &str| {
            engine
                .compile(source)
                .and_then(|program| engine.evaluate(&program, &BTreeMap::new()))
        };
        for (source, expected) in [
            ("duration('P1D') == duration('PT24H')", true),
            ("[duration('PT1H')].all(d, d == duration('PT60M'))", true),
            ("duration('P1DT2H') > duration('P1D')", true),
        ] {
            assert_eq!(
                evaluate(source).unwrap(),
                serde_json::json!(expected),
                "{source}"
            );
        }
        // The standard library's Go-style strings are not portable mdbase durations.
        for source in ["duration('1h30m')", "duration('P1Y')", "duration(1)"] {
            assert!(evaluate(source).is_err(), "{source}");
        }
    }

    #[test]
    fn persisted_integers_support_int_arithmetic_and_keep_numeric_comparisons() {
        let engine = MdbaseCelEngine::default();
        let bindings = BTreeMap::from([
            ("priority".to_string(), serde_json::json!(3)),
            ("debt".to_string(), serde_json::json!(-2)),
            ("ratio".to_string(), serde_json::json!(1.5)),
            ("huge".to_string(), serde_json::json!(u64::MAX)),
            ("nested".to_string(), serde_json::json!({"list": [4, 5]})),
        ]);
        for (source, expected) in [
            ("priority * 2", serde_json::json!(6)),
            ("priority + 10", serde_json::json!(13)),
            ("priority - 5", serde_json::json!(-2)),
            ("priority + debt", serde_json::json!(1)),
            ("nested.list[0] * nested.list[1]", serde_json::json!(20)),
            ("nested.list.map(n, n * 2)", serde_json::json!([8, 10])),
            (
                "priority == 3 && priority > 2u && priority < 3.5",
                serde_json::json!(true),
            ),
            ("ratio * 2.0", serde_json::json!(3.0)),
            ("huge == 18446744073709551615u", serde_json::json!(true)),
            // Above i64::MAX a value stays `uint` and keeps uint arithmetic.
            ("huge - 1u", serde_json::json!(u64::MAX - 1)),
        ] {
            let program = engine.compile(source).unwrap();
            assert_eq!(
                engine.evaluate(&program, &bindings).unwrap(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn link_index_dependency_uses_calls_not_literal_text_or_branch_results() {
        let engine = MdbaseCelEngine::default();
        assert!(!engine
            .compile("'asFile' == 'asFile'")
            .unwrap()
            .requires_link_index());
        assert!(!engine
            .compile("file.basename == 'asFile'")
            .unwrap()
            .requires_link_index());
        assert!(engine
            .compile("false && link('target').asFile() != null")
            .unwrap()
            .requires_link_index());
        assert!(engine
            .compile("[link('target')].exists(item, item.asFile() != null)")
            .unwrap()
            .requires_link_index());
    }
    use crate::mdbase::MdbaseRecordFileMetadata;
    use serde_json::json;

    fn engine_with(mut update: impl FnMut(&mut MdbaseCelLimits)) -> MdbaseCelEngine {
        let mut limits = MdbaseCelLimits::default();
        update(&mut limits);
        MdbaseCelEngine::new(limits)
    }

    fn fixed_clock() -> MdbaseCelClock {
        MdbaseCelClock::new(
            "2026-06-14T22:30:00Z".parse().expect("valid time"),
            "Europe/Berlin",
        )
        .expect("valid timezone")
    }

    fn record() -> MdbaseRecordDocument {
        MdbaseRecordDocument {
            path: "tasks/open.md".to_string(),
            revision: "sha256:test".to_string(),
            types: vec!["task".to_string()],
            frontmatter: json!({
                "title": "Open task",
                "status": null,
                "tags": ["project/alpha", "urgent"],
                "record": "frontmatter collision"
            }),
            effective_frontmatter: json!({
                "title": "Open task",
                "status": null,
                "priority": 3,
                "tags": ["project/alpha", "urgent"],
                "record": "frontmatter collision"
            }),
            body: "Body #runtime".to_string(),
            document: None,
            file: MdbaseRecordFileMetadata {
                path: "tasks/open.md".to_string(),
                name: "open.md".to_string(),
                basename: "open".to_string(),
                ext: "md".to_string(),
                folder: "tasks".to_string(),
                size: 100,
                mtime: Some("2026-06-14T08:00:00Z".to_string()),
                ctime: None,
            },
            links: Vec::new(),
            tags: vec![
                "project/alpha".to_string(),
                "runtime".to_string(),
                "urgent".to_string(),
            ],
            display: None,
            contract_views: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn adapter_compiles_and_evaluates_without_exposing_engine_types() {
        let engine = MdbaseCelEngine::default();
        let program = engine
            .compile("status == 'open' && tags.exists(t, t == 'urgent')")
            .expect("expression compiles");
        let bindings = BTreeMap::from([
            ("status".to_string(), json!("open")),
            ("tags".to_string(), json!(["urgent", "project"])),
        ]);

        assert_eq!(
            engine.evaluate(&program, &bindings).expect("evaluates"),
            true
        );
        assert!(program.stats().ast_nodes > 1);
        assert!(program.stats().estimated_work > program.stats().ast_nodes);
    }

    #[test]
    fn default_limits_meet_the_portable_profile_minimums() {
        let limits = MdbaseCelLimits::default();

        assert!(limits.max_source_bytes >= 64 * 1024);
        assert!(limits.max_ast_depth >= 100);
        assert!(limits.max_link_traversal >= 10);
    }

    #[test]
    fn source_tokens_ast_and_work_are_bounded_before_evaluation() {
        let source = engine_with(|limits| limits.max_source_bytes = 4)
            .compile("true && true")
            .expect_err("source should be bounded");
        assert_eq!(source.code, "expression_limit_exceeded");

        let tokens = engine_with(|limits| limits.max_lexical_tokens = 2)
            .compile("a + b")
            .expect_err("tokens should be bounded");
        assert!(tokens.message.contains("token"));

        let depth = engine_with(|limits| limits.max_ast_depth = 2)
            .compile("(((true)))")
            .expect_err("depth should be bounded");
        assert!(depth.message.contains("depth"));

        let work = engine_with(|limits| limits.max_evaluation_work = 10)
            .compile("items.exists(item, item == 1)")
            .expect_err("comprehension work should be bounded");
        assert!(work.message.contains("work"));
    }

    #[test]
    fn input_output_memory_and_iteration_are_bounded() {
        let input_engine = engine_with(|limits| limits.max_collection_items = 1);
        let input_program = input_engine
            .compile("items.size()")
            .expect("expression compiles");
        let input = input_engine
            .evaluate(
                &input_program,
                &BTreeMap::from([("items".to_string(), json!([1, 2]))]),
            )
            .expect_err("input width should be bounded");
        assert!(input.message.contains("iteration width"));

        let output_engine = engine_with(|limits| limits.max_value_bytes = 8);
        let output_program = output_engine
            .compile("'long output'")
            .expect("expression compiles");
        let output = output_engine
            .evaluate(&output_program, &BTreeMap::new())
            .expect_err("output memory should be bounded");
        assert!(output.message.contains("output value size"));
    }

    #[test]
    fn link_traversal_budget_fails_closed() {
        let engine = engine_with(|limits| limits.max_link_traversal = 1);
        let mut budget = engine.link_budget();

        budget.consume().expect("first traversal is allowed");
        let error = budget.consume().expect_err("second traversal is denied");
        assert_eq!(error.code, "expression_link_traversal_limit");
        assert_eq!(budget.remaining(), 0);
    }

    #[test]
    fn query_context_preserves_raw_effective_presence_and_reserved_namespaces() {
        let engine = MdbaseCelEngine::default();
        let program = engine
            .compile(
                "status == null && missing == null && priority == 3 && \
                 present.raw.priority == false && present.record.priority && \
                 present.raw.status && record.record == 'frontmatter collision'",
            )
            .expect("expression compiles");
        let context = MdbaseCelContext::query(
            MdbaseCelContextKind::QueryFilter,
            &record(),
            ["title", "status", "priority", "missing", "record"]
                .into_iter()
                .map(str::to_string),
            json!({}),
            None,
            fixed_clock(),
        )
        .expect("query context");

        let result = engine
            .evaluate_context(&program, &context)
            .expect("expression evaluates");
        assert_eq!(result.value, true);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn matching_context_uses_raw_values_and_file_helpers() {
        let engine = MdbaseCelEngine::default();
        let program = engine
            .compile(
                "priority == null && !present.raw.priority && \
                 file.inFolder('tasks') && file.hasTag('project') && \
                 !file.hasTag('proj') && file.hasTag('runtime')",
            )
            .expect("expression compiles");
        let context = MdbaseCelContext::inferred_match(
            &record(),
            ["priority"].into_iter().map(str::to_string),
            fixed_clock(),
        );

        assert_eq!(
            engine
                .evaluate_context(&program, &context)
                .expect("expression evaluates")
                .value,
            true
        );
    }

    #[test]
    #[ignore = "release component benchmark; run serialized with --nocapture"]
    fn link_registration_component_benchmark() {
        let records = MdbaseRecordSet {
            records: (0..10_000)
                .map(|i| {
                    let mut record = record();
                    record.path = format!("tasks/{i:05}.md");
                    record.file.path = record.path.clone();
                    record.file.basename = format!("{i:05}");
                    record.file.name = format!("{i:05}.md");
                    record
                })
                .collect(),
        };
        let index = Arc::new(MdbaseCelLinkIndex::new(&records, "id"));
        let engine = MdbaseCelEngine::default();
        let clock = fixed_clock();
        for legacy in [true, false] {
            let mut samples = Vec::new();
            for iteration in 0..1020 {
                let start = std::time::Instant::now();
                {
                    let mut context = mdbase_context();
                    // Reproduce the previous registration's full snapshot copy.
                    let captured = if legacy {
                        Arc::new((*index).clone())
                    } else {
                        Arc::clone(&index)
                    };
                    add_mdbase_functions(
                        &mut context,
                        &clock,
                        Some("tasks/00000.md"),
                        Some(&captured),
                        engine.link_budget(),
                    );
                    std::hint::black_box(&context);
                }
                if iteration >= 20 {
                    samples.push(start.elapsed().as_secs_f64() * 1_000_000.0);
                }
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "{}",
                json!({"mode": if legacy {"deep_copy"} else {"shared_arc"},
                "records": 10000, "links_per_record": 0, "samples": samples.len(),
                "warmup": 20, "unit": "microseconds", "p50": samples[499],
                "p95": samples[949], "p99": samples[989]})
            );
        }
    }

    #[test]
    fn function_registration_retains_the_same_index_and_releases_it() {
        let records = MdbaseRecordSet {
            records: vec![record()],
        };
        let index = Arc::new(MdbaseCelLinkIndex::new(&records, "id"));
        for _ in 0..128 {
            let mut context = mdbase_context();
            add_mdbase_functions(
                &mut context,
                &fixed_clock(),
                Some("tasks/open.md"),
                Some(&index),
                MdbaseCelEngine::default().link_budget(),
            );
            // Both closures must own this exact allocation, not deep copies.
            assert_eq!(Arc::strong_count(&index), 3);
            let value = mdbase_cel_env()
                .compile("link('[[open]]').asFile().path")
                .expect("compile")
                .execute(&context)
                .expect("resolve");
            assert_eq!(value.json().expect("JSON"), "tasks/open.md");
            drop(context);
            assert_eq!(Arc::strong_count(&index), 1);
        }
    }

    #[test]
    fn reused_link_context_resets_traversal_budget_per_evaluation() {
        let record = record();
        let index = Arc::new(MdbaseCelLinkIndex::new(
            &MdbaseRecordSet {
                records: vec![record.clone()],
            },
            "id",
        ));
        let context = MdbaseCelContext::query(
            MdbaseCelContextKind::QueryFilter,
            &record,
            std::iter::empty(),
            json!({}),
            None,
            fixed_clock(),
        )
        .expect("context")
        .with_link_index(Arc::clone(&index));
        let engine = engine_with(|limits| limits.max_link_traversal = 1);
        let program = engine
            .compile("link('[[open]]').asFile().path")
            .expect("compile");
        for _ in 0..128 {
            let result = engine
                .evaluate_context(&program, &context)
                .expect("evaluate");
            assert_eq!(result.value, "tasks/open.md");
            assert!(result.diagnostics.is_empty());
            assert_eq!(Arc::strong_count(&index), 2);
        }
    }

    #[test]
    fn query_context_exposes_links_embeds_tags_and_bounded_traversal() {
        let mut child = record();
        child.links = vec![
            MdbaseLink {
                raw: "[[task-1|Parent]]".to_string(),
                target: "task-1".to_string(),
                alias: Some("Parent".to_string()),
                anchor: None,
                format: MdbaseLinkFormat::Wikilink,
                is_relative: true,
                source: super::super::MdbaseLinkSource::Body,
                field: None,
                target_type: None,
                validate_exists: false,
                embed: false,
                resolved_path: Some("tasks/parent.md".to_string()),
                resolution: MdbaseLinkResolution::Resolved,
            },
            MdbaseLink {
                raw: "![[diagram.png]]".to_string(),
                target: "diagram.png".to_string(),
                alias: None,
                anchor: None,
                format: MdbaseLinkFormat::Wikilink,
                is_relative: true,
                source: super::super::MdbaseLinkSource::Body,
                field: None,
                target_type: None,
                validate_exists: false,
                embed: true,
                resolved_path: None,
                resolution: MdbaseLinkResolution::NotFound,
            },
        ];
        let mut parent = record();
        parent.path = "tasks/parent.md".to_string();
        parent.file.path = parent.path.clone();
        parent.file.name = "parent.md".to_string();
        parent.file.basename = "parent".to_string();
        parent.frontmatter["id"] = json!("task-1");
        parent.effective_frontmatter["id"] = json!("task-1");
        let records = MdbaseRecordSet {
            records: vec![child.clone(), parent],
        };
        let index = Arc::new(MdbaseCelLinkIndex::new(&records, "id"));
        let context = MdbaseCelContext::query(
            MdbaseCelContextKind::QueryFilter,
            &child,
            std::iter::empty(),
            json!({}),
            None,
            fixed_clock(),
        )
        .expect("query context")
        .with_link_index(index);
        let engine = MdbaseCelEngine::default();
        let program = engine
            .compile(
                "file.links.size() == 1 && file.embeds.size() == 1 && \
                 file.hasLink('tasks/parent.md') && file.hasLink(link('[[task-1]]')) && \
                 file.asLink().target == 'tasks/open.md' && \
                 file.links[0].asFile().path == 'tasks/parent.md' && \
                 link('[[task-1]]').asFile().basename == 'parent'",
            )
            .expect("link expression compiles");

        let result = engine
            .evaluate_context(&program, &context)
            .expect("link expression evaluates");
        assert_eq!(result.value, true);
        assert!(result.diagnostics.is_empty());

        let limited_engine = engine_with(|limits| limits.max_link_traversal = 1);
        let limited = limited_engine
            .compile("file.links[0].asFile().asLink().asFile()")
            .expect("bounded traversal compiles");
        let result = limited_engine
            .evaluate_context(&limited, &context)
            .expect("query traversal failures become diagnostics");
        assert!(result.value.is_null());
        assert!(result.diagnostics[0]
            .message
            .contains("link traversal budget is exhausted"));
    }

    #[test]
    fn collections_without_a_timezone_use_a_valid_device_zone() {
        assert_eq!(mdbase_timezone_or_default(Some("Asia/Tokyo")), "Asia/Tokyo");
        let device = mdbase_timezone_or_default(None);
        assert!(crate::timefmt::time_zone(&device).is_some(), "{device}");
        assert!(MdbaseCelClock::new(Timestamp::now(), &device).is_ok());
    }

    #[test]
    fn operation_clock_timezone_and_iso_durations_are_fixed_and_typed() {
        let engine = MdbaseCelEngine::default();
        let program = engine
            .compile(
                "now() == timestamp('2026-06-14T22:30:00Z') && \
                 now() == now() && today() == '2026-06-15' && \
                 duration('PT1H30M') == duration('PT90M')",
            )
            .expect("expression compiles");
        let context = MdbaseCelContext::system(
            MdbaseCelContextKind::QuerySummary,
            BTreeMap::from([("values".to_string(), json!([]))]),
            fixed_clock(),
        )
        .expect("summary context");

        assert_eq!(context.clock.timezone(), "Europe/Berlin");
        assert_eq!(context.clock.today(), "2026-06-15");
        assert_eq!(
            engine
                .evaluate_context(&program, &context)
                .expect("expression evaluates")
                .value,
            true
        );
        assert!(MdbaseCelClock::new(fixed_clock().now_utc(), "+02:00").is_err());
    }

    #[test]
    fn evaluation_failures_follow_the_embedding_context_policy() {
        let engine = MdbaseCelEngine::default();
        let program = engine.compile("'due' + 1").expect("expression compiles");
        let query = MdbaseCelContext::query(
            MdbaseCelContextKind::QueryFilter,
            &record(),
            std::iter::empty(),
            json!({}),
            None,
            fixed_clock(),
        )
        .expect("query context");
        let result = engine
            .evaluate_context(&program, &query)
            .expect("query errors become diagnostics");
        assert_eq!(result.value, serde_json::Value::Null);
        assert_eq!(result.diagnostics[0].code, "expression_evaluation_error");
        assert_eq!(
            result.diagnostics[0].details.as_ref().unwrap()["context"],
            "query_filter"
        );

        let lifecycle = MdbaseCelContext::system(
            MdbaseCelContextKind::LifecycleGuard,
            BTreeMap::new(),
            fixed_clock(),
        )
        .expect("lifecycle context");
        let error = engine
            .evaluate_context(&program, &lifecycle)
            .expect_err("lifecycle errors fail the operation");
        assert_eq!(error.code, "lifecycle_expression_error");
    }

    #[test]
    fn reserved_bindings_are_context_checked_before_execution() {
        let engine = MdbaseCelEngine::default();
        let program = engine
            .compile("steps['finished'].status")
            .expect("expression compiles");
        let trigger = MdbaseCelContext::system(
            MdbaseCelContextKind::WorkflowTrigger,
            BTreeMap::from([("event".to_string(), json!({}))]),
            fixed_clock(),
        )
        .expect("trigger context");

        let error = engine
            .evaluate_context(&program, &trigger)
            .expect_err("steps are unavailable before workflow steps run");
        assert_eq!(error.code, "expression_context_binding_unavailable");
    }

    #[test]
    fn workflow_expression_objects_evaluate_recursively_but_strings_stay_literal() {
        let engine = MdbaseCelEngine::default();
        let context = MdbaseCelContext::system(
            MdbaseCelContextKind::WorkflowStep,
            BTreeMap::from([
                (
                    "event".to_string(),
                    json!({"data": {"file": {"path": "tasks/card-001.md"}}}),
                ),
                (
                    "steps".to_string(),
                    json!({"patch-task-status": {"status": "succeeded"}}),
                ),
            ]),
            fixed_clock(),
        )
        .expect("workflow context");
        let template = json!({
            "path": {"$expr": "event.data.file.path"},
            "state": {"$expr": "steps['patch-task-status'].status"},
            "literal": "event.data.file.path"
        });

        let result = engine
            .evaluate_expression_value(&template, &context)
            .expect("template evaluates");
        assert_eq!(
            result.value,
            json!({
                "path": "tasks/card-001.md",
                "state": "succeeded",
                "literal": "event.data.file.path"
            })
        );
    }
}
