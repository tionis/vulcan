//! Field assignments for `TaskNotes` tasks: what `tasks set`, `task_set`,
//! and the custom fields of `tasks add` and `task_create` write, checked so
//! the frontmatter stays well-formed and readable by `TaskNotes`.

use std::collections::BTreeSet;

use vulcan_core::config::TaskNotesUserFieldType;
use vulcan_core::VaultConfig;
use yaml_serde::Value as YamlValue;

use super::{parse_tasknote_cli_value, resolve_tasknote_date_input, tasknote_frontmatter_key};
use crate::AppError;

/// One field to set on a task. `property` is a logical `TaskNotes` field
/// name (`status`, `due`, `blockedBy`, ...) mapped through the vault's field
/// mapping, or any other frontmatter key. A YAML null removes the field.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskFieldAssignment {
    pub property: String,
    pub value: YamlValue,
}

impl TaskFieldAssignment {
    /// A field from command-line text, read as YAML (`null` removes, `[a,
    /// b]` is a list). A lone wikilink such as `[[Server Package]]` stays a
    /// string rather than becoming YAML's nested list.
    #[must_use]
    pub fn from_cli(property: &str, value: &str) -> Self {
        let trimmed = value.trim();
        let value = if is_lone_wikilink(trimmed) {
            YamlValue::String(trimmed.to_string())
        } else {
            parse_tasknote_cli_value(value)
        };
        Self {
            property: property.to_string(),
            value,
        }
    }

    /// A field from a JSON value, as MCP and REST callers send it.
    pub fn from_json(property: &str, value: &serde_json::Value) -> Result<Self, AppError> {
        Ok(Self {
            property: property.to_string(),
            value: yaml_serde::to_value(value).map_err(AppError::operation)?,
        })
    }

    /// Parse `KEY=VALUE`, as `tasks add --field` takes it.
    pub fn parse_cli_pair(pair: &str) -> Result<Self, AppError> {
        let (key, value) = pair.split_once('=').ok_or_else(|| {
            AppError::operation(format!("field `{pair}` must be written KEY=VALUE"))
        })?;
        let key = key.trim();
        if key.is_empty() {
            return Err(AppError::operation(format!(
                "field `{pair}` has an empty key"
            )));
        }
        Ok(Self::from_cli(key, value))
    }
}

/// A field checked and ready to write: its frontmatter key and value, or
/// `None` to remove it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ValidatedTaskField {
    pub(super) key: String,
    pub(super) value: Option<YamlValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    Text,
    Status,
    Priority,
    Date {
        scheduled: bool,
    },
    Number,
    Boolean,
    List,
    Dependencies,
    /// Lists Vulcan and `TaskNotes` keep themselves (time entries,
    /// reminders, instances): any list, written as given.
    Structured,
    Any,
}

/// Check every assignment against the vault's `TaskNotes` configuration:
/// statuses and priorities must be configured values, dates must parse
/// (natural phrases such as `tomorrow` resolve to a date), list fields take
/// a list or one value, and configured user fields keep their declared
/// type. A key may be named only once.
pub(super) fn validate_task_fields(
    config: &VaultConfig,
    assignments: &[TaskFieldAssignment],
) -> Result<Vec<ValidatedTaskField>, AppError> {
    let mut seen = BTreeSet::new();
    let mut validated = Vec::with_capacity(assignments.len());
    for assignment in assignments {
        let property = assignment.property.trim();
        if property.is_empty() {
            return Err(AppError::operation("task field name cannot be empty"));
        }
        let key = tasknote_frontmatter_key(config, property);
        if !seen.insert(key.clone()) {
            return Err(AppError::operation(format!(
                "task field `{key}` is given more than once"
            )));
        }
        let value = match &assignment.value {
            YamlValue::Null => None,
            value => Some(
                validate_value(config, field_kind(config, &key), value).map_err(|message| {
                    AppError::operation(format!("task field `{key}`: {message}"))
                })?,
            ),
        };
        validated.push(ValidatedTaskField { key, value });
    }
    Ok(validated)
}

fn field_kind(config: &VaultConfig, key: &str) -> FieldKind {
    let mapping = &config.tasknotes.field_mapping;
    if key == mapping.status {
        FieldKind::Status
    } else if key == mapping.priority {
        FieldKind::Priority
    } else if key == mapping.due || key == mapping.completed_date {
        FieldKind::Date { scheduled: false }
    } else if key == mapping.scheduled {
        FieldKind::Date { scheduled: true }
    } else if key == mapping.title || key == mapping.recurrence || key == mapping.recurrence_anchor
    {
        FieldKind::Text
    } else if key == mapping.time_estimate {
        FieldKind::Number
    } else if key == mapping.contexts || key == mapping.projects || key == "tags" {
        FieldKind::List
    } else if key == mapping.blocked_by {
        FieldKind::Dependencies
    } else if key == mapping.time_entries
        || key == mapping.reminders
        || key == mapping.complete_instances
        || key == mapping.skipped_instances
        || key == mapping.pomodoros
    {
        FieldKind::Structured
    } else if let Some(field) = config
        .tasknotes
        .user_fields
        .iter()
        .find(|field| field.key == key)
    {
        match field.field_type {
            TaskNotesUserFieldType::Text => FieldKind::Text,
            TaskNotesUserFieldType::Number => FieldKind::Number,
            TaskNotesUserFieldType::Date => FieldKind::Date { scheduled: false },
            TaskNotesUserFieldType::Boolean => FieldKind::Boolean,
            TaskNotesUserFieldType::List => FieldKind::List,
        }
    } else {
        FieldKind::Any
    }
}

fn validate_value(
    config: &VaultConfig,
    kind: FieldKind,
    value: &YamlValue,
) -> Result<YamlValue, String> {
    match kind {
        FieldKind::Text => scalar_text(value).map(YamlValue::String),
        FieldKind::Status => {
            let text = scalar_text(value)?;
            let statuses = &config.tasknotes.statuses;
            if statuses.is_empty() || statuses.iter().any(|status| status.value == text) {
                Ok(YamlValue::String(text))
            } else {
                Err(format!(
                    "`{text}` is not a configured status (expected one of {})",
                    statuses
                        .iter()
                        .map(|status| format!("`{}`", status.value))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            }
        }
        FieldKind::Priority => {
            let text = scalar_text(value)?;
            let priorities = &config.tasknotes.priorities;
            if priorities.is_empty() || priorities.iter().any(|priority| priority.value == text) {
                Ok(YamlValue::String(text))
            } else {
                Err(format!(
                    "`{text}` is not a configured priority (expected one of {})",
                    priorities
                        .iter()
                        .map(|priority| format!("`{}`", priority.value))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            }
        }
        FieldKind::Date { scheduled } => {
            let text = scalar_text(value)?;
            resolve_tasknote_date_input(config, &text, scheduled)
                .map(YamlValue::String)
                .map_err(|_| {
                    format!(
                        "`{text}` is not a date (use YYYY-MM-DD or a phrase such as `tomorrow`)"
                    )
                })
        }
        FieldKind::Number => match value {
            YamlValue::Number(_) => Ok(value.clone()),
            _ => Err("expected a number".to_string()),
        },
        FieldKind::Boolean => match value {
            YamlValue::Bool(_) => Ok(value.clone()),
            _ => Err("expected true or false".to_string()),
        },
        FieldKind::List => {
            let items = list_items(value)?
                .into_iter()
                .map(|item| scalar_text(&item).map(YamlValue::String))
                .collect::<Result<Vec<_>, _>>()?;
            for item in &items {
                if let YamlValue::String(text) = item {
                    check_link_text(text)?;
                }
            }
            Ok(YamlValue::Sequence(items))
        }
        FieldKind::Dependencies => {
            let items = list_items(value)?
                .into_iter()
                .map(|item| match item {
                    YamlValue::Mapping(ref mapping) => {
                        match mapping.get(YamlValue::String("uid".to_string())) {
                            Some(YamlValue::String(uid)) if !uid.trim().is_empty() => {
                                check_link_text(uid)?;
                                Ok(item)
                            }
                            _ => Err("a dependency object needs a `uid` string".to_string()),
                        }
                    }
                    item => {
                        let text = scalar_text(&item)?;
                        check_link_text(&text)?;
                        Ok(YamlValue::String(text))
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(YamlValue::Sequence(items))
        }
        FieldKind::Structured => match value {
            YamlValue::Sequence(_) => Ok(value.clone()),
            _ => Err("expected a list".to_string()),
        },
        FieldKind::Any => {
            check_any_value(value)?;
            Ok(value.clone())
        }
    }
}

/// A scalar as text; lists and objects are refused.
fn scalar_text(value: &YamlValue) -> Result<String, String> {
    match value {
        YamlValue::String(text) => Ok(text.clone()),
        YamlValue::Number(number) => Ok(number.to_string()),
        YamlValue::Bool(flag) => Ok(flag.to_string()),
        YamlValue::Sequence(items) if looks_like_parsed_wikilink(items) => {
            Err("a wikilink was read as a nested list; quote it (\"[[Note]]\")".to_string())
        }
        YamlValue::Sequence(_) | YamlValue::Mapping(_) => {
            Err("expected a single value, not a list or object".to_string())
        }
        YamlValue::Tagged(tagged) => scalar_text(&tagged.value),
        YamlValue::Null => Err("expected a value".to_string()),
    }
}

/// A list field's items: a list, or one value standing for a list of one.
fn list_items(value: &YamlValue) -> Result<Vec<YamlValue>, String> {
    match value {
        YamlValue::Sequence(items) if looks_like_parsed_wikilink(items) => {
            Ok(vec![YamlValue::String(format!(
                "[[{}]]",
                wikilink_target(items).unwrap_or_default()
            ))])
        }
        YamlValue::Sequence(items) => Ok(items.clone()),
        YamlValue::Mapping(_) => Err("expected a list, not an object".to_string()),
        other => Ok(vec![other.clone()]),
    }
}

/// Refuse what YAML reads from an unquoted wikilink, anywhere in a free
/// value: `[[Note]]` becomes a list holding a list.
fn check_any_value(value: &YamlValue) -> Result<(), String> {
    match value {
        YamlValue::Sequence(items) => {
            if looks_like_parsed_wikilink(items) {
                return Err(
                    "a wikilink was read as a nested list; quote it (\"[[Note]]\")".to_string(),
                );
            }
            items.iter().try_for_each(check_any_value)
        }
        YamlValue::Mapping(mapping) => mapping.values().try_for_each(check_any_value),
        YamlValue::String(text) => check_link_text(text),
        _ => Ok(()),
    }
}

/// A string that opens a wikilink must close it.
fn check_link_text(text: &str) -> Result<(), String> {
    if text.matches("[[").count() == text.matches("]]").count() {
        Ok(())
    } else {
        Err(format!("`{text}` has an unbalanced wikilink"))
    }
}

/// `[[Note]]` read as YAML: a list whose only item is a list of one string.
fn looks_like_parsed_wikilink(items: &[YamlValue]) -> bool {
    wikilink_target(items).is_some()
}

fn wikilink_target(items: &[YamlValue]) -> Option<String> {
    match items {
        [YamlValue::Sequence(inner)] => match inner.as_slice() {
            [YamlValue::String(target)] => Some(target.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn is_lone_wikilink(text: &str) -> bool {
    text.strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
        .is_some_and(|inner| !inner.is_empty() && !inner.contains("[[") && !inner.contains("]]"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vulcan_core::config::{TaskNotesUserFieldConfig, TaskNotesUserFieldType};

    fn config() -> VaultConfig {
        let mut config = VaultConfig::default();
        config.tasknotes.user_fields = vec![
            TaskNotesUserFieldConfig {
                id: "review".to_string(),
                display_name: "Review".to_string(),
                key: "review".to_string(),
                field_type: TaskNotesUserFieldType::Date,
            },
            TaskNotesUserFieldConfig {
                id: "needs".to_string(),
                display_name: "Needs".to_string(),
                key: "needs".to_string(),
                field_type: TaskNotesUserFieldType::List,
            },
        ];
        config
    }

    fn validate(property: &str, value: &str) -> Result<Option<YamlValue>, String> {
        validate_task_fields(&config(), &[TaskFieldAssignment::from_cli(property, value)])
            .map(|mut fields| fields.remove(0).value)
            .map_err(|error| error.to_string())
    }

    #[test]
    fn cli_wikilinks_stay_strings_and_lists_wrap_single_values() {
        assert_eq!(
            validate("projects", "[[Server Package]]").unwrap(),
            Some(YamlValue::Sequence(vec![YamlValue::String(
                "[[Server Package]]".to_string()
            )]))
        );
        assert_eq!(
            validate("blockedBy", "[\"[[a]]\", \"[[b]]\"]").unwrap(),
            Some(YamlValue::Sequence(vec![
                YamlValue::String("[[a]]".to_string()),
                YamlValue::String("[[b]]".to_string()),
            ]))
        );
        assert_eq!(
            validate("needs", "shell").unwrap(),
            Some(YamlValue::Sequence(vec![YamlValue::String(
                "shell".to_string()
            )]))
        );
        // An unquoted wikilink inside a free field is refused, not mangled.
        let nested = TaskFieldAssignment::from_json("owner", &serde_json::json!([["a"]])).unwrap();
        assert!(validate_task_fields(&config(), &[nested])
            .unwrap_err()
            .to_string()
            .contains("read as a nested list"));
    }

    #[test]
    fn statuses_priorities_and_dates_are_checked() {
        assert!(validate("status", "in-progress").is_ok());
        assert!(validate("status", "bogus")
            .unwrap_err()
            .contains("not a configured status"));
        assert!(validate("priority", "urgent")
            .unwrap_err()
            .contains("not a configured priority"));
        assert_eq!(
            validate("review", "2026-12-31").unwrap(),
            Some(YamlValue::String("2026-12-31".to_string()))
        );
        assert!(validate("review", "someday soonish")
            .unwrap_err()
            .contains("not a date"));
        assert!(validate("due", "[1, 2]").is_err());
        assert_eq!(validate("review", "null").unwrap(), None);
    }

    #[test]
    fn json_values_and_repeated_keys() {
        let fields = validate_task_fields(
            &config(),
            &[
                TaskFieldAssignment::from_json("owner", &serde_json::json!("agent")).unwrap(),
                TaskFieldAssignment::from_json("needs", &serde_json::json!(["shell", "approval"]))
                    .unwrap(),
            ],
        )
        .unwrap();
        assert_eq!(fields[0].key, "owner");
        assert_eq!(
            fields[1].value,
            Some(YamlValue::Sequence(vec![
                YamlValue::String("shell".to_string()),
                YamlValue::String("approval".to_string()),
            ]))
        );
        let error = validate_task_fields(
            &config(),
            &[
                TaskFieldAssignment::from_cli("blockedBy", "[[a]]"),
                TaskFieldAssignment::from_cli("blocked_by", "[[b]]"),
            ],
        )
        .unwrap_err();
        assert!(error.to_string().contains("more than once"));
        assert!(TaskFieldAssignment::parse_cli_pair("owner").is_err());
        assert_eq!(
            TaskFieldAssignment::parse_cli_pair("owner=agent").unwrap(),
            TaskFieldAssignment::from_cli("owner", "agent")
        );
    }
}
