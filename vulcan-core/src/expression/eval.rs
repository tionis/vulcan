use crate::note_lookup::NoteLookup;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use serde_json::Value;

use crate::expression::ast::{BinOp, Expr, UnOp};
use crate::expression::functions::call_function;
use crate::expression::functions::{
    date_field_value, parse_date_like_string, parse_wikilink, render_wikilink,
};
use crate::expression::methods::call_method;
use crate::expression::value::DataviewTimeZone;
use crate::file_metadata::FileMetadataResolver;
use crate::properties::NoteRecord;
use crate::resource_limits::EvaluationBudget;

/// Context for evaluating expressions against a single note row.
pub struct EvalContext<'a> {
    pub note: &'a NoteRecord,
    /// The fields expressions read as the row's properties: the note's own,
    /// or a row's in its place, such as a Dataview task row's fields (its
    /// own fields over the page's). `file.*` always describes the note.
    pub properties: &'a Value,
    pub formulas: &'a BTreeMap<String, Value>,
    pub now_ms: i64,
    pub time_zone: DataviewTimeZone,
    /// Scoped variables for list.filter/map/reduce callbacks.
    pub locals: BTreeMap<String, Value>,
    /// Link-reachable notes keyed like `build_note_lookup_index`. Used to
    /// resolve link fields, `.asFile()`, and `.linksTo()`; dereferenced
    /// file objects come from [`NoteLookup::hydrated`].
    pub note_lookup: Option<&'a dyn NoteLookup>,
    /// The note that contains the query (for Dataview `this` semantics).
    /// When set, `this` resolves to this note rather than the current row's note.
    /// Used so that `WHERE file.name != this.file.name` filters out the query-containing file.
    pub this_note: Option<&'a NoteRecord>,
    /// When `true` and `this_note` is `None`, `this` resolves to `null` instead of falling back
    /// to the current row.  This is the correct behavior for DQL queries run from the CLI where
    /// there is no source note — `file.name != this.file.name` should be vacuously true.
    pub this_null_when_missing: bool,
    /// Functions defined outside the built-in library, such as the `CustomJS`
    /// DQL bridge. Built-in names always win.
    pub external_functions: Option<&'a dyn ExternalFunctions>,
    pub(crate) budget: Rc<EvaluationBudget>,
    /// Link targets already resolved for comparisons; a query shares one
    /// across its rows.
    pub(crate) link_targets: Rc<LinkTargets>,
}

/// Link resolution memoized for one query: targets keyed by the folder a
/// link is written in and its target as written (resolution depends on
/// nothing else), and the `this` page object with its links resolved.
#[derive(Debug, Default)]
pub(crate) struct LinkTargets {
    targets: RefCell<HashMap<(String, String), Option<String>>>,
    this_page: RefCell<Option<(String, Rc<Value>)>>,
    /// The lookup's identities indexed, for a lookup that does not index
    /// them itself; built once a few links have resolved by scanning.
    identities: std::cell::OnceCell<crate::note_lookup::IdentityIndex>,
    scans: std::cell::Cell<usize>,
}

/// Links a [`LinkTargets`] resolves by scanning every note before it
/// indexes them: a row's few links scan, a query's many share an index.
const SCANS_BEFORE_INDEXING: usize = 8;

impl LinkTargets {
    /// The vault path (without `.md`) a link target written in the note at
    /// `source` resolves to among `lookup`'s notes: that note itself for an
    /// empty target (`[[#Heading]]`); `None` when nothing matches. One
    /// `LinkTargets` serves one lookup.
    pub(crate) fn resolve(
        &self,
        lookup: &dyn NoteLookup,
        source: &str,
        target: &str,
    ) -> Option<String> {
        fn link_path(path: &str) -> String {
            path.strip_suffix(".md").unwrap_or(path).to_string()
        }
        if target.is_empty() {
            return (!source.is_empty()).then(|| link_path(source));
        }
        let folder = source.rsplit_once('/').map_or("", |(folder, _)| folder);
        let key = (folder.to_string(), target.to_string());
        if let Some(resolved) = self.targets.borrow().get(&key) {
            return resolved.clone();
        }
        let scans = self.scans.get();
        let resolved = if lookup.indexes_identities() || scans < SCANS_BEFORE_INDEXING {
            self.scans.set(scans + 1);
            lookup.resolve_path(source, target).map(link_path)
        } else {
            self.identities
                .get_or_init(|| crate::note_lookup::IdentityIndex::from_notes(lookup))
                .resolve(source, target)
                .map(link_path)
        };
        self.targets.borrow_mut().insert(key, resolved.clone());
        resolved
    }
}

/// A source of extra expression functions, consulted for names the built-in
/// library does not define.
pub trait ExternalFunctions {
    fn has_function(&self, name: &str) -> bool;
    /// Call `name` with already evaluated arguments.
    ///
    /// # Errors
    ///
    /// Returns the error message the expression should fail with.
    fn call_function(&self, name: &str, args: Vec<Value>) -> Result<Value, String>;
}

impl<'a> EvalContext<'a> {
    #[must_use]
    pub fn new(note: &'a NoteRecord, formulas: &'a BTreeMap<String, Value>) -> Self {
        Self {
            note,
            properties: &note.properties,
            formulas,
            now_ms: crate::current_utc_timestamp_ms(),
            time_zone: DataviewTimeZone::default(),
            locals: BTreeMap::new(),
            note_lookup: None,
            this_note: None,
            this_null_when_missing: false,
            external_functions: None,
            budget: Rc::new(EvaluationBudget::default()),
            link_targets: Rc::default(),
        }
    }

    /// Shares `link_targets` with other rows of the same query.
    #[must_use]
    pub(crate) fn with_link_targets(mut self, link_targets: Rc<LinkTargets>) -> Self {
        self.link_targets = link_targets;
        self
    }

    /// See [`LinkTargets::resolve`]; `None` without a lookup.
    fn resolved_link_target(&self, source: &str, target: &str) -> Option<String> {
        self.link_targets.resolve(self.note_lookup?, source, target)
    }

    /// `this`: the note containing the query, with its links resolved from
    /// it (as Dataview indexes them), so that comparing them with the row's
    /// links, which resolve from the row, compares the notes they name.
    /// Built once per query and shared, not copied, by the rows.
    fn this_page(&self, this_note: &NoteRecord) -> Rc<Value> {
        let path = this_note.document_path.as_str();
        if let Some((cached_path, page)) = self.link_targets.this_page.borrow().as_ref() {
            if cached_path == path {
                return Rc::clone(page);
            }
        }
        let page = Rc::new(resolve_links_from(
            note_to_page_object(this_note),
            self,
            path,
        ));
        *self.link_targets.this_page.borrow_mut() = Some((path.to_string(), Rc::clone(&page)));
        page
    }

    /// Reads `properties` as the row's properties instead of the note's.
    #[must_use]
    pub fn with_properties(mut self, properties: &'a Value) -> Self {
        self.properties = properties;
        self
    }

    #[must_use]
    pub fn with_note_lookup(mut self, lookup: &'a dyn NoteLookup) -> Self {
        self.note_lookup = Some(lookup);
        self
    }

    #[must_use]
    pub fn with_time_zone(mut self, time_zone: DataviewTimeZone) -> Self {
        self.time_zone = time_zone;
        self
    }

    /// Set the note that contains the query, used to resolve `this` in expressions.
    #[must_use]
    pub fn with_this_note(mut self, this_note: &'a NoteRecord) -> Self {
        self.this_note = Some(this_note);
        self
    }

    #[must_use]
    pub fn with_external_functions(mut self, functions: Option<&'a dyn ExternalFunctions>) -> Self {
        self.external_functions = functions;
        self
    }

    /// When set, `this` resolves to `null` if no source note is provided rather than
    /// falling back to the current row.
    #[must_use]
    pub fn with_this_null_when_missing(mut self) -> Self {
        self.this_null_when_missing = true;
        self
    }
}

pub fn evaluate(expr: &Expr, ctx: &EvalContext) -> Result<Value, String> {
    let _budget_guard = ctx.budget.enter()?;
    match expr {
        Expr::Null => Ok(Value::Null),
        Expr::Bool(b) => Ok(Value::Bool(*b)),
        Expr::Number(n) => Ok(number_to_value(*n)),
        Expr::Str(s) => Ok(Value::String(s.clone())),

        Expr::Array(elements) => {
            let values: Result<Vec<Value>, String> =
                elements.iter().map(|e| evaluate(e, ctx)).collect();
            Ok(Value::Array(values?))
        }

        Expr::Object(entries) => {
            let mut map = serde_json::Map::new();
            for (key, value_expr) in entries {
                map.insert(key.clone(), evaluate(value_expr, ctx)?);
            }
            Ok(Value::Object(map))
        }

        Expr::Regex { pattern, flags } => {
            // Store as a structured string for now; methods handle dispatch
            Ok(Value::String(format!("/{pattern}/{flags}")))
        }

        Expr::Identifier(name) => {
            // Check locals first (for list.filter/map/reduce)
            if let Some(value) = ctx.locals.get(name) {
                return Ok(value.clone());
            }
            let normalized_name = normalize_field_name(name);
            if normalized_name == "this" {
                // In Dataview, `this` refers to the note that *contains* the query, not the
                // current row being evaluated.  When a source note is provided via `this_note`
                // we use it; otherwise fall back to the current row (e.g. in Bases formulas
                // where there is no separate source context).
                // When `this_null_when_missing` is set (DQL CLI context), resolve to null
                // instead of the current row so `file.name != this.file.name` is vacuously true.
                if let Some(this_note) = ctx.this_note {
                    return Ok((*ctx.this_page(this_note)).clone());
                }
                if ctx.this_null_when_missing {
                    return Ok(Value::Null);
                }
                return Ok(page_object(ctx.note, ctx.properties));
            }
            // `file` standalone → basename string (usable as link target)
            if normalized_name == "file" {
                return Ok(Value::String(ctx.note.file_name.clone()));
            }
            // `note` standalone → properties object (so note.title accesses frontmatter)
            if normalized_name == "note" {
                return Ok(ctx.properties.clone());
            }
            // Then check note properties
            Ok(resolve_property(ctx, name))
        }

        Expr::FieldAccess(receiver, field) => eval_field_access(receiver, field, ctx),

        Expr::IndexAccess(receiver, index) => eval_index_access(receiver, index, ctx),

        Expr::Lambda(_, _) => Err("cannot evaluate lambda outside a higher-order call".to_string()),

        Expr::FormulaRef(name) => Ok(ctx.formulas.get(name).cloned().unwrap_or(Value::Null)),

        Expr::BinaryOp(left, op, right) => {
            let lval = evaluate(left, ctx)?;
            // Short-circuit for && and ||
            match op {
                BinOp::And => {
                    if !is_truthy(&lval) {
                        return Ok(lval);
                    }
                    return evaluate(right, ctx);
                }
                BinOp::Or => {
                    if is_truthy(&lval) {
                        return Ok(lval);
                    }
                    return evaluate(right, ctx);
                }
                _ => {}
            }
            let rval = evaluate(right, ctx)?;
            if is_comparison(*op) && is_wikilink(&lval) && is_wikilink(&rval) {
                let lval = resolve_comparison_links(compared_operand(Some(left), lval, ctx), ctx);
                let rval = resolve_comparison_links(compared_operand(Some(right), rval, ctx), ctx);
                return Ok(eval_binary_op(&lval, *op, &rval));
            }
            Ok(eval_binary_op(&lval, *op, &rval))
        }

        Expr::UnaryOp(op, operand) => {
            let val = evaluate(operand, ctx)?;
            match op {
                UnOp::Not => Ok(Value::Bool(!is_truthy(&val))),
                UnOp::Neg => match &val {
                    Value::Number(n) => {
                        let f = n.as_f64().unwrap_or(0.0);
                        Ok(number_to_value(-f))
                    }
                    _ => Ok(Value::Null),
                },
            }
        }

        Expr::FunctionCall(name, args) => call_function(name, args, ctx),

        Expr::MethodCall(receiver, method, args) => {
            // Special-case: file.method(...) routes to file-specific methods
            if let Expr::Identifier(name) = receiver.as_ref() {
                if name == "file" {
                    return call_file_method(method, args, ctx);
                }
            }
            let receiver_val = evaluate(receiver, ctx)?;
            call_method(&receiver_val, method, args, ctx)
        }
    }
}

fn eval_field_access(receiver: &Expr, field: &str, ctx: &EvalContext) -> Result<Value, String> {
    // Special-case: `file.X` on the implicit file object
    if let Expr::Identifier(name) = receiver {
        if normalize_field_name(name) == "file" {
            return Ok(resolve_file_field(ctx, field));
        }
    }
    if let Some(value) = resolve_task_status_metadata_field(receiver, field, ctx)? {
        return Ok(value);
    }
    if let Some(value) = this_field(receiver, field, ctx) {
        return Ok(value);
    }

    let receiver_val = evaluate(receiver, ctx)?;
    Ok(resolve_value_field(&receiver_val, field, ctx))
}

/// `this.a.b…` read from the shared `this` page without copying it: each
/// object field by reference, the rest as [`resolve_value_field`] reads it.
/// `None` when `receiver` is not rooted at `this` or there is no query note.
fn this_field(receiver: &Expr, field: &str, ctx: &EvalContext) -> Option<Value> {
    fn path<'e>(expr: &'e Expr, fields: &mut Vec<&'e str>) -> bool {
        match expr {
            Expr::Identifier(name) => normalize_field_name(name) == "this",
            Expr::FieldAccess(base, field) => {
                let rooted = path(base, fields);
                fields.push(field);
                rooted
            }
            _ => false,
        }
    }
    let this_note = ctx.this_note?;
    if ctx
        .locals
        .keys()
        .any(|name| normalize_field_name(name) == "this")
    {
        return None;
    }
    let mut fields = Vec::new();
    if !path(receiver, &mut fields) {
        return None;
    }
    fields.push(field);
    let page = ctx.this_page(this_note);
    let mut current: &Value = &page;
    let mut rest = fields.as_slice();
    while let (Some((first, tail)), Value::Object(map)) = (rest.split_first(), current) {
        current = normalized_object_field(map, first).unwrap_or(&Value::Null);
        rest = tail;
    }
    let mut value = current.clone();
    for field in rest {
        value = resolve_value_field(&value, field, ctx);
    }
    Some(value)
}

fn resolve_task_status_metadata_field(
    receiver: &Expr,
    field: &str,
    ctx: &EvalContext,
) -> Result<Option<Value>, String> {
    let Expr::FieldAccess(base, status_field) = receiver else {
        return Ok(None);
    };
    if normalize_field_name(status_field) != "status" {
        return Ok(None);
    }

    let field_key = match normalize_field_name(field).as_str() {
        "symbol" => "status",
        "name" => "statusName",
        "type" => "statusType",
        "next" | "nextsymbol" | "nextstatussymbol" => "statusNext",
        _ => return Ok(None),
    };

    Ok(Some(match evaluate(base, ctx)? {
        Value::Object(object) => normalized_object_field(&object, field_key)
            .cloned()
            .unwrap_or(Value::Null),
        Value::Array(values) => swizzle_array_field(&values, field_key, ctx),
        _ => Value::Null,
    }))
}

fn eval_index_access(receiver: &Expr, index: &Expr, ctx: &EvalContext) -> Result<Value, String> {
    if let Expr::Identifier(name) = receiver {
        if normalize_field_name(name) == "file" {
            let field = evaluate(index, ctx)?;
            return Ok(match field {
                Value::String(field) => resolve_file_field(ctx, &field),
                _ => Value::Null,
            });
        }
    }

    let receiver_val = evaluate(receiver, ctx)?;
    let index_val = evaluate(index, ctx)?;

    match (&receiver_val, &index_val) {
        (Value::Array(values), Value::String(field)) => Ok(swizzle_array_field(values, field, ctx)),
        (Value::String(link), Value::String(field)) if parse_wikilink(link).is_some() => {
            Ok(resolve_link_field(ctx, link, field))
        }
        (Value::Array(values), _) => {
            let Some(index) =
                integer_value_ms(&index_val).and_then(|index| usize::try_from(index).ok())
            else {
                return Ok(Value::Null);
            };
            Ok(values.get(index).cloned().unwrap_or(Value::Null))
        }
        (Value::Object(object), Value::String(key)) => Ok(normalized_object_field(object, key)
            .cloned()
            .unwrap_or(Value::Null)),
        _ => Ok(Value::Null),
    }
}

fn resolve_file_field(ctx: &EvalContext, field: &str) -> Value {
    let field = canonical_file_field_name(field);
    FileMetadataResolver::field(ctx.note, &field)
}

fn resolve_value_field(value: &Value, field: &str, ctx: &EvalContext) -> Value {
    let normalized_field = normalize_field_name(field);
    match value {
        Value::String(s) => {
            if parse_wikilink(s).is_some() {
                return resolve_link_field(ctx, s, field);
            }
            if normalized_field == "length" {
                return Value::Number(s.chars().count().into());
            }
            if let Some(ms) = parse_date_like_string(s) {
                if let Some(value) = date_field_value(ms, &canonical_date_field_name(field)) {
                    return value;
                }
            }
            Value::Null
        }
        Value::Array(arr) => {
            if normalized_field == "length" {
                Value::Number(arr.len().into())
            } else {
                swizzle_array_field(arr, field, ctx)
            }
        }
        Value::Object(map) => normalized_object_field(map, field)
            .cloned()
            .unwrap_or(Value::Null),
        Value::Number(n) => n
            .as_i64()
            .and_then(|ms| date_field_value(ms, &canonical_date_field_name(field)))
            .unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

fn swizzle_array_field(values: &[Value], field: &str, ctx: &EvalContext) -> Value {
    let mut result = Vec::new();
    for value in values {
        match resolve_value_field(value, field, ctx) {
            Value::Array(items) => result.extend(items),
            other => result.push(other),
        }
    }
    Value::Array(result)
}

/// Convert a `NoteRecord` into the file object Value returned by `.asFile()`.
#[must_use]
pub fn note_to_file_object(note: &NoteRecord) -> Value {
    FileMetadataResolver::object(note)
}

#[must_use]
pub fn note_to_page_object(note: &NoteRecord) -> Value {
    page_object(note, &note.properties)
}

/// `note`'s page object with `properties` as its fields.
fn page_object(note: &NoteRecord, properties: &Value) -> Value {
    let mut object = properties
        .as_object()
        .cloned()
        .unwrap_or_else(serde_json::Map::new);
    object.insert("file".to_string(), note_to_file_object(note));
    Value::Object(object)
}

/// Parse the target filename from a wikilink string like `[[target]]` or `[[target|display]]`.
/// Falls back to the raw string if it is not a wikilink (treating it as a plain filename).
#[must_use]
pub fn parse_wikilink_target(s: &str) -> String {
    parse_wikilink(s).map_or_else(|| s.trim().to_string(), |link| link.path)
}

/// An operand of a link comparison: a link written in the query (a literal,
/// or a list of literals) names what it names from the note containing the
/// query, whatever row it is compared with; without one, from the row.
/// Elsewhere a literal stays the text as written.
pub(crate) fn compared_operand(expr: Option<&Expr>, value: Value, ctx: &EvalContext) -> Value {
    let literal = match expr {
        Some(Expr::Str(_)) => true,
        Some(Expr::Array(elements)) => elements.iter().all(|element| {
            matches!(
                element,
                Expr::Str(_) | Expr::Number(_) | Expr::Bool(_) | Expr::Null
            )
        }),
        _ => false,
    };
    match ctx.this_note {
        Some(this_note) if literal => resolve_links_from(value, ctx, &this_note.document_path),
        _ => value,
    }
}

fn is_comparison(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Eq | BinOp::Ne | BinOp::Gt | BinOp::Lt | BinOp::Ge | BinOp::Le
    )
}

/// Whether `value` is a wikilink.
pub(crate) fn is_wikilink(value: &Value) -> bool {
    matches!(value, Value::String(text) if parse_wikilink(text).is_some())
}

/// Whether `value` is a wikilink or a list holding one.
pub(crate) fn holds_wikilink(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(holds_wikilink),
        value => is_wikilink(value),
    }
}

/// `value` with each wikilink, also inside lists, naming the note it
/// resolves to from the row's note, so that two links to one note compare
/// equal however they are written: Dataview resolves a page's links when it
/// indexes it and compares links by that path (then subpath). Values read
/// from other notes (`this`, a linked note's fields) and links written in
/// the query arrive resolved from where they were written, and stay so: an
/// exact path resolves to itself. Links that resolve to nothing, and every
/// link without a note lookup, stay as written.
pub(crate) fn resolve_comparison_links(value: Value, ctx: &EvalContext) -> Value {
    let source = ctx.note.document_path.clone();
    resolve_links_from(value, ctx, &source)
}

/// `value` with each wikilink, also inside lists and objects, naming the
/// note it resolves to from the note at `source`.
pub(crate) fn resolve_links_from(value: Value, ctx: &EvalContext, source: &str) -> Value {
    if ctx.note_lookup.is_none() {
        return value;
    }
    match value {
        Value::String(text) => {
            resolve_link_string_from(&text, ctx, source).map_or(Value::String(text), Value::String)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| resolve_links_from(item, ctx, source))
                .collect(),
        ),
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, item)| (key, resolve_links_from(item, ctx, source)))
                .collect(),
        ),
        other => other,
    }
}

/// `text`, a wikilink, naming the note it resolves to from `source`;
/// `None` when it is no link, resolves to nothing, or already names it.
pub(crate) fn resolve_link_string_from(
    text: &str,
    ctx: &EvalContext,
    source: &str,
) -> Option<String> {
    let link = parse_wikilink(text)?;
    let target = match ctx.resolved_link_target(source, &link.path) {
        Some(target) => target,
        // A relative link to no note still names one place, from where it
        // was written: compare it as that path, not as written.
        None if ctx.note_lookup.is_some()
            && (link.path.starts_with("./") || link.path.starts_with("../")) =>
        {
            let joined = crate::resolver::explicit_relative_path(source, &link.path)?;
            joined.strip_suffix(".md").unwrap_or(&joined).to_string()
        }
        None => return None,
    };
    (target != link.path).then(|| render_wikilink(&link, &target))
}

pub(crate) fn resolve_note_reference<'a>(
    lookup: &'a dyn NoteLookup,
    source_path: &str,
    target: &str,
) -> Option<&'a NoteRecord> {
    lookup.resolve(source_path, target)
}

fn resolve_link_field(ctx: &EvalContext, link: &str, field: &str) -> Value {
    let Some(link_meta) = parse_wikilink(link) else {
        return Value::Null;
    };
    let Some(lookup) = ctx.note_lookup else {
        return Value::Null;
    };
    let Some(note) = resolve_note_reference(lookup, &ctx.note.document_path, &link_meta.path)
    else {
        return Value::Null;
    };

    // The linked note wrote these values: its links resolve from it.
    let source = note.document_path.as_str();
    if normalize_field_name(field) == "file" {
        return resolve_links_from(note_to_file_object(&lookup.hydrated(note)), ctx, source);
    }
    resolve_links_from(resolve_property_for_note(note, field), ctx, source)
}

fn resolve_property_for_note(note: &NoteRecord, name: &str) -> Value {
    note.properties
        .as_object()
        .and_then(|props| normalized_object_field(props, name))
        .cloned()
        .unwrap_or(Value::Null)
}

fn call_file_method(
    method: &str,
    args: &[crate::expression::ast::Expr],
    ctx: &EvalContext,
) -> Result<Value, String> {
    use crate::expression::methods::eval_arg;
    match method {
        "hasTag" => {
            let tag_arg = eval_arg(args, 0, ctx)?;
            let tag = match &tag_arg {
                Value::String(s) => s.trim_start_matches('#').to_string(),
                _ => return Ok(Value::Bool(false)),
            };
            let matches = ctx.note.tags.iter().any(|t| {
                let t = t.trim_start_matches('#');
                t == tag || t.starts_with(&format!("{tag}/"))
            });
            Ok(Value::Bool(matches))
        }
        "hasProperty" => {
            let prop_arg = eval_arg(args, 0, ctx)?;
            let prop = match &prop_arg {
                Value::String(s) => s.as_str(),
                _ => return Ok(Value::Bool(false)),
            };
            let has = ctx
                .properties
                .as_object()
                .is_some_and(|m| m.contains_key(prop) && m.get(prop) != Some(&Value::Null));
            Ok(Value::Bool(has))
        }
        "inFolder" => {
            let folder_arg = eval_arg(args, 0, ctx)?;
            let folder = match &folder_arg {
                Value::String(s) => s.trim_end_matches('/').to_string(),
                _ => return Ok(Value::Bool(false)),
            };
            let in_folder = ctx.note.document_path.starts_with(&format!("{folder}/"));
            Ok(Value::Bool(in_folder))
        }
        "hasLink" => {
            let link_arg = eval_arg(args, 0, ctx)?;
            let target = match &link_arg {
                Value::String(s) => s.as_str(),
                _ => return Ok(Value::Bool(false)),
            };
            let has = ctx.note.links.iter().any(|l| l == target);
            Ok(Value::Bool(has))
        }
        "asLink" => {
            let path = &ctx.note.document_path;
            let basename = path.rfind('/').map_or(path.as_str(), |i| &path[i + 1..]);
            let basename = basename.trim_end_matches(".md");
            Ok(Value::String(format!("[[{basename}]]")))
        }
        _ => Err(format!("unknown file method `{method}`")),
    }
}

fn resolve_property(ctx: &EvalContext, name: &str) -> Value {
    ctx.properties
        .as_object()
        .and_then(|props| normalized_object_field(props, name))
        .cloned()
        .unwrap_or(Value::Null)
}

pub(crate) fn normalized_object_field<'a>(
    object: &'a serde_json::Map<String, Value>,
    field: &str,
) -> Option<&'a Value> {
    object.get(field).or_else(|| {
        let normalized_field = normalize_field_name(field);
        object.iter().find_map(|(key, value)| {
            (normalize_field_name(key) == normalized_field).then_some(value)
        })
    })
}

fn canonical_date_field_name(field: &str) -> String {
    match normalize_field_name(field).as_str() {
        "week-year" => "weekyear".to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn canonical_file_field_name(field: &str) -> String {
    match normalize_field_name(field).as_str() {
        "base-name" => "basename".to_string(),
        "c-day" => "cday".to_string(),
        "c-time" => "ctime".to_string(),
        "front-matter" => "frontmatter".to_string(),
        "in-links" => "inlinks".to_string(),
        "m-day" => "mday".to_string(),
        "m-time" => "mtime".to_string(),
        "out-links" => "outlinks".to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn normalize_field_name(field: &str) -> String {
    let stripped = strip_field_formatting(field);
    let mut normalized = String::new();
    let mut last_was_hyphen = false;

    for ch in stripped.trim().chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                normalized.push(lower);
            }
            last_was_hyphen = false;
        } else if ch.is_whitespace() || ch == '_' || ch == '-' || ch.is_ascii_punctuation() {
            if !normalized.is_empty() && !last_was_hyphen {
                normalized.push('-');
                last_was_hyphen = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                normalized.push(lower);
            }
            last_was_hyphen = false;
        }
    }

    normalized.trim_matches('-').to_string()
}

fn strip_field_formatting(field: &str) -> String {
    let mut stripped = field.trim().to_string();

    loop {
        let next = strip_wrapping_field_formatting(&stripped);
        if next == stripped {
            return stripped;
        }
        stripped = next;
    }
}

fn strip_wrapping_field_formatting(field: &str) -> String {
    for marker in ["**", "__", "~~", "`", "*", "_"] {
        if let Some(inner) = field
            .strip_prefix(marker)
            .and_then(|inner| inner.strip_suffix(marker))
        {
            return inner.trim().to_string();
        }
    }

    field.to_string()
}

pub(crate) fn eval_binary_op(left: &Value, op: BinOp, right: &Value) -> Value {
    match op {
        BinOp::Add => eval_add(left, right),
        BinOp::Sub => eval_sub(left, right),
        BinOp::Mul => eval_mul(left, right),
        BinOp::Div => {
            if left.is_null() || right.is_null() {
                return Value::Null;
            }
            let b = as_number(right);
            if b == 0.0 {
                return Value::Null;
            }
            eval_div(left, right)
        }
        BinOp::Mod => eval_mod(left, right),
        BinOp::Eq => Value::Bool(values_equal(left, right)),
        BinOp::Ne => Value::Bool(!values_equal(left, right)),
        BinOp::Gt => Value::Bool(compare_values(left, right) == Some(std::cmp::Ordering::Greater)),
        BinOp::Lt => Value::Bool(compare_values(left, right) == Some(std::cmp::Ordering::Less)),
        BinOp::Ge => Value::Bool(matches!(
            compare_values(left, right),
            Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal)
        )),
        BinOp::Le => Value::Bool(matches!(
            compare_values(left, right),
            Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
        )),
        BinOp::And | BinOp::Or => unreachable!("handled by short-circuit"),
    }
}

#[allow(clippy::cast_precision_loss)]
fn eval_add(left: &Value, right: &Value) -> Value {
    if left.is_null() || right.is_null() {
        return Value::Null;
    }

    if let Some(left_date_ms) = date_string_value_ms(left) {
        if let Some(right_duration_ms) = duration_like_value_ms(right) {
            return number_to_value((left_date_ms + right_duration_ms) as f64);
        }
    }
    if let Some(right_date_ms) = date_string_value_ms(right) {
        if let Some(left_duration_ms) = duration_like_value_ms(left) {
            return number_to_value((left_duration_ms + right_date_ms) as f64);
        }
    }
    if let Some(left_duration_ms) = duration_string_value_ms(left) {
        if let Some(right_duration_ms) = duration_like_value_ms(right) {
            return number_to_value((left_duration_ms + right_duration_ms) as f64);
        }
    }
    if let Some(right_duration_ms) = duration_string_value_ms(right) {
        if let Some(left_duration_ms) = duration_like_value_ms(left) {
            return number_to_value((left_duration_ms + right_duration_ms) as f64);
        }
    }

    // String concatenation if either side is a string
    match (left, right) {
        (Value::String(a), Value::String(b)) => Value::String(format!("{a}{b}")),
        (Value::String(a), _) => Value::String(format!("{a}{}", value_to_display(right))),
        (_, Value::String(b)) => Value::String(format!("{}{b}", value_to_display(left))),
        _ => eval_arithmetic(left, right, |a, b| a + b),
    }
}

#[allow(clippy::cast_precision_loss)]
fn eval_sub(left: &Value, right: &Value) -> Value {
    if left.is_null() || right.is_null() {
        return Value::Null;
    }

    if let Some(left_date_ms) = date_string_value_ms(left) {
        if let Some(right_date_ms) = date_like_value_ms(right) {
            return number_to_value((left_date_ms - right_date_ms) as f64);
        }
        if let Some(right_duration_ms) = duration_like_value_ms(right) {
            return number_to_value((left_date_ms - right_duration_ms) as f64);
        }
    }
    if let Some(right_date_ms) = date_string_value_ms(right) {
        if let Some(left_date_ms) = integer_value_ms(left) {
            return number_to_value((left_date_ms - right_date_ms) as f64);
        }
    }
    if let Some(left_duration_ms) = duration_string_value_ms(left) {
        if let Some(right_duration_ms) = duration_like_value_ms(right) {
            return number_to_value((left_duration_ms - right_duration_ms) as f64);
        }
    }
    if let Some(right_duration_ms) = duration_string_value_ms(right) {
        if let Some(left_duration_ms) = duration_like_value_ms(left) {
            return number_to_value((left_duration_ms - right_duration_ms) as f64);
        }
    }
    eval_arithmetic(left, right, |a, b| a - b)
}

#[allow(clippy::cast_precision_loss)]
fn eval_mul(left: &Value, right: &Value) -> Value {
    if left.is_null() || right.is_null() {
        return Value::Null;
    }

    if let Some(duration_ms) = duration_string_value_ms(left) {
        let factor = as_number(right);
        if factor.is_finite() {
            return number_to_value(duration_ms as f64 * factor);
        }
    }
    if let Some(duration_ms) = duration_string_value_ms(right) {
        let factor = as_number(left);
        if factor.is_finite() {
            return number_to_value(duration_ms as f64 * factor);
        }
    }

    if let Some(repeated) = repeat_string(left, right).or_else(|| repeat_string(right, left)) {
        return Value::String(repeated);
    }

    eval_arithmetic(left, right, |a, b| a * b)
}

#[allow(clippy::cast_precision_loss)]
fn eval_div(left: &Value, right: &Value) -> Value {
    if let Some(left_duration_ms) = duration_string_value_ms(left) {
        let divisor = as_number(right);
        if divisor.is_finite() && divisor != 0.0 {
            return number_to_value(left_duration_ms as f64 / divisor);
        }
    }
    eval_arithmetic(left, right, |a, b| a / b)
}

#[allow(clippy::cast_precision_loss)]
fn eval_mod(left: &Value, right: &Value) -> Value {
    if left.is_null() || right.is_null() {
        return Value::Null;
    }
    let divisor = as_number(right);
    if divisor == 0.0 {
        return Value::Null;
    }
    if let Some(left_duration_ms) = duration_string_value_ms(left) {
        if divisor.is_finite() {
            return number_to_value(left_duration_ms as f64 % divisor);
        }
    }
    eval_arithmetic(left, right, |a, b| a % b)
}

fn eval_arithmetic(left: &Value, right: &Value, f: fn(f64, f64) -> f64) -> Value {
    if left.is_null() || right.is_null() {
        return Value::Null;
    }
    let a = as_number(left);
    let b = as_number(right);
    if a.is_nan() || b.is_nan() {
        return Value::Null;
    }
    number_to_value(f(a, b))
}

fn values_equal(left: &Value, right: &Value) -> bool {
    if let Some(ordering) = compare_date_like_values(left, right) {
        return ordering == std::cmp::Ordering::Equal;
    }
    if let Some(ordering) = compare_duration_like_values(left, right) {
        return ordering == std::cmp::Ordering::Equal;
    }
    if let Some(ordering) = compare_link_values(left, right) {
        return ordering == std::cmp::Ordering::Equal;
    }
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Array(a), Value::Array(b)) => a == b,
        _ => false,
    }
}

pub(crate) fn compare_values(left: &Value, right: &Value) -> Option<std::cmp::Ordering> {
    match (left, right) {
        (Value::Null, Value::Null) => return Some(std::cmp::Ordering::Equal),
        (Value::Null, _) => return Some(std::cmp::Ordering::Less),
        (_, Value::Null) => return Some(std::cmp::Ordering::Greater),
        _ => {}
    }
    if let Some(ordering) = compare_date_like_values(left, right) {
        return Some(ordering);
    }
    if let Some(ordering) = compare_duration_like_values(left, right) {
        return Some(ordering);
    }
    if let Some(ordering) = compare_link_values(left, right) {
        return Some(ordering);
    }
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&b.as_f64().unwrap_or(0.0)),
        (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
        (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

/// Dataview's link order: by path, then kind (file, heading, block), then
/// subpath; display text and embedding do not count, so `[[A|x]]` equals
/// `[[A]]`. Paths compare as written: comparisons with a note lookup first
/// point both links at the notes they resolve to
/// ([`resolve_comparison_links`]).
pub(crate) fn compare_link_values(left: &Value, right: &Value) -> Option<std::cmp::Ordering> {
    let (Value::String(left), Value::String(right)) = (left, right) else {
        return None;
    };
    let left = parse_wikilink(left)?;
    let right = parse_wikilink(right)?;
    Some(
        left.path
            .cmp(&right.path)
            .then_with(|| left.link_type.cmp(right.link_type))
            .then_with(|| left.subpath.cmp(&right.subpath)),
    )
}

fn compare_date_like_values(left: &Value, right: &Value) -> Option<std::cmp::Ordering> {
    match (date_string_value_ms(left), date_string_value_ms(right)) {
        (Some(left_ms), Some(right_ms)) => Some(left_ms.cmp(&right_ms)),
        (Some(left_ms), None) => integer_value_ms(right).map(|right_ms| left_ms.cmp(&right_ms)),
        (None, Some(right_ms)) => integer_value_ms(left).map(|left_ms| left_ms.cmp(&right_ms)),
        (None, None) => None,
    }
}

fn compare_duration_like_values(left: &Value, right: &Value) -> Option<std::cmp::Ordering> {
    match (
        duration_string_value_ms(left),
        duration_string_value_ms(right),
    ) {
        (Some(left_ms), Some(right_ms)) => Some(left_ms.cmp(&right_ms)),
        (Some(left_ms), None) => integer_value_ms(right).map(|right_ms| left_ms.cmp(&right_ms)),
        (None, Some(right_ms)) => integer_value_ms(left).map(|left_ms| left_ms.cmp(&right_ms)),
        (None, None) => None,
    }
}

fn date_like_value_ms(value: &Value) -> Option<i64> {
    date_string_value_ms(value).or_else(|| integer_value_ms(value))
}

/// The kind [`compare_values`] orders `value` by: 0 for null (before every
/// value), 1 booleans, 2 numbers, 3 plain strings, 4 date-like strings (by
/// instant), 5 duration-like strings (by length); `None` for lists and
/// objects. Among nulls and values of one kind it is a total order; across
/// kinds it may fall back to display text and is not transitive.
pub(crate) fn comparison_kind(value: &Value) -> Option<u8> {
    match value {
        Value::Null => Some(0),
        Value::Bool(_) => Some(1),
        Value::Number(_) => Some(2),
        Value::String(_) if date_string_value_ms(value).is_some() => Some(4),
        Value::String(_) if duration_string_value_ms(value).is_some() => Some(5),
        Value::String(_) => Some(3),
        Value::Array(_) | Value::Object(_) => None,
    }
}

fn date_string_value_ms(value: &Value) -> Option<i64> {
    let Value::String(text) = value else {
        return None;
    };
    parse_date_like_string(text)
}

fn duration_like_value_ms(value: &Value) -> Option<i64> {
    duration_string_value_ms(value).or_else(|| integer_value_ms(value))
}

fn duration_string_value_ms(value: &Value) -> Option<i64> {
    let Value::String(text) = value else {
        return None;
    };
    crate::expression::functions::parse_duration_string(text)
}

fn integer_value_ms(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().or_else(|| {
            let value = number.as_f64()?;
            if value.is_finite() && value.fract() == 0.0 {
                value.to_string().parse::<i64>().ok()
            } else {
                None
            }
        }),
        _ => None,
    }
}

fn repeat_string(string_value: &Value, count_value: &Value) -> Option<String> {
    let Value::String(text) = string_value else {
        return None;
    };
    if date_string_value_ms(string_value).is_some()
        || duration_string_value_ms(string_value).is_some()
    {
        return None;
    }
    let count = integer_value_ms(count_value)?;
    usize::try_from(count)
        .ok()
        .and_then(|count| crate::resource_limits::checked_repeat(text, count))
}

#[must_use]
pub fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

#[must_use]
pub fn as_number(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::Bool(true) => 1.0,
        Value::Bool(false) => 0.0,
        Value::String(s) => s.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

#[must_use]
pub fn value_to_display(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(0.0);
            // Intentional: check if float is exactly an integer value
            #[allow(clippy::float_cmp)]
            if f == f.trunc() && f.abs() < 1e15 {
                #[allow(clippy::cast_possible_truncation)]
                return format!("{}", f as i64);
            }
            n.to_string()
        }
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

pub fn number_to_value(n: f64) -> Value {
    // Intentional: check if float is exactly an integer value within i64 range
    #[allow(clippy::float_cmp, clippy::cast_precision_loss)]
    if n == n.trunc() && n.abs() < (i64::MAX as f64) {
        #[allow(clippy::cast_possible_truncation)]
        return Value::Number(serde_json::Number::from(n as i64));
    }
    serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expression::parse::Parser;
    use crate::expression::value::DataviewTimeZone;
    use serde_json::json;
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::time::Duration;

    #[test]
    fn comparison_kinds_order_their_values_totally() {
        use serde_json::json;
        let values = [
            json!(null),
            json!(true),
            json!(false),
            json!(1),
            json!(10),
            json!(2.5),
            json!(-3),
            json!("9"),
            json!("10a"),
            json!("b"),
            json!(""),
            json!("2026-01-02"),
            json!("2025-12-31T23:00:00"),
            json!("2026-1-5"),
            json!("3 days"),
            json!("1 day, 2 hours"),
            json!("45 minutes"),
            json!([1]),
        ];
        let kind = |value: &Value| comparison_kind(value);
        assert_eq!(kind(&json!("2026-01-02")), Some(4));
        assert_eq!(kind(&json!("3 days")), Some(5));
        assert_eq!(kind(&json!("b")), Some(3));
        assert_eq!(kind(&json!([1])), None);
        // Within nulls plus one kind, the comparison is defined and
        // transitive.
        for left in &values {
            for middle in &values {
                for right in &values {
                    let kinds = [kind(left), kind(middle), kind(right)];
                    let Some(shared) = kinds.iter().flatten().copied().find(|kind| *kind != 0)
                    else {
                        continue;
                    };
                    if kinds
                        .iter()
                        .any(|kind| !matches!(kind, Some(0)) && *kind != Some(shared))
                    {
                        continue;
                    }
                    let order = |a: &Value, b: &Value| compare_values(a, b).expect("same kind");
                    if order(left, middle).is_le() && order(middle, right).is_le() {
                        assert!(order(left, right).is_le(), "{left} {middle} {right}");
                    }
                }
            }
        }
    }

    fn eval(input: &str) -> Value {
        eval_with_now(input, 1_776_482_700_000)
    }

    fn test_note() -> NoteRecord {
        NoteRecord {
            bindings: Vec::new(),
            relationships: Vec::new(),
            derived: crate::properties::NoteDerived::default(),
            document_id: "note-id".to_string(),
            document_path: "note.md".to_string(),
            file_name: "note".to_string(),
            file_ext: "md".to_string(),
            file_mtime: 0,
            file_ctime: 0,
            file_size: 0,
            properties: serde_json::json!({}),
            tags: Vec::new(),
            links: Vec::new(),
            body_links: Vec::new(),
            starred: false,
            inlinks: Vec::new(),
            aliases: Vec::new(),
            frontmatter: serde_json::json!({}),
            periodic_type: None,
            periodic_date: None,
            list_items: Vec::new(),
            tasks: Vec::new(),
            raw_inline_expressions: Vec::new(),
            inline_expressions: Vec::new(),
            property_order: Vec::new(),
        }
    }

    fn eval_with_now(input: &str, now_ms: i64) -> Value {
        let expr = Parser::new(input).unwrap().parse().unwrap();
        let note = NoteRecord {
            bindings: Vec::new(),
            relationships: Vec::new(),
            derived: crate::properties::NoteDerived::default(),
            document_id: "note-id".to_string(),
            document_path: "folder/note.md".to_string(),
            file_name: "note".to_string(),
            file_ext: "md".to_string(),
            file_mtime: 1_700_000_000,
            file_ctime: 1_600_000_000,
            file_size: 1234,
            properties: serde_json::json!({
                "status": "done",
                "count": 42,
                "tags": ["a", "b"],
                "due": "2026-04",
                "due date": "2026-04",
                "estimate": "1d 3h",
                "author": "[[alice]]",
                "Mixed CASE": "loud",
                "snake_case": "yes"
            }),
            tags: vec!["#tag1".to_string(), "#tag2/nested".to_string()],
            links: vec!["other.md".to_string()],
            body_links: Vec::new(),
            starred: false,
            inlinks: vec!["[[home]]".to_string()],
            aliases: vec!["Note Alias".to_string()],
            frontmatter: serde_json::json!({"Date": "2026-04-18", "status": "done"}),
            periodic_type: None,
            periodic_date: None,
            list_items: vec![],
            tasks: vec![],
            raw_inline_expressions: vec![],
            inline_expressions: vec![],
            property_order: Vec::new(),
        };
        let formulas = BTreeMap::new();
        let mut ctx = EvalContext::new(&note, &formulas);
        ctx.now_ms = now_ms;
        ctx.time_zone = DataviewTimeZone::FixedOffsetMinutes(0);
        evaluate(&expr, &ctx).unwrap()
    }

    fn eval_with_now_and_time_zone(input: &str, now_ms: i64, time_zone: DataviewTimeZone) -> Value {
        let expr = Parser::new(input).unwrap().parse().unwrap();
        let note = NoteRecord {
            bindings: Vec::new(),
            relationships: Vec::new(),
            derived: crate::properties::NoteDerived::default(),
            document_id: "note-id".to_string(),
            document_path: "folder/note.md".to_string(),
            file_name: "note".to_string(),
            file_ext: "md".to_string(),
            file_mtime: 1_700_000_000,
            file_ctime: 1_600_000_000,
            file_size: 1234,
            properties: serde_json::json!({
                "status": "done",
                "count": 42,
                "tags": ["a", "b"],
                "due": "2026-04",
                "due date": "2026-04",
                "estimate": "1d 3h",
                "author": "[[alice]]",
                "Mixed CASE": "loud",
                "snake_case": "yes"
            }),
            tags: vec!["#tag1".to_string(), "#tag2/nested".to_string()],
            links: vec!["other.md".to_string()],
            body_links: Vec::new(),
            starred: false,
            inlinks: vec!["[[home]]".to_string()],
            aliases: vec!["Note Alias".to_string()],
            frontmatter: serde_json::json!({"Date": "2026-04-18", "status": "done"}),
            periodic_type: None,
            periodic_date: None,
            list_items: vec![],
            tasks: vec![],
            raw_inline_expressions: vec![],
            inline_expressions: vec![],
            property_order: Vec::new(),
        };
        let formulas = BTreeMap::new();
        let mut ctx = EvalContext::new(&note, &formulas);
        ctx.now_ms = now_ms;
        ctx.time_zone = time_zone;
        evaluate(&expr, &ctx).unwrap()
    }

    #[test]
    fn eval_literals() {
        assert_eq!(eval("null"), Value::Null);
        assert_eq!(eval("true"), Value::Bool(true));
        assert_eq!(eval("42"), serde_json::json!(42));
        assert_eq!(eval(r#""hello""#), Value::String("hello".to_string()));
    }

    #[test]
    fn eval_arithmetic() {
        assert_eq!(eval("1 + 2"), serde_json::json!(3));
        assert_eq!(eval("10 - 3"), serde_json::json!(7));
        assert_eq!(eval("4 * 5"), serde_json::json!(20));
        assert_eq!(eval("10 / 3"), serde_json::json!(10.0 / 3.0));
        assert_eq!(eval("7 % 4"), serde_json::json!(3));
        assert_eq!(eval("(1 + 2) * 3"), serde_json::json!(9));
    }

    #[test]
    fn eval_string_concatenation() {
        assert_eq!(
            eval(r#""hello" + " " + "world""#),
            Value::String("hello world".to_string())
        );
        assert_eq!(
            eval(r#""count: " + 42"#),
            Value::String("count: 42".to_string())
        );
    }

    #[test]
    fn eval_comparison() {
        assert_eq!(eval("1 > 0"), Value::Bool(true));
        assert_eq!(eval("1 < 0"), Value::Bool(false));
        assert_eq!(eval("1 = 1"), Value::Bool(true));
        assert_eq!(eval("1 == 1"), Value::Bool(true));
        assert_eq!(eval("1 != 2"), Value::Bool(true));
        assert_eq!(eval("5 >= 5"), Value::Bool(true));
        assert_eq!(eval("5 <= 4"), Value::Bool(false));
    }

    #[test]
    fn eval_boolean_logic() {
        assert_eq!(eval("true && false"), Value::Bool(false));
        assert_eq!(eval("true || false"), Value::Bool(true));
        assert_eq!(eval("!true"), Value::Bool(false));
        assert_eq!(eval("!false"), Value::Bool(true));
        assert_eq!(eval("!null"), Value::Bool(true));
    }

    #[test]
    fn eval_property_access() {
        assert_eq!(eval("status"), Value::String("done".to_string()));
        assert_eq!(eval("count"), serde_json::json!(42));
        assert_eq!(eval("nonexistent"), Value::Null);
    }

    #[test]
    fn eval_task_status_metadata_access() {
        let status_object =
            r#"{"status":"x","statusName":"Done","statusType":"DONE","statusNext":" "}"#;
        assert_eq!(
            eval(&format!("{status_object}.status.symbol")),
            Value::String("x".to_string())
        );
        assert_eq!(
            eval(&format!("{status_object}.status.name")),
            Value::String("Done".to_string())
        );
        assert_eq!(
            eval(&format!("{status_object}.status.type")),
            Value::String("DONE".to_string())
        );
        assert_eq!(
            eval(&format!("{status_object}.status.nextSymbol")),
            Value::String(" ".to_string())
        );
        assert_eq!(eval(&format!("{status_object}.status.length")), json!(1));
    }

    #[test]
    fn eval_field_name_normalization() {
        assert_eq!(eval("DUE-DATE.month"), serde_json::json!(4));
        assert_eq!(eval("mixed-case"), Value::String("loud".to_string()));
        assert_eq!(eval("SNAKE-CASE"), Value::String("yes".to_string()));
        assert_eq!(eval("FILE.NAME"), Value::String("note".to_string()));
        assert_eq!(
            eval(r#"{"Due Date": "2026-04"}["due-date"].month"#),
            serde_json::json!(4)
        );
        assert_eq!(
            eval(r#"{"Mixed CASE": 7}.mixed-case"#),
            serde_json::json!(7)
        );
    }

    #[test]
    fn eval_file_fields() {
        assert_eq!(
            eval("file.path"),
            Value::String("folder/note.md".to_string())
        );
        assert_eq!(eval("file.name"), Value::String("note".to_string()));
        assert_eq!(eval("file.basename"), Value::String("note".to_string()));
        assert_eq!(eval("file.ext"), Value::String("md".to_string()));
        assert_eq!(eval("file.folder"), Value::String("folder".to_string()));
        assert_eq!(
            eval("file.link"),
            Value::String("[[folder/note]]".to_string())
        );
        assert_eq!(eval("file.size"), serde_json::json!(1234));
        assert_eq!(eval("file.mtime"), serde_json::json!(1_700_000_000));
        assert_eq!(eval("file.ctime"), serde_json::json!(1_600_000_000));
        assert_eq!(eval("file.mday"), Value::String("1970-01-20".to_string()));
        assert_eq!(eval("file.cday"), Value::String("1970-01-19".to_string()));
        assert_eq!(eval("file.mtime.year"), serde_json::json!(1970));
        assert_eq!(eval("file.mtime.month"), serde_json::json!(1));
        assert_eq!(eval("file.mtime.weekday"), serde_json::json!(2));
    }

    #[test]
    fn eval_file_tags_and_links() {
        assert_eq!(
            eval("file.tags"),
            serde_json::json!(["#tag1", "#tag2", "#tag2/nested"])
        );
        assert_eq!(
            eval("file.etags"),
            serde_json::json!(["#tag1", "#tag2/nested"])
        );
        assert_eq!(eval("file.links"), serde_json::json!(["other.md"]));
        assert_eq!(eval("file.outlinks"), serde_json::json!(["other.md"]));
        assert_eq!(eval("file.inlinks"), serde_json::json!(["[[home]]"]));
        assert_eq!(eval("file.aliases"), serde_json::json!(["Note Alias"]));
    }

    #[test]
    fn eval_file_day_and_frontmatter() {
        assert_eq!(eval("file.day"), Value::String("2026-04-18".to_string()));
        assert_eq!(eval("file.day.year"), serde_json::json!(2026));
        assert_eq!(eval("due.month"), serde_json::json!(4));
        assert_eq!(eval(r#"note["status"]"#), Value::String("done".to_string()));
        assert_eq!(
            eval("file.frontmatter.status"),
            Value::String("done".to_string())
        );
    }

    #[test]
    fn eval_this_binding() {
        assert_eq!(eval("this.status"), Value::String("done".to_string()));
        assert_eq!(eval("this.file.name"), Value::String("note".to_string()));
        assert_eq!(eval("this.file.day.year"), serde_json::json!(2026));
        assert_eq!(
            eval(r#"this["due date"]"#),
            Value::String("2026-04".to_string())
        );
        assert_eq!(
            eval(r#"default(this.missing, "none")"#),
            Value::String("none".to_string())
        );
        assert_eq!(
            eval(r##"contains(this.file.tags, "#tag2")"##),
            Value::Bool(true)
        );
    }

    #[test]
    fn eval_date_shortcuts() {
        use crate::expression::functions::parse_date_string;

        let now_ms = 1_776_482_700_000;

        assert_eq!(
            eval_with_now("date(now)", now_ms),
            serde_json::json!(now_ms)
        );
        assert_eq!(
            eval_with_now("date(today)", now_ms),
            serde_json::json!(parse_date_string("2026-04-18").unwrap())
        );
        assert_eq!(
            eval_with_now("date(tomorrow)", now_ms),
            serde_json::json!(parse_date_string("2026-04-19").unwrap())
        );
        assert_eq!(
            eval_with_now("date(yesterday)", now_ms),
            serde_json::json!(parse_date_string("2026-04-17").unwrap())
        );
        assert_eq!(
            eval_with_now("date(sow)", now_ms),
            serde_json::json!(parse_date_string("2026-04-13").unwrap())
        );
        assert_eq!(
            eval_with_now("date(eow)", now_ms),
            serde_json::json!(parse_date_string("2026-04-19").unwrap())
        );
        assert_eq!(
            eval_with_now("date(som)", now_ms),
            serde_json::json!(parse_date_string("2026-04-01").unwrap())
        );
        assert_eq!(
            eval_with_now("date(eom)", now_ms),
            serde_json::json!(parse_date_string("2026-04-30").unwrap())
        );
        assert_eq!(
            eval_with_now("date(soy)", now_ms),
            serde_json::json!(parse_date_string("2026-01-01").unwrap())
        );
        assert_eq!(
            eval_with_now("date(eoy)", now_ms),
            serde_json::json!(parse_date_string("2026-12-31").unwrap())
        );
    }

    #[test]
    fn eval_date_shortcuts_and_localtime_use_configured_timezone() {
        use crate::expression::functions::parse_date_string;

        let now_ms = parse_date_string("2026-04-17T22:30:00Z").unwrap();
        let tz = DataviewTimeZone::FixedOffsetMinutes(120);

        assert_eq!(
            eval_with_now_and_time_zone("date(now)", now_ms, tz),
            serde_json::json!(parse_date_string("2026-04-18T00:30:00").unwrap())
        );
        assert_eq!(
            eval_with_now_and_time_zone("date(today)", now_ms, tz),
            serde_json::json!(parse_date_string("2026-04-18").unwrap())
        );
        assert_eq!(
            eval_with_now_and_time_zone(
                r#"dateformat(localtime(date("2026-04-17T22:00:00Z")), "yyyy-MM-dd HH:mm")"#,
                now_ms,
                tz
            ),
            Value::String("2026-04-18 00:00".to_string())
        );
    }

    #[test]
    fn links_compare_by_target_as_in_dataview() {
        let link = |text: &str| Value::String(text.to_string());
        let equal = Some(std::cmp::Ordering::Equal);
        assert_eq!(compare_values(&link("[[A|shown]]"), &link("[[A]]")), equal);
        assert_eq!(compare_values(&link("![[A]]"), &link("[[A]]")), equal);
        assert_eq!(
            compare_values(&link("[[A]]"), &link("[[A#Heading]]")),
            Some(std::cmp::Ordering::Less),
            "a file link sorts before heading links by kind"
        );
        assert_eq!(
            compare_values(&link("[[A#One]]"), &link("[[A#Two|x]]")),
            Some(std::cmp::Ordering::Less)
        );
        assert_eq!(
            compare_values(&link("[[B|a]]"), &link("[[A|z]]")),
            Some(std::cmp::Ordering::Greater)
        );
        assert_eq!(eval("[[A|shown]] = [[A]]"), Value::Bool(true));
    }

    #[test]
    fn eval_unquoted_date_and_duration_literals() {
        assert_eq!(
            eval("date(2026-04-18)"),
            serde_json::json!(1_776_470_400_000_i64)
        );
        assert_eq!(eval("dur(1d 3h 20m)"), serde_json::json!(98_400_000_i64));
    }

    #[test]
    fn eval_typeof_and_duration_alias() {
        assert_eq!(
            eval("duration(\"1d 3h\")"),
            serde_json::json!(97_200_000_i64)
        );
        assert_eq!(eval("dur(1d 3h)"), serde_json::json!(97_200_000_i64));
        assert_eq!(eval("typeof(due)"), Value::String("date".to_string()));
        assert_eq!(
            eval("typeof(estimate)"),
            Value::String("duration".to_string())
        );
        assert_eq!(eval("typeof(author)"), Value::String("link".to_string()));
        assert_eq!(
            eval("typeof(file.mtime)"),
            Value::String("date".to_string())
        );
        assert_eq!(
            eval(r#"typeof(link("My Project"))"#),
            Value::String("link".to_string())
        );
        assert_eq!(
            eval("typeof(dur(1d 3h))"),
            Value::String("duration".to_string())
        );
    }

    #[test]
    fn eval_type_coercion_rules() {
        use crate::expression::functions::parse_date_like_string;

        assert_eq!(
            eval("date(2026-04-18) - date(2026-04-17)"),
            serde_json::json!(86_400_000_i64)
        );
        assert_eq!(
            eval("due + dur(1d)"),
            serde_json::json!(parse_date_like_string("2026-04-02").unwrap())
        );
        assert_eq!(
            eval("estimate + dur(1h)"),
            serde_json::json!(100_800_000_i64)
        );
        assert_eq!(eval(r#""ha" * 3"#), Value::String("hahaha".to_string()));
        assert_eq!(eval(r#"3 * "ha""#), Value::String("hahaha".to_string()));
        assert_eq!(eval("estimate * 2"), serde_json::json!(194_400_000_i64));
    }

    #[test]
    fn eval_null_ordering_and_propagation() {
        assert_eq!(eval("null < 0"), Value::Bool(true));
        assert_eq!(eval("null <= date(today)"), Value::Bool(true));
        assert_eq!(eval("nonexistent < 0"), Value::Bool(true));
        assert_eq!(eval("1 + null"), Value::Null);
        assert_eq!(eval("null * 3"), Value::Null);
        assert_eq!(eval("10 % null"), Value::Null);
    }

    #[test]
    fn eval_date_and_duration_comparisons() {
        assert_eq!(eval("due < date(2026-05-01)"), Value::Bool(true));
        assert_eq!(eval("due == date(2026-04)"), Value::Bool(true));
        assert_eq!(eval("estimate == dur(1d 3h)"), Value::Bool(true));
        assert_eq!(eval("estimate > dur(1d)"), Value::Bool(true));
    }

    #[test]
    fn eval_string_length() {
        assert_eq!(eval(r#""hello".length"#), serde_json::json!(5));
    }

    #[test]
    fn string_multiplication_respects_the_shared_output_budget() {
        let input = format!(
            "\"ab\" * {}",
            crate::resource_limits::MAX_EXPRESSION_OUTPUT_CHARS
        );
        assert_eq!(eval(&input), Value::Null);
    }

    #[test]
    fn evaluation_rejects_excessive_ast_operations() {
        let note = test_note();
        let formulas = BTreeMap::new();
        let mut ctx = EvalContext::new(&note, &formulas);
        ctx.budget = Rc::new(crate::resource_limits::EvaluationBudget::with_limits(
            3,
            Duration::from_secs(1),
        ));
        let expr = Expr::Array(vec![Expr::Null, Expr::Null, Expr::Null]);

        let error = evaluate(&expr, &ctx).expect_err("operation budget should be enforced");
        assert!(error.contains("maximum operation count of 3"));
    }

    #[test]
    fn evaluation_rejects_an_expired_deadline() {
        let note = test_note();
        let formulas = BTreeMap::new();
        let mut ctx = EvalContext::new(&note, &formulas);
        ctx.budget = Rc::new(crate::resource_limits::EvaluationBudget::with_limits(
            3,
            Duration::ZERO,
        ));

        let error = evaluate(&Expr::Null, &ctx).expect_err("deadline should be enforced");
        assert!(error.contains("time budget"));
    }

    #[test]
    fn evaluation_budget_resets_between_top_level_calls() {
        let note = test_note();
        let formulas = BTreeMap::new();
        let mut ctx = EvalContext::new(&note, &formulas);
        ctx.budget = Rc::new(crate::resource_limits::EvaluationBudget::with_limits(
            1,
            Duration::from_secs(1),
        ));

        assert_eq!(evaluate(&Expr::Null, &ctx), Ok(Value::Null));
        assert_eq!(evaluate(&Expr::Null, &ctx), Ok(Value::Null));
    }

    #[test]
    fn eval_array_length() {
        assert_eq!(eval("[1, 2, 3].length"), serde_json::json!(3));
    }

    #[test]
    fn eval_array_swizzling() {
        assert_eq!(
            eval(r#"[{"name": "Ada"}, {"name": "Lin"}].name"#),
            serde_json::json!(["Ada", "Lin"])
        );
        assert_eq!(
            eval(r#"[{"tags": ["a", "b"]}, {"tags": ["c"]}].tags"#),
            serde_json::json!(["a", "b", "c"])
        );
        assert_eq!(
            eval(r#"[{"user": {"name": "Ada"}}, {"user": {"name": "Lin"}}].user.name"#),
            serde_json::json!(["Ada", "Lin"])
        );
        assert_eq!(
            eval(r#"[{"name": "Ada"}, {}].name"#),
            serde_json::json!(["Ada", null])
        );
        assert_eq!(
            eval(r#"[{"name": "Ada"}, {"name": "Lin"}]["name"]"#),
            serde_json::json!(["Ada", "Lin"])
        );
    }

    #[test]
    fn eval_formula_ref() {
        let expr = Parser::new("formula.total").unwrap().parse().unwrap();
        let note = NoteRecord {
            bindings: Vec::new(),
            relationships: Vec::new(),
            derived: crate::properties::NoteDerived::default(),
            document_id: "test-id".to_string(),
            document_path: "test.md".to_string(),
            file_name: "test".to_string(),
            file_ext: "md".to_string(),
            file_mtime: 0,
            file_ctime: 0,
            file_size: 0,
            properties: serde_json::json!({}),
            tags: vec![],
            links: vec![],
            body_links: Vec::new(),
            starred: false,
            inlinks: vec![],
            aliases: vec![],
            frontmatter: serde_json::json!({}),
            periodic_type: None,
            periodic_date: None,
            list_items: vec![],
            tasks: vec![],
            raw_inline_expressions: vec![],
            inline_expressions: vec![],
            property_order: Vec::new(),
        };
        let mut formulas = BTreeMap::new();
        formulas.insert("total".to_string(), serde_json::json!(100));
        let ctx = EvalContext::new(&note, &formulas);
        assert_eq!(evaluate(&expr, &ctx).unwrap(), serde_json::json!(100));
    }

    #[test]
    fn eval_division_by_zero() {
        assert_eq!(eval("10 / 0"), Value::Null);
    }

    #[test]
    fn eval_negation() {
        assert_eq!(eval("-5"), serde_json::json!(-5));
        assert_eq!(eval("-(3 + 2)"), serde_json::json!(-5));
    }

    #[test]
    fn eval_nested_boolean() {
        assert_eq!(eval("1 > 0 && 2 > 1"), Value::Bool(true));
        assert_eq!(eval("1 > 0 && 2 < 1"), Value::Bool(false));
    }

    #[test]
    fn eval_object_field_access() {
        assert_eq!(
            eval("file.properties.status"),
            Value::String("done".to_string())
        );
    }

    #[test]
    fn eval_array_literal() {
        assert_eq!(eval("[1, 2, 3]"), serde_json::json!([1, 2, 3]));
    }

    #[test]
    fn eval_index_access() {
        assert_eq!(eval("[10, 20, 30][1 + 1]"), serde_json::json!(30));
        assert_eq!(eval(r#"{"where": 7}["where"]"#), serde_json::json!(7));
        assert_eq!(eval(r#"file["name"]"#), Value::String("note".to_string()));
        assert_eq!(
            eval(r#"file["aliases"][0]"#),
            Value::String("Note Alias".to_string())
        );
    }

    #[test]
    fn eval_meta_link_fields() {
        assert_eq!(
            eval(r"meta([[2021-11-01|Displayed link text]]).display"),
            Value::String("Displayed link text".to_string())
        );
        assert_eq!(
            eval(r#"meta(link("My Project#Next Actions", "Shown")).display"#),
            Value::String("Shown".to_string())
        );
        assert_eq!(
            eval(r"meta([[My Project#Next Actions]]).path"),
            Value::String("My Project".to_string())
        );
        assert_eq!(
            eval(r"meta([[My Project#^9bcbe8]]).subpath"),
            Value::String("9bcbe8".to_string())
        );
        assert_eq!(
            eval(r"meta(![[My Project#^9bcbe8]]).embed"),
            Value::Bool(true)
        );
        assert_eq!(
            eval(r"meta([[My Project#Next Actions]]).type"),
            Value::String("header".to_string())
        );
        assert_eq!(
            eval(r#"meta(link("My Project#Next Actions", "Shown")).subpath"#),
            Value::String("Next Actions".to_string())
        );
    }

    #[test]
    fn eval_object_literal() {
        assert_eq!(
            eval(r#"{"a": 1, "b": 2}"#),
            serde_json::json!({"a": 1, "b": 2})
        );
    }

    fn eval_with_lookup(input: &str, lookup: &HashMap<String, NoteRecord>) -> Value {
        let expr = Parser::new(input).unwrap().parse().unwrap();
        let note = NoteRecord {
            bindings: Vec::new(),
            relationships: Vec::new(),
            derived: crate::properties::NoteDerived::default(),
            document_id: "note-id".to_string(),
            document_path: "folder/note.md".to_string(),
            file_name: "note".to_string(),
            file_ext: "md".to_string(),
            file_mtime: 1_700_000_000,
            file_ctime: 1_700_000_000,
            file_size: 1234,
            properties: serde_json::json!({"author": "[[alice]]"}),
            tags: vec![],
            links: vec!["[[alice]]".to_string()],
            body_links: Vec::new(),
            starred: false,
            inlinks: vec![],
            aliases: vec![],
            frontmatter: serde_json::json!({}),
            periodic_type: None,
            periodic_date: None,
            list_items: vec![],
            tasks: vec![],
            raw_inline_expressions: vec![],
            inline_expressions: vec![],
            property_order: Vec::new(),
        };
        let formulas = BTreeMap::new();
        let ctx = EvalContext::new(&note, &formulas).with_note_lookup(lookup);
        evaluate(&expr, &ctx).unwrap()
    }

    #[test]
    fn link_equality_resolves_links_to_their_notes() {
        let note = |path: &str| NoteRecord {
            bindings: Vec::new(),
            relationships: Vec::new(),
            derived: crate::properties::NoteDerived::default(),
            document_id: path.to_string(),
            document_path: path.to_string(),
            file_name: path
                .rsplit('/')
                .next()
                .unwrap()
                .trim_end_matches(".md")
                .to_string(),
            file_ext: "md".to_string(),
            file_mtime: 0,
            file_ctime: 0,
            file_size: 0,
            properties: serde_json::json!({}),
            tags: vec![],
            links: vec![],
            body_links: Vec::new(),
            starred: false,
            inlinks: vec![],
            aliases: vec![],
            frontmatter: serde_json::json!({}),
            periodic_type: None,
            periodic_date: None,
            list_items: vec![],
            tasks: vec![],
            raw_inline_expressions: vec![],
            inline_expressions: vec![],
            property_order: Vec::new(),
        };
        let mut lookup = HashMap::new();
        lookup.insert("alice".to_string(), note("people/alice.md"));
        lookup.insert("bob".to_string(), note("people/bob.md"));
        let eval = |input: &str| eval_with_lookup(input, &lookup);

        // The row's `author` is `[[alice]]`; display text and embedding do
        // not count, the note and the subpath do.
        assert_eq!(eval("author = [[people/alice|Alice]]"), Value::Bool(true));
        assert_eq!(eval("[[people/alice.md]] = author"), Value::Bool(true));
        assert_eq!(eval("author != ![[people/alice]]"), Value::Bool(false));
        assert_eq!(eval("author = [[people/alice#Bio]]"), Value::Bool(false));
        assert_eq!(eval("author = [[people/bob]]"), Value::Bool(false));
        assert_eq!(
            eval("contains(file.outlinks, [[people/alice|A]])"),
            Value::Bool(true)
        );
        assert_eq!(
            eval("contains([ [[alice#^b1|x]] ], [[people/alice#^b1]])"),
            Value::Bool(true)
        );
        assert_eq!(
            eval("contains(file.outlinks, [[people/alice#^b1]])"),
            Value::Bool(false)
        );
        assert_eq!(eval("contains(file.outlinks, [[bob]])"), Value::Bool(false));
        assert_eq!(
            eval("file.outlinks.contains([[people/alice]])"),
            Value::Bool(true)
        );
        assert_eq!(
            eval("file.outlinks.containsAny([[bob]], [[people/alice|x]])"),
            Value::Bool(true)
        );
        assert_eq!(
            eval("file.outlinks.containsAll([[bob]], [[people/alice]])"),
            Value::Bool(false)
        );
        // A needle that is not a link still matches link text as text.
        assert_eq!(eval("contains(file.outlinks, \"ali\")"), Value::Bool(true));
    }

    #[test]
    fn link_equality_without_a_lookup_compares_paths_as_written() {
        assert_eq!(eval("contains([ [[A|shown]] ], [[A]])"), Value::Bool(true));
        assert_eq!(eval("contains([[A|shown]], [[A]])"), Value::Bool(true));
        assert_eq!(eval("contains([ [[A#H]] ], [[A]])"), Value::Bool(false));
        assert_eq!(eval("[[A]] = [[folder/A]]"), Value::Bool(false));
        assert_eq!(eval("econtains([ [[A|x]] ], [[A]])"), Value::Bool(true));
        assert_eq!(eval("[ [[A|x]] ].contains([[A]])"), Value::Bool(true));
    }

    #[test]
    fn eval_as_file_and_links_to() {
        let alice = NoteRecord {
            bindings: Vec::new(),
            relationships: Vec::new(),
            derived: crate::properties::NoteDerived::default(),
            document_id: "alice-id".to_string(),
            document_path: "people/alice.md".to_string(),
            file_name: "alice".to_string(),
            file_ext: "md".to_string(),
            file_mtime: 1_700_000_001,
            file_ctime: 1_700_000_001,
            file_size: 500,
            properties: serde_json::json!({"role": "editor"}),
            tags: vec!["#person".to_string()],
            links: vec!["[[note]]".to_string()],
            body_links: Vec::new(),
            starred: false,
            inlinks: vec!["[[note]]".to_string()],
            aliases: vec!["Alice".to_string()],
            frontmatter: serde_json::json!({"role": "editor"}),
            periodic_type: None,
            periodic_date: None,
            list_items: vec![],
            tasks: vec![],
            raw_inline_expressions: vec![],
            inline_expressions: vec![],
            property_order: Vec::new(),
        };
        let mut lookup = HashMap::new();
        lookup.insert("alice".to_string(), alice);

        // asFile() on a wikilink returns the file object
        let file_obj = eval_with_lookup(r#""[[alice]]".asFile()"#, &lookup);
        assert_eq!(
            file_obj.get("name").unwrap(),
            &Value::String("alice".to_string())
        );
        assert_eq!(
            file_obj.get("ext").unwrap(),
            &Value::String("md".to_string())
        );
        assert_eq!(
            file_obj.get("properties").unwrap().get("role").unwrap(),
            &Value::String("editor".to_string())
        );

        // asFile() on unknown link returns null
        assert_eq!(
            eval_with_lookup(r#""[[nobody]]".asFile()"#, &lookup),
            Value::Null
        );

        // linksTo() checks outbound links of the source note
        assert_eq!(
            eval_with_lookup(r#""[[alice]]".linksTo("[[note]]")"#, &lookup),
            Value::Bool(true)
        );
        assert_eq!(
            eval_with_lookup(r#""[[alice]]".linksTo("[[other]]")"#, &lookup),
            Value::Bool(false)
        );

        // asFile().property navigation
        assert_eq!(
            eval_with_lookup(r#""[[alice]]".asFile().properties.role"#, &lookup),
            Value::String("editor".to_string())
        );
    }

    #[test]
    fn eval_link_indexing_and_alias_resolution() {
        let alice = NoteRecord {
            bindings: Vec::new(),
            relationships: Vec::new(),
            derived: crate::properties::NoteDerived::default(),
            document_id: "alice-id".to_string(),
            document_path: "people/alice.md".to_string(),
            file_name: "alice".to_string(),
            file_ext: "md".to_string(),
            file_mtime: 1_700_000_001,
            file_ctime: 1_700_000_001,
            file_size: 500,
            properties: serde_json::json!({"role": "editor", "team": "docs", "Display Name": "Alice A."}),
            tags: vec!["#person".to_string()],
            links: vec!["[[note]]".to_string()],
            body_links: Vec::new(),
            starred: false,
            inlinks: vec!["[[note]]".to_string()],
            aliases: vec!["Alice".to_string()],
            frontmatter: serde_json::json!({"role": "editor"}),
            periodic_type: None,
            periodic_date: None,
            list_items: vec![],
            tasks: vec![],
            raw_inline_expressions: vec![],
            inline_expressions: vec![],
            property_order: Vec::new(),
        };
        let mut lookup = HashMap::new();
        lookup.insert("alice".to_string(), alice);

        assert_eq!(
            eval_with_lookup("[[alice]].role", &lookup),
            Value::String("editor".to_string())
        );
        assert_eq!(
            eval_with_lookup("[[people/alice]].team", &lookup),
            Value::String("docs".to_string())
        );
        assert_eq!(
            eval_with_lookup(r#"[[Alice]]["role"]"#, &lookup),
            Value::String("editor".to_string())
        );
        assert_eq!(
            eval_with_lookup("[[alice]].file.name", &lookup),
            Value::String("alice".to_string())
        );
        assert_eq!(
            eval_with_lookup("[[Alice]].display-name", &lookup),
            Value::String("Alice A.".to_string())
        );
        assert_eq!(
            eval_with_lookup("[[Alice]].FILE.NAME", &lookup),
            Value::String("alice".to_string())
        );
        assert_eq!(eval_with_lookup("[[nobody]].role", &lookup), Value::Null);
    }
}
