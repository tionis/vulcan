//! The daemon side of the notification pipeline
//! (`docs/design/notifications.md`): the producers `sync`, `route`,
//! `validation`, `digest`, `reminder` and the hub's `ask`, `message` and
//! `watch` ([`hub`]) write records to this device's outbox, and the worker
//! sends what is due through the email and Home Assistant channels.
//!
//! Sync notices and route results reach the outbox through the alert
//! ledger, as its `notify` sink, so they keep the ledger's durability and
//! deduplication; they go there beside the ledger's other sinks until
//! migration ends (§3.2, §8). Validation problems and digests are produced
//! here, on the vault's `[notifications] sender` only, as are reminders and
//! the hub's records.
//!
//! Only a device with `[notifications.email]` or
//! `[notifications.home_assistant]` runs any of it, in the
//! `worker.alert-delivery` service beside the ledger; a device without a
//! channel keeps its desktop or Termux notice. With Home Assistant, a
//! second thread holds the websocket that hears button presses
//! ([`home_assistant`]).

use crate::alert_delivery::RouteRunEvent;
use crate::alerts::{SyncAlert, SyncAlertReason, SYNC_RECOVERED, SYNC_REMINDER};
use crate::registry::{DaemonConfig, WikiRegistration, WikiRegistry};
use crate::shutdown::ShutdownSignal;
use crate::worker_gate::HostedWorkerGate;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use vulcan_app::notify::email::EmailChannel;
use vulcan_app::notify::home_assistant::{home_assistant_actions, HomeAssistantChannel};
use vulcan_app::notify::outbox::{DueDelivery, Outbox};
use vulcan_app::notify::{
    plan_deliveries, ChannelRef, DeliveryError, Notification, NotificationAction, NotificationKind,
    NotificationLevel, NotificationPersonConfig, NotificationsConfig, NotifyChannel, Rendered,
};
use vulcan_core::{
    load_vault_config, resolve_device_permission_profile, PermissionGuard, ProfilePermissionGuard,
    VaultPaths,
};

/// How often the worker wakes to read hub feeds, send what is due and check
/// digests (the Telegram bot reads hub feeds as often).
const TICK: Duration = Duration::from_secs(5);
/// How often validation runs (the chat bot's interval).
const VALIDATION_INTERVAL: Duration = Duration::from_mins(15);
/// How often reminder plans are checked (the chat bot's interval).
const REMINDER_INTERVAL: Duration = Duration::from_mins(1);
const PRUNE_INTERVAL: Duration = Duration::from_hours(1);
/// How often forwarding devices are checked for staleness.
const STALENESS_INTERVAL: Duration = Duration::from_mins(1);
/// Deliveries sent per tick at most.
const BATCH: usize = 50;

/// Whether this device runs the pipeline: it has a channel configured.
#[must_use]
pub fn notify_worker_needed(config: &DaemonConfig) -> bool {
    config.notifications.has_channel()
}

/// The sending loop: produces validation alerts and digests where this
/// device is the vault's sender, sends due deliveries, and prunes the
/// outbox, until `stop`.
pub fn run_notify_worker(
    registry: &WikiRegistry,
    state_root: &Path,
    gate: Option<&HostedWorkerGate>,
    stop: &ShutdownSignal,
) -> Result<(), String> {
    let mut outbox = Outbox::open(state_root).map_err(|error| error.to_string())?;
    let heard = AtomicBool::new(false);
    let listens = registry
        .poll()
        .is_ok_and(|config| config.notifications.home_assistant.is_some());
    std::thread::scope(|scope| {
        if listens {
            std::thread::Builder::new()
                .name("vulcan-notify-ha".to_string())
                .spawn_scoped(scope, || {
                    home_assistant::run_listener(registry, state_root, gate, stop, &heard);
                })
                .map_err(|error| format!("Home Assistant listener: {error}"))?;
        }
        let mut next_validation = Instant::now();
        let mut next_reminders = Instant::now();
        let mut next_prune = Instant::now();
        let mut next_staleness = Instant::now();
        loop {
            if let Ok(config) = registry.poll() {
                let now = vulcan_core::current_utc_timestamp_ms();
                if Instant::now() >= next_validation {
                    next_validation = Instant::now() + VALIDATION_INTERVAL;
                    produce_validation(&mut outbox, &config, now, &is_local_owner);
                }
                produce_digests(&mut outbox, &config, now, &is_local_owner);
                hub::produce_hub(&mut outbox, &config, now, &is_local_owner);
                if Instant::now() >= next_reminders {
                    next_reminders = Instant::now() + REMINDER_INTERVAL;
                    reminders::produce_reminders(&mut outbox, &config, now, &is_local_owner);
                }
                if Instant::now() >= next_staleness {
                    next_staleness = Instant::now() + STALENESS_INTERVAL;
                    produce_staleness(&mut outbox, &config, now);
                }
                deliver_due(&outbox, &config, now, heard.load(Ordering::SeqCst));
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
    })
}

/// The staleness producer for the devices that forward their sync notices
/// here (`docs/design/central-sync-notifications.md` §6.3): a device's
/// collector vault's `[notifications]` decide where its records go, and a
/// collector no longer registered reports nothing.
fn produce_staleness(outbox: &mut Outbox, config: &DaemonConfig, now: i64) {
    let routes = |vault: &str| {
        registration(config, vault)
            .map(|registration| load_vault_config(&VaultPaths::new(&registration.path)))
            .map(|loaded| loaded.config.notifications)
    };
    if let Err(error) = vulcan_app::notify::devices::produce_staleness(outbox, &routes, now) {
        log_failure("staleness", &error.to_string());
    }
}

/// How long a record may wait on Home Assistant before it goes by email
/// (design §7.2).
pub const FALLBACK_AFTER_MS: i64 = 2 * 60 * 1_000;

/// What a channel did with a delivery.
struct Sent {
    reference: String,
    /// Sent without its buttons, to be sent again once presses are heard.
    withheld: bool,
}

/// Sends every due delivery through its channel and records the outcome,
/// adds email fallbacks for records Home Assistant did not deliver, and
/// takes back notifications whose records settled. `heard` says whether
/// Home Assistant presses are heard now (its websocket is up).
pub fn deliver_due(outbox: &Outbox, config: &DaemonConfig, now: i64, heard: bool) -> usize {
    fall_back_overdue(outbox, config, now);
    let due = match outbox.due(now, BATCH) {
        Ok(due) => due,
        Err(error) => {
            log_failure("outbox", &error.to_string());
            return 0;
        }
    };
    let email = config.notifications.email.clone().map(EmailChannel::new);
    let home_assistant = config
        .notifications
        .home_assistant
        .clone()
        .map(HomeAssistantChannel::new);
    let mut sent = 0;
    for delivery in due {
        let record = &delivery.notification;
        let person = person_config(config, &record.vault, &record.person);
        let result = match delivery.channel.as_str() {
            "email" => send_email(email.as_ref(), person.as_ref(), &delivery),
            "home_assistant" => send_home_assistant(
                outbox,
                home_assistant.as_ref(),
                person.as_ref(),
                &delivery,
                heard,
                now,
            ),
            other => Err(DeliveryError::Configuration(format!(
                "this device has no `{other}` channel configured"
            ))),
        };
        let outcome = match result {
            Ok(done) => {
                sent += 1;
                outbox
                    .mark_delivered(&record.id, &delivery.channel, Some(&done.reference), now)
                    .and_then(|()| {
                        if done.withheld {
                            outbox.mark_withheld(&record.id, &delivery.channel)
                        } else {
                            Ok(())
                        }
                    })
            }
            Err(error) => outbox
                .mark_failed(&record.id, &delivery.channel, &error, now)
                .map(|attempts| {
                    if attempts == 1 || attempts.is_power_of_two() || !error.is_retryable() {
                        log_failure(&delivery.channel, &error.to_string());
                    }
                    // A configuration error will not heal by waiting.
                    if delivery.channel == "home_assistant" && !error.is_retryable() {
                        fall_back(outbox, config, record, person.as_ref(), now);
                    }
                }),
        };
        if let Err(error) = outcome {
            log_failure("outbox", &error.to_string());
        }
    }
    clear_settled(outbox, home_assistant.as_ref(), now);
    sent
}

fn send_email(
    channel: Option<&EmailChannel>,
    person: Option<&NotificationPersonConfig>,
    delivery: &DueDelivery,
) -> Result<Sent, DeliveryError> {
    let record = &delivery.notification;
    let channel = channel.ok_or_else(|| {
        DeliveryError::Configuration(
            "this device has no `[notifications.email]` in daemon.toml".to_string(),
        )
    })?;
    let recipient = person
        .and_then(|person| person.email.clone())
        .ok_or_else(|| {
            DeliveryError::Configuration(format!(
                "person `{}` has no email address in vault `{}`",
                record.person, record.vault
            ))
        })?;
    channel
        .send(&Rendered {
            notification: record,
            detail: delivery.detail,
            quiet: delivery.quiet,
            recipient: &recipient,
            follows_thread: delivery.follows_thread,
            actions: &[],
            fallback: delivery.fallback,
        })
        .map(|reference| Sent {
            reference: reference.0,
            withheld: false,
        })
}

/// Sends to every notify service of the person. The buttons get their
/// tokens first; while presses are not heard only Open goes out and the
/// delivery is marked withheld. A service that fails while another took
/// the notification counts as delivered, with the failure in the channel's
/// health; otherwise the first failure is the delivery's.
fn send_home_assistant(
    outbox: &Outbox,
    channel: Option<&HomeAssistantChannel>,
    person: Option<&NotificationPersonConfig>,
    delivery: &DueDelivery,
    heard: bool,
    now: i64,
) -> Result<Sent, DeliveryError> {
    let record = &delivery.notification;
    let channel = channel.ok_or_else(|| {
        DeliveryError::Configuration(
            "this device has no `[notifications.home_assistant]` in daemon.toml".to_string(),
        )
    })?;
    let services = person
        .map(|person| person.home_assistant.clone())
        .filter(|services| !services.is_empty())
        .ok_or_else(|| {
            DeliveryError::Configuration(format!(
                "person `{}` has no `home_assistant` notify services in vault `{}`",
                record.person, record.vault
            ))
        })?;
    let actions = home_assistant_actions(record, channel.config().allow_permission, heard);
    let withheld = !heard
        && record
            .actions
            .iter()
            .any(|action| *action != NotificationAction::Open);
    let buttons = outbox
        .issue_tokens(record, "home_assistant", &actions, now)
        .map_err(|error| DeliveryError::Retryable(error.to_string()))?;
    let mut references = Vec::new();
    let mut failure = None;
    for service in &services {
        match channel.send(&Rendered {
            notification: record,
            detail: delivery.detail,
            quiet: delivery.quiet,
            recipient: service,
            follows_thread: delivery.follows_thread,
            actions: &buttons,
            fallback: delivery.fallback,
        }) {
            Ok(reference) => references.push(reference.0),
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    match failure {
        Some(error) if references.is_empty() || error.is_retryable() => Err(error),
        Some(error) => {
            let _ = outbox.record_channel_failure("home_assistant", &error, now);
            log_failure("home_assistant", &error.to_string());
            Ok(Sent {
                reference: references.join("\n"),
                withheld,
            })
        }
        None => Ok(Sent {
            reference: references.join("\n"),
            withheld,
        }),
    }
}

/// Records Home Assistant has not delivered within two minutes go by
/// email too (design §7.2), for people with an address whose route did
/// not already include email.
fn fall_back_overdue(outbox: &Outbox, config: &DaemonConfig, now: i64) {
    if config.notifications.email.is_none() || config.notifications.home_assistant.is_none() {
        return;
    }
    match outbox.undelivered_without("home_assistant", "email", now - FALLBACK_AFTER_MS) {
        Ok(records) => {
            for record in records {
                let person = person_config(config, &record.vault, &record.person);
                fall_back(outbox, config, &record, person.as_ref(), now);
            }
        }
        Err(error) => log_failure("outbox", &error.to_string()),
    }
}

fn fall_back(
    outbox: &Outbox,
    config: &DaemonConfig,
    record: &Notification,
    person: Option<&NotificationPersonConfig>,
    now: i64,
) {
    let Some(person) = person.filter(|person| person.email.is_some()) else {
        return;
    };
    if config.notifications.email.is_none() {
        return;
    }
    match outbox.fall_back(&record.id, "email", person.detail_for("email"), false, now) {
        Ok(true) => eprintln!(
            "level=info event=notification_fallback channel=home_assistant to=email notification={}",
            record.id
        ),
        Ok(false) => {}
        Err(error) => log_failure("outbox", &error.to_string()),
    }
}

/// Takes back, on Home Assistant, the notifications whose records settled
/// (best effort: iOS may not clear for an app not used recently).
fn clear_settled(outbox: &Outbox, channel: Option<&HomeAssistantChannel>, now: i64) {
    let clears = match outbox.due_clears(now, BATCH) {
        Ok(clears) => clears,
        Err(error) => {
            log_failure("outbox", &error.to_string());
            return;
        }
    };
    for clear in clears {
        let error = match (clear.channel.as_str(), channel) {
            ("home_assistant", Some(channel)) => clear
                .reference
                .lines()
                .find_map(|reference| channel.clear(&ChannelRef(reference.to_string())).err()),
            _ => Some(DeliveryError::Configuration(format!(
                "this device cannot clear on `{}`",
                clear.channel
            ))),
        };
        if let Err(error) =
            outbox.mark_cleared(&clear.notification, &clear.channel, error.as_ref(), now)
        {
            log_failure("outbox", &error.to_string());
        }
    }
}

/// The settings of `person` in the configuration of vault `vault`.
pub(crate) fn person_config(
    config: &DaemonConfig,
    vault: &str,
    person: &str,
) -> Option<NotificationPersonConfig> {
    let registration = registration(config, vault)?;
    load_vault_config(&VaultPaths::new(&registration.path))
        .config
        .notifications
        .people
        .get(person)
        .cloned()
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

/// Records `record` for `person` with the deliveries the router plans; a
/// record no channel of this Vulcan takes is not kept.
fn enqueue_for_person(
    outbox: &mut Outbox,
    person: &NotificationPersonConfig,
    record: &Notification,
    now: i64,
) -> Result<(), String> {
    let deliveries = plan_deliveries(record, person, now);
    if deliveries.is_empty() {
        return Ok(());
    }
    outbox
        .enqueue(record, &deliveries, now)
        .map(|_| ())
        .map_err(|error| error.to_string())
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
        for key in fixed_keys(state_root, alert, &problem) {
            outbox
                .settle(&format!("sync:{key}"), now)
                .map_err(|_| "outbox_write")?;
        }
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

/// The problem keys a fixed notice settles: its own, and the problem part
/// of each notice that opened its problems. A member of a grouped opening
/// names the group's notice, whose id is the first member's, so the
/// group's records settle too, but only once no problem still open was
/// told of by that notice: a group stays open while any member is.
fn fixed_keys(state_root: &Path, alert: &SyncAlert, own: &str) -> Vec<String> {
    let open = crate::problems::stored_problems(state_root).unwrap_or_default();
    let still_open = |key: &str| {
        open.iter().any(|problem| {
            problem
                .notified
                .as_deref()
                .and_then(|notice| notice.rsplit_once(':'))
                .is_some_and(|(opened, _)| opened == key)
        })
    };
    let mut keys = std::iter::once(own.to_string())
        .chain(alert.notice.opened_by.iter().filter_map(|notice| {
            notice
                .rsplit_once(':')
                .map(|(problem, _)| problem.to_string())
        }))
        .collect::<Vec<_>>();
    keys.sort();
    keys.dedup();
    keys.retain(|key| !still_open(key));
    keys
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
/// notifications (design §3.6), as `config` issues: a device that sends
/// for the vault (its `sender`, or the owner of a route with reminders)
/// without a channel its routes name (`notify-no-channel`), a channel
/// whose last attempt failed (`notify-channel-failing`), deliveries given
/// up on (`notify-failed-deliveries`), Home Assistant presses not heard
/// because its websocket is down (`notify-presses-unheard`), and a sender
/// that does not hold the hub store its people's hub routes need
/// (`notify-sender-without-hub`). A device that
/// neither sends for the vault nor has a channel has nothing to report.
#[must_use]
pub fn device_doctor_issues(
    config: &DaemonConfig,
    state_root: &Path,
    vault: &vulcan_core::config::VaultConfig,
    local: &LocalOwner,
) -> Vec<vulcan_core::DoctorDiagnosticIssue> {
    let notifications = &vault.notifications;
    let issue = |code: &str, message: String| vulcan_core::DoctorDiagnosticIssue {
        document_path: Some(".vulcan/config.toml".to_string()),
        message,
        code: Some(code.to_string()),
        ..Default::default()
    };
    let mut issues = Vec::new();
    let reminder_owner = notifications.routes_kind(NotificationKind::Reminder)
        && vault.integrations.routes.values().any(|route| {
            route.reminders.as_ref().is_some_and(|reminders| {
                reminders.mode != vulcan_core::config::SourceReminderMode::None
            }) && route.owner_device.as_deref().is_some_and(local)
        });
    let sends = is_sender(notifications, local) || reminder_owner;
    for (channel, configured) in [
        ("email", config.notifications.email.is_some()),
        (
            "home_assistant",
            config.notifications.home_assistant.is_some(),
        ),
    ] {
        let routed = notifications.people.values().any(|person| {
            NotificationKind::ALL
                .into_iter()
                .any(|kind| person.channels_for(kind).any(|routed| routed == channel))
        });
        if routed && !configured && sends {
            let role = if is_sender(notifications, local) {
                "the vault's `[notifications] sender`"
            } else {
                "the owner of a route with reminders"
            };
            issues.push(issue(
                "notify-no-channel",
                format!(
                    "this device is {role} and routes ask for {channel}, but its daemon.toml has \
                     no `[notifications.{channel}]`, so nothing is sent there; see `vulcan help \
                     notifications`"
                ),
            ));
        }
    }
    if let Some(message) = hub_sender_issue(vault, local) {
        issues.push(issue("notify-sender-without-hub", message));
    }
    if !config.notifications.has_channel() {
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
    let listener = outbox
        .state(home_assistant::LISTENER_STATE)
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str::<home_assistant::ListenerState>(&value).ok());
    if let Some(listener) = listener
        .filter(|listener| !listener.connected && config.notifications.home_assistant.is_some())
    {
        issues.push(issue(
            "notify-presses-unheard",
            format!(
                "the daemon's websocket to Home Assistant is down ({}), so notifications carry \
                 Open only and presses are not heard; check it with `vulcan notify status --probe`",
                listener.last_error.as_deref().unwrap_or("not connected")
            ),
        ));
    }
    issues
}

/// Why this device, the vault's sender, cannot produce the hub records its
/// people route: the vault has no hub, or its hub is on another device.
fn hub_sender_issue(
    vault: &vulcan_core::config::VaultConfig,
    local: &LocalOwner,
) -> Option<String> {
    let notifications = &vault.notifications;
    let routes_hub = vulcan_app::notify::hub::HUB_KINDS
        .into_iter()
        .any(|kind| notifications.routes_kind(kind));
    if !routes_hub || !is_sender(notifications, local) {
        return None;
    }
    let missing = if !vault.hub.enabled {
        "the vault has no hub (`[hub] enabled`)"
    } else if vault.hub.remote.is_some() {
        "its hub is on another device (`[hub.remote]`)"
    } else {
        return None;
    };
    Some(format!(
        "this device is the vault's `[notifications] sender` and people route ask, message or \
         watch, but {missing}, so no hub notifications are sent; make the hub host the sender"
    ))
}

fn log_failure(sink: &str, reason: &str) {
    eprintln!("level=warning event=notification_delivery_failed sink=notify:{sink}; {reason}");
}

pub mod home_assistant;
pub(crate) mod hub;
pub(crate) mod reminders;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_home_assistant;
#[cfg(test)]
mod tests_hub;
