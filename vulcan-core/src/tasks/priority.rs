//! Priority ranking for the Tasks `priority is` filter.
//!
//! Inline tasks rank on the Tasks plugin's scale, where a task without a
//! priority is `none` (also called `normal`). `TaskNotes` tasks rank by the
//! weight of their configured priority, named by its value, id, or label, so
//! a vault whose priorities are `1`, `0`, `-1` labelled `High`, `Normal`,
//! `Low` answers `priority is above normal`.

use serde_json::Value;

use super::{TasksFilter, TasksPriorityRelation, TasksQuery, TasksQueryCommand};
use crate::config::TaskNotesConfig;

/// The Tasks plugin's levels, lowest first, with their accepted names.
const INLINE_LEVELS: [&[&str]; 6] = [
    &["lowest"],
    &["low"],
    &["none", "normal"],
    &["medium"],
    &["high"],
    &["highest"],
];

/// Where a task without a priority sits on the Tasks plugin's scale.
const INLINE_NONE: usize = 2;

/// One configured `TaskNotes` priority.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskNotesLevel {
    value: String,
    label: String,
    id: String,
    weight: i32,
}

impl TaskNotesLevel {
    fn named(&self, name: &str) -> bool {
        [&self.value, &self.id, &self.label]
            .iter()
            .any(|candidate| candidate.trim().eq_ignore_ascii_case(name))
    }
}

/// The priority levels a vault knows: the Tasks plugin's, and its configured
/// `TaskNotes` priorities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TasksPriorities {
    tasknotes: Vec<TaskNotesLevel>,
}

impl Default for TasksPriorities {
    fn default() -> Self {
        Self::from_config(&TaskNotesConfig::default())
    }
}

impl TasksPriorities {
    #[must_use]
    pub fn from_config(config: &TaskNotesConfig) -> Self {
        Self {
            tasknotes: config
                .priorities
                .iter()
                .map(|priority| TaskNotesLevel {
                    value: priority.value.clone(),
                    label: priority.label.clone(),
                    id: priority.id.clone(),
                    weight: priority.weight,
                })
                .collect(),
        }
    }

    fn inline_rank(name: &str) -> Option<usize> {
        let name = name.trim();
        INLINE_LEVELS
            .iter()
            .position(|names| names.iter().any(|level| level.eq_ignore_ascii_case(name)))
    }

    fn tasknotes_level(&self, name: &str) -> Option<&TaskNotesLevel> {
        let name = name.trim();
        // A value names a level before an id or label does.
        self.tasknotes
            .iter()
            .find(|level| level.value.trim().eq_ignore_ascii_case(name))
            .or_else(|| self.tasknotes.iter().find(|level| level.named(name)))
    }

    fn knows(&self, name: &str) -> bool {
        Self::inline_rank(name).is_some() || self.tasknotes_level(name).is_some()
    }

    /// Reject a `priority is` level that neither scale knows, naming the
    /// valid ones, so a typo or another vault's level is not silently an
    /// empty result.
    ///
    /// # Errors
    ///
    /// Names the first unknown level and every valid one.
    pub fn validate(&self, query: &TasksQuery) -> Result<(), String> {
        fn check(priorities: &TasksPriorities, filter: &TasksFilter) -> Result<(), String> {
            match filter {
                TasksFilter::PriorityIs { value, .. } if !priorities.knows(value) => Err(format!(
                    "unknown priority `{value}`; valid priorities are {}",
                    priorities.describe()
                )),
                TasksFilter::Not { filter } => check(priorities, filter),
                TasksFilter::And { filters } | TasksFilter::Or { filters } => filters
                    .iter()
                    .try_for_each(|filter| check(priorities, filter)),
                _ => Ok(()),
            }
        }
        query.commands.iter().try_for_each(|command| match command {
            TasksQueryCommand::Filter { filter } => check(self, filter),
            _ => Ok(()),
        })
    }

    fn describe(&self) -> String {
        let inline = INLINE_LEVELS
            .iter()
            .map(|names| match names {
                [name, alias] => format!("{name} ({alias})"),
                names => names[0].to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut levels = self.tasknotes.iter().collect::<Vec<_>>();
        levels.sort_by_key(|level| std::cmp::Reverse(level.weight));
        let tasknotes = levels
            .iter()
            .map(|level| {
                if level.label.trim().is_empty() || level.label.eq_ignore_ascii_case(&level.value) {
                    level.value.clone()
                } else {
                    format!("{} ({})", level.value, level.label)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        if tasknotes.is_empty() {
            format!("{inline} (inline tasks)")
        } else {
            format!("{inline} (inline tasks); {tasknotes} (TaskNotes, highest first)")
        }
    }

    /// Whether a task with priority `priority` (null when it has none) from
    /// `source` (`file` for `TaskNotes`) matches `relation` to `level`.
    #[must_use]
    pub(crate) fn matches(
        &self,
        source: Option<&str>,
        priority: &Value,
        relation: TasksPriorityRelation,
        level: &str,
    ) -> bool {
        let priority = match priority {
            Value::String(text) => Some(text.trim().to_string()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
        .filter(|text| !text.is_empty());
        let ordering = if source == Some("file") {
            self.tasknotes_level(level).and_then(|level| {
                let task = priority.as_deref().and_then(|p| self.tasknotes_level(p))?;
                Some(task.weight.cmp(&level.weight))
            })
        } else {
            Self::inline_rank(level).and_then(|level| {
                let task = match priority.as_deref() {
                    None => Some(INLINE_NONE),
                    Some(priority) => Self::inline_rank(priority),
                }?;
                Some(task.cmp(&level))
            })
        };
        let exact = ordering.map_or_else(
            // A level off this task's scale matches only its literal text.
            || {
                priority
                    .as_deref()
                    .is_some_and(|priority| priority.eq_ignore_ascii_case(level.trim()))
            },
            std::cmp::Ordering::is_eq,
        );
        match relation {
            TasksPriorityRelation::Is => exact,
            TasksPriorityRelation::Not => !exact,
            TasksPriorityRelation::Above => ordering.is_some_and(std::cmp::Ordering::is_gt),
            TasksPriorityRelation::Below => ordering.is_some_and(std::cmp::Ordering::is_lt),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TaskNotesPriorityConfig;
    use serde_json::json;

    fn numeric() -> TasksPriorities {
        let config = TaskNotesConfig {
            priorities: [("1", "High", 3), ("0", "Normal", 2), ("-1", "Low", 1)]
                .into_iter()
                .map(|(value, label, weight)| TaskNotesPriorityConfig {
                    id: label.to_ascii_lowercase(),
                    value: value.to_string(),
                    label: label.to_string(),
                    color: String::new(),
                    weight,
                })
                .collect(),
            ..TaskNotesConfig::default()
        };
        TasksPriorities::from_config(&config)
    }

    #[test]
    fn ranks_tasknotes_priorities_by_weight_and_label() {
        let scale = numeric();
        let file = Some("file");
        assert!(scale.matches(file, &json!("1"), TasksPriorityRelation::Is, "high"));
        assert!(scale.matches(file, &json!(1), TasksPriorityRelation::Is, "1"));
        assert!(scale.matches(file, &json!("1"), TasksPriorityRelation::Above, "normal"));
        assert!(!scale.matches(file, &json!("0"), TasksPriorityRelation::Above, "normal"));
        assert!(scale.matches(file, &json!("-1"), TasksPriorityRelation::Below, "0"));
        assert!(scale.matches(file, &json!("0"), TasksPriorityRelation::Not, "High"));
    }

    #[test]
    fn ranks_inline_tasks_on_the_tasks_plugin_scale() {
        let scale = TasksPriorities::default();
        let inline = Some("inline");
        assert!(scale.matches(inline, &Value::Null, TasksPriorityRelation::Is, "none"));
        assert!(scale.matches(inline, &Value::Null, TasksPriorityRelation::Is, "normal"));
        assert!(scale.matches(
            inline,
            &json!("medium"),
            TasksPriorityRelation::Above,
            "normal"
        ));
        assert!(scale.matches(inline, &json!("low"), TasksPriorityRelation::Below, "none"));
        assert!(!scale.matches(
            inline,
            &json!("highest"),
            TasksPriorityRelation::Below,
            "high"
        ));
    }

    #[test]
    fn rejects_unknown_levels_naming_the_valid_ones() {
        let query = super::super::parse_tasks_query("not done\npriority is above urgent")
            .expect("query should parse");
        let error = numeric().validate(&query).expect_err("urgent is unknown");
        assert!(error.contains("unknown priority `urgent`"), "{error}");
        assert!(error.contains("1 (High), 0 (Normal), -1 (Low)"), "{error}");
        assert!(error.contains("none (normal)"), "{error}");

        let query = super::super::parse_tasks_query("priority is high").unwrap();
        numeric().validate(&query).expect("high is a label");
    }
}
