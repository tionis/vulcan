//! Data templates: Knap templates that render data they are given into
//! Markdown (`docs/design/knap.md` §6). This module is the pure part every
//! surface shares: the engine a vault's `[data_templates]` configures, the
//! JSON report, and the rule for which files are data templates. Reading
//! template files and writing notes live in `vulcan-app::data_templates`.

use serde::Serialize;

use crate::config::DataTemplatesConfig;
use crate::knap::{self, Engine, Map, TemplateError, TemplateWarning, Value};

/// The conventional data-template extensions, upstream's editor grammars.
pub const DATA_TEMPLATE_EXTENSIONS: [&str; 2] = [".knap.md", ".knap"];

/// The report of a render or a check, the same on every surface. Codes are
/// upstream's, verbatim, plus `UNSUPPORTED_FILTER`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DataTemplateReport {
    pub language: &'static str,
    pub language_commit: &'static str,
    pub output: String,
    pub errors: Vec<TemplateError>,
    pub warnings: Vec<TemplateWarning>,
}

impl DataTemplateReport {
    fn new(output: String, errors: Vec<TemplateError>, warnings: Vec<TemplateWarning>) -> Self {
        Self {
            language: "knap",
            language_commit: knap::REVIEWED_COMMIT,
            output,
            errors,
            warnings,
        }
    }

    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// One line per error, `line:column CODE message`, for error messages.
    #[must_use]
    pub fn error_summary(&self) -> String {
        self.errors
            .iter()
            .map(|error| {
                format!(
                    "{}:{} {} {}",
                    error.line,
                    error.column,
                    error.code.as_str(),
                    error.message
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The engine a vault's configuration describes: the standard filters under
/// its limits and regex setting.
#[must_use]
pub fn engine(config: &DataTemplatesConfig) -> Engine {
    Engine::default()
        .with_limits(config.limits())
        .with_allow_regex(config.allow_regex)
}

/// Renders `template` over `data`, which must be a JSON object (its keys are
/// the template's variables) or null for no variables.
///
/// # Errors
///
/// When `data` is neither an object nor null.
pub fn render(
    config: &DataTemplatesConfig,
    template: &str,
    data: &Value,
) -> Result<DataTemplateReport, String> {
    let variables = variables(data)?;
    let result = engine(config).render(template, &variables);
    Ok(DataTemplateReport::new(
        result.output,
        result.errors,
        result.warnings,
    ))
}

/// Parses `template` and validates its filters without rendering: parse
/// errors, else `UNKNOWN_FILTER` and `INVALID_FILTER_ARGUMENTS` for literal
/// arguments. The report's output is empty.
#[must_use]
pub fn check(config: &DataTemplatesConfig, template: &str) -> DataTemplateReport {
    DataTemplateReport::new(String::new(), engine(config).validate(template), Vec::new())
}

/// Parses JSON data text into render data.
///
/// # Errors
///
/// When the text is not JSON.
pub fn parse_data(text: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    Value::from_json(text).map_err(|error| format!("data is not valid JSON: {error}"))
}

fn variables(data: &Value) -> Result<Map, String> {
    match data {
        Value::Object(map) => Ok(map.as_ref().clone()),
        Value::Undefined | Value::Null => Ok(Map::new()),
        _ => Err("data must be a JSON object whose keys are the template's variables".to_owned()),
    }
}

/// Whether the vault-relative `path` is a data template the scan skips: a
/// `*.knap.md` or `*.knap` file, or any file in the configured folder.
#[must_use]
pub fn is_data_template_path(config: &DataTemplatesConfig, path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if DATA_TEMPLATE_EXTENSIONS
        .iter()
        .any(|extension| lower.ends_with(extension))
    {
        return true;
    }
    config.folder_path().is_some_and(|folder| {
        path.strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knap::ErrorCode;

    fn data(json: &str) -> Value {
        parse_data(json).expect("data")
    }

    #[test]
    fn renders_object_data_into_a_report() {
        let report = render(
            &DataTemplatesConfig::default(),
            "# {{ title }}\n{% for tag in tags %}- {{ tag }}\n{% endfor %}",
            &data(r#"{"title": "Hello", "tags": ["a", "b"]}"#),
        )
        .expect("render");
        assert_eq!(report.output, "# Hello\n- a\n- b");
        assert!(report.is_ok());
        assert_eq!(report.language, "knap");
        assert_eq!(report.language_commit, knap::REVIEWED_COMMIT);
    }

    #[test]
    fn null_or_empty_data_means_no_variables_and_other_json_is_refused() {
        let config = DataTemplatesConfig::default();
        assert_eq!(
            render(&config, "[{{ x }}]", &data(""))
                .expect("empty")
                .output,
            "[]"
        );
        assert_eq!(
            render(&config, "[{{ x }}]", &data("null"))
                .expect("null")
                .output,
            "[]"
        );
        assert!(render(&config, "x", &data("[1]")).is_err());
        assert!(parse_data("{").is_err());
    }

    #[test]
    fn check_reports_parse_errors_without_rendering() {
        let report = check(&DataTemplatesConfig::default(), "{% if x %}open");
        assert_eq!(report.output, "");
        assert_eq!(report.errors[0].code, ErrorCode::ParseError);
        assert!(report.error_summary().contains("PARSE_ERROR"));
        assert!(check(&DataTemplatesConfig::default(), "{{ x }}").is_ok());
    }

    #[test]
    fn configured_limits_apply() {
        let config = DataTemplatesConfig {
            max_output_length: 3,
            ..DataTemplatesConfig::default()
        };
        let report = render(&config, "{{ x }}", &data(r#"{"x": "longer"}"#)).expect("render");
        assert_eq!(report.output, "");
        assert_eq!(report.errors[0].code, ErrorCode::LimitExceeded);
    }

    #[test]
    fn data_template_paths_are_the_extensions_and_the_folder() {
        let config = DataTemplatesConfig {
            folder: Some("Templates/Data/".to_owned()),
            ..DataTemplatesConfig::default()
        };
        assert!(is_data_template_path(&config, "Clip.knap.md"));
        assert!(is_data_template_path(&config, "a/Clip.KNAP"));
        assert!(is_data_template_path(&config, "Templates/Data/book.md"));
        assert!(!is_data_template_path(&config, "Templates/DataX/book.md"));
        assert!(!is_data_template_path(&config, "Notes/knap.md"));
        assert!(!is_data_template_path(
            &DataTemplatesConfig::default(),
            "Templates/Data/book.md"
        ));
    }
}
