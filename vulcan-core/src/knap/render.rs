//! Knap's evaluator, a port of upstream's `src/renderer.ts` and the render
//! half of `src/engine.ts` at [`super::REVIEWED_COMMIT`]: variable
//! resolution (§4.2), operators (§4.5), conditions and loops (§4.6–4.7),
//! filters (§4.8), `set` scoping (§4.9), whitespace (§4.11), and error
//! ordering (§4.12) of `docs/design/knap.md`.

use std::collections::HashSet;
use std::sync::Arc;

use super::filters::{self, Clock, FilterInput, FilterRegistry};
use super::limits::{Budget, Fault, Limits};
use super::parser::{is_literal_argument, BinaryOp, Expr, ExprKind, Literal, Node};
use super::value::{count, is_js_whitespace, utf16_len, Map, Value};
use super::{ErrorCode, TemplateError, TemplateWarning, WarningCode};

pub(crate) struct Rendered {
    pub output: String,
    pub errors: Vec<TemplateError>,
    pub warnings: Vec<TemplateWarning>,
}

struct Renderer<'a> {
    filters: &'a FilterRegistry,
    allow_regex: bool,
    clock: &'a Clock,
    budget: Budget,
    errors: Vec<TemplateError>,
    warnings: Vec<TemplateWarning>,
    warning_keys: HashSet<(WarningCode, String, u32, u32, String)>,
    pending_trim: bool,
    /// The caller's variables, never written.
    base: &'a Map,
    /// Scopes above `base`: the render's own top-level scope, then one per
    /// active loop iteration. `set` writes into the last.
    frames: Vec<Map>,
}

pub(crate) fn render(
    ast: &[Node],
    variables: &Map,
    filters: &FilterRegistry,
    limits: Limits,
    allow_regex: bool,
    clock: &Clock,
) -> Rendered {
    let mut renderer = Renderer {
        filters,
        allow_regex,
        clock,
        budget: Budget::new(limits),
        errors: Vec::new(),
        warnings: Vec::new(),
        warning_keys: HashSet::new(),
        pending_trim: false,
        base: variables,
        frames: vec![Map::new()],
    };
    let result = renderer
        .budget
        .variables(variables)
        .and_then(|()| renderer.nodes(ast));
    match result {
        Ok(output) => Rendered {
            output,
            errors: renderer.errors,
            warnings: renderer.warnings,
        },
        Err(fault) => {
            let mut errors = renderer.errors;
            errors.push(TemplateError {
                code: fault.code,
                message: fault.message,
                line: fault.line.unwrap_or(1),
                column: fault.column.unwrap_or(1),
            });
            Rendered {
                output: String::new(),
                errors,
                warnings: renderer.warnings,
            }
        }
    }
}

/// Where a dotted path walk currently is: the variable scope or a value.
enum Cursor {
    Scope,
    Value(Value),
}

impl Renderer<'_> {
    /// The value of the innermost scope that binds `key`.
    fn lookup(&self, key: &str) -> Value {
        self.frames
            .iter()
            .rev()
            .find_map(|frame| frame.get(key))
            .or_else(|| self.base.get(key))
            .cloned()
            .unwrap_or_default()
    }

    fn own(&self, cursor: &Cursor, key: &str) -> Value {
        match cursor {
            Cursor::Scope => self.lookup(key),
            Cursor::Value(value) => value.property_str(key),
        }
    }

    /// Records a statement's failure, or passes a limit violation on.
    fn record(&mut self, fault: Fault, line: u32, column: u32) -> Result<String, Fault> {
        if fault.code == ErrorCode::LimitExceeded {
            return Err(fault);
        }
        self.errors.push(TemplateError {
            code: fault.code,
            message: fault.message,
            line: fault.line.unwrap_or(line),
            column: fault.column.unwrap_or(column),
        });
        Ok(String::new())
    }

    fn nodes(&mut self, nodes: &[Node]) -> Result<String, Fault> {
        let mut output = String::new();
        // The output's length in UTF-16 code units, kept as it grows so the
        // limit check never recounts what is already there.
        let mut length = 0;
        for node in nodes {
            let rendered = self.node(node)?;
            let rendered_length = utf16_len(&rendered);
            self.budget.output_length(length + rendered_length)?;
            if self.pending_trim && !rendered.is_empty() {
                let trimmed = trim_leading_line(&rendered);
                let removed = &rendered[..rendered.len() - trimmed.len()];
                length += rendered_length - utf16_len(removed);
                output.push_str(trimmed);
                self.pending_trim = false;
            } else {
                length += rendered_length;
                output.push_str(&rendered);
            }
        }
        Ok(output)
    }

    fn node(&mut self, node: &Node) -> Result<String, Fault> {
        self.budget.step()?;
        match node {
            Node::Text { value } => {
                if self.pending_trim {
                    self.pending_trim = false;
                    return Ok(trim_leading_line(value).to_owned());
                }
                Ok(value.clone())
            }
            Node::Variable {
                expression,
                line,
                column,
            } => match self
                .evaluate(expression)
                .and_then(|value| self.stringify(&value))
            {
                Ok(text) => Ok(text.to_string()),
                Err(fault) => self.record(fault, *line, *column),
            },
            Node::If {
                condition,
                consequent,
                elseifs,
                alternate,
                trim_right,
                line,
                column,
            } => match self.render_if(condition, consequent, elseifs, alternate.as_deref()) {
                Ok(output) => {
                    if *trim_right {
                        self.pending_trim = true;
                    }
                    Ok(output)
                }
                Err(fault) => self.record(fault, *line, *column),
            },
            Node::For {
                iterator,
                iterable,
                body,
                trim_right,
                line,
                column,
            } => match self.render_for(iterator, iterable, body, *line, *column) {
                Ok(output) => {
                    if *trim_right {
                        self.pending_trim = true;
                    }
                    Ok(output)
                }
                Err(fault) => self.record(fault, *line, *column),
            },
            Node::Set {
                variable,
                value,
                trim_right,
                line,
                column,
            } => {
                let assigned = self.evaluate(value).and_then(|value| {
                    self.budget.value(&value)?;
                    Ok(value)
                });
                match assigned {
                    Ok(value) => {
                        if let Some(frame) = self.frames.last_mut() {
                            frame.insert(variable.clone(), value);
                        }
                        if *trim_right {
                            self.pending_trim = true;
                        }
                        Ok(String::new())
                    }
                    Err(fault) => self.record(fault, *line, *column),
                }
            }
        }
    }

    fn render_if(
        &mut self,
        condition: &Expr,
        consequent: &[Node],
        elseifs: &[(Expr, Vec<Node>)],
        alternate: Option<&[Node]>,
    ) -> Result<String, Fault> {
        if self.evaluate(condition)?.is_truthy() {
            return self.nodes(consequent);
        }
        for (condition, body) in elseifs {
            if self.evaluate(condition)?.is_truthy() {
                return self.nodes(body);
            }
        }
        match alternate {
            Some(alternate) => self.nodes(alternate),
            None => Ok(String::new()),
        }
    }

    fn render_for(
        &mut self,
        iterator: &str,
        iterable: &Expr,
        body: &[Node],
        line: u32,
        column: u32,
    ) -> Result<String, Fault> {
        let mut value = self.evaluate(iterable)?;
        if value.is_nullish() {
            return Ok(String::new());
        }
        if let Value::String(text) = &value {
            // `JSON.parse` stops at the first character of anything else.
            let rest = text.trim_start_matches(is_js_whitespace);
            self.budget.touch(text.len() - rest.len())?;
            if rest.starts_with('[') {
                self.budget.touch(rest.len())?;
                if let Ok(parsed @ Value::Array(_)) = Value::from_json(text) {
                    value = parsed;
                }
            }
        }
        let Value::Array(items) = value else {
            self.errors.push(TemplateError {
                code: ErrorCode::RenderError,
                message: format!(
                    "For loop iterable is not an array: {}",
                    javascript_typeof(&value)
                ),
                line,
                column,
            });
            return Ok(String::new());
        };
        // Each iteration starts from the whitespace state before the loop.
        let pending_before = self.pending_trim;
        let index_name = format!("{iterator}_index");
        let length = items.len();
        let mut results: Vec<String> = Vec::new();
        let mut output_length = 0;
        for (index, item) in items.iter().enumerate() {
            self.budget.step()?;
            let mut frame = Map::new();
            frame.insert(iterator.to_owned(), item.clone());
            frame.insert(index_name.clone(), count(index));
            frame.insert("loop".to_owned(), loop_value(index, length));
            self.frames.push(frame);
            self.pending_trim = pending_before;
            let rendered = self.nodes(body);
            self.frames.pop();
            let rendered = rendered?;
            // Drop the opening tag's line break, keeping extra blank lines.
            let result = trim_leading_line(&rendered);
            // An iteration that rendered nothing adds no separator.
            if !result.is_empty() {
                let separator = results.last().is_some_and(|last| !last.ends_with('\n'));
                output_length += utf16_len(result) + usize::from(separator);
                self.budget.output_length(output_length)?;
                results.push(result.to_owned());
            }
        }
        self.pending_trim = pending_before;
        let count = results.len();
        let mut output = String::new();
        for (position, result) in results.iter().enumerate() {
            if position + 1 == count {
                // The closing tag's line break separates iterations; only the
                // last iteration loses it.
                output.push_str(trim_trailing_line(result));
            } else {
                output.push_str(result);
                if !result.ends_with('\n') {
                    output.push('\n');
                }
            }
        }
        Ok(output)
    }

    /// `valueToString` with its size checks. A string is shared, not
    /// copied.
    fn stringify(&mut self, value: &Value) -> Result<Arc<str>, Fault> {
        self.budget.value(value)?;
        if let Value::String(text) = value {
            return Ok(Arc::clone(text));
        }
        let text = value.to_output();
        if value.prints_as_json() {
            self.budget.text(&text)?;
        }
        Ok(text.into())
    }

    fn evaluate(&mut self, expression: &Expr) -> Result<Value, Fault> {
        self.budget.step()?;
        match &expression.kind {
            ExprKind::Literal { value, .. } => Ok(match value {
                Literal::String(text) => Value::String(Arc::clone(text)),
                Literal::Number(number) => Value::Number(*number),
                Literal::Bool(value) => Value::Bool(*value),
                Literal::Null => Value::Null,
            }),
            ExprKind::Identifier { name, path } => {
                let (value, touched) = self.resolve(name, path.as_deref());
                self.budget.touch(touched)?;
                Ok(value)
            }
            ExprKind::Group(inner) => self.evaluate(inner),
            ExprKind::Not(argument) => Ok(Value::Bool(!self.evaluate(argument)?.is_truthy())),
            ExprKind::Member { object, property } => {
                let object = self.evaluate(object)?;
                let property = self.evaluate(property)?;
                if object.is_nullish() {
                    return Ok(Value::Undefined);
                }
                // Indexing a string and its `length` walk it.
                self.charge_string(&object)?;
                Ok(object.property(&property))
            }
            ExprKind::Binary { op, left, right } => {
                let left = self.evaluate(left)?;
                if *op == BinaryOp::Nullish {
                    return if left.is_truthy() {
                        Ok(left)
                    } else {
                        self.evaluate(right)
                    };
                }
                let right = self.evaluate(right)?;
                self.charge_operands(*op, &left, &right)?;
                let ordering = || left.js_compare(&right);
                Ok(Value::Bool(match op {
                    BinaryOp::Eq => left.loose_eq(&right),
                    BinaryOp::NotEq => !left.loose_eq(&right),
                    BinaryOp::Greater => ordering().is_some_and(std::cmp::Ordering::is_gt),
                    BinaryOp::Less => ordering().is_some_and(std::cmp::Ordering::is_lt),
                    BinaryOp::GreaterEq => ordering().is_some_and(std::cmp::Ordering::is_ge),
                    BinaryOp::LessEq => ordering().is_some_and(std::cmp::Ordering::is_le),
                    BinaryOp::Contains => left.contains(&right),
                    BinaryOp::And => left.is_truthy() && right.is_truthy(),
                    BinaryOp::Or => left.is_truthy() || right.is_truthy(),
                    BinaryOp::Nullish => unreachable!("handled above"),
                }))
            }
            ExprKind::Filter { value, name, args } => {
                self.filter(value, name, args, expression.line, expression.column)
            }
        }
    }

    /// Charges for walking a string: indexing it, measuring it, comparing
    /// or searching it.
    fn charge_string(&mut self, value: &Value) -> Result<(), Fault> {
        if let Value::String(text) = value {
            self.budget.touch(text.len())?;
        }
        Ok(())
    }

    /// Charges for the work an operator does on its operands beyond
    /// upstream's step: strings are compared, converted, or searched in full,
    /// and collections are stringified or scanned when the operator needs
    /// their contents rather than their identity.
    fn charge_operands(&mut self, op: BinaryOp, left: &Value, right: &Value) -> Result<(), Fault> {
        let collection = |value: &Value| matches!(value, Value::Array(_) | Value::Object(_));
        let scanned = |value: &Value, other: &Value| match op {
            BinaryOp::Eq | BinaryOp::NotEq => {
                collection(value) && !collection(other) && !other.is_nullish()
            }
            BinaryOp::Greater | BinaryOp::Less | BinaryOp::GreaterEq | BinaryOp::LessEq => {
                collection(value)
            }
            BinaryOp::Contains => collection(value) && !left.is_nullish() && !right.is_nullish(),
            BinaryOp::And | BinaryOp::Or | BinaryOp::Nullish => false,
        };
        if matches!(op, BinaryOp::And | BinaryOp::Or | BinaryOp::Nullish) {
            return Ok(());
        }
        for (value, other) in [(left, right), (right, left)] {
            if scanned(value, other) {
                self.budget.value(value)?;
            } else {
                self.charge_string(value)?;
            }
        }
        Ok(())
    }

    fn filter(
        &mut self,
        value: &Expr,
        name: &str,
        args: &[Expr],
        line: u32,
        column: u32,
    ) -> Result<Value, Fault> {
        let value = self.evaluate(value)?;
        let mut arguments = Vec::with_capacity(args.len());
        for arg in args {
            let mut argument = self.evaluate(arg)?;
            // An unquoted identifier that resolves to nothing stands for its
            // own text: `date:YYYY-MM-DD`, `callout:info`.
            if let (Value::Undefined, ExprKind::Identifier { name, .. }) = (&argument, &arg.kind) {
                argument = Value::from(name.as_str());
            }
            self.budget.value(&argument)?;
            arguments.push(argument);
        }
        let raw_arguments: Vec<Value> = args
            .iter()
            .zip(&arguments)
            .map(|(arg, argument)| {
                let mut arg = arg;
                while let ExprKind::Group(inner) = &arg.kind {
                    arg = inner;
                }
                match &arg.kind {
                    ExprKind::Literal {
                        unquoted: Some(unquoted),
                        ..
                    } => Value::from(unquoted.as_str()),
                    _ => argument.clone(),
                }
            })
            .collect();
        let text = self.stringify(&value)?;
        let param = (!arguments.is_empty()).then(|| {
            arguments
                .iter()
                .map(filters::format_argument)
                .collect::<Vec<_>>()
                .join(",")
        });
        match &param {
            Some(param) => self.budget.text(param)?,
            None => self.budget.value(&Value::Undefined)?,
        }
        let input = FilterInput {
            text: &text,
            value: &value,
        };
        let validate_resolved = !args.iter().all(is_literal_argument);
        let (result, warnings) = filters::apply(
            self.filters,
            name,
            &input,
            param.as_deref(),
            &raw_arguments,
            validate_resolved,
            self.allow_regex,
            self.clock,
            &mut self.budget,
        );
        for (code, message) in warnings {
            let key = (code, name.to_owned(), line, column, message.clone());
            if self.warning_keys.insert(key) {
                self.warnings.push(TemplateWarning {
                    code,
                    filter: name.to_owned(),
                    message,
                    line,
                    column,
                });
            }
        }
        let result = match result {
            None => Value::String(text),
            Some(Ok(result)) => result,
            Some(Err(mut fault)) => {
                fault.line = fault.line.or(Some(line));
                fault.column = fault.column.or(Some(column));
                return Err(fault);
            }
        };
        self.budget.value(&result)?;
        Ok(result)
    }

    /// §4.2: the `{{name}}`-wrapped key, the plain key, then a dotted path.
    /// Also returns the bytes of intermediate strings the path walk read
    /// properties of, for the budget.
    fn resolve(&self, name: &str, path: Option<&[String]>) -> (Value, usize) {
        let trimmed = name.trim_matches(is_js_whitespace);
        let wrapped = self.lookup(&format!("{{{{{trimmed}}}}}"));
        if !matches!(wrapped, Value::Undefined) {
            return (wrapped, 0);
        }
        let plain = self.lookup(trimmed);
        if !matches!(plain, Value::Undefined) || !trimmed.contains('.') {
            return (plain, 0);
        }
        match path {
            Some(path) => self.nested(path.iter().map(String::as_str)),
            None => self.nested(trimmed.split('.')),
        }
    }

    fn nested<'k>(&self, keys: impl Iterator<Item = &'k str>) -> (Value, usize) {
        let mut cursor = Cursor::Scope;
        let mut touched = 0;
        for key in keys {
            if let Cursor::Value(Value::String(text)) = &cursor {
                // `length` and indexes walk the string, once per key form.
                touched += 2 * text.len();
            }
            if let Cursor::Value(value) = &cursor {
                if value.is_nullish() {
                    return (Value::Undefined, touched);
                }
            }
            if let Some((array_key, index)) = bracket_segment(key) {
                let base = if array_key.is_empty() {
                    match &cursor {
                        Cursor::Scope => {
                            // Upstream indexes the variables object itself.
                            cursor = Cursor::Value(self.lookup(strip_one_quote(index)));
                            continue;
                        }
                        Cursor::Value(value) => value.clone(),
                    }
                } else {
                    self.own(&cursor, array_key)
                };
                cursor = Cursor::Value(match &base {
                    Value::Array(_) => base.property(&Value::Number(parse_int(index))),
                    Value::Object(_) => base.property_str(strip_one_quote(index)),
                    _ => return (Value::Undefined, touched),
                });
                continue;
            }
            let wrapped = self.own(&cursor, &format!("{{{{{key}}}}}"));
            cursor = Cursor::Value(if matches!(wrapped, Value::Undefined) {
                self.own(&cursor, key)
            } else {
                wrapped
            });
        }
        match cursor {
            Cursor::Scope => (Value::Undefined, touched),
            Cursor::Value(value) => (value, touched),
        }
    }
}

/// `index.replace(/^["']|["']$/g, '')`: at most one quote from each end.
fn strip_one_quote(index: &str) -> &str {
    let index = index.strip_prefix(['"', '\'']).unwrap_or(index);
    index.strip_suffix(['"', '\'']).unwrap_or(index)
}

/// `/^([^\[]*)\[([^\]]+)\]/` on a path segment with both brackets.
fn bracket_segment(key: &str) -> Option<(&str, &str)> {
    if !key.contains('[') || !key.contains(']') {
        return None;
    }
    let open = key.find('[')?;
    let rest = &key[open + 1..];
    let close = rest.find(']')?;
    if close == 0 {
        return None;
    }
    Some((&key[..open], &rest[..close]))
}

/// JavaScript's `parseInt(text, 10)`, except that upstream calls it without
/// a radix, so a `0x` prefix reads hexadecimal.
fn parse_int(text: &str) -> f64 {
    let text = text.trim_start_matches(is_js_whitespace);
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (radix, digits) = match unsigned.get(..2) {
        Some("0x" | "0X") => (16, &unsigned[2..]),
        _ => (10, unsigned),
    };
    let digits: String = digits
        .chars()
        .take_while(|char| char.is_digit(radix))
        .collect();
    if digits.is_empty() {
        return f64::NAN;
    }
    let magnitude = digits.chars().fold(0.0, |total, char| {
        total * f64::from(radix) + f64::from(char.to_digit(radix).unwrap_or(0))
    });
    if negative {
        -magnitude
    } else {
        magnitude
    }
}

fn loop_value(index: usize, length: usize) -> Value {
    let mut map = Map::new();
    map.insert("index".to_owned(), count(index + 1));
    map.insert("index0".to_owned(), count(index));
    map.insert("first".to_owned(), Value::Bool(index == 0));
    map.insert("last".to_owned(), Value::Bool(index + 1 == length));
    map.insert("length".to_owned(), count(length));
    Value::object(map)
}

fn javascript_typeof(value: &Value) -> &'static str {
    match value {
        Value::Undefined => "undefined",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Null | Value::Array(_) | Value::Object(_) => "object",
    }
}

/// `/^[\t ]*\r?\n?/`: leading spaces and tabs and one line break.
fn trim_leading_line(text: &str) -> &str {
    let rest = text.trim_start_matches([' ', '\t']);
    rest.strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .or_else(|| rest.strip_prefix('\r'))
        .unwrap_or(rest)
}

/// `/[\t ]*\r?\n?$/`: one trailing line break and the spaces and tabs before
/// it.
fn trim_trailing_line(text: &str) -> &str {
    let rest = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .or_else(|| text.strip_suffix('\r'))
        .unwrap_or(text);
    rest.trim_end_matches([' ', '\t'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_trimming_matches_upstreams_regexes() {
        assert_eq!(trim_leading_line(" \t\nrest\n"), "rest\n");
        assert_eq!(trim_leading_line("  \r\n\nx"), "\nx");
        assert_eq!(trim_leading_line("  x"), "x");
        assert_eq!(trim_trailing_line("a \n"), "a");
        assert_eq!(trim_trailing_line("a\n\n"), "a\n");
        assert_eq!(trim_trailing_line("a \t"), "a");
        assert_eq!(trim_trailing_line("a\r\n"), "a");
    }

    #[test]
    fn parse_int_reads_a_prefix() {
        assert_eq!(parse_int(" 12abc"), 12.0);
        assert_eq!(parse_int("-3"), -3.0);
        assert_eq!(parse_int("0x1f"), 31.0);
        assert!(parse_int("*").is_nan());
    }

    #[test]
    fn bracket_segments_need_content() {
        assert_eq!(bracket_segment("author[*]"), Some(("author", "*")));
        assert_eq!(bracket_segment("[0]"), Some(("", "0")));
        assert_eq!(bracket_segment("a[]"), None);
        assert_eq!(bracket_segment("a]b["), None);
    }
}
