//! Knap, the template language that renders structured data into Markdown
//! (roadmap track KNP, semantics in `docs/design/knap.md`).
//!
//! KNP.1 pinned the upstream language and its portable rendering fixtures;
//! KNP.2 added the native renderer: [`tokenizer`], [`parser`], and [`render`]
//! are ports of upstream's modules at [`REVIEWED_COMMIT`], over Knap's own
//! [`Value`] model. KNP.3 ports the standard filters ([`standard_filters`]).
//! [`conformance`] runs upstream's fixtures (see `fixtures/PROVENANCE.md`)
//! with an explicit skip list.

#[cfg(test)]
mod conformance;
mod filters;
#[cfg(test)]
mod hostile;
mod limits;
#[cfg(test)]
mod markdown_index;
mod parser;
mod render;
mod tokenizer;
mod value;

use serde::{Deserialize, Serialize};

pub use filters::{
    standard_filters, Filter, FilterContext, FilterFailure, FilterFn, FilterInput, FilterRegistry,
    ParamValidator,
};
pub use limits::{Limits, MAX_DEPTH_CEILING};
pub use value::{format_number, utf16_len, Map, Value};

/// The upstream repository these semantics are reviewed against.
pub const UPSTREAM_REPOSITORY: &str = "https://github.com/obsidianmd/knap";
/// The reviewed upstream commit: package version 0.6.0 plus the portable
/// fixture commits that followed the tag.
pub const REVIEWED_COMMIT: &str = "0160089887642f27579de868ee75eb43fdf40cc8";
/// The npm package version at [`REVIEWED_COMMIT`].
pub const REVIEWED_VERSION: &str = "0.6.0";
/// The portable fixture format version Vulcan reads.
pub const FIXTURE_FORMAT_VERSION: u64 = 1;

/// Error codes: upstream's, verbatim, plus `UNSUPPORTED_FILTER` (§4.12).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    ParseError,
    UnknownFilter,
    InvalidFilterArguments,
    ResolveError,
    FilterError,
    LimitExceeded,
    RenderError,
    /// A standard filter Vulcan recognizes but does not implement yet; it
    /// fails instead of passing markup through.
    UnsupportedFilter,
}

impl ErrorCode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::ParseError => "PARSE_ERROR",
            ErrorCode::UnknownFilter => "UNKNOWN_FILTER",
            ErrorCode::InvalidFilterArguments => "INVALID_FILTER_ARGUMENTS",
            ErrorCode::ResolveError => "RESOLVE_ERROR",
            ErrorCode::FilterError => "FILTER_ERROR",
            ErrorCode::LimitExceeded => "LIMIT_EXCEEDED",
            ErrorCode::RenderError => "RENDER_ERROR",
            ErrorCode::UnsupportedFilter => "UNSUPPORTED_FILTER",
        }
    }
}

/// Warning codes, upstream's verbatim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WarningCode {
    InvalidFilterInput,
    FilterWarning,
}

impl WarningCode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            WarningCode::InvalidFilterInput => "INVALID_FILTER_INPUT",
            WarningCode::FilterWarning => "FILTER_WARNING",
        }
    }
}

/// An error with its 1-based line and column (UTF-16 code units).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateError {
    pub code: ErrorCode,
    pub message: String,
    pub line: u32,
    pub column: u32,
}

/// A non-fatal filter fallback, positioned at the filter's name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateWarning {
    pub code: WarningCode,
    pub filter: String,
    pub message: String,
    pub line: u32,
    pub column: u32,
}

/// The outcome of a render. With a parse error or an exceeded limit the
/// output is empty; other errors leave the rest of the output in place.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderResult {
    pub output: String,
    pub errors: Vec<TemplateError>,
    pub warnings: Vec<TemplateWarning>,
}

/// Per-render options.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderOptions {
    /// Trim whitespace from both ends of the output (off by default, as
    /// upstream's `trimOutput`).
    pub trim_output: bool,
}

/// A configured renderer: a filter registry, limits, and whether filters may
/// use regular expressions.
#[derive(Clone)]
pub struct Engine {
    filters: FilterRegistry,
    limits: Limits,
    allow_regex: bool,
    time_zone: Option<jiff::tz::TimeZone>,
    now: Option<jiff::Timestamp>,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new(standard_filters())
    }
}

impl Engine {
    #[must_use]
    pub fn new(filters: FilterRegistry) -> Self {
        Self {
            filters,
            limits: Limits::default(),
            allow_regex: true,
            time_zone: None,
            now: None,
        }
    }

    /// The zone the date filters read and write local time in (upstream's
    /// JavaScript runtime zone). The system zone by default.
    #[must_use]
    pub fn with_time_zone(mut self, time_zone: jiff::tz::TimeZone) -> Self {
        self.time_zone = Some(time_zone);
        self
    }

    /// A fixed current time for `now` and for date formats that leave
    /// fields out. The time of each render by default.
    #[must_use]
    pub fn with_now(mut self, now: jiff::Timestamp) -> Self {
        self.now = Some(now);
        self
    }

    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// `false` is the mode for untrusted templates: literal `split`, no
    /// regex `replace`.
    #[must_use]
    pub fn with_allow_regex(mut self, allow_regex: bool) -> Self {
        self.allow_regex = allow_regex;
        self
    }

    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Parse errors, or when there are none, the filter validation errors
    /// (`UNKNOWN_FILTER`, `INVALID_FILTER_ARGUMENTS` for literal arguments).
    #[must_use]
    pub fn validate(&self, template: &str) -> Vec<TemplateError> {
        let parsed = parser::parse(template, &self.limits);
        if !parsed.errors.is_empty() {
            return parse_errors(parsed.errors);
        }
        self.validate_filters(&parsed.ast)
    }

    #[must_use]
    pub fn render(&self, template: &str, variables: &Map) -> RenderResult {
        self.render_with(template, variables, RenderOptions::default())
    }

    pub fn render_with(
        &self,
        template: &str,
        variables: &Map,
        options: RenderOptions,
    ) -> RenderResult {
        let parsed = parser::parse(template, &self.limits);
        if !parsed.errors.is_empty() {
            return RenderResult {
                output: String::new(),
                errors: parse_errors(parsed.errors),
                warnings: Vec::new(),
            };
        }
        let mut errors = self.validate_filters(&parsed.ast);
        let clock = filters::Clock {
            time_zone: self
                .time_zone
                .clone()
                .unwrap_or_else(jiff::tz::TimeZone::system),
            now: self.now.unwrap_or_else(jiff::Timestamp::now),
        };
        let rendered = render::render(
            &parsed.ast,
            variables,
            &self.filters,
            self.limits,
            self.allow_regex,
            &clock,
        );
        errors.extend(rendered.errors);
        let output = if options.trim_output {
            rendered
                .output
                .trim_matches(value::is_js_whitespace)
                .to_owned()
        } else {
            rendered.output
        };
        RenderResult {
            output,
            errors,
            warnings: rendered.warnings,
        }
    }

    /// Upstream's `validateFilters`: every filter use in template order,
    /// each chain from its outermost filter inward.
    fn validate_filters(&self, ast: &[parser::Node]) -> Vec<TemplateError> {
        let mut uses = Vec::new();
        collect_filter_uses(ast, &mut uses);
        let mut errors = Vec::new();
        for (name, args, line, column) in uses {
            let Some(filter) = self.filters.get(name) else {
                let mut message = format!("Unknown filter \"{name}\"");
                if let Some(similar) = filters::similar_filter(name, self.filters.names()) {
                    message = format!("{message}. Did you mean \"{similar}\"?");
                }
                errors.push(TemplateError {
                    code: ErrorCode::UnknownFilter,
                    message,
                    line,
                    column,
                });
                continue;
            };
            let Some(validate) = filter.validate else {
                continue;
            };
            if !args.iter().all(parser::is_literal_argument) {
                continue;
            }
            let param = (!args.is_empty()).then(|| {
                args.iter()
                    .map(parser::expression_to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            });
            if let Err(error) = validate(param.as_deref()) {
                if !error.is_empty() {
                    errors.push(TemplateError {
                        code: ErrorCode::InvalidFilterArguments,
                        message: format!("Filter \"{name}\" {error}"),
                        line,
                        column,
                    });
                }
            }
        }
        errors
    }
}

/// Renders with the standard filters and default limits.
#[must_use]
pub fn render(template: &str, variables: &Map) -> RenderResult {
    Engine::default().render(template, variables)
}

fn parse_errors(errors: Vec<parser::ParseError>) -> Vec<TemplateError> {
    errors
        .into_iter()
        .map(|error| TemplateError {
            code: error.code,
            message: error.message,
            line: error.line,
            column: error.column,
        })
        .collect()
}

type FilterUse<'a> = (&'a str, &'a [parser::Expr], u32, u32);

fn collect_filter_uses<'a>(nodes: &'a [parser::Node], uses: &mut Vec<FilterUse<'a>>) {
    use parser::Node;
    for node in nodes {
        match node {
            Node::Text { .. } => {}
            Node::Variable { expression, .. } => collect_expression_filters(expression, uses),
            Node::Set { value, .. } => collect_expression_filters(value, uses),
            Node::If {
                condition,
                consequent,
                elseifs,
                alternate,
                ..
            } => {
                collect_expression_filters(condition, uses);
                collect_filter_uses(consequent, uses);
                for (condition, body) in elseifs {
                    collect_expression_filters(condition, uses);
                    collect_filter_uses(body, uses);
                }
                if let Some(alternate) = alternate {
                    collect_filter_uses(alternate, uses);
                }
            }
            Node::For { iterable, body, .. } => {
                collect_expression_filters(iterable, uses);
                collect_filter_uses(body, uses);
            }
        }
    }
}

fn collect_expression_filters<'a>(expression: &'a parser::Expr, uses: &mut Vec<FilterUse<'a>>) {
    use parser::ExprKind;
    match &expression.kind {
        ExprKind::Filter { value, name, args } => {
            uses.push((name, args, expression.line, expression.column));
            collect_expression_filters(value, uses);
            for arg in args {
                collect_expression_filters(arg, uses);
            }
        }
        ExprKind::Binary { left, right, .. } => {
            collect_expression_filters(left, uses);
            collect_expression_filters(right, uses);
        }
        ExprKind::Not(inner) | ExprKind::Group(inner) => collect_expression_filters(inner, uses),
        ExprKind::Member { object, property } => {
            collect_expression_filters(object, uses);
            collect_expression_filters(property, uses);
        }
        ExprKind::Literal { .. } | ExprKind::Identifier { .. } => {}
    }
}

#[cfg(test)]
mod tests;
