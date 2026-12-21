use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::{
    TaskNotesConfig, TaskNotesDateDefault, TaskNotesDefaultReminderConfig,
    TaskNotesDefaultReminderType, TaskNotesIdentificationMethod, TaskNotesRecurrenceDefault,
    TaskNotesReminderDirection, TaskNotesReminderUnit, TaskNotesStatusConfig,
    TaskNotesUserFieldType,
};
use crate::expression::functions::{date_components, parse_date_like_string};
use crate::tasks::parse_recurrence_text;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexedTaskNote {
    pub title: String,
    pub status: String,
    pub priority: String,
    pub due: Option<String>,
    pub scheduled: Option<String>,
    pub completed_date: Option<String>,
    pub date_created: Option<String>,
    pub date_modified: Option<String>,
    pub archived: bool,
    pub tags: Vec<String>,
    pub contexts: Vec<String>,
    pub projects: Vec<String>,
    pub time_estimate: Option<f64>,
    pub recurrence: Option<String>,
    pub recurrence_anchor: Option<String>,
    pub complete_instances: Vec<String>,
    pub skipped_instances: Vec<String>,
    pub blocked_by: Vec<Value>,
    pub reminders: Vec<Value>,
    pub time_entries: Vec<Value>,
    pub custom_fields: Map<String, Value>,
}

impl IndexedTaskNote {
    #[must_use]
    pub fn json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskNotesTimeEntry {
    pub start_time: String,
    pub end_time: Option<String>,
    pub description: Option<String>,
    pub duration_minutes: i64,
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskNotesReminder {
    pub id: String,
    pub reminder_type: String,
    pub related_to: Option<String>,
    pub offset: Option<String>,
    pub absolute_time: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskNotesStatusState {
    pub name: String,
    pub status_type: String,
    pub completed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedTaskNoteInput {
    pub title: String,
    pub status: Option<String>,
    pub priority: Option<String>,
    pub due: Option<String>,
    pub scheduled: Option<String>,
    pub contexts: Vec<String>,
    pub projects: Vec<String>,
    pub tags: Vec<String>,
    pub time_estimate: Option<usize>,
    pub recurrence: Option<String>,
}

#[must_use]
pub fn parse_tasknote_natural_language(
    text: &str,
    config: &TaskNotesConfig,
    reference_ms: i64,
) -> ParsedTaskNoteInput {
    let original = text.trim();
    if original.is_empty() {
        return ParsedTaskNoteInput::default();
    }

    let mut remaining = normalize_nlp_input_for_language(original, &config.nlp_language);
    // `in 5 minutes` is a moment, taken before a bare `5 minutes` becomes
    // a time estimate as in TaskNotes.
    let relative = extract_relative_moment(&mut remaining, reference_ms);
    let mut parsed = ParsedTaskNoteInput {
        contexts: extract_prefixed_values(&mut remaining, nlp_trigger(config, "contexts"), true),
        tags: extract_prefixed_values(&mut remaining, nlp_trigger(config, "tags"), false),
        projects: extract_project_values(&mut remaining, nlp_trigger(config, "projects")),
        status: extract_choice_value(
            &mut remaining,
            nlp_trigger(config, "status"),
            &config
                .statuses
                .iter()
                .map(|status| status.value.as_str())
                .collect::<Vec<_>>(),
        ),
        priority: extract_priority_value(&mut remaining, config),
        time_estimate: extract_time_estimate(&mut remaining),
        recurrence: extract_recurrence(&mut remaining),
        ..Default::default()
    };

    let mut due = extract_date_value(&mut remaining, "due", reference_ms);
    let mut scheduled = extract_date_value(&mut remaining, "scheduled", reference_ms)
        .or_else(|| extract_date_value(&mut remaining, "schedule", reference_ms));
    if due.is_none() && scheduled.is_none() {
        let default_field = if config.nlp_default_to_scheduled {
            "scheduled"
        } else {
            "due"
        };
        if let Some(value) =
            relative.or_else(|| extract_ambiguous_date_value(&mut remaining, reference_ms))
        {
            match default_field {
                "scheduled" => scheduled = Some(value),
                _ => due = Some(value),
            }
        }
    }
    parsed.due = due;
    parsed.scheduled = scheduled;

    let normalized_title = normalize_nlp_title(&remaining);
    parsed.title = if normalized_title.is_empty() {
        original.to_string()
    } else {
        normalized_title
    };
    parsed
}

#[must_use]
pub fn extract_tasknote(
    document_path: &str,
    document_title: &str,
    properties: &Value,
    config: &TaskNotesConfig,
) -> Option<IndexedTaskNote> {
    let object = properties.as_object()?;
    if !is_tasknote_document(document_path, object, config) {
        return None;
    }

    let mapping = &config.field_mapping;
    let title = string_field(object, &mapping.title).unwrap_or_else(|| document_title.to_string());
    let status = status_value(object, config);
    let priority =
        string_field(object, &mapping.priority).unwrap_or_else(|| config.default_priority.clone());
    let tags = string_list_field(object, "tags");
    let archived = tags
        .iter()
        .any(|tag| normalized_tag(tag) == normalized_tag(&mapping.archive_tag));

    Some(IndexedTaskNote {
        title,
        status,
        priority,
        due: string_field(object, &mapping.due),
        scheduled: string_field(object, &mapping.scheduled),
        completed_date: string_field(object, &mapping.completed_date),
        date_created: string_field(object, &mapping.date_created),
        date_modified: string_field(object, &mapping.date_modified),
        archived,
        tags,
        contexts: string_list_field(object, &mapping.contexts),
        projects: string_list_field(object, &mapping.projects),
        time_estimate: numeric_field(object, &mapping.time_estimate),
        recurrence: string_field(object, &mapping.recurrence),
        recurrence_anchor: recurrence_anchor_field(object, &mapping.recurrence_anchor),
        complete_instances: string_list_field(object, &mapping.complete_instances),
        skipped_instances: string_list_field(object, &mapping.skipped_instances),
        blocked_by: value_list_field(object, &mapping.blocked_by),
        reminders: value_list_field(object, &mapping.reminders),
        time_entries: value_list_field(object, &mapping.time_entries),
        custom_fields: custom_fields(object, config),
    })
}

#[must_use]
pub fn is_tasknote_document(
    document_path: &str,
    properties: &Map<String, Value>,
    config: &TaskNotesConfig,
) -> bool {
    if is_excluded_path(document_path, &config.excluded_folders) {
        return false;
    }

    match config.identification_method {
        TaskNotesIdentificationMethod::Tag => {
            let task_tag = normalized_tag(&config.task_tag);
            string_list_field(properties, "tags")
                .iter()
                .any(|tag| normalized_tag(tag) == task_tag)
        }
        TaskNotesIdentificationMethod::Property => {
            if let Some(property_name) = &config.task_property_name {
                let Some(value) = properties.get(property_name) else {
                    return false;
                };
                if let Some(expected) = &config.task_property_value {
                    return value_matches_text(value, expected);
                }
                return true;
            }

            let mapping = &config.field_mapping;
            properties.contains_key(&mapping.status) && properties.contains_key(&mapping.priority)
        }
    }
}

#[must_use]
pub fn tasknotes_status_state(config: &TaskNotesConfig, status: &str) -> TaskNotesStatusState {
    let normalized = status.trim().to_ascii_lowercase();
    let definition = tasknotes_status_definition(config, status)
        .cloned()
        .unwrap_or_else(|| fallback_status_definition(config, &normalized));
    let status_type = if definition.is_completed {
        "DONE"
    } else if matches!(
        normalized.as_str(),
        "in-progress" | "in_progress" | "in progress" | "started" | "doing"
    ) {
        "IN_PROGRESS"
    } else if matches!(normalized.as_str(), "cancelled" | "canceled" | "abandoned") {
        "CANCELLED"
    } else {
        "TODO"
    };

    TaskNotesStatusState {
        name: definition.label,
        status_type: status_type.to_string(),
        completed: definition.is_completed,
    }
}

#[must_use]
pub fn tasknotes_status_definition<'a>(
    config: &'a TaskNotesConfig,
    status: &str,
) -> Option<&'a TaskNotesStatusConfig> {
    config
        .statuses
        .iter()
        .find(|candidate| candidate.value.trim().eq_ignore_ascii_case(status))
}

#[must_use]
pub fn tasknotes_priority_weight(config: &TaskNotesConfig, priority: &str) -> Option<f64> {
    config
        .priorities
        .iter()
        .find(|candidate| candidate.value.eq_ignore_ascii_case(priority))
        .map(|candidate| f64::from(candidate.weight))
}

#[must_use]
pub fn parse_tasknote_time_entries(values: &[Value], now_ms: i64) -> Vec<TaskNotesTimeEntry> {
    values
        .iter()
        .filter_map(|value| parse_tasknote_time_entry(value, now_ms))
        .collect()
}

#[must_use]
pub fn active_tasknote_time_entry(values: &[Value], now_ms: i64) -> Option<TaskNotesTimeEntry> {
    parse_tasknote_time_entries(values, now_ms)
        .into_iter()
        .rev()
        .find(|entry| entry.is_active)
}

#[must_use]
pub fn tasknotes_total_time_minutes(values: &[Value], now_ms: i64) -> i64 {
    parse_tasknote_time_entries(values, now_ms)
        .into_iter()
        .map(|entry| entry.duration_minutes)
        .sum()
}

#[must_use]
pub fn parse_tasknote_reminders(values: &[Value]) -> Vec<TaskNotesReminder> {
    values.iter().filter_map(parse_tasknote_reminder).collect()
}

/// A `TaskNotes` reminder object from a short spec, for creating reminders
/// without writing YAML.
///
/// - Relative: an optional `due` or `scheduled` anchor and a signed offset,
///   `-15m`, `due-1h`, `scheduled+2d`, `-1w`, or an ISO 8601 duration such as
///   `-PT15M`; a bare anchor (`due`) fires at the anchor. Without an anchor,
///   the reminder is relative to `default_related_to`.
/// - Absolute: a date or date-time such as `2026-11-05T14:00`, kept as given;
///   the app layer gives a floating time the reminder timezone's offset.
///
/// # Errors
///
/// Returns a message when the spec is neither, or when a relative reminder
/// has no anchor and no default.
pub fn tasknote_reminder_from_spec(
    spec: &str,
    id: &str,
    default_related_to: Option<&str>,
    description: Option<&str>,
) -> Result<Value, String> {
    let spec = spec.trim();
    let lowered = spec.to_ascii_lowercase();
    let (anchor, rest) = ["scheduled", "due"]
        .into_iter()
        .find_map(|anchor| {
            lowered
                .strip_prefix(anchor)
                .map(|_| (Some(anchor), spec[anchor.len()..].trim()))
        })
        .unwrap_or((None, spec));

    let mut object = Map::new();
    object.insert("id".to_string(), Value::String(id.to_string()));
    if let Some(description) = description.map(str::trim).filter(|value| !value.is_empty()) {
        object.insert(
            "description".to_string(),
            Value::String(description.to_string()),
        );
    }

    let offset = if rest.is_empty() && anchor.is_some() {
        Some("PT0M".to_string())
    } else if let Some((sign, duration)) = rest
        .strip_prefix('-')
        .map(|duration| ("-", duration))
        .or_else(|| rest.strip_prefix('+').map(|duration| ("", duration)))
    {
        Some(reminder_offset(sign, duration.trim()).ok_or_else(|| {
            format!("invalid reminder offset `{rest}`: use e.g. -15m, -1h, -2d, -1w, or -PT15M")
        })?)
    } else {
        None
    };

    match offset {
        Some(offset) => {
            let related_to = anchor.or(default_related_to).ok_or_else(|| {
                format!("reminder `{spec}` is relative but the task has no due or scheduled date")
            })?;
            object.insert("type".to_string(), Value::String("relative".to_string()));
            object.insert(
                "relatedTo".to_string(),
                Value::String(related_to.to_string()),
            );
            object.insert("offset".to_string(), Value::String(offset));
        }
        None if anchor.is_none() && parse_date_like_string(spec).is_some() => {
            object.insert("type".to_string(), Value::String("absolute".to_string()));
            object.insert("absoluteTime".to_string(), Value::String(spec.to_string()));
        }
        None => {
            return Err(format!(
                "invalid reminder `{spec}`: use an offset such as -15m or due-1h, or a date-time such as 2026-11-05T14:00"
            ));
        }
    }
    Ok(Value::Object(object))
}

/// An ISO 8601 offset from `15m`, `1h`, `2d`, `1w`, or an ISO duration
/// (`PT15M`), negated by `sign` `-`.
fn reminder_offset(sign: &str, duration: &str) -> Option<String> {
    let upper = duration.to_ascii_uppercase();
    if upper.starts_with('P') {
        parse_iso8601_duration_ms(&upper)?;
        return Some(format!("{sign}{upper}"));
    }
    let digits = duration.chars().take_while(char::is_ascii_digit).count();
    let amount = duration[..digits].parse::<u64>().ok()?;
    let iso = match duration[digits..].trim().to_ascii_lowercase().as_str() {
        "m" | "min" | "mins" | "minute" | "minutes" => format!("PT{amount}M"),
        "h" | "hour" | "hours" => format!("PT{amount}H"),
        "d" | "day" | "days" => format!("P{amount}D"),
        "w" | "week" | "weeks" => format!("P{}D", amount.checked_mul(7)?),
        _ => return None,
    };
    Some(format!("{sign}{iso}"))
}

#[must_use]
pub fn parse_iso8601_duration_ms(duration: &str) -> Option<i64> {
    let captures = Regex::new(
        r"^(-?)P(?:(\d+)Y)?(?:(\d+)M)?(?:(\d+)W)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?)?$",
    )
    .expect("valid ISO 8601 duration regex")
    .captures(duration.trim())?;

    let sign = captures.get(1).map_or("", |value| value.as_str());
    let years = capture_i64(&captures, 2);
    let months = capture_i64(&captures, 3);
    let weeks = capture_i64(&captures, 4);
    let days = capture_i64(&captures, 5);
    let hours = capture_i64(&captures, 6);
    let minutes = capture_i64(&captures, 7);
    let seconds = capture_i64(&captures, 8);

    let mut total_ms = 0_i64;
    total_ms += years * 365 * 24 * 60 * 60 * 1_000;
    total_ms += months * 30 * 24 * 60 * 60 * 1_000;
    total_ms += weeks * 7 * 24 * 60 * 60 * 1_000;
    total_ms += days * 24 * 60 * 60 * 1_000;
    total_ms += hours * 60 * 60 * 1_000;
    total_ms += minutes * 60 * 1_000;
    total_ms += seconds * 1_000;

    Some(if sign == "-" { -total_ms } else { total_ms })
}

#[must_use]
pub fn tasknotes_reminder_notify_at(
    task: &IndexedTaskNote,
    reminder: &TaskNotesReminder,
) -> Option<i64> {
    if reminder.reminder_type.eq_ignore_ascii_case("absolute") {
        return reminder
            .absolute_time
            .as_deref()
            .and_then(parse_date_like_string);
    }

    let anchor = match reminder.related_to.as_deref() {
        Some("scheduled") => task.scheduled.as_deref(),
        Some("due") => task.due.as_deref(),
        _ => None,
    }?;
    let offset_ms = reminder
        .offset
        .as_deref()
        .and_then(parse_iso8601_duration_ms)?;
    parse_date_like_string(anchor).map(|anchor_ms| anchor_ms + offset_ms)
}

#[must_use]
pub fn tasknotes_default_date_value(
    default: TaskNotesDateDefault,
    reference_ms: i64,
) -> Option<String> {
    let day_ms = day_start(reference_ms);
    let resolved = match default {
        TaskNotesDateDefault::None => return None,
        TaskNotesDateDefault::Today => day_ms,
        TaskNotesDateDefault::Tomorrow => day_ms + DAY_MS,
        TaskNotesDateDefault::NextWeek => day_ms + (7 * DAY_MS),
    };
    Some(format_day_ms(resolved))
}

#[must_use]
pub fn tasknotes_default_recurrence_rule(default: TaskNotesRecurrenceDefault) -> Option<String> {
    match default {
        TaskNotesRecurrenceDefault::None => None,
        TaskNotesRecurrenceDefault::Daily => Some("FREQ=DAILY;INTERVAL=1".to_string()),
        TaskNotesRecurrenceDefault::Weekly => Some("FREQ=WEEKLY;INTERVAL=1".to_string()),
        TaskNotesRecurrenceDefault::Monthly => Some("FREQ=MONTHLY;INTERVAL=1".to_string()),
        TaskNotesRecurrenceDefault::Yearly => Some("FREQ=YEARLY;INTERVAL=1".to_string()),
    }
}

#[must_use]
pub fn tasknotes_default_reminder_values(
    defaults: &[TaskNotesDefaultReminderConfig],
) -> Vec<Value> {
    defaults
        .iter()
        .filter_map(tasknotes_default_reminder_value)
        .collect()
}

fn nlp_trigger<'a>(config: &'a TaskNotesConfig, property_id: &str) -> Option<&'a str> {
    config
        .nlp_triggers
        .iter()
        .find(|trigger| trigger.enabled && trigger.property_id.eq_ignore_ascii_case(property_id))
        .map(|trigger| trigger.trigger.as_str())
}

fn normalize_nlp_input_for_language(text: &str, language: &str) -> String {
    let normalized_language = language.trim().to_ascii_lowercase();
    match normalized_language.as_str() {
        "de" | "de-de" | "de-at" | "de-ch" => normalize_german_nlp_input(text),
        "fr" | "fr-fr" | "fr-ca" | "fr-be" | "fr-ch" => normalize_french_nlp_input(text),
        "es" | "es-es" | "es-mx" | "es-ar" => normalize_spanish_nlp_input(text),
        _ => text.to_string(),
    }
}

fn normalize_german_nlp_input(text: &str) -> String {
    let text = replace_case_insensitive_regex(text, r"\bin\s+(\d+)\s+tagen?\b", "in $1 days");
    let text = replace_case_insensitive_regex(&text, r"\b(\d{1,2})\s*uhr\b", "$1:00");
    let text = replace_case_insensitive_regex(&text, r"\bum\s+(\d{1,2}(?::\d{2})?)\b", "at $1");
    apply_nlp_replacements(
        &text,
        &[
            (r"\bnächste\s+woche\b", "next week"),
            (r"\bnaechste\s+woche\b", "next week"),
            (r"\bheute\b", "today"),
            (r"\bmorgen\b", "tomorrow"),
            (r"\bnächsten\s+montag\b", "next monday"),
            (r"\bnaechsten\s+montag\b", "next monday"),
            (r"\bnächsten\s+dienstag\b", "next tuesday"),
            (r"\bnaechsten\s+dienstag\b", "next tuesday"),
            (r"\bnächsten\s+mittwoch\b", "next wednesday"),
            (r"\bnaechsten\s+mittwoch\b", "next wednesday"),
            (r"\bnächsten\s+donnerstag\b", "next thursday"),
            (r"\bnaechsten\s+donnerstag\b", "next thursday"),
            (r"\bnächsten\s+freitag\b", "next friday"),
            (r"\bnaechsten\s+freitag\b", "next friday"),
            (r"\bnächsten\s+samstag\b", "next saturday"),
            (r"\bnaechsten\s+samstag\b", "next saturday"),
            (r"\bnächsten\s+sonntag\b", "next sunday"),
            (r"\bnaechsten\s+sonntag\b", "next sunday"),
            (r"\bmontag\b", "monday"),
            (r"\bdienstag\b", "tuesday"),
            (r"\bmittwoch\b", "wednesday"),
            (r"\bdonnerstag\b", "thursday"),
            (r"\bfreitag\b", "friday"),
            (r"\bsamstag\b", "saturday"),
            (r"\bsonntag\b", "sunday"),
            (r"\bdringend\b", "urgent"),
            (r"\beilig\b", "urgent"),
            (r"\bkritisch\b", "urgent"),
            (r"\bsofort\b", "urgent"),
        ],
    )
}

fn normalize_french_nlp_input(text: &str) -> String {
    apply_nlp_replacements(
        &replace_case_insensitive_regex(text, r"\bdans\s+(\d+)\s+jours?\b", "in $1 days"),
        &[
            (r"\bsemaine\s+prochaine\b", "next week"),
            (r"\baujourd['’]hui\b", "today"),
            (r"\bdemain\b", "tomorrow"),
            (r"\blundi\s+prochain\b", "next monday"),
            (r"\bmardi\s+prochain\b", "next tuesday"),
            (r"\bmercredi\s+prochain\b", "next wednesday"),
            (r"\bjeudi\s+prochain\b", "next thursday"),
            (r"\bvendredi\s+prochain\b", "next friday"),
            (r"\bsamedi\s+prochain\b", "next saturday"),
            (r"\bdimanche\s+prochain\b", "next sunday"),
            (r"\blundi\b", "monday"),
            (r"\bmardi\b", "tuesday"),
            (r"\bmercredi\b", "wednesday"),
            (r"\bjeudi\b", "thursday"),
            (r"\bvendredi\b", "friday"),
            (r"\bsamedi\b", "saturday"),
            (r"\bdimanche\b", "sunday"),
            (r"\burgent\b", "urgent"),
            (r"\burgente\b", "urgent"),
            (r"\bcritique\b", "urgent"),
            (r"\bprioritaire\b", "urgent"),
        ],
    )
}

fn normalize_spanish_nlp_input(text: &str) -> String {
    apply_nlp_replacements(
        &replace_case_insensitive_regex(text, r"\ben\s+(\d+)\s+d[ií]as?\b", "in $1 days"),
        &[
            (r"\bpr[oó]xima\s+semana\b", "next week"),
            (r"\bhoy\b", "today"),
            (r"\bma[nñ]ana\b", "tomorrow"),
            (r"\bpr[oó]ximo\s+lunes\b", "next monday"),
            (r"\bpr[oó]ximo\s+martes\b", "next tuesday"),
            (r"\bpr[oó]ximo\s+mi[eé]rcoles\b", "next wednesday"),
            (r"\bpr[oó]ximo\s+jueves\b", "next thursday"),
            (r"\bpr[oó]ximo\s+viernes\b", "next friday"),
            (r"\bpr[oó]ximo\s+s[aá]bado\b", "next saturday"),
            (r"\bpr[oó]ximo\s+domingo\b", "next sunday"),
            (r"\blunes\b", "monday"),
            (r"\bmartes\b", "tuesday"),
            (r"\bmi[eé]rcoles\b", "wednesday"),
            (r"\bjueves\b", "thursday"),
            (r"\bviernes\b", "friday"),
            (r"\bs[aá]bado\b", "saturday"),
            (r"\bdomingo\b", "sunday"),
            (r"\burgente\b", "urgent"),
            (r"\bcr[ií]tico\b", "urgent"),
            (r"\bcr[ií]tica\b", "urgent"),
            (r"\bprioritario\b", "urgent"),
            (r"\bprioritaria\b", "urgent"),
        ],
    )
}

fn apply_nlp_replacements(text: &str, replacements: &[(&str, &str)]) -> String {
    replacements
        .iter()
        .fold(text.to_string(), |normalized, (pattern, replacement)| {
            replace_case_insensitive_regex(&normalized, pattern, replacement)
        })
}

fn tasknotes_default_reminder_value(config: &TaskNotesDefaultReminderConfig) -> Option<Value> {
    let id = config.id.trim();
    if id.is_empty() {
        return None;
    }

    let mut object = Map::new();
    object.insert("id".to_string(), Value::String(id.to_string()));
    if let Some(description) = config
        .description
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        object.insert(
            "description".to_string(),
            Value::String(description.to_string()),
        );
    }

    match config.reminder_type {
        TaskNotesDefaultReminderType::Relative => {
            let related_to = config.related_to?;
            let offset = config.offset?;
            let unit = config.unit.unwrap_or_default();
            let direction = config.direction.unwrap_or_default();
            let duration = iso8601_duration_from_default(offset, unit, direction)?;
            object.insert("type".to_string(), Value::String("relative".to_string()));
            object.insert(
                "relatedTo".to_string(),
                Value::String(
                    match related_to {
                        crate::config::TaskNotesReminderAnchor::Due => "due",
                        crate::config::TaskNotesReminderAnchor::Scheduled => "scheduled",
                    }
                    .to_string(),
                ),
            );
            object.insert("offset".to_string(), Value::String(duration));
        }
        TaskNotesDefaultReminderType::Absolute => {
            let absolute_date = config.absolute_date.as_deref().map(str::trim)?;
            let absolute_time = config.absolute_time.as_deref().map(str::trim)?;
            if absolute_date.is_empty() || absolute_time.is_empty() {
                return None;
            }
            object.insert("type".to_string(), Value::String("absolute".to_string()));
            object.insert(
                "absoluteTime".to_string(),
                Value::String(format!("{absolute_date}T{absolute_time}:00")),
            );
        }
    }

    Some(Value::Object(object))
}

fn iso8601_duration_from_default(
    offset: i64,
    unit: TaskNotesReminderUnit,
    direction: TaskNotesReminderDirection,
) -> Option<String> {
    if offset < 0 {
        return None;
    }

    let duration = match unit {
        TaskNotesReminderUnit::Minutes => format!("PT{offset}M"),
        TaskNotesReminderUnit::Hours => format!("PT{offset}H"),
        TaskNotesReminderUnit::Days => format!("P{offset}D"),
    };
    Some(match direction {
        TaskNotesReminderDirection::Before => format!("-{duration}"),
        TaskNotesReminderDirection::After => duration,
    })
}

fn replace_case_insensitive_regex(text: &str, pattern: &str, replacement: &str) -> String {
    Regex::new(&format!("(?i){pattern}"))
        .expect("language normalization regex should compile")
        .replace_all(text, replacement)
        .into_owned()
}

fn extract_prefixed_values(
    text: &mut String,
    trigger: Option<&str>,
    keep_prefix: bool,
) -> Vec<String> {
    let Some(trigger) = trigger.filter(|trigger| !trigger.is_empty()) else {
        return Vec::new();
    };
    let regex = Regex::new(&format!(
        r#"(?P<prefix>^|\s){}(?P<value>"[^"]+"|[^\s]+)"#,
        regex::escape(trigger)
    ))
    .expect("valid NLP prefix regex");
    let values = regex
        .captures_iter(text)
        .filter_map(|capture| {
            let value = capture.name("value")?.as_str().trim_matches('"').trim();
            if value.is_empty() {
                None
            } else if keep_prefix && !value.starts_with('@') {
                Some(format!("@{value}"))
            } else {
                Some(value.to_string())
            }
        })
        .collect::<Vec<_>>();
    *text = regex.replace_all(text, "$prefix").into_owned();
    dedup_preserve_order(values)
}

fn extract_project_values(text: &mut String, trigger: Option<&str>) -> Vec<String> {
    let Some(trigger) = trigger.filter(|trigger| !trigger.is_empty()) else {
        return Vec::new();
    };
    let regex = Regex::new(&format!(
        r#"(?P<prefix>^|\s){}(?P<value>\[\[[^\]]+\]\]|"[^"]+"|[^\s]+)"#,
        regex::escape(trigger)
    ))
    .expect("valid NLP project regex");
    let values = regex
        .captures_iter(text)
        .filter_map(|capture| {
            let raw = capture.name("value")?.as_str().trim_matches('"').trim();
            if raw.is_empty() {
                None
            } else if raw.starts_with("[[") && raw.ends_with("]]") {
                Some(raw.to_string())
            } else {
                Some(format!("[[{raw}]]"))
            }
        })
        .collect::<Vec<_>>();
    *text = regex.replace_all(text, "$prefix").into_owned();
    dedup_preserve_order(values)
}

fn extract_choice_value(
    text: &mut String,
    trigger: Option<&str>,
    choices: &[&str],
) -> Option<String> {
    let trigger = trigger.filter(|trigger| !trigger.is_empty())?;
    let regex = Regex::new(&format!(
        r#"(?P<prefix>^|\s){}(?P<value>"[^"]+"|[^\s]+)"#,
        regex::escape(trigger)
    ))
    .expect("valid NLP choice regex");
    let capture = regex.captures(text)?;
    let raw = capture
        .name("value")
        .map(|value| value.as_str().trim_matches('"').trim().to_string())?;
    *text = regex.replace(text, "$prefix").into_owned();
    choices
        .iter()
        .find(|choice| choice.eq_ignore_ascii_case(&raw))
        .map(|choice| (*choice).to_string())
        .or(Some(raw))
}

fn extract_priority_value(text: &mut String, config: &TaskNotesConfig) -> Option<String> {
    if let Some(priority) = extract_choice_value(
        text,
        nlp_trigger(config, "priority"),
        &config
            .priorities
            .iter()
            .map(|priority| priority.value.as_str())
            .collect::<Vec<_>>(),
    ) {
        return Some(priority);
    }

    for priority in &config.priorities {
        let phrases = [
            format!("{} priority", priority.value),
            format!("{} priority", priority.label.to_ascii_lowercase()),
        ];
        for phrase in phrases {
            if remove_phrase_case_insensitive(text, &phrase).is_some() {
                return Some(priority.value.clone());
            }
        }
    }

    if remove_phrase_case_insensitive(text, "urgent").is_some() {
        if let Some(priority) = config
            .priorities
            .iter()
            .find(|priority| priority.value.eq_ignore_ascii_case("urgent"))
        {
            return Some(priority.value.clone());
        }
        if let Some(priority) = config
            .priorities
            .iter()
            .find(|priority| priority.value.eq_ignore_ascii_case("high"))
        {
            return Some(priority.value.clone());
        }
    }

    None
}

fn extract_time_estimate(text: &mut String) -> Option<usize> {
    let compact = Regex::new(r"(?i)(?P<prefix>^|\s)~?(?P<hours>\d+)h(?P<minutes>\d+)m\b")
        .expect("valid compact estimate regex");
    if let Some(capture) = compact.captures(text) {
        let hours = capture
            .name("hours")
            .and_then(|value| value.as_str().parse::<usize>().ok())
            .unwrap_or_default();
        let minutes = capture
            .name("minutes")
            .and_then(|value| value.as_str().parse::<usize>().ok())
            .unwrap_or_default();
        *text = compact.replace(text, "$prefix").into_owned();
        return Some((hours * 60) + minutes);
    }

    let simple = Regex::new(
        r"(?i)(?P<prefix>^|\s)~?(?P<amount>\d+)\s*(?P<unit>h|hr|hrs|hour|hours|m|min|mins|minute|minutes)\b",
    )
    .expect("valid estimate regex");
    let capture = simple.captures(text)?;
    let amount = capture
        .name("amount")
        .and_then(|value| value.as_str().parse::<usize>().ok())?;
    let unit = capture.name("unit")?.as_str().to_ascii_lowercase();
    *text = simple.replace(text, "$prefix").into_owned();
    Some(if unit.starts_with('h') {
        amount * 60
    } else {
        amount
    })
}

fn extract_recurrence(text: &mut String) -> Option<String> {
    let regex = Regex::new(
        r"(?i)(?P<prefix>^|\s)(?P<phrase>every weekday|every day|every week|every month|every year|every monday|every tuesday|every wednesday|every thursday|every friday|every saturday|every sunday|daily|weekly|monthly|yearly)\b",
    )
    .expect("valid recurrence regex");
    let capture = regex.captures(text)?;
    let phrase = capture.name("phrase")?.as_str().to_string();
    *text = regex.replace(text, "$prefix").into_owned();
    parse_recurrence_text(&phrase).map(|recurrence| recurrence.rule)
}

/// Date phrases the task NLP recognizes.
const NLP_DATE_PHRASE: &str = r"today|tomorrow|next week|in \d+ days?|next monday|next tuesday|next wednesday|next thursday|next friday|next saturday|next sunday|monday|tuesday|wednesday|thursday|friday|saturday|sunday|[0-9]{4}-[0-9]{2}-[0-9]{2}|(?:jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:t(?:ember)?)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)\s+\d{1,2}(?:st|nd|rd|th)?(?:,\s*\d{4})?";

/// An optional clock time after a date phrase: `at 3`, `at 15:30`, or, without `at`, a time that
/// cannot be mistaken for a count (`15:30`, `3pm`, `10:00 am`), so `tomorrow 3 apples` keeps its
/// number.
const NLP_TIME_SUFFIX: &str = r"(?:\s+at\s+(?P<time>\d{1,2}(?::\d{2})?\s*(?:am|pm)?)|\s+(?P<bare_time>\d{1,2}:\d{2}(?:\s*(?:am|pm))?|\d{1,2}\s*(?:am|pm)))?\b";

/// A word joining a date to the title (`pay rent by friday`), removed with
/// the date so the title does not end in a dangling preposition.
const NLP_DATE_CONNECTOR: &str = r"(?:(?:on|by|before|until)\s+)?";

/// A clock time on its own (`at 14:00`, `14:00`, `3pm`): only shapes that
/// cannot be a count, so `look at 3 options` keeps its number.
const NLP_STANDALONE_TIME: &str =
    r"(?i)(?P<prefix>^|\s)(?:at\s+)?(?P<time>\d{1,2}:\d{2}(?:\s*(?:am|pm))?|\d{1,2}\s*(?:am|pm))\b";

fn extract_date_value(text: &mut String, keyword: &str, reference_ms: i64) -> Option<String> {
    let regex = Regex::new(&format!(
        r"(?i)(?P<prefix>^|\s){}(?P<separator>\s+){NLP_DATE_CONNECTOR}(?P<phrase>{NLP_DATE_PHRASE}){NLP_TIME_SUFFIX}",
        regex::escape(keyword)
    ))
    .expect("valid explicit date regex");
    take_date_match(text, &regex, reference_ms)
}

fn extract_ambiguous_date_value(text: &mut String, reference_ms: i64) -> Option<String> {
    let regex = Regex::new(&format!(
        r"(?i)(?P<prefix>^|\s){NLP_DATE_CONNECTOR}(?P<phrase>{NLP_DATE_PHRASE}){NLP_TIME_SUFFIX}"
    ))
    .expect("valid ambiguous date regex");
    take_date_match(text, &regex, reference_ms)
        .or_else(|| extract_standalone_time(text, reference_ms))
}

/// `in 5 minutes`, `in 2h`, `in 1h30m`, `in 90 min`: the reference moment
/// plus that duration, to the minute. Days and weeks stay date phrases.
fn extract_relative_moment(text: &mut String, reference_ms: i64) -> Option<String> {
    let regex = Regex::new(
        r"(?i)(?P<prefix>^|\s)in\s+(?:(?P<compact_hours>\d+)h(?P<compact_minutes>\d+)m|(?P<amount>\d+)\s*(?P<unit>h|hr|hrs|hour|hours|m|min|mins|minute|minutes))\b",
    )
    .expect("valid relative moment regex");
    let capture = regex.captures(text)?;
    let number = |name: &str| {
        capture
            .name(name)
            .and_then(|value| value.as_str().parse::<i64>().ok())
    };
    let minutes = if let Some(hours) = number("compact_hours") {
        hours * 60 + number("compact_minutes").unwrap_or_default()
    } else {
        let amount = number("amount")?;
        if capture
            .name("unit")?
            .as_str()
            .to_ascii_lowercase()
            .starts_with('h')
        {
            amount * 60
        } else {
            amount
        }
    };
    let at = reference_ms.checked_add(minutes.checked_mul(60_000)?)?;
    let minute_of_day = (at - day_start(at)) / 60_000;
    *text = regex.replace(text, "$prefix").into_owned();
    Some(format!(
        "{}T{:02}:{:02}:00",
        format_day_ms(day_start(at)),
        minute_of_day / 60,
        minute_of_day % 60
    ))
}

/// A time without a date means its next occurrence: today while it is still
/// ahead of `reference_ms`, otherwise tomorrow.
fn extract_standalone_time(text: &mut String, reference_ms: i64) -> Option<String> {
    let regex = Regex::new(NLP_STANDALONE_TIME).expect("valid standalone time regex");
    let capture = regex.captures(text)?;
    let (hour, minute) = parse_clock_time(capture.name("time")?.as_str())?;
    let today = day_start(reference_ms);
    let at = today + (hour * 60 + minute) * 60_000;
    let day = if at > reference_ms {
        today
    } else {
        today + DAY_MS
    };
    *text = regex.replace(text, "$prefix").into_owned();
    Some(format!("{}T{hour:02}:{minute:02}:00", format_day_ms(day)))
}

fn take_date_match(text: &mut String, regex: &Regex, reference_ms: i64) -> Option<String> {
    let capture = regex.captures(text)?;
    let phrase = capture.name("phrase")?.as_str();
    let time = capture
        .name("time")
        .or_else(|| capture.name("bare_time"))
        .map(|value| value.as_str());
    let value = parse_nlp_date_phrase(phrase, time, reference_ms)?;
    *text = regex.replace(text, "$prefix").into_owned();
    Some(value)
}

fn parse_nlp_date_phrase(phrase: &str, time: Option<&str>, reference_ms: i64) -> Option<String> {
    let normalized = phrase.trim().to_ascii_lowercase();
    let day_ms = if normalized == "today" {
        day_start(reference_ms)
    } else if normalized == "tomorrow" {
        day_start(reference_ms) + DAY_MS
    } else if normalized == "next week" {
        day_start(reference_ms) + (7 * DAY_MS)
    } else if let Some(days) = normalized
        .strip_prefix("in ")
        .and_then(|value| value.strip_suffix(" days"))
        .or_else(|| {
            normalized
                .strip_prefix("in ")
                .and_then(|value| value.strip_suffix(" day"))
        })
        .and_then(|value| value.parse::<i64>().ok())
    {
        day_start(reference_ms) + (days * DAY_MS)
    } else if let Some(target_weekday) = weekday_name_to_index(&normalized) {
        next_weekday(reference_ms, target_weekday, false)
    } else if let Some(target_weekday) = normalized
        .strip_prefix("next ")
        .and_then(weekday_name_to_index)
    {
        next_weekday(reference_ms, target_weekday, false)
    } else if let Some(parsed) = parse_month_day_phrase(&normalized, reference_ms) {
        parsed
    } else {
        parse_date_like_string(phrase).map(day_start)?
    };

    if let Some(time_text) = time {
        let (hour, minute) = parse_clock_time(time_text)?;
        return Some(format!(
            "{}T{:02}:{:02}:00",
            format_day_ms(day_ms),
            hour,
            minute
        ));
    }

    Some(format_day_ms(day_ms))
}

fn parse_month_day_phrase(phrase: &str, reference_ms: i64) -> Option<i64> {
    let regex = Regex::new(
        r"(?i)^(?P<month>jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:t(?:ember)?)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)\s+(?P<day>\d{1,2})(?:st|nd|rd|th)?(?:,\s*(?P<year>\d{4}))?$",
    )
    .expect("valid month-day regex");
    let capture = regex.captures(phrase)?;
    let month = month_name_to_number(capture.name("month")?.as_str())?;
    let day = capture
        .name("day")
        .and_then(|value| value.as_str().parse::<i64>().ok())?;
    let reference_day = day_start(reference_ms);
    let (reference_year, _, _, _, _, _, _) = date_components(reference_day);
    let year = capture
        .name("year")
        .and_then(|value| value.as_str().parse::<i64>().ok())
        .unwrap_or(reference_year);
    let base = parse_date_like_string(&format!("{year:04}-{month:02}-{day:02}"))?;
    let candidate = if capture.name("year").is_none() && base < reference_day {
        parse_date_like_string(&format!("{:04}-{month:02}-{day:02}", year + 1))?
    } else {
        base
    };
    Some(day_start(candidate))
}

fn parse_clock_time(text: &str) -> Option<(i64, i64)> {
    let regex =
        Regex::new(r"(?i)^(?P<hour>\d{1,2})(?::(?P<minute>\d{2}))?\s*(?P<ampm>am|pm)?$").ok()?;
    let capture = regex.captures(text.trim())?;
    let mut hour = capture
        .name("hour")
        .and_then(|value| value.as_str().parse::<i64>().ok())?;
    let minute = capture
        .name("minute")
        .and_then(|value| value.as_str().parse::<i64>().ok())
        .unwrap_or(0);
    if let Some(ampm) = capture
        .name("ampm")
        .map(|value| value.as_str().to_ascii_lowercase())
    {
        if hour == 12 {
            hour = 0;
        }
        if ampm == "pm" {
            hour += 12;
        }
    }
    (hour < 24 && minute < 60).then_some((hour, minute))
}

/// Tidy what is left of the title once dates and tokens are removed: collapse
/// spaces, close up brackets around a removed phrase (`(end of promo )`), drop
/// emptied brackets, and trim separators and brackets left unpaired at the
/// ends while keeping balanced ones.
fn normalize_nlp_title(text: &str) -> String {
    let mut title = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for (pattern, replacement) in [
        (r"\s+([)\],;:.!?])", "$1"),
        (r"([(\[])\s+", "$1"),
        (r"\(\)|\[\]", ""),
    ] {
        title = Regex::new(pattern)
            .expect("valid title cleanup regex")
            .replace_all(&title, replacement)
            .into_owned();
    }
    loop {
        let trimmed = title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_matches(|character: char| matches!(character, ',' | ';' | ':' | '-'))
            .trim()
            .to_string();
        let unpaired_end = |open: char, close: char| {
            trimmed.matches(open).count() != trimmed.matches(close).count()
        };
        let next = if trimmed.starts_with('(') && unpaired_end('(', ')') {
            trimmed[1..].to_string()
        } else if trimmed.ends_with(')') && unpaired_end('(', ')') {
            trimmed[..trimmed.len() - 1].to_string()
        } else {
            trimmed
        };
        if next == title {
            return title;
        }
        title = next;
    }
}

fn dedup_preserve_order(values: Vec<String>) -> Vec<String> {
    let mut deduped: Vec<String> = Vec::new();
    for value in values {
        if !deduped
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&value))
        {
            deduped.push(value);
        }
    }
    deduped
}

fn remove_phrase_case_insensitive(text: &mut String, phrase: &str) -> Option<String> {
    let regex = Regex::new(&format!(
        r"(?i)(?P<prefix>^|\s)(?P<phrase>{})\b",
        regex::escape(phrase)
    ))
    .expect("valid phrase regex");
    let capture = regex.captures(text)?;
    let value = capture.name("phrase")?.as_str().to_ascii_lowercase();
    *text = regex.replace(text, "$prefix").into_owned();
    Some(value)
}

fn weekday_name_to_index(text: &str) -> Option<i64> {
    match text {
        "monday" => Some(1),
        "tuesday" => Some(2),
        "wednesday" => Some(3),
        "thursday" => Some(4),
        "friday" => Some(5),
        "saturday" => Some(6),
        "sunday" => Some(7),
        _ => None,
    }
}

fn month_name_to_number(text: &str) -> Option<i64> {
    match text {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn next_weekday(reference_ms: i64, target: i64, force_next_week: bool) -> i64 {
    let current_day = day_start(reference_ms);
    let current_weekday = weekday_number(current_day);
    let mut delta = (target - current_weekday).rem_euclid(7);
    if force_next_week || delta == 0 {
        delta += 7;
    }
    current_day + (delta * DAY_MS)
}

fn weekday_number(ms: i64) -> i64 {
    ((ms.div_euclid(DAY_MS) + 3).rem_euclid(7)) + 1
}

fn day_start(ms: i64) -> i64 {
    ms.div_euclid(DAY_MS) * DAY_MS
}

fn format_day_ms(ms: i64) -> String {
    let (year, month, day, _, _, _, _) = date_components(ms);
    format!("{year:04}-{month:02}-{day:02}")
}

const DAY_MS: i64 = 86_400_000;

fn parse_tasknote_time_entry(value: &Value, now_ms: i64) -> Option<TaskNotesTimeEntry> {
    let object = value.as_object()?;
    let start_time = object.get("startTime")?.as_str()?.trim().to_string();
    if start_time.is_empty() {
        return None;
    }

    let end_time = object
        .get("endTime")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let description = object
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let is_active = end_time.is_none();
    let duration_minutes = object
        .get("duration")
        .and_then(Value::as_i64)
        .or_else(|| {
            let start_ms = parse_date_like_string(&start_time)?;
            let end_ms = end_time
                .as_deref()
                .and_then(parse_date_like_string)
                .unwrap_or(now_ms);
            Some((end_ms - start_ms).div_euclid(60_000))
        })
        .unwrap_or_default()
        .max(0);

    Some(TaskNotesTimeEntry {
        start_time,
        end_time,
        description,
        duration_minutes,
        is_active,
    })
}

fn parse_tasknote_reminder(value: &Value) -> Option<TaskNotesReminder> {
    let object = value.as_object()?;
    let id = object.get("id")?.as_str()?.trim().to_string();
    let reminder_type = object.get("type")?.as_str()?.trim().to_string();
    if id.is_empty() || reminder_type.is_empty() {
        return None;
    }

    Some(TaskNotesReminder {
        id,
        reminder_type,
        related_to: object
            .get("relatedTo")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
        offset: object
            .get("offset")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
        absolute_time: object
            .get("absoluteTime")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
        description: object
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
    })
}

fn capture_i64(captures: &regex::Captures<'_>, index: usize) -> i64 {
    captures
        .get(index)
        .and_then(|value| value.as_str().parse::<i64>().ok())
        .unwrap_or_default()
}

fn custom_fields(properties: &Map<String, Value>, config: &TaskNotesConfig) -> Map<String, Value> {
    let reserved = config.field_mapping.reserved_property_names();
    let typed_fields = config
        .user_fields
        .iter()
        .map(|field| (field.key.as_str(), field.field_type))
        .collect::<std::collections::HashMap<_, _>>();
    let mut custom_fields = Map::new();

    for (key, value) in properties {
        if reserved.contains(key.as_str()) {
            continue;
        }
        if let Some(field_type) = typed_fields.get(key.as_str()) {
            if let Some(normalized) = normalize_user_field_value(value, *field_type) {
                custom_fields.insert(key.clone(), normalized);
            }
            continue;
        }
        custom_fields.insert(key.clone(), value.clone());
    }

    custom_fields
}

fn normalize_user_field_value(value: &Value, field_type: TaskNotesUserFieldType) -> Option<Value> {
    match field_type {
        TaskNotesUserFieldType::Number => value.as_f64().map(number_value),
        TaskNotesUserFieldType::Text | TaskNotesUserFieldType::Date => {
            string_scalar(value).map(Value::String)
        }
        TaskNotesUserFieldType::Boolean => value.as_bool().map(Value::Bool),
        TaskNotesUserFieldType::List => Some(Value::Array(
            string_list_from_value(value)
                .into_iter()
                .map(Value::String)
                .collect(),
        )),
    }
}

fn fallback_status_definition(config: &TaskNotesConfig, normalized: &str) -> TaskNotesStatusConfig {
    if normalized == "true" {
        return config
            .statuses
            .iter()
            .find(|status| status.is_completed)
            .cloned()
            .unwrap_or_else(|| TaskNotesStatusConfig {
                id: "done".to_string(),
                value: "done".to_string(),
                label: "Done".to_string(),
                color: "#16a34a".to_string(),
                is_completed: true,
                order: 0,
                auto_archive: false,
                auto_archive_delay: 5,
            });
    }

    if normalized == "false" {
        return config
            .statuses
            .iter()
            .find(|status| !status.is_completed)
            .cloned()
            .unwrap_or_else(|| TaskNotesStatusConfig {
                id: "open".to_string(),
                value: config.default_status.clone(),
                label: "Open".to_string(),
                color: "#808080".to_string(),
                is_completed: false,
                order: 0,
                auto_archive: false,
                auto_archive_delay: 5,
            });
    }

    TaskNotesStatusConfig {
        id: normalized.to_string(),
        value: normalized.to_string(),
        label: normalized.to_string(),
        color: "#808080".to_string(),
        is_completed: false,
        order: 0,
        auto_archive: false,
        auto_archive_delay: 5,
    }
}

fn status_value(properties: &Map<String, Value>, config: &TaskNotesConfig) -> String {
    let value = properties.get(&config.field_mapping.status);
    match value {
        Some(Value::Bool(flag)) => {
            if *flag {
                config
                    .statuses
                    .iter()
                    .find(|status| status.is_completed)
                    .map_or_else(|| "done".to_string(), |status| status.value.clone())
            } else {
                config.default_status.clone()
            }
        }
        Some(_) => string_field(properties, &config.field_mapping.status)
            .unwrap_or_else(|| config.default_status.clone()),
        None => config.default_status.clone(),
    }
}

fn recurrence_anchor_field(properties: &Map<String, Value>, key: &str) -> Option<String> {
    let value = string_field(properties, key)?;
    match value.as_str() {
        "scheduled" | "completion" => Some(value),
        _ => None,
    }
}

fn string_field(properties: &Map<String, Value>, key: &str) -> Option<String> {
    properties.get(key).and_then(string_scalar)
}

fn numeric_field(properties: &Map<String, Value>, key: &str) -> Option<f64> {
    properties.get(key).and_then(|value| match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    })
}

fn string_list_field(properties: &Map<String, Value>, key: &str) -> Vec<String> {
    properties
        .get(key)
        .map_or_else(Vec::new, string_list_from_value)
}

fn value_list_field(properties: &Map<String, Value>, key: &str) -> Vec<Value> {
    properties
        .get(key)
        .map_or_else(Vec::new, value_list_from_value)
}

fn string_list_from_value(value: &Value) -> Vec<String> {
    match value {
        Value::Array(values) => values.iter().filter_map(string_scalar).collect(),
        Value::String(text) => split_multivalue_string(text),
        other => string_scalar(other).into_iter().collect(),
    }
}

fn value_list_from_value(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(values) => values.clone(),
        Value::Null => Vec::new(),
        other => vec![other.clone()],
    }
}

fn split_multivalue_string(text: &str) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains(',') {
        trimmed
            .split(',')
            .filter_map(|item| string_scalar(&Value::String(item.to_string())))
            .collect()
    } else {
        vec![trimmed.to_string()]
    }
}

fn string_scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn normalized_tag(tag: &str) -> String {
    tag.trim().trim_start_matches('#').to_ascii_lowercase()
}

fn value_matches_text(value: &Value, expected: &str) -> bool {
    let expected = expected.trim();
    match value {
        Value::Array(values) => values.iter().any(|item| value_matches_text(item, expected)),
        Value::String(text) => text.trim().eq_ignore_ascii_case(expected),
        Value::Bool(flag) => flag.to_string().eq_ignore_ascii_case(expected),
        Value::Number(number) => number.to_string().eq_ignore_ascii_case(expected),
        _ => false,
    }
}

fn is_excluded_path(document_path: &str, excluded_folders: &[String]) -> bool {
    excluded_folders.iter().any(|folder| {
        let normalized = folder.trim().trim_matches('/');
        !normalized.is_empty()
            && (document_path == normalized || document_path.starts_with(&format!("{normalized}/")))
    })
}

fn number_value(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// Paths of the indexed `TaskNotes` tasks titled `title` (ignoring ASCII
/// case) that `filter` lets the caller read, in path order. A task's title
/// can differ from its file name (zettel or timestamp file names), so a
/// reference by title does not resolve as a note reference. Empty when the
/// cache does not exist yet.
pub fn tasknote_paths_by_title(
    paths: &crate::paths::VaultPaths,
    title: &str,
    filter: Option<&crate::permissions::PermissionFilter>,
) -> Result<Vec<String>, rusqlite::Error> {
    let Some(connection) = indexed_connection(paths)? else {
        return Ok(Vec::new());
    };
    let candidates = connection
        .prepare(
            "SELECT documents.path FROM tasknotes_tasks
             JOIN documents ON documents.id = tasknotes_tasks.document_id
             WHERE tasknotes_tasks.title = ?1 COLLATE NOCASE
             ORDER BY documents.path",
        )?
        .query_map([title.trim()], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(candidates
        .into_iter()
        .filter(|path| filter.is_none_or(|filter| filter.is_allowed(path)))
        .collect())
}

/// The longest task slug a reference may name.
pub const MAX_TASK_SLUG_CHARS: usize = 120;

/// Whether `slug` may name a task note in a reference: one line of at most
/// [`MAX_TASK_SLUG_CHARS`] characters, without control characters, path
/// separators or surrounding whitespace.
#[must_use]
pub fn valid_task_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.trim() == slug
        && slug.chars().count() <= MAX_TASK_SLUG_CHARS
        && !slug
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\'))
        && !matches!(slug, "." | "..")
}

/// A task note's slug (`docs/specs/hub-attention.md` §6.1): the text of
/// `id_property` in its frontmatter when that is a string or an integer
/// that can be a slug ([`valid_task_slug`]), else its filename stem when
/// that can be one; `None` when neither can.
#[must_use]
pub fn tasknote_slug(path: &str, frontmatter: &Value, id_property: &str) -> Option<String> {
    frontmatter
        .get(id_property)
        .and_then(slug_value)
        .filter(|slug| valid_task_slug(slug))
        .or_else(|| stem_slug(path))
}

/// The largest integer an `id` may be and still read back exactly.
const MAX_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

fn slug_value(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number
            .as_i64()
            .map(|integer| integer.to_string())
            .or_else(|| number.as_u64().map(|integer| integer.to_string()))
            .filter(|_| {
                number
                    .as_f64()
                    .is_some_and(|value| value.abs() <= MAX_EXACT_INTEGER)
            })?,
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

fn stem_slug(path: &str) -> Option<String> {
    std::path::Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(ToOwned::to_owned)
        .filter(|stem| valid_task_slug(stem))
}

/// One indexed task note's identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskNoteIdentity {
    pub path: String,
    /// Its slug: the `id_property` when that can be a slug, else the
    /// filename stem when that can be one.
    pub slug: Option<String>,
    /// Whether the note sets `id_property` at all.
    pub has_id: bool,
    /// The `id_property` value when it is set but cannot be a slug (too
    /// long, a path, a fraction, an integer too large to read back, a
    /// list): the note falls back to its stem, and doctor reports it.
    pub unusable_id: Option<String>,
}

/// Every indexed `TaskNotes` task note with its identity, by path.
///
/// # Errors
///
/// When the cache cannot be read.
pub fn tasknote_identities(
    connection: &rusqlite::Connection,
    id_property: &str,
) -> Result<Vec<TaskNoteIdentity>, rusqlite::Error> {
    let rows = connection
        .prepare(
            "SELECT documents.path, pv.value_type, pv.value_text, pv.value_number
             FROM tasknotes_tasks
             JOIN documents ON documents.id = tasknotes_tasks.document_id
             LEFT JOIN property_values pv
               ON pv.document_id = documents.id AND pv.key = ?1
              AND pv.origin = 'frontmatter'
             ORDER BY documents.path",
        )?
        .query_map([id_property], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<f64>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .map(|(path, kind, text, number)| {
            let (has_id, raw, id) = match (kind, text, number) {
                (None, _, _) => (false, None, None),
                (_, Some(text), _) if text.trim().is_empty() => (false, None, None),
                (_, Some(text), _) => {
                    let trimmed = text.trim().to_string();
                    let id = valid_task_slug(&trimmed).then(|| trimmed.clone());
                    (true, Some(trimmed), id)
                }
                (_, None, Some(number)) => {
                    let exact = number.fract() == 0.0 && number.abs() <= MAX_EXACT_INTEGER;
                    #[allow(clippy::cast_possible_truncation)]
                    let id = exact.then(|| (number as i64).to_string());
                    (true, Some(number.to_string()), id)
                }
                (Some(kind), None, None) => (kind != "null", Some(kind), None),
            };
            let unusable_id = if has_id && id.is_none() { raw } else { None };
            TaskNoteIdentity {
                slug: id.or_else(|| stem_slug(&path)),
                path,
                has_id,
                unusable_id,
            }
        })
        .collect())
}

/// The `TaskNotes` task notes whose slug ([`tasknote_slug`]) is `slug`, by
/// path, whether the slug comes from `id_property` or from the stem: more
/// than one is an ambiguous reference; none is a note not (yet) in the
/// index.
///
/// # Errors
///
/// When the cache cannot be read.
pub fn tasknote_paths_by_slug(
    paths: &crate::paths::VaultPaths,
    id_property: &str,
    slug: &str,
) -> Result<Vec<String>, rusqlite::Error> {
    let Some(connection) = indexed_connection(paths)? else {
        return Ok(Vec::new());
    };
    Ok(tasknote_identities(&connection, id_property)?
        .into_iter()
        .filter(|identity| identity.slug.as_deref() == Some(slug))
        .map(|identity| identity.path)
        .collect())
}

/// A connection to the cache once its task-note table exists, else `None`:
/// the file can exist before its schema does, while another process
/// creates the cache, and an unindexed vault has no task notes to find.
fn indexed_connection(
    paths: &crate::paths::VaultPaths,
) -> Result<Option<rusqlite::Connection>, rusqlite::Error> {
    if !paths.cache_db().exists() {
        return Ok(None);
    }
    let connection = crate::open_cache_connection(paths)?;
    let ready = rusqlite::OptionalExtension::optional(connection.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'tasknotes_tasks'",
        [],
        |_| Ok(()),
    ))?
    .is_some();
    Ok(ready.then_some(connection))
}

/// Every indexed `TaskNotes` task note that has a slug, with it, by path.
///
/// # Errors
///
/// When the cache cannot be read.
pub fn tasknote_slugs(
    paths: &crate::paths::VaultPaths,
    id_property: &str,
) -> Result<Vec<(String, String)>, rusqlite::Error> {
    let Some(connection) = indexed_connection(paths)? else {
        return Ok(Vec::new());
    };
    Ok(tasknote_identities(&connection, id_property)?
        .into_iter()
        .filter_map(|identity| identity.slug.map(|slug| (identity.path, slug)))
        .collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn lookups_treat_a_cache_without_its_schema_as_empty() {
        // Another process has created the file but not yet its tables.
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = crate::paths::VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
        rusqlite::Connection::open(paths.cache_db()).expect("empty cache file");
        assert!(tasknote_paths_by_title(&paths, "Review", None)
            .expect("no error")
            .is_empty());
        assert!(tasknote_slugs(&paths, "id").expect("no error").is_empty());
    }

    #[test]
    fn reminder_specs_become_tasknotes_reminder_objects() {
        let reminder = |spec: &str, default: Option<&str>| {
            super::tasknote_reminder_from_spec(spec, "rem_1", default, None)
        };
        assert_eq!(
            reminder("-15m", Some("due")).unwrap(),
            serde_json::json!({"id": "rem_1", "type": "relative", "relatedTo": "due", "offset": "-PT15M"})
        );
        assert_eq!(
            reminder("scheduled-1h", Some("due")).unwrap()["relatedTo"],
            "scheduled"
        );
        assert_eq!(reminder("due+2d", None).unwrap()["offset"], "P2D");
        assert_eq!(reminder("-1w", Some("due")).unwrap()["offset"], "-P7D");
        assert_eq!(reminder("-pt30m", Some("due")).unwrap()["offset"], "-PT30M");
        assert_eq!(reminder("Due", None).unwrap()["offset"], "PT0M");
        assert_eq!(
            reminder("2026-11-05T14:00", None).unwrap(),
            serde_json::json!({"id": "rem_1", "type": "absolute", "absoluteTime": "2026-11-05T14:00"})
        );
        assert_eq!(
            super::tasknote_reminder_from_spec("-15m", "rem_2", Some("due"), Some(" Leave now "))
                .unwrap()["description"],
            "Leave now"
        );

        assert!(reminder("-15m", None)
            .unwrap_err()
            .contains("no due or scheduled"));
        assert!(reminder("-15 parsecs", Some("due"))
            .unwrap_err()
            .contains("invalid reminder offset"));
        assert!(reminder("whenever", Some("due"))
            .unwrap_err()
            .contains("invalid reminder"));
    }

    use serde_json::json;

    use crate::config::{
        TaskNotesConfig, TaskNotesDateDefault, TaskNotesDefaultReminderConfig,
        TaskNotesDefaultReminderType, TaskNotesFieldMapping, TaskNotesIdentificationMethod,
        TaskNotesRecurrenceDefault, TaskNotesReminderAnchor, TaskNotesReminderDirection,
        TaskNotesReminderUnit, TaskNotesUserFieldConfig, TaskNotesUserFieldType,
    };

    use super::*;

    #[test]
    fn extracts_tag_identified_tasknotes_with_mapped_fields() {
        let config = TaskNotesConfig {
            field_mapping: TaskNotesFieldMapping {
                due: "deadline".to_string(),
                ..TaskNotesFieldMapping::default()
            },
            user_fields: vec![TaskNotesUserFieldConfig {
                id: "effort".to_string(),
                display_name: "Effort".to_string(),
                key: "effort".to_string(),
                field_type: TaskNotesUserFieldType::Number,
            }],
            ..TaskNotesConfig::default()
        };

        let properties = json!({
            "title": "Write docs",
            "status": "in-progress",
            "priority": "high",
            "deadline": "2026-04-10",
            "tags": ["task", "docs"],
            "contexts": ["@desk"],
            "projects": ["[[Website]]"],
            "blockedBy": [{"uid": "[[Prep]]", "reltype": "FINISHTOSTART"}],
            "reminders": [{"id": "r1", "type": "relative"}],
            "timeEntries": [{"startTime": "2026-04-01T10:00:00Z"}],
            "effort": 3,
        });

        let indexed = extract_tasknote(
            "TaskNotes/Tasks/Write docs.md",
            "Write docs",
            &properties,
            &config,
        )
        .expect("tasknote should be indexed");

        assert_eq!(indexed.title, "Write docs");
        assert_eq!(indexed.status, "in-progress");
        assert_eq!(indexed.priority, "high");
        assert_eq!(indexed.due.as_deref(), Some("2026-04-10"));
        assert_eq!(indexed.contexts, vec!["@desk".to_string()]);
        assert_eq!(indexed.projects, vec!["[[Website]]".to_string()]);
        assert_eq!(indexed.blocked_by.len(), 1);
        assert_eq!(indexed.reminders.len(), 1);
        assert_eq!(indexed.time_entries.len(), 1);
        assert_eq!(indexed.custom_fields.get("effort"), Some(&json!(3.0)));
    }

    #[test]
    fn supports_property_identification_with_status_priority_fallback() {
        let config = TaskNotesConfig {
            identification_method: TaskNotesIdentificationMethod::Property,
            ..TaskNotesConfig::default()
        };

        let fallback = json!({
            "title": "Fallback task",
            "status": "open",
            "priority": "normal"
        });
        assert!(extract_tasknote(
            "TaskNotes/Tasks/Fallback.md",
            "Fallback",
            &fallback,
            &config
        )
        .is_some());

        let explicit_config = TaskNotesConfig {
            task_property_name: Some("isTask".to_string()),
            task_property_value: Some("yes".to_string()),
            ..config.clone()
        };
        let explicit = json!({
            "title": "Explicit task",
            "status": "open",
            "priority": "normal",
            "isTask": "yes"
        });
        assert!(extract_tasknote(
            "TaskNotes/Tasks/Explicit.md",
            "Explicit",
            &explicit,
            &explicit_config
        )
        .is_some());

        let not_a_task = json!({
            "title": "Project note",
            "status": "open",
            "priority": "normal",
            "isTask": "no"
        });
        assert!(extract_tasknote(
            "Projects/Project.md",
            "Project",
            &not_a_task,
            &explicit_config
        )
        .is_none());
    }

    #[test]
    fn excludes_configured_folders_and_computes_archived_tag() {
        let config = TaskNotesConfig {
            excluded_folders: vec!["TaskNotes/Archive".to_string()],
            ..TaskNotesConfig::default()
        };

        let archived = json!({
            "title": "Archived task",
            "status": true,
            "priority": "low",
            "tags": ["task", "archived"]
        });

        assert!(extract_tasknote(
            "TaskNotes/Archive/Archived task.md",
            "Archived task",
            &archived,
            &config
        )
        .is_none());

        let indexed = extract_tasknote(
            "TaskNotes/Tasks/Archived task.md",
            "Archived task",
            &archived,
            &config,
        )
        .expect("task outside excluded folders should index");

        assert_eq!(indexed.status, "done");
        assert!(indexed.archived);
    }

    #[test]
    fn maps_status_values_into_unified_task_categories() {
        let config = TaskNotesConfig::default();

        assert_eq!(tasknotes_status_state(&config, "done").status_type, "DONE");
        assert_eq!(
            tasknotes_status_state(&config, "in-progress").status_type,
            "IN_PROGRESS"
        );
        assert_eq!(tasknotes_status_state(&config, "open").status_type, "TODO");
    }

    #[test]
    fn parses_natural_language_task_with_tags_contexts_dates_and_priority() {
        let config = TaskNotesConfig::default();

        let parsed = parse_tasknote_natural_language(
            "Buy groceries tomorrow at 3pm @home #errands high priority",
            &config,
            parse_date_like_string("2026-04-04").expect("reference date should parse"),
        );

        assert_eq!(parsed.title, "Buy groceries");
        assert_eq!(parsed.priority.as_deref(), Some("high"));
        assert_eq!(parsed.due.as_deref(), Some("2026-04-05T15:00:00"));
        assert_eq!(parsed.contexts, vec!["@home".to_string()]);
        assert_eq!(parsed.tags, vec!["errands".to_string()]);
    }

    #[test]
    fn parses_natural_language_projects_estimates_and_recurrence() {
        let config = TaskNotesConfig::default();

        let parsed = parse_tasknote_natural_language(
            "Water plants every monday +[[Projects/Home Ops]] ~30m",
            &config,
            parse_date_like_string("2026-04-04").expect("reference date should parse"),
        );

        assert_eq!(parsed.title, "Water plants");
        assert_eq!(parsed.projects, vec!["[[Projects/Home Ops]]".to_string()]);
        assert_eq!(parsed.time_estimate, Some(30));
        assert_eq!(
            parsed.recurrence.as_deref(),
            Some("FREQ=WEEKLY;INTERVAL=1;BYDAY=MO")
        );
    }

    #[test]
    fn honors_nlp_default_to_scheduled_for_ambiguous_dates() {
        let config = TaskNotesConfig {
            nlp_default_to_scheduled: true,
            ..TaskNotesConfig::default()
        };

        let parsed = parse_tasknote_natural_language(
            "Plan sprint next monday",
            &config,
            parse_date_like_string("2026-04-04").expect("reference date should parse"),
        );

        assert_eq!(parsed.title, "Plan sprint");
        assert_eq!(parsed.due, None);
        assert_eq!(parsed.scheduled.as_deref(), Some("2026-04-06"));
    }

    #[test]
    fn parses_german_natural_language_dates_and_priority_keywords() {
        let config = TaskNotesConfig {
            nlp_language: "de".to_string(),
            ..TaskNotesConfig::default()
        };

        let parsed = parse_tasknote_natural_language(
            "Bericht morgen @arbeit #wichtig dringend",
            &config,
            parse_date_like_string("2026-04-04").expect("reference date should parse"),
        );

        assert_eq!(parsed.title, "Bericht");
        assert_eq!(parsed.priority.as_deref(), Some("high"));
        assert_eq!(parsed.due.as_deref(), Some("2026-04-05"));
        assert_eq!(parsed.contexts, vec!["@arbeit".to_string()]);
        assert_eq!(parsed.tags, vec!["wichtig".to_string()]);
    }

    #[test]
    fn parses_times_after_dates_without_at() {
        let config = TaskNotesConfig::default();
        let reference = parse_date_like_string("2026-04-04").expect("reference date should parse");
        let due = |text: &str| {
            let parsed = parse_tasknote_natural_language(text, &config, reference);
            (parsed.title, parsed.due)
        };

        for (text, expected) in [
            ("Call Anna tomorrow 10:00", "2026-04-05T10:00:00"),
            ("Call Anna tomorrow 3pm", "2026-04-05T15:00:00"),
            ("Call Anna tomorrow 9:30 am", "2026-04-05T09:30:00"),
            ("Call Anna 2026-04-10 18:15", "2026-04-10T18:15:00"),
            ("Call Anna tomorrow at 7", "2026-04-05T07:00:00"),
        ] {
            assert_eq!(
                due(text),
                ("Call Anna".to_string(), Some(expected.to_string())),
                "{text}"
            );
        }
        // A bare number is a count, not a time.
        assert_eq!(
            due("Buy tomorrow 3 apples"),
            ("Buy 3 apples".to_string(), Some("2026-04-05".to_string()))
        );
        // A date phrase inside a longer word is not a date.
        assert_eq!(due("Plan mondays").1, None);
    }

    #[test]
    fn date_phrases_leave_clean_titles_and_bare_times_schedule_their_next_occurrence() {
        let config = TaskNotesConfig::default();
        // 2026-04-04 10:30 on the vault's wall clock.
        let reference = parse_date_like_string("2026-04-04").expect("reference date should parse")
            + (10 * 60 + 30) * 60_000;
        let parse = |text: &str| {
            let parsed = parse_tasknote_natural_language(text, &config, reference);
            (parsed.title, parsed.due)
        };
        for (text, title, due) in [
            (
                "cancel audible on 2027-01-12",
                "cancel audible",
                "2027-01-12",
            ),
            (
                "cancel audible (end of promo 2027-01-12)",
                "cancel audible (end of promo)",
                "2027-01-12",
            ),
            ("pay rent by friday", "pay rent", "2026-04-10"),
            (
                "dentist on 2026-04-20 at 9:30",
                "dentist",
                "2026-04-20T09:30:00",
            ),
            (
                "call (re: invoice) tomorrow",
                "call (re: invoice)",
                "2026-04-05",
            ),
            (
                "take a look at Termix at 14:00",
                "take a look at Termix",
                "2026-04-04T14:00:00",
            ),
            (
                "take a look at Termix 14:00",
                "take a look at Termix",
                "2026-04-04T14:00:00",
            ),
            // Already past at 10:30, so tomorrow.
            ("standup 9am", "standup", "2026-04-05T09:00:00"),
            ("due by monday ship it", "ship it", "2026-04-06"),
            (
                "test reminder in 5 minutes",
                "test reminder",
                "2026-04-04T10:35:00",
            ),
            ("call back in 2h", "call back", "2026-04-04T12:30:00"),
            ("stretch in 1h30m", "stretch", "2026-04-04T12:00:00"),
            (
                "night shift in 14 hours",
                "night shift",
                "2026-04-05T00:30:00",
            ),
        ] {
            assert_eq!(
                parse(text),
                (title.to_string(), Some(due.to_string())),
                "{text}"
            );
        }
        // Counts and balanced brackets are not dates or debris.
        assert_eq!(
            parse("look at 3 options"),
            ("look at 3 options".to_string(), None)
        );
        assert_eq!(
            parse("fix login (urgent)"),
            ("fix login (urgent)".to_string(), None)
        );
        // Without `in`, a duration stays a time estimate, as in TaskNotes.
        let estimate = parse_tasknote_natural_language("stretch 5 minutes", &config, reference);
        assert_eq!(
            (estimate.title.as_str(), estimate.time_estimate),
            ("stretch", Some(5))
        );
        assert_eq!(estimate.due, None);
    }

    #[test]
    fn parses_german_clock_times() {
        let config = TaskNotesConfig {
            nlp_language: "de".to_string(),
            ..TaskNotesConfig::default()
        };
        let reference = parse_date_like_string("2026-04-04").expect("reference date should parse");

        for text in ["Anna anrufen morgen um 12 Uhr", "Anna anrufen morgen 12:00"] {
            let parsed = parse_tasknote_natural_language(text, &config, reference);
            assert_eq!(parsed.title, "Anna anrufen", "{text}");
            assert_eq!(parsed.due.as_deref(), Some("2026-04-05T12:00:00"), "{text}");
        }
    }

    #[test]
    fn parses_french_and_spanish_natural_language_dates() {
        let reference_ms =
            parse_date_like_string("2026-04-04").expect("reference date should parse");

        let french = TaskNotesConfig {
            nlp_language: "fr".to_string(),
            ..TaskNotesConfig::default()
        };
        let french_parsed =
            parse_tasknote_natural_language("Planifier revue demain", &french, reference_ms);
        assert_eq!(french_parsed.title, "Planifier revue");
        assert_eq!(french_parsed.due.as_deref(), Some("2026-04-05"));

        let spanish = TaskNotesConfig {
            nlp_language: "es".to_string(),
            ..TaskNotesConfig::default()
        };
        let spanish_parsed = parse_tasknote_natural_language(
            "Planificar entrega proximo lunes",
            &spanish,
            reference_ms,
        );
        assert_eq!(spanish_parsed.title, "Planificar entrega");
        assert_eq!(spanish_parsed.due.as_deref(), Some("2026-04-06"));
    }

    #[test]
    fn tasknotes_creation_defaults_expand_dates_and_recurrence() {
        let reference_ms =
            parse_date_like_string("2026-04-04").expect("reference date should parse");

        assert_eq!(
            tasknotes_default_date_value(TaskNotesDateDefault::Today, reference_ms).as_deref(),
            Some("2026-04-04")
        );
        assert_eq!(
            tasknotes_default_date_value(TaskNotesDateDefault::NextWeek, reference_ms).as_deref(),
            Some("2026-04-11")
        );
        assert_eq!(
            tasknotes_default_recurrence_rule(TaskNotesRecurrenceDefault::Monthly).as_deref(),
            Some("FREQ=MONTHLY;INTERVAL=1")
        );
    }

    #[test]
    fn converts_default_reminders_into_task_reminder_objects() {
        let reminders = tasknotes_default_reminder_values(&[
            TaskNotesDefaultReminderConfig {
                id: "rem-relative".to_string(),
                reminder_type: TaskNotesDefaultReminderType::Relative,
                related_to: Some(TaskNotesReminderAnchor::Due),
                offset: Some(15),
                unit: Some(TaskNotesReminderUnit::Minutes),
                direction: Some(TaskNotesReminderDirection::Before),
                absolute_time: None,
                absolute_date: None,
                description: Some("Before due".to_string()),
            },
            TaskNotesDefaultReminderConfig {
                id: "rem-absolute".to_string(),
                reminder_type: TaskNotesDefaultReminderType::Absolute,
                related_to: None,
                offset: None,
                unit: None,
                direction: None,
                absolute_time: Some("09:00".to_string()),
                absolute_date: Some("2026-04-10".to_string()),
                description: Some("Morning review".to_string()),
            },
        ]);

        assert_eq!(reminders.len(), 2);
        assert_eq!(reminders[0]["type"], "relative");
        assert_eq!(reminders[0]["relatedTo"], "due");
        assert_eq!(reminders[0]["offset"], "-PT15M");
        assert_eq!(reminders[1]["type"], "absolute");
        assert_eq!(reminders[1]["absoluteTime"], "2026-04-10T09:00:00");
    }

    #[test]
    fn parses_time_entries_and_reports_active_sessions() {
        let now_ms = parse_date_like_string("2026-04-04T12:00:00Z").expect("now should parse");
        let entries = vec![
            json!({
                "startTime": "2026-04-04T09:00:00Z",
                "endTime": "2026-04-04T10:15:00Z",
                "description": "Deep work"
            }),
            json!({
                "startTime": "2026-04-04T11:30:00Z",
                "description": "Follow-up"
            }),
        ];

        let parsed = parse_tasknote_time_entries(&entries, now_ms);

        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].duration_minutes, 75);
        assert_eq!(parsed[1].duration_minutes, 30);
        assert!(parsed[1].is_active);
        assert_eq!(tasknotes_total_time_minutes(&entries, now_ms), 105);
        assert_eq!(
            active_tasknote_time_entry(&entries, now_ms)
                .as_ref()
                .and_then(|entry| entry.description.as_deref()),
            Some("Follow-up")
        );
    }

    #[test]
    fn resolves_relative_and_absolute_reminders() {
        let task = IndexedTaskNote {
            title: "Write docs".to_string(),
            status: "in-progress".to_string(),
            priority: "high".to_string(),
            due: Some("2026-04-10T09:00:00Z".to_string()),
            scheduled: Some("2026-04-08".to_string()),
            completed_date: None,
            date_created: None,
            date_modified: None,
            archived: false,
            tags: vec!["task".to_string()],
            contexts: Vec::new(),
            projects: Vec::new(),
            time_estimate: Some(90.0),
            recurrence: None,
            recurrence_anchor: None,
            complete_instances: Vec::new(),
            skipped_instances: Vec::new(),
            blocked_by: Vec::new(),
            reminders: Vec::new(),
            time_entries: Vec::new(),
            custom_fields: Map::new(),
        };
        let reminders = parse_tasknote_reminders(&[
            json!({
                "id": "rel-1",
                "type": "relative",
                "relatedTo": "due",
                "offset": "-PT15M",
                "description": "Before due"
            }),
            json!({
                "id": "abs-1",
                "type": "absolute",
                "absoluteTime": "2026-04-09T18:30:00Z"
            }),
        ]);

        assert_eq!(reminders.len(), 2);
        assert_eq!(parse_iso8601_duration_ms("-PT15M"), Some(-900_000));
        assert_eq!(
            tasknotes_reminder_notify_at(&task, &reminders[0])
                .map(format_day_ms)
                .as_deref(),
            Some("2026-04-10")
        );
        assert_eq!(
            tasknotes_reminder_notify_at(&task, &reminders[1]),
            parse_date_like_string("2026-04-09T18:30:00Z")
        );
    }
}
