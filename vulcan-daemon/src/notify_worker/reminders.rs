//! The `reminder` producer (design §4, §8 step 2): task, calendar and
//! birthday reminders for the people who route `reminder`, with Done,
//! Snooze and Later as buttons, and what a press on them does.
//!
//! Task reminders are produced on the vault's `[notifications] sender`;
//! calendar and birthday reminders on the device that owns their route, as
//! the chat bot does. Route reminders name their recipients by person
//! (`[integrations.routes.*.reminders] recipients`). Each person's ledger
//! lives in the outbox; the planning and the actions are the chat bot's.

use super::{enqueue_for_person, is_sender, log_failure, vault_link, LocalOwner};
use crate::registry::{DaemonConfig, WikiRegistration};
use crate::worker_gate::HostedWorkerGate;
use vulcan_app::chat::reminders::{
    add_source_reminders, plan_chat_reminders, plan_without_tasks, reminder_steps,
    run_reminder_action, run_reminder_snooze_text, PlannedReminder, ReminderPlan, ReminderStep,
    DONE_ACTION, LATER_ACTION,
};
use vulcan_app::chat::state::{ReminderLedgerEntry, ReminderState};
use vulcan_app::chat::ChatVault;
use vulcan_app::execution::MutationGate;
use vulcan_app::notify::outbox::Outbox;
use vulcan_app::notify::{
    ActionTarget, Notification, NotificationAction, NotificationKind, NotificationLevel,
};
use vulcan_app::tasks::ReminderSettings;
use vulcan_core::{
    load_vault_config, resolve_device_permission_profile, ProfilePermissionGuard, VaultPaths,
};

/// The key a reminder occurrence's records settle with.
#[must_use]
pub fn reminder_key(vault: &str, occurrence: &str) -> String {
    format!("reminder:{vault}:{occurrence}")
}

/// Runs `work` against `registration` with the device's registration
/// profile (as validation and digests do) and, for writes, the daemon's
/// per-vault mutation permit.
pub(super) fn with_device_vault<T>(
    registration: &WikiRegistration,
    gate: Option<&HostedWorkerGate>,
    now: i64,
    work: impl FnOnce(&ChatVault<'_>) -> Result<T, vulcan_app::AppError>,
) -> Result<T, String> {
    let paths = VaultPaths::new(&registration.path);
    let selection =
        resolve_device_permission_profile(&paths, registration.permissions_profile.as_deref())
            .map_err(|error| error.to_string())?;
    let profile = selection.name.clone();
    let guard = ProfilePermissionGuard::new(&paths, selection);
    let today = ReminderSettings::from_config(&load_vault_config(&paths).config.tasks.reminders)
        .map_err(|error| error.to_string())?
        .timezone
        .date_at(now);
    let vault_gate = gate.map(|gate| gate.for_file_writes(registration));
    let gate: &dyn MutationGate = match vault_gate.as_ref() {
        Some(gate) => gate,
        None => &vulcan_app::execution::Ungated,
    };
    work(&ChatVault {
        paths: &paths,
        guard: &guard,
        profile: &profile,
        gate,
        today,
    })
    .map_err(|error| error.to_string())
}

/// Plans each vault's reminders for the people who route `reminder` and
/// sends, expires and settles them against their ledgers.
pub fn produce_reminders(outbox: &mut Outbox, config: &DaemonConfig, now: i64, local: &LocalOwner) {
    for registration in &config.vaults {
        let notifications = load_vault_config(&VaultPaths::new(&registration.path))
            .config
            .notifications;
        let people = notifications
            .people
            .iter()
            .filter(|(_, person)| {
                person
                    .channels_for(NotificationKind::Reminder)
                    .next()
                    .is_some()
            })
            .collect::<Vec<_>>();
        if people.is_empty() {
            continue;
        }
        let vault = registration.id.as_str();
        let sender = is_sender(&notifications, local);
        let link = vault_link(config, vault);
        for (name, person) in people {
            let planned = with_device_vault(registration, None, now, |chat| {
                let mut plan = if sender {
                    plan_chat_reminders(chat)?
                } else {
                    plan_without_tasks(chat)?
                };
                add_source_reminders(&mut plan, chat, &[name.as_str()], now)?;
                Ok(plan)
            });
            let plan = match planned {
                Ok(plan) => plan,
                Err(error) => {
                    log_failure("reminder", &format!("{vault}: {error}"));
                    continue;
                }
            };
            let ledger = match outbox.reminder_entries(name, vault) {
                Ok(ledger) => ledger,
                Err(error) => {
                    log_failure("reminder", &error.to_string());
                    continue;
                }
            };
            let plan = if sender {
                plan
            } else {
                // Task reminders belong to the sender: their entries here
                // are left alone rather than resolved.
                keep_task_entries(plan, &ledger)
            };
            for step in reminder_steps(&plan, &ledger, now) {
                if let Err(error) = perform(outbox, vault, name, person, &step, link.as_ref(), now)
                {
                    log_failure("reminder", &error);
                }
            }
        }
    }
}

/// `plan` with every open task entry of the ledger planned as it is, so
/// that a device which only owns sources never resolves task reminders.
fn keep_task_entries(mut plan: ReminderPlan, ledger: &[ReminderLedgerEntry]) -> ReminderPlan {
    for entry in ledger.iter().filter(|entry| {
        !entry
            .occurrence_id
            .starts_with(vulcan_app::chat::reminders::SOURCE_REMINDER_PREFIX)
    }) {
        plan.reminders.push(PlannedReminder::recorded(entry));
    }
    plan
}

fn perform(
    outbox: &mut Outbox,
    vault: &str,
    person_name: &str,
    person: &vulcan_app::notify::NotificationPersonConfig,
    step: &ReminderStep,
    link: Option<&String>,
    now: i64,
) -> Result<(), String> {
    let entry = |reminder: &PlannedReminder, text: String, state| ReminderLedgerEntry {
        chat_id: 0,
        vault: vault.to_string(),
        occurrence_id: reminder.occurrence_id.clone(),
        task_key: reminder.task_key.clone(),
        task: reminder.task.clone(),
        path: reminder.path.clone(),
        text,
        notify_ms: reminder.notify_ms,
        state,
        message_id: None,
        updated_ms: now,
        actions: Vec::new(),
    };
    match step {
        ReminderStep::Expire { reminder } => outbox
            .put_reminder(
                person_name,
                &entry(reminder, reminder.message(true), ReminderState::Expired),
                None,
            )
            .map_err(|error| error.to_string()),
        ReminderStep::Send { reminder, late } => {
            let text = reminder.message(*late);
            let record = reminder_record(vault, person_name, reminder, &text, link);
            let id = record.id.clone();
            enqueue_for_person(outbox, person, &record, now)?;
            outbox
                .put_reminder(
                    person_name,
                    &entry(reminder, text, ReminderState::Open),
                    Some(&id),
                )
                .map_err(|error| error.to_string())
        }
        ReminderStep::Resolve { entry, .. } => {
            outbox
                .settle(&reminder_key(vault, &entry.occurrence_id), now)
                .map_err(|error| error.to_string())?;
            let mut resolved = entry.clone();
            resolved.state = ReminderState::Resolved;
            resolved.updated_ms = now;
            outbox
                .put_reminder(person_name, &resolved, None)
                .map_err(|error| error.to_string())
        }
    }
}

/// The record of one reminder: its first line (without the icon) as the
/// subject, the rest (where, when) as the body, its buttons as actions.
fn reminder_record(
    vault: &str,
    person: &str,
    reminder: &PlannedReminder,
    text: &str,
    link: Option<&String>,
) -> Notification {
    let mut lines = text.lines();
    let subject = lines
        .next()
        .unwrap_or_default()
        .trim_start_matches(|ch: char| !ch.is_alphanumeric())
        .to_string();
    let body = lines
        .map(|line| format!("{line}  "))
        .collect::<Vec<_>>()
        .join("\n");
    let key = reminder_key(vault, &reminder.occurrence_id);
    let actions = reminder
        .actions
        .iter()
        .map(|action| match action.as_str() {
            DONE_ACTION => NotificationAction::Done,
            LATER_ACTION => NotificationAction::Later,
            option => NotificationAction::Snooze {
                option: option.to_string(),
            },
        })
        .collect();
    Notification::new(
        NotificationKind::Reminder,
        NotificationLevel::Notify,
        person,
        vault,
        key.clone(),
        &subject,
        body.trim_end().to_string(),
    )
    .linking(link.cloned())
    .settling(key)
    .acting(
        ActionTarget::Reminder {
            occurrence: reminder.occurrence_id.clone(),
        },
        actions,
    )
}

/// Runs a reminder button on occurrence `occurrence` of `registration`:
/// Done completes the task, Snooze moves it, Later snoozes it to the typed
/// time. The outcome is the chat bot's wording.
pub(super) fn run_reminder_press(
    registration: &WikiRegistration,
    gate: Option<&HostedWorkerGate>,
    occurrence: &str,
    action: &NotificationAction,
    reply_text: Option<&str>,
    now: i64,
) -> Result<String, String> {
    with_device_vault(registration, gate, now, |chat| match action {
        NotificationAction::Done => run_reminder_action(chat, occurrence, DONE_ACTION, now),
        NotificationAction::Snooze { option } => run_reminder_action(chat, occurrence, option, now),
        NotificationAction::Later => {
            let text = reply_text.unwrap_or_default();
            run_reminder_snooze_text(chat, occurrence, text, now)?.ok_or_else(|| {
                vulcan_app::AppError::operation(format!(
                    "`{text}` is not a time; nothing was snoozed."
                ))
            })
        }
        other => Err(vulcan_app::AppError::operation(format!(
            "{} does not apply to a reminder.",
            other.label()
        ))),
    })
}
