use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasksQuery {
    pub commands: Vec<TasksQueryCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TasksQueryCommand {
    Filter { filter: TasksFilter },
    Sort { field: String, reverse: bool },
    Group { field: String, reverse: bool },
    Limit { value: usize },
    LimitGroups { value: usize },
    Hide { field: String },
    Show { field: String },
    ShortMode,
    Explain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TasksFilter {
    Done {
        value: bool,
    },
    StatusIs {
        value: String,
    },
    StatusNameIncludes {
        value: String,
    },
    StatusTypeIs {
        value: String,
    },
    Date {
        field: TasksDateField,
        relation: TasksDateRelation,
        value: String,
    },
    HasDate {
        field: TasksDateField,
        value: bool,
    },
    /// `<field> date is invalid`: the task has the date, but it names no
    /// real day (`📅 2022-02-30`).
    DateInvalid {
        field: TasksDateField,
    },
    TextIncludes {
        field: TasksTextField,
        value: String,
    },
    TagIncludes {
        value: String,
    },
    ContextIncludes {
        value: String,
    },
    ProjectIncludes {
        value: String,
    },
    /// `priority is [above|below|not] <level>`, ranked by the task's own
    /// scale: the Tasks plugin's levels for inline tasks, the configured
    /// `TaskNotes` priorities for task notes.
    PriorityIs {
        #[serde(default, skip_serializing_if = "TasksPriorityRelation::is_exact")]
        relation: TasksPriorityRelation,
        value: String,
    },
    SourceIs {
        value: String,
    },
    Archived {
        value: bool,
    },
    Recurring {
        value: bool,
    },
    Blocked {
        value: bool,
    },
    HasId,
    Not {
        filter: Box<TasksFilter>,
    },
    And {
        filters: Vec<TasksFilter>,
    },
    Or {
        filters: Vec<TasksFilter>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TasksDateField {
    Due,
    Created,
    /// `starts` (or `start`): tasks without a start date match its date
    /// filters, as in the Tasks plugin.
    Start,
    Scheduled,
    Done,
    Cancelled,
    /// Any of the start, scheduled, and due dates.
    Happens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TasksDateRelation {
    /// Before the date, or before a range's first day.
    Before,
    /// After the date, or after a range's last day.
    After,
    /// On the date, or `in` the range (also the relation when omitted).
    On,
    /// `on or before` / `in or before`.
    OnOrBefore,
    /// `on or after` / `in or after`.
    OnOrAfter,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TasksPriorityRelation {
    #[default]
    Is,
    Not,
    Above,
    Below,
}

impl TasksPriorityRelation {
    #[allow(clippy::trivially_copy_pass_by_ref)]
    fn is_exact(&self) -> bool {
        *self == Self::Is
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TasksTextField {
    Description,
    Path,
    Heading,
    /// The file name with its extension, as the Tasks plugin matches it.
    Filename,
}
