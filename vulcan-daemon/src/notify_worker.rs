//! The daemon side of the notification pipeline
//! (`docs/design/notifications.md`, slice 1): the producers `sync`, `route`,
//! `validation` and `digest` write records to this device's outbox, and the
//! worker sends what is due through the email channel.
//!
//! Sync notices and route results reach the outbox through the alert
//! ledger, as its `notify` sink, so they keep the ledger's durability and
//! deduplication; they go there beside the ledger's other sinks until
//! migration ends (§3.2, §8). Validation problems and digests are produced
//! here, on the vault's `[notifications] sender` only.
//!
//! Only a device with `[notifications.email]` runs any of it, in the
//! `worker.alert-delivery` service beside the ledger; a device without a
//! channel keeps its desktop or Termux notice.

use crate::alert_delivery::RouteRunEvent;
use crate::alerts::{SyncAlert, SyncAlertReason, SYNC_RECOVERED, SYNC_REMINDER};
use crate::registry::{DaemonConfig, WikiRegistration, WikiRegistry};
use crate::shutdown::ShutdownSignal;
use std::path::Path;
use std::time::{Duration, Instant};
use vulcan_app::notify::email::EmailChannel;
use vulcan_app::notify::outbox::Outbox;
use vulcan_app::notify::{
    plan_deliveries, DeliveryError, Notification, NotificationKind, NotificationLevel,
    NotificationsConfig, NotifyChannel, Rendered,
};
use vulcan_core::{
    load_vault_config, resolve_device_permission_profile, PermissionGuard, ProfilePermissionGuard,
    VaultPaths,
};

/// How often the worker wakes to send what is due and check digests.
const TICK: Duration = Duration::from_secs(30);
/// How often validation runs (the chat bot's interval).
const VALIDATION_INTERVAL: Duration = Duration::from_mins(15);
const PRUNE_INTERVAL: Duration = Duration::from_hours(1);
/// Deliveries sent per tick at most.
const BATCH: usize = 50;

/// Whether this device runs the pipeline: it has a channel configured.
#[must_use]
pub fn notify_worker_needed(config: &DaemonConfig) -> bool {
    config.notifications.email.is_some()
}

/// The sending loop: produces validation alerts and digests where this
/// device is the vault's sender, sends due deliveries, and prunes the
/// outbox, until `stop`.
pub fn run_notify_worker(
    registry: &WikiRegistry,
    state_root: &Path,
    stop: &ShutdownSignal,
) -> Result<(), String> {
    let mut outbox = Outbox::open(state_root).map_err(|error| error.to_string())?;
    let mut next_validation = Instant::now();
    let mut next_prune = Instant::now();
    loop {
        if let Ok(config) = registry.poll() {
            let now = vulcan_core::current_utc_timestamp_ms();
            if Instant::now() >= next_validation {
                next_validation = Instant::now() + VALIDATION_INTERVAL;
                produce_validation(&mut outbox, &config, now, &is_local_owner);
            }
            produce_digests(&mut outbox, &config, now, &is_local_owner);
            deliver_due(&outbox, &config, now);
            if Instant::now() >= next_prune {
                next_prune = Instant::now() + PRUNE_INTERVAL;
                if let Err(error) = outbox.prune(now) {
                    log_failure("outbox", &error.to_string());
                }
            }
        }
        if stop.wait_timeout(TICK) {
            return Ok(());
        }
    }
}

/// Sends every due delivery through its channel and records the outcome.
pub fn deliver_due(outbox: &Outbox, config: &DaemonConfig, now: i64) -> usize {
    let due = match outbox.due(now, BATCH) {
        Ok(due) => due,
        Err(error) => {
            log_failure("outbox", &error.to_string());
            return 0;
        }
    };
    let channel = config.notifications.email.clone().map(EmailChannel::new);
    let mut sent = 0;
    for delivery in due {
        let record = &delivery.notification;
        let result = match (delivery.channel.as_str(), &channel) {
            ("email", Some(channel)) => person_email(config, &record.vault, &record.person)
                .ok_or_else(|| {
                    DeliveryError::Configuration(format!(
                        "person `{}` has no email address in vault `{}`",
                        record.person, record.vault
                    ))
                })
                .and_then(|recipient| {
                    channel.send(&Rendered {
                        notification: record,
                        detail: delivery.detail,
                        quiet: delivery.quiet,
                        recipient: &recipient,
                        follows_thread: delivery.follows_thread,
                        actions: &[],
                        fallback: delivery.fallback,
                    })
                }),
            (other, _) => Err(DeliveryError::Configuration(format!(
                "this device has no `{other}` channel configured"
            ))),
        };
        let outcome = match result {
            Ok(reference) => {
                sent += 1;
                outbox.mark_delivered(&record.id, &delivery.channel, Some(&reference.0), now)
            }
            Err(error) => outbox
                .mark_failed(&record.id, &delivery.channel, &error, now)
                .map(|attempts| {
                    if attempts == 1 || attempts.is_power_of_two() || !error.is_retryable() {
                        log_failure(&delivery.channel, &error.to_string());
                    }
                }),
        };
        if let Err(error) = outcome {
            log_failure("outbox", &error.to_string());
        }
    }
    sent
}

/// The address of `person` in the configuration of vault `vault`.
fn person_email(config: &DaemonConfig, vault: &str, person: &str) -> Option<String> {
    let registration = config
        .vaults
        .iter()
        .find(|registration| registration.id.as_str() == vault)?;
    load_vault_config(&VaultPaths::new(&registration.path))
        .config
        .notifications
        .people
        .get(person)?
        .email
        .clone()
}

/// Records `build(person)` for every person of `notifications` who routes
/// `kind`. A record no channel of this Vulcan takes is not kept.
fn enqueue_for_people(
    outbox: &mut Outbox,
    notifications: &NotificationsConfig,
    kind: NotificationKind,
    now: i64,
    build: impl Fn(&str) -> Notification,
) -> Result<(), String> {
    for (name, person) in &notifications.people {
        if person.channels_for(kind).next().is_none() {
            continue;
        }
        let record = build(name);
        let deliveries = plan_deliveries(&record, person, now);
        if deliveries.is_empty() {
            continue;
        }
        outbox
            .enqueue(&record, &deliveries, now)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// The web app's home of `vault`, when a named remote serves it over https.
#[must_use]
pub fn vault_link(config: &DaemonConfig, vault: &str) -> Option<String> {
    crate::telegram_bot::hub::AppLinks::for_vault(config, vault).vault_home(vault)
}

fn registration<'a>(config: &'a DaemonConfig, vault: &str) -> Option<&'a WikiRegistration> {
    config
        .vaults
        .iter()
        .find(|registration| registration.id.as_str() == vault)
}

/// The sync producer: one record per person who routes `sync`, in every
/// vault the notice names. A combined notice is one record per person (the
/// dedupe key is the notice's). A fixed notice settles the problem's
/// earlier records, so one not yet sent is never sent, and is itself a
/// silent record in the problem's thread.
pub(crate) fn produce_sync(
    state_root: &Path,
    registry: &WikiRegistry,
    alert: &SyncAlert,
) -> Result<(), &'static str> {
    let config = registry.load().map_err(|_| "registry_unavailable")?;
    let mut outbox = Outbox::open(state_root).map_err(|_| "outbox_unavailable")?;
    let now = vulcan_core::current_utc_timestamp_ms();
    let notice = alert
        .notice
        .notice_id
        .clone()
        .unwrap_or_else(|| alert.job_id.clone());
    let problem = notice
        .rsplit_once(':')
        .map_or(notice.as_str(), |(problem, _)| problem)
        .to_string();
    let problem_key = format!("sync:{problem}");
    let fixed = alert.event == SYNC_RECOVERED;
    if fixed {
        outbox
            .settle(&problem_key, now)
            .map_err(|_| "outbox_write")?;
    }
    let level = if fixed {
        NotificationLevel::Silent
    } else if matches!(
        alert.reason,
        Some(SyncAlertReason::BranchPaused | SyncAlertReason::SharedDeviceIdentity)
    ) && alert.event != SYNC_REMINDER
    {
        NotificationLevel::Alert
    } else {
        NotificationLevel::Notify
    };
    let (subject, body) = (alert.desktop_title(), alert.desktop_body());
    for wiki in alert.wikis() {
        let Some(registration) = registration(&config, wiki) else {
            continue;
        };
        let notifications = load_vault_config(&VaultPaths::new(&registration.path))
            .config
            .notifications;
        let link = vault_link(&config, wiki);
        enqueue_for_people(
            &mut outbox,
            &notifications,
            NotificationKind::Sync,
            now,
            |person| {
                let record = Notification::new(
                    NotificationKind::Sync,
                    level,
                    person,
                    wiki,
                    format!("sync:{notice}"),
                    &subject,
                    body.clone(),
                )
                .linking(link.clone())
                .threaded(problem_key.clone());
                if fixed {
                    record
                } else {
                    record.settling(problem_key.clone())
                }
            },
        )
        .map_err(|_| "outbox_write")?;
    }
    Ok(())
}

/// The route producer: a failed or interrupted run is a record for every
/// person who routes `route`, and so is a completed run with conflicts. A
/// clean run settles the route's earlier records, so a failure not yet sent
/// is dropped once the route works again.
pub(crate) fn produce_route(
    state_root: &Path,
    registry: &WikiRegistry,
    event: &RouteRunEvent,
) -> Result<(), &'static str> {
    let config = registry.load().map_err(|_| "registry_unavailable")?;
    let Some(registration) = registration(&config, &event.wiki_id) else {
        return Ok(());
    };
    let mut outbox = Outbox::open(state_root).map_err(|_| "outbox_unavailable")?;
    let now = vulcan_core::current_utc_timestamp_ms();
    let route_key = format!("route:{}:{}", event.wiki_id, event.route);
    let conflicts = event.counts.map_or(0, |counts| counts.conflicts);
    if event.outcome == "completed" && conflicts == 0 {
        outbox.settle(&route_key, now).map_err(|_| "outbox_write")?;
        return Ok(());
    }
    let notifications = load_vault_config(&VaultPaths::new(&registration.path))
        .config
        .notifications;
    let subject = if event.outcome == "completed" {
        format!("{} finished with {conflicts} conflicts", event.route)
    } else {
        format!("{} {}", event.route, event.outcome)
    };
    let body = event.body();
    let link = vault_link(&config, &event.wiki_id);
    enqueue_for_people(
        &mut outbox,
        &notifications,
        NotificationKind::Route,
        now,
        |person| {
            Notification::new(
                NotificationKind::Route,
                NotificationLevel::Notify,
                person,
                &event.wiki_id,
                format!("route:{}", event.operation_id),
                &subject,
                body.clone(),
            )
            .linking(link.clone())
            .settling(route_key.clone())
        },
    )
    .map_err(|_| "outbox_write")
}

/// Whether this process is the device or runner `owner` names.
pub type LocalOwner = dyn Fn(&str) -> bool;

fn is_local_owner(owner: &str) -> bool {
    vulcan_app::integrations::is_local_owner(owner)
}

/// Whether this device is the sender of a vault with these settings.
fn is_sender(notifications: &NotificationsConfig, local: &LocalOwner) -> bool {
    notifications.sender.as_deref().is_some_and(local)
}

/// The device's guard for `registration`: its registration profile, as the
/// alert ledger and the daemon's other vault work use.
fn device_guard(
    paths: &VaultPaths,
    registration: &WikiRegistration,
) -> Option<ProfilePermissionGuard> {
    resolve_device_permission_profile(paths, registration.permissions_profile.as_deref())
        .ok()
        .map(|selection| ProfilePermissionGuard::new(paths, selection))
}

/// The validation producer: for each vault this device sends for, the mdbase
/// problems not yet told are one record per person who routes
/// `validation`. Each problem is told once; one fixed and back is told again.
pub fn produce_validation(
    outbox: &mut Outbox,
    config: &DaemonConfig,
    now: i64,
    local: &LocalOwner,
) {
    for registration in &config.vaults {
        let paths = VaultPaths::new(&registration.path);
        let notifications = load_vault_config(&paths).config.notifications;
        if !is_sender(&notifications, local)
            || !notifications.routes_kind(NotificationKind::Validation)
        {
            continue;
        }
        let Some(guard) = device_guard(&paths, registration) else {
            log_failure("validation", "permission_profile_invalid");
            continue;
        };
        let vault = registration.id.as_str();
        let problems = match vulcan_app::chat::validation::vault_validation_problems(
            &paths,
            Some(&guard.read_filter()),
        ) {
            Ok(problems) => problems,
            Err(error) => {
                log_failure("validation", &error.to_string());
                continue;
            }
        };
        let key = format!("validation:{vault}");
        let reported = outbox
            .state(&key)
            .ok()
            .flatten()
            .and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok())
            .unwrap_or_default();
        let new = vulcan_app::chat::validation::new_problems(&problems, &reported);
        if !new.is_empty() {
            let lines = vulcan_app::chat::validation::validation_message(vault, &new);
            let body = match lines.as_slice() {
                [heading, list @ .., advice] => format!(
                    "{heading}\n\n{}\n\n{advice}",
                    list.iter()
                        .map(|line| line.replacen("• ", "- ", 1))
                        .collect::<Vec<_>>()
                        .join("\n")
                ),
                _ => lines.join("\n"),
            };
            let subject = if new.len() == 1 {
                "1 note fails its mdbase schema".to_string()
            } else {
                format!("{} notes fail their mdbase schema", new.len())
            };
            let fingerprint = blake3::hash(
                new.iter()
                    .map(|problem| problem.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .as_bytes(),
            );
            let link = vault_link(config, vault);
            if let Err(error) = enqueue_for_people(
                outbox,
                &notifications,
                NotificationKind::Validation,
                now,
                |person| {
                    Notification::new(
                        NotificationKind::Validation,
                        NotificationLevel::Notify,
                        person,
                        vault,
                        format!("validation:{vault}:{}", &fingerprint.to_hex()[..16]),
                        &subject,
                        body.clone(),
                    )
                    .linking(link.clone())
                    .threaded(format!("validation:{vault}"))
                },
            ) {
                log_failure("validation", &error);
                continue;
            }
        }
        if let Ok(value) = serde_json::to_string(&problems) {
            if let Err(error) = outbox.set_state(&key, &value) {
                log_failure("validation", &error.to_string());
            }
        }
    }
}

/// The digest producer: once a local day, at or after the person's
/// `digest_time`, the vault's agenda for today, for each person who routes
/// `digest`, in each vault this device sends for. A day with nothing on it
/// sends nothing.
pub fn produce_digests(outbox: &mut Outbox, config: &DaemonConfig, now: i64, local: &LocalOwner) {
    for registration in &config.vaults {
        let paths = VaultPaths::new(&registration.path);
        let notifications = load_vault_config(&paths).config.notifications;
        if !is_sender(&notifications, local) {
            continue;
        }
        let vault = registration.id.as_str();
        for (name, person) in &notifications.people {
            if person
                .channels_for(NotificationKind::Digest)
                .next()
                .is_none()
            {
                continue;
            }
            let local = jiff::Timestamp::from_millisecond(now)
                .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
                .to_zoned(person.zone());
            let minute = u16::try_from(local.hour()).unwrap_or(0) * 60
                + u16::try_from(local.minute()).unwrap_or(0);
            let day = local.date().to_string();
            let key = format!("digest:{name}:{vault}");
            if minute < person.digest_minute()
                || outbox.state(&key).ok().flatten().as_deref() == Some(day.as_str())
            {
                continue;
            }
            // Once a day either way: a failing vault must not retry every
            // tick.
            if let Err(error) = outbox.set_state(&key, &day) {
                log_failure("digest", &error.to_string());
                continue;
            }
            let Some(guard) = device_guard(&paths, registration) else {
                log_failure("digest", "permission_profile_invalid");
                continue;
            };
            let agenda = match vulcan_app::agenda::build_vault_agenda_for(&paths, &guard, now, None)
            {
                Ok(agenda) => agenda,
                Err(error) => {
                    log_failure("digest", &error.to_string());
                    continue;
                }
            };
            let Some(digest) = vulcan_app::chat::render_chat_digest(&[(vault.to_string(), agenda)])
            else {
                continue;
            };
            let mut lines = digest.text.lines();
            let heading = lines
                .next()
                .unwrap_or_default()
                .trim_start_matches(|ch: char| !ch.is_alphanumeric())
                .to_string();
            // Hard line breaks keep the agenda's lines apart in HTML.
            let body = lines
                .map(|line| {
                    if line.trim().is_empty() {
                        String::new()
                    } else {
                        format!("{line}  ")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            let record = Notification::new(
                NotificationKind::Digest,
                NotificationLevel::Silent,
                name,
                vault,
                format!("digest:{vault}:{day}"),
                &heading,
                body.trim().to_string(),
            )
            .linking(vault_link(config, vault));
            let deliveries = plan_deliveries(&record, person, now);
            if deliveries.is_empty() {
                continue;
            }
            if let Err(error) = outbox.enqueue(&record, &deliveries, now) {
                log_failure("digest", &error.to_string());
            }
        }
    }
}

/// What `vulcan doctor` reports about this device's part in a vault's
/// notifications (design §3.6), as `config` issues: the vault's sender
/// without a channel (`notify-no-channel`), a channel whose last attempt
/// failed (`notify-channel-failing`), and deliveries given up on
/// (`notify-failed-deliveries`). A device that neither sends for the vault
/// nor has a channel has nothing to report.
#[must_use]
pub fn device_doctor_issues(
    config: &DaemonConfig,
    state_root: &Path,
    notifications: &NotificationsConfig,
    local: &LocalOwner,
) -> Vec<vulcan_core::DoctorDiagnosticIssue> {
    let issue = |code: &str, message: String| vulcan_core::DoctorDiagnosticIssue {
        document_path: Some(".vulcan/config.toml".to_string()),
        message,
        code: Some(code.to_string()),
        ..Default::default()
    };
    let mut issues = Vec::new();
    let routes_email = notifications.people.values().any(|person| {
        NotificationKind::ALL
            .into_iter()
            .any(|kind| person.channels_for(kind).any(|channel| channel == "email"))
    });
    if routes_email && config.notifications.email.is_none() && is_sender(notifications, local) {
        issues.push(issue(
            "notify-no-channel",
            "this device is the vault's `[notifications] sender` and routes ask for email, but its \
             daemon.toml has no `[notifications.email]`, so nothing is sent; see `vulcan help notifications`"
                .to_string(),
        ));
    }
    if config.notifications.email.is_none() {
        return issues;
    }
    let Ok(Some(outbox)) = Outbox::open_existing(state_root) else {
        return issues;
    };
    let Ok(status) = outbox.status(0) else {
        return issues;
    };
    for channel in &status.channels {
        if let (Some(error), Some(failed)) = (&channel.last_error, channel.last_error_ms) {
            if channel
                .last_success_ms
                .is_none_or(|success| success < failed)
            {
                issues.push(issue(
                    "notify-channel-failing",
                    format!(
                        "the `{}` channel's last attempt on this device failed: {error}; check it with `vulcan notify status --probe`",
                        channel.channel
                    ),
                ));
            }
        }
    }
    if status.failed > 0 {
        issues.push(issue(
            "notify-failed-deliveries",
            format!(
                "{} notification deliveries on this device failed for good (a configuration error); `vulcan notify status` lists them",
                status.failed
            ),
        ));
    }
    issues
}

fn log_failure(sink: &str, reason: &str) {
    eprintln!("level=warning event=notification_delivery_failed sink=notify:{sink}; {reason}");
}

#[cfg(test)]
mod tests;
