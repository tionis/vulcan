//! Task reminders for agents, posted to the hub (`docs/specs/agent-hub.md`
//! §11, Reminders).
//!
//! A task whose `[hub.reminders] field` (default `owner`) names an agent,
//! through `recipients` or as a hub address itself, has its due reminders
//! posted as hub threads to that address, so they reach the agent's inbox
//! and wake it like any post. [`deliver_hub_reminders`] runs in the daemon:
//! it reads the current reminder plan, so a task completed, cancelled or
//! rescheduled before its reminder is posted is not posted, and posts what
//! is due within the catch-up window. Each occurrence is posted with the
//! idempotency key `reminder:<occurrence id>`, so repeated passes, restarts
//! and other devices on the same stream post it once without a ledger.

use super::{Address, Hub, HubCaller, HubError, PostRequest, Priority};
use crate::tasks::{build_task_reminders_report_with_guard, TaskReminderItem};
use serde_json::Value;
use vulcan_core::expression::functions::{parse_date_like_string, parse_duration_string};
use vulcan_core::{HubPermissionConfig, HubRemindersConfig, VaultPaths};

/// The grant key and name reminders are posted under, the same on every
/// device so that the idempotency keys of two devices meet.
pub const REMINDER_SENDER: &str = "reminders";

/// What one pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HubReminderReport {
    /// Occurrences posted now.
    pub posted: Vec<String>,
    /// Occurrences already posted earlier (by this or another device).
    pub already: usize,
    /// Set when the hub's rate limit stopped the pass; the rest follow.
    pub rate_limited: bool,
}

/// The caller reminders post as: an agent-like sender that may post to
/// every topic and address, under the hub's rate limits.
#[must_use]
pub fn reminder_caller() -> HubCaller {
    HubCaller {
        grant_key: REMINDER_SENDER.to_string(),
        grant_name: REMINDER_SENDER.to_string(),
        session: None,
        human: None,
        access: vulcan_core::HubGrant::from_config(&HubPermissionConfig::post_all()),
        read_paths: None,
        read_profiles: Vec::new(),
        read_hooked: false,
    }
}

/// Where a task's reminders go, if they are the hub's.
#[must_use]
pub fn reminder_recipient(config: &HubRemindersConfig, properties: &Value) -> Option<Address> {
    let value = field_text(properties.get(config.field.trim())?)?;
    if let Some(address) = config.recipients.get(&value) {
        return address.parse().ok();
    }
    // A value that is an address needs no entry; people's names do not
    // count, they have their own reminders.
    let address: Address = value.parse().ok()?;
    (!matches!(address, Address::Human(_))).then_some(address)
}

/// Posts the due reminders of tasks for agents in the vault at `paths`.
pub fn deliver_hub_reminders(
    paths: &VaultPaths,
    hub: &Hub,
    config: &HubRemindersConfig,
    now: jiff::Timestamp,
) -> Result<HubReminderReport, HubError> {
    let mut report = HubReminderReport::default();
    if !config.enabled {
        return Ok(report);
    }
    let catch_up_ms = parse_duration_string(config.catch_up_window.trim())
        .filter(|window| *window >= 0)
        .ok_or_else(|| {
            HubError::Config(format!(
                "hub.reminders.catch_up_window is not a duration: {}",
                config.catch_up_window
            ))
        })?;
    let now_ms = now.as_millisecond();
    let plan = build_task_reminders_report_with_guard(paths, "1m", None)
        .map_err(|error| HubError::Internal(error.to_string()))?;
    let caller = reminder_caller();
    for item in plan.reminders {
        let Some(notify_ms) = parse_date_like_string(&item.notify_at) else {
            continue;
        };
        // Not yet due, missed beyond the window, or already due when the
        // task was made (a default reminder on a task for today).
        if notify_ms > now_ms
            || now_ms - notify_ms > catch_up_ms
            || item.created_ms.is_some_and(|created| notify_ms < created)
        {
            continue;
        }
        let Some(to) = reminder_recipient(config, &item.properties) else {
            continue;
        };
        match hub.post(&caller, &reminder_post(&item, to), now) {
            Ok(outcome) if outcome.replayed => report.already += 1,
            Ok(_) => report.posted.push(item.occurrence_id),
            // The same occurrence posted when the task read differently.
            Err(HubError::Conflict(_)) => report.already += 1,
            Err(HubError::RateLimited { .. }) => {
                report.rate_limited = true;
                break;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(report)
}

fn reminder_post(item: &TaskReminderItem, to: Address) -> PostRequest {
    let description = item
        .description
        .as_deref()
        .filter(|text| !text.is_empty())
        .map_or_else(String::new, |text| format!("\n\n{text}"));
    let body = format!(
        "⏰ Reminder: {}\n\nTask: `{}`\nDue at {}.{description}",
        item.title, item.task, item.notify_at
    );
    PostRequest {
        to: Some(to),
        title: Some(format!("Reminder: {}", item.title)),
        body,
        priority: match item.priority.as_str() {
            "high" | "urgent" => Priority::High,
            _ => Priority::Normal,
        },
        refs: vec![format!("task:{}", item.task)],
        idempotency_key: Some(format!("reminder:{}", item.occurrence_id)),
        ..PostRequest::default()
    }
}

/// A property value as text: a string, the first string of a list, a
/// wiki link's target.
fn field_text(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.trim(),
        Value::Array(values) => return values.iter().find_map(field_text),
        _ => return None,
    };
    let text = text
        .strip_prefix("[[")
        .and_then(|inner| inner.strip_suffix("]]"))
        .map_or(text, |inner| inner.split('|').next().unwrap_or(inner))
        .trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> HubRemindersConfig {
        HubRemindersConfig {
            enabled: true,
            recipients: [("agent".to_string(), "@dispatcher".to_string())].into(),
            ..HubRemindersConfig::default()
        }
    }

    #[test]
    fn the_owner_field_maps_to_an_address() {
        let config = config();
        let to =
            |properties: Value| reminder_recipient(&config, &properties).map(|a| a.to_string());
        assert_eq!(
            to(json!({"owner": "agent"})).as_deref(),
            Some("@dispatcher")
        );
        assert_eq!(
            to(json!({"owner": ["agent"]})).as_deref(),
            Some("@dispatcher")
        );
        assert_eq!(to(json!({"owner": "@ops"})).as_deref(), Some("@ops"));
        assert_eq!(
            to(json!({"owner": "session:hub/sprite"})).as_deref(),
            Some("session:hub/sprite")
        );
        // People and unmapped values are not the hub's.
        assert_eq!(to(json!({"owner": "eric"})), None);
        assert_eq!(to(json!({"owner": "human:eric"})), None);
        assert_eq!(to(json!({"owner": "external"})), None);
        assert_eq!(to(json!({"assignee": "agent"})), None);
        assert_eq!(
            to(json!({"owner": "[[agent]]"})).as_deref(),
            Some("@dispatcher")
        );
    }
}
