//! `vulcan notify test|status|devices|forward|unmute`: the notification pipeline's
//! operations (`docs/design/notifications.md` §3.6,
//! `docs/design/central-sync-notifications.md` §6.2).

use crate::output::print_json;
use crate::{Cli, CliError, NotifyChannelArg, NotifyCommand, OutputFormat};
use serde::Serialize;
use vulcan_app::notify::email::{EmailChannel, EmailChannelConfig};
use vulcan_app::notify::home_assistant::{
    home_assistant_actions, render_home_assistant, HomeAssistantChannel, HomeAssistantChannelConfig,
};
use vulcan_app::notify::hub::{Mute, MuteKind};
use vulcan_app::notify::outbox::{Outbox, OutboxStatus};
use vulcan_app::notify::render::render_email;
use vulcan_app::notify::{
    ActionTarget, ChannelAction, Notification, NotificationAction, NotificationKind,
    NotificationLevel, NotificationPersonConfig, NotifyChannel, PermissionAnswer, Rendered,
};
use vulcan_core::{load_vault_config, VaultPaths};
use vulcan_daemon::environment::load_daemon_environment;
use vulcan_daemon::notify_worker::home_assistant::{
    LastPress, ListenerState, LAST_PRESS_STATE, LISTENER_STATE,
};
use vulcan_daemon::process::DaemonProcessContext;
use vulcan_daemon::registry::DaemonConfig;

#[derive(Debug, Serialize)]
struct NotifyTestReport {
    person: String,
    channel: String,
    kind: String,
    vault: String,
    recipient: String,
    subject: String,
    /// The mail's `Message-ID`.
    #[serde(skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    /// The Home Assistant tag (the record ID).
    #[serde(skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
    /// The buttons sent, by label.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    buttons: Vec<String>,
    dry_run: bool,
    sent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

#[derive(Debug, Serialize)]
struct NotifyStatusReport {
    vault: String,
    /// The vault's `[notifications] sender`.
    #[serde(skip_serializing_if = "Option::is_none")]
    sender: Option<String>,
    /// Whether this device is that sender.
    is_sender: bool,
    people: Vec<PersonStatus>,
    channels: ChannelsStatus,
    /// The hub mutes in force in this vault, kept in this device's outbox.
    mutes: Vec<Mute>,
    outbox: OutboxStatus,
}

#[derive(Debug, Serialize)]
struct NotifyUnmuteReport {
    vault: String,
    person: String,
    /// The mutes ended (or, with `--dry-run`, that would end).
    mutes: Vec<Mute>,
    dry_run: bool,
}

#[derive(Debug, Serialize)]
struct PersonStatus {
    name: String,
    email: bool,
    /// Home Assistant notify services.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    home_assistant: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quiet_hours: Option<String>,
    /// Kind → channels.
    routes: std::collections::BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Serialize)]
struct ChannelsStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<EmailStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    home_assistant: Option<HomeAssistantStatus>,
}

#[derive(Debug, Serialize)]
struct HomeAssistantStatus {
    url: String,
    token_env: String,
    allow_permission: bool,
    /// The settings and token as this process sees them: `ok`, or the
    /// problem.
    check: String,
    /// With `--probe`: `ok`, the notify services HA does not know, or the
    /// error.
    #[serde(skip_serializing_if = "Option::is_none")]
    probe: Option<String>,
    /// The daemon's websocket, as it last reported it.
    #[serde(skip_serializing_if = "Option::is_none")]
    listener: Option<ListenerState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_press: Option<LastPress>,
}

#[derive(Debug, Serialize)]
struct EmailStatus {
    host: String,
    port: u16,
    security: &'static str,
    from: String,
    /// The channel's settings and credentials as this process sees them:
    /// `ok`, or the problem.
    check: String,
    /// The result of logging in, with `--probe`.
    #[serde(skip_serializing_if = "Option::is_none")]
    probe: Option<String>,
}

pub(crate) fn handle_notify_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &NotifyCommand,
) -> Result<(), CliError> {
    let context = DaemonProcessContext::user_default().map_err(CliError::operation)?;
    // The daemon reads channel credentials from daemon.env; so does this.
    if let Some(directory) = context.registry.path().parent() {
        load_daemon_environment(directory).map_err(CliError::operation)?;
    }
    let config = context.registry.load().map_err(CliError::operation)?;
    let vault = context
        .registry
        .find_by_path(paths.vault_root())
        .map_or_else(
            |_| {
                paths.vault_root().file_name().map_or_else(
                    || "vault".to_string(),
                    |name| name.to_string_lossy().into_owned(),
                )
            },
            |registration| registration.id.to_string(),
        );
    match command {
        NotifyCommand::Test {
            person,
            channel,
            kind,
            dry_run,
        } => {
            let report = notify_test(
                &context, &config, paths, &vault, person, *channel, kind, *dry_run,
            )?;
            if cli.output == OutputFormat::Json {
                return print_json(&report);
            }
            if let Some(text) = &report.text {
                println!(
                    "To: {}\nSubject: {}\n\n{text}",
                    report.recipient, report.subject
                );
            } else {
                println!(
                    "Sent a test {} to {} ({}) by {}: {}",
                    report.kind, report.person, report.recipient, report.channel, report.subject
                );
            }
            Ok(())
        }
        NotifyCommand::Status { probe } => {
            let report = notify_status(&context, &config, paths, &vault, *probe)?;
            if cli.output == OutputFormat::Json {
                return print_json(&report);
            }
            print_status(&report);
            Ok(())
        }
        NotifyCommand::Forward {
            command: crate::cli::NotifyForwardCommand::Test { dry_run },
        } => notify_forward_test(cli, &context, &config, *dry_run),
        NotifyCommand::Devices { command } => {
            notify_devices(cli, &context, &config, command.as_ref())
        }
        NotifyCommand::Unmute {
            person,
            thread,
            sender,
            all,
            dry_run,
        } => {
            let report = notify_unmute(
                &context,
                &vault,
                person,
                thread.as_deref(),
                sender.as_deref(),
                *all,
                *dry_run,
            )?;
            if cli.output == OutputFormat::Json {
                return print_json(&report);
            }
            if report.mutes.is_empty() {
                println!("No such mute of {} in {}.", report.person, report.vault);
            }
            for mute in &report.mutes {
                println!(
                    "{} the mute of {} {} ({}).",
                    if report.dry_run { "Would end" } else { "Ended" },
                    mute.kind.as_str(),
                    mute.label,
                    mute.value
                );
            }
            Ok(())
        }
    }
}

/// Ends the person's mutes in `vault` that the arguments name: one thread,
/// one sender, or all of them.
fn notify_unmute(
    context: &DaemonProcessContext,
    vault: &str,
    person: &str,
    thread: Option<&str>,
    sender: Option<&str>,
    all: bool,
    dry_run: bool,
) -> Result<NotifyUnmuteReport, CliError> {
    if thread.is_none() && sender.is_none() && !all {
        return Err(CliError::operation(
            "name the mute to end with --thread, --sender or --all",
        ));
    }
    let chosen = |mute: &Mute| {
        mute.vault == vault
            && (all
                || match mute.kind {
                    MuteKind::Thread => thread == Some(mute.value.as_str()),
                    MuteKind::Sender => sender == Some(mute.value.as_str()),
                })
    };
    let now = vulcan_core::current_utc_timestamp_ms();
    let mutes = match Outbox::open_existing(&context.state_root).map_err(CliError::operation)? {
        Some(outbox) => {
            let mutes = outbox
                .mutes(Some(person), now)
                .map_err(CliError::operation)?
                .into_iter()
                .filter(|mute| chosen(mute))
                .collect::<Vec<_>>();
            if !dry_run {
                outbox
                    .remove_mutes(Some(person), now, chosen)
                    .map_err(CliError::operation)?;
            }
            mutes
        }
        None => Vec::new(),
    };
    Ok(NotifyUnmuteReport {
        vault: vault.to_string(),
        person: person.to_string(),
        mutes,
        dry_run,
    })
}

/// This device's notification and hub pairing problems for `vulcan
/// doctor`; none when the device configuration cannot be read (doctor
/// reports that elsewhere).
pub(crate) fn doctor_issues(paths: &VaultPaths) -> Vec<vulcan_core::DoctorDiagnosticIssue> {
    let Ok(context) = DaemonProcessContext::user_default() else {
        return Vec::new();
    };
    let Ok(config) = context.registry.load() else {
        return Vec::new();
    };
    let vault = load_vault_config(paths).config;
    let mut issues = vulcan_daemon::notify_worker::device_doctor_issues(
        &config,
        &context.state_root,
        &vault,
        &vulcan_app::integrations::is_local_owner,
    );
    issues.extend(vulcan_daemon::hub_pairing::doctor_issues(&config, paths));
    let vault_id = context
        .registry
        .find_by_path(paths.vault_root())
        .ok()
        .map(|registration| registration.id.to_string());
    issues.extend(vulcan_daemon::forward::forward_doctor_issues(
        &config,
        context.registry.path().parent(),
        &context.state_root,
        vault_id.as_deref(),
        &vault.notifications,
        vulcan_core::current_utc_timestamp_ms(),
    ));
    issues
}

#[allow(clippy::too_many_arguments)]
fn notify_test(
    context: &DaemonProcessContext,
    config: &DaemonConfig,
    paths: &VaultPaths,
    vault: &str,
    person: &str,
    channel: NotifyChannelArg,
    kind: &str,
    dry_run: bool,
) -> Result<NotifyTestReport, CliError> {
    let kind = NotificationKind::parse(kind).ok_or_else(|| {
        CliError::operation(format!(
            "`{kind}` is not a notification kind ({})",
            NotificationKind::ALL
                .map(NotificationKind::as_str)
                .join(", ")
        ))
    })?;
    let notifications = load_vault_config(paths).config.notifications;
    let entry = notifications.people.get(person).ok_or_else(|| {
        CliError::operation(format!(
            "`{person}` is not in `[notifications.people]` of this vault"
        ))
    })?;
    let device = vulcan_app::device_identity::DeviceIdentityStore::user_default()
        .ok()
        .and_then(|store| store.inspect().device_id)
        .unwrap_or_else(|| "this device".to_string());
    let record = Notification::new(
        kind,
        NotificationLevel::Notify,
        person,
        vault,
        format!("test:{}", ulid::Ulid::new()),
        "Test notification",
        format!(
            "A test from `vulcan notify test` on {device}. It shows how a `{}` notification \
             reaches you; nothing needs doing.",
            kind.as_str()
        ),
    )
    .linking(vulcan_daemon::notify_worker::vault_link(config, vault));
    let test = Test {
        context,
        person,
        entry,
        kind,
        dry_run,
    };
    match channel {
        NotifyChannelArg::Email => test.email(config, vault, &record),
        NotifyChannelArg::HomeAssistant => test.home_assistant(config, vault, record),
    }
}

/// One `notify test`.
struct Test<'a> {
    context: &'a DaemonProcessContext,
    person: &'a str,
    entry: &'a NotificationPersonConfig,
    kind: NotificationKind,
    dry_run: bool,
}

impl Test<'_> {
    fn report(
        &self,
        channel: &str,
        vault: &str,
        recipient: String,
        subject: String,
    ) -> NotifyTestReport {
        NotifyTestReport {
            person: self.person.to_string(),
            channel: channel.to_string(),
            kind: self.kind.as_str().to_string(),
            vault: vault.to_string(),
            recipient,
            subject,
            message_id: None,
            tag: None,
            buttons: Vec::new(),
            dry_run: self.dry_run,
            sent: false,
            text: None,
        }
    }

    fn email(
        &self,
        config: &DaemonConfig,
        vault: &str,
        record: &Notification,
    ) -> Result<NotifyTestReport, CliError> {
        let recipient = self.entry.email.clone().ok_or_else(|| {
            CliError::operation(format!(
                "`{}` has no `email` in `[notifications.people]`",
                self.person
            ))
        })?;
        let email = email_config(config)?;
        let rendered = Rendered {
            notification: record,
            detail: self.entry.detail_for("email"),
            quiet: false,
            recipient: &recipient,
            follows_thread: false,
            actions: &[],
            fallback: false,
        };
        let mail = render_email(&rendered, &email.from_domain());
        let mut report = self.report("email", vault, recipient.clone(), mail.subject.clone());
        report.message_id = Some(mail.message_id.clone());
        if self.dry_run {
            report.text = Some(mail.text);
            return Ok(report);
        }
        let outbox = Outbox::open(&self.context.state_root).map_err(CliError::operation)?;
        let now = vulcan_core::current_utc_timestamp_ms();
        let result = EmailChannel::new(email.clone()).send(&rendered).map(|_| ());
        record_health(&outbox, "email", result.as_ref().err(), now)?;
        result.map_err(|error| CliError::operation(format!("sending failed: {error}")))?;
        report.sent = true;
        Ok(report)
    }

    /// Sends the sample to every notify service of the person, with sample
    /// buttons for its kind that answer only themselves (the daemon hears
    /// the presses, so they need it running): Allow and Deny for an ask
    /// (Allow only with `allow_permission`), Done and snoozes for a
    /// reminder, Acknowledge otherwise.
    fn home_assistant(
        &self,
        config: &DaemonConfig,
        vault: &str,
        record: Notification,
    ) -> Result<NotifyTestReport, CliError> {
        let services = self.entry.home_assistant.clone();
        if services.is_empty() {
            return Err(CliError::operation(format!(
                "`{}` has no `home_assistant` notify services in `[notifications.people]`",
                self.person
            )));
        }
        let channel_config = home_assistant_config(config)?;
        let record = record.acting(ActionTarget::Test, sample_actions(self.kind));
        let mut outbox = if self.dry_run {
            None
        } else {
            Some(Outbox::open(&self.context.state_root).map_err(CliError::operation)?)
        };
        let heard = outbox
            .as_ref()
            .and_then(|outbox| outbox.state(LISTENER_STATE).ok().flatten())
            .and_then(|value| serde_json::from_str::<ListenerState>(&value).ok())
            .is_some_and(|listener| listener.connected);
        let actions = home_assistant_actions(
            &record,
            channel_config.allow_permission,
            heard || self.dry_run,
        );
        let now = vulcan_core::current_utc_timestamp_ms();
        let buttons = match &mut outbox {
            Some(outbox) => {
                // The record holds the tokens the daemon resolves; it has
                // no deliveries of its own.
                outbox
                    .enqueue(&record, &[], now)
                    .and_then(|_| outbox.issue_tokens(&record, "home_assistant", &actions, now))
                    .map_err(CliError::operation)?
            }
            None => actions
                .iter()
                .map(|action| ChannelAction {
                    label: action.label(),
                    token: (*action != NotificationAction::Open).then(|| "<token>".to_string()),
                    text_input: action.text_input(),
                    authentication_required: matches!(
                        action,
                        NotificationAction::Answer {
                            permission: Some(PermissionAnswer::Allow),
                            ..
                        }
                    ),
                })
                .collect(),
        };
        let first = Rendered {
            notification: &record,
            detail: self.entry.detail_for("home_assistant"),
            quiet: false,
            recipient: &services[0],
            follows_thread: false,
            actions: &buttons,
            fallback: false,
        };
        let body = render_home_assistant(&first);
        let mut report = self.report(
            "home_assistant",
            vault,
            services.join(", "),
            body["title"].as_str().unwrap_or_default().to_string(),
        );
        report.tag = Some(record.id.clone());
        report.buttons = buttons.iter().map(|button| button.label.clone()).collect();
        let Some(outbox) = outbox else {
            report.text = Some(serde_json::to_string_pretty(&body).unwrap_or_default());
            return Ok(report);
        };
        let channel = HomeAssistantChannel::new(channel_config.clone());
        let mut failure = None;
        for service in &services {
            if let Err(error) = channel.send(&Rendered {
                recipient: service,
                ..first
            }) {
                failure.get_or_insert(error);
            }
        }
        record_health(&outbox, "home_assistant", failure.as_ref(), now)?;
        if let Some(error) = failure {
            return Err(CliError::operation(format!("sending failed: {error}")));
        }
        report.sent = true;
        Ok(report)
    }
}

/// The sample buttons of a test notification of `kind`.
fn sample_actions(kind: NotificationKind) -> Vec<NotificationAction> {
    match kind {
        NotificationKind::Ask => vec![
            NotificationAction::Answer {
                choice: "allow".to_string(),
                label: "Allow".to_string(),
                permission: Some(PermissionAnswer::Allow),
            },
            NotificationAction::Answer {
                choice: "deny".to_string(),
                label: "Deny".to_string(),
                permission: Some(PermissionAnswer::Deny),
            },
        ],
        NotificationKind::Reminder => vec![
            NotificationAction::Done,
            NotificationAction::Snooze {
                option: "1h".to_string(),
            },
            NotificationAction::Snooze {
                option: "tomorrow".to_string(),
            },
        ],
        _ => vec![NotificationAction::Acknowledge],
    }
}

fn record_health(
    outbox: &Outbox,
    channel: &str,
    error: Option<&vulcan_app::notify::DeliveryError>,
    now: i64,
) -> Result<(), CliError> {
    match error {
        None => outbox.record_channel_success(channel, now),
        Some(error) => outbox.record_channel_failure(channel, error, now),
    }
    .map_err(CliError::operation)
}

fn home_assistant_config(config: &DaemonConfig) -> Result<&HomeAssistantChannelConfig, CliError> {
    config.notifications.home_assistant.as_ref().ok_or_else(|| {
        CliError::operation(
            "this device has no `[notifications.home_assistant]` in daemon.toml; see `vulcan help notify`",
        )
    })
}

fn email_config(config: &DaemonConfig) -> Result<&EmailChannelConfig, CliError> {
    config.notifications.email.as_ref().ok_or_else(|| {
        CliError::operation(
            "this device has no `[notifications.email]` in daemon.toml; see `vulcan help notify`",
        )
    })
}

fn notify_status(
    context: &DaemonProcessContext,
    config: &DaemonConfig,
    paths: &VaultPaths,
    vault: &str,
    probe: bool,
) -> Result<NotifyStatusReport, CliError> {
    let notifications = load_vault_config(paths).config.notifications;
    let is_sender = notifications
        .sender
        .as_deref()
        .is_some_and(vulcan_app::integrations::is_local_owner);
    let people = notifications
        .people
        .iter()
        .map(|(name, person)| PersonStatus {
            name: name.clone(),
            email: person.email.is_some(),
            home_assistant: person.home_assistant.clone(),
            quiet_hours: person.quiet_hours.clone(),
            routes: person.routes.clone(),
        })
        .collect();
    let email = config
        .notifications
        .email
        .as_ref()
        .map(|email| EmailStatus {
            host: email.host.clone(),
            port: email.port,
            security: email.effective_security().as_str(),
            from: email.from.clone(),
            check: email
                .check()
                .map_or_else(|error| error.message().to_string(), |()| "ok".to_string()),
            probe: probe.then(|| {
                EmailChannel::new(email.clone())
                    .probe()
                    .map_or_else(|error| error.to_string(), |()| "ok".to_string())
            }),
        });
    let existing = Outbox::open_existing(&context.state_root).map_err(CliError::operation)?;
    let state = |key: &str| {
        existing
            .as_ref()
            .and_then(|outbox| outbox.state(key).ok().flatten())
    };
    let services = notifications
        .people
        .values()
        .flat_map(|person| person.home_assistant.iter().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let home_assistant = config
        .notifications
        .home_assistant
        .as_ref()
        .map(|home_assistant| HomeAssistantStatus {
            url: home_assistant.url.clone(),
            token_env: home_assistant.token_env.clone(),
            allow_permission: home_assistant.allow_permission,
            check: home_assistant
                .check()
                .map_or_else(|error| error.message().to_string(), |()| "ok".to_string()),
            probe: probe.then(|| {
                match HomeAssistantChannel::new(home_assistant.clone()).probe(&services) {
                    Ok(missing) if missing.is_empty() => "ok".to_string(),
                    Ok(missing) => format!(
                        "Home Assistant has no notify service {}",
                        missing.join(", ")
                    ),
                    Err(error) => error.to_string(),
                }
            }),
            listener: state(LISTENER_STATE).and_then(|value| serde_json::from_str(&value).ok()),
            last_press: state(LAST_PRESS_STATE).and_then(|value| serde_json::from_str(&value).ok()),
        });
    let mutes = existing
        .as_ref()
        .map(|outbox| outbox.mutes(None, vulcan_core::current_utc_timestamp_ms()))
        .transpose()
        .map_err(CliError::operation)?
        .unwrap_or_default()
        .into_iter()
        .filter(|mute| mute.vault == vault)
        .collect();
    let outbox = existing
        .map(|outbox| outbox.status(10))
        .transpose()
        .map_err(CliError::operation)?
        .unwrap_or_default();
    Ok(NotifyStatusReport {
        vault: vault.to_string(),
        sender: notifications.sender,
        is_sender,
        people,
        channels: ChannelsStatus {
            email,
            home_assistant,
        },
        mutes,
        outbox,
    })
}

fn print_home_assistant(status: Option<&HomeAssistantStatus>) {
    match status {
        Some(home_assistant) => {
            println!(
                "Home Assistant: {} (token from {}{}); settings {}.",
                home_assistant.url,
                home_assistant.token_env,
                if home_assistant.allow_permission {
                    ", Allow on permission asks"
                } else {
                    ""
                },
                home_assistant.check
            );
            if let Some(probe) = &home_assistant.probe {
                println!("  Probe: {probe}");
            }
            match &home_assistant.listener {
                Some(listener) if listener.connected => {
                    println!("  Presses: heard (websocket up).");
                }
                Some(listener) => println!(
                    "  Presses: not heard; the websocket is down ({}).",
                    listener.last_error.as_deref().unwrap_or("not connected")
                ),
                None => println!("  Presses: the daemon has not connected yet."),
            }
            if let Some(press) = &home_assistant.last_press {
                println!("  Last press: {}", press.outcome);
            }
        }
        None => println!(
            "Home Assistant: not configured on this device (`[notifications.home_assistant]` in daemon.toml)."
        ),
    }
}

fn print_status(report: &NotifyStatusReport) {
    match &report.sender {
        Some(sender) if report.is_sender => {
            println!("Vault {}: this device is its sender ({sender}).", report.vault);
        }
        Some(sender) => println!(
            "Vault {}: sent from {sender}, not this device; this device sends only its own sync notices and route results.",
            report.vault
        ),
        None => println!(
            "Vault {}: no `[notifications] sender`, so no device sends its digests and validation alerts.",
            report.vault
        ),
    }
    if report.people.is_empty() {
        println!("No people in `[notifications.people]`.");
    }
    for person in &report.people {
        let routes = person
            .routes
            .iter()
            .map(|(kind, channels)| format!("{kind} → {}", channels.join(", ")))
            .collect::<Vec<_>>();
        println!(
            "  {}{}: {}",
            person.name,
            match (person.email, person.home_assistant.is_empty()) {
                (true, true) => String::new(),
                (true, false) => format!(" (phones: {})", person.home_assistant.join(", ")),
                (false, true) => " (no email)".to_string(),
                (false, false) =>
                    format!(" (no email; phones: {})", person.home_assistant.join(", ")),
            },
            if routes.is_empty() {
                "nothing routed".to_string()
            } else {
                routes.join("; ")
            }
        );
    }
    match &report.channels.email {
        Some(email) => {
            println!(
                "Email: {}:{} ({}), from {}; settings {}.",
                email.host, email.port, email.security, email.from, email.check
            );
            if let Some(probe) = &email.probe {
                println!("  Login: {probe}");
            }
        }
        None => println!(
            "Email: not configured on this device (`[notifications.email]` in daemon.toml)."
        ),
    }
    print_home_assistant(report.channels.home_assistant.as_ref());
    for channel in &report.outbox.channels {
        if let Some(error) = &channel.last_error {
            println!("  Last {} error: {error}", channel.channel);
        }
    }
    for mute in &report.mutes {
        let until = jiff::Timestamp::from_millisecond(mute.until_ms)
            .map_or_else(|_| mute.until_ms.to_string(), |time| time.to_string());
        println!(
            "Muted for {}: {} {} ({}) until {until}; `vulcan notify unmute` ends it.",
            mute.person,
            mute.kind.as_str(),
            mute.label,
            mute.value
        );
    }
    println!(
        "Outbox: {} pending, {} failed.",
        report.outbox.pending, report.outbox.failed
    );
    for row in &report.outbox.undelivered {
        println!(
            "  {} {} to {} by {}: {}{}",
            row.state,
            row.kind,
            row.person,
            row.channel,
            // Rows stored before subjects were cleaned may still hold
            // escapes.
            vulcan_app::notify::clean_line(&row.subject),
            row.last_error
                .as_deref()
                .map_or_else(String::new, |error| format!(" ({error})"))
        );
    }
}

/// `vulcan notify devices [forget <name>]`.
fn notify_devices(
    cli: &Cli,
    context: &DaemonProcessContext,
    config: &DaemonConfig,
    command: Option<&crate::cli::NotifyDevicesCommand>,
) -> Result<(), CliError> {
    if let Some(crate::cli::NotifyDevicesCommand::Forget { device, dry_run }) = command {
        let known = vulcan_daemon::forward::forget_device(&context.state_root, device, *dry_run)
            .map_err(CliError::operation)?;
        if cli.output == OutputFormat::Json {
            return print_json(&serde_json::json!({
                "device": device,
                "known": known,
                "dry_run": dry_run,
            }));
        }
        match (known, *dry_run) {
            (false, _) => println!("No state is kept for device `{device}` here."),
            (true, true) => println!("Would forget device `{device}`."),
            (true, false) => {
                println!("Forgot device `{device}`; it shows again if it sends a heartbeat.");
            }
        }
        return Ok(());
    }
    let report = vulcan_daemon::forward::devices_report(
        config,
        &context.state_root,
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    print_devices(cli, &report);
    Ok(())
}

fn print_devices(cli: &Cli, report: &vulcan_daemon::forward::DevicesReport) {
    use crate::output::{render_table, Cell};
    use std::io::IsTerminal as _;
    let checkouts = |checkouts: &[vulcan_app::notify::devices::HeartbeatCheckout]| {
        if checkouts.is_empty() {
            return "-".to_string();
        }
        checkouts
            .iter()
            .map(|checkout| {
                // Wiki names come from the devices: nothing invisible or
                // bidirectional reaches the terminal.
                format!(
                    "{} {}",
                    vulcan_app::notify::clean_line(&checkout.wiki),
                    checkout.state.as_str()
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let this = &report.this_device;
    let mut rows = vec![vec![
        Cell::plain(this.device.clone()),
        Cell::plain("(this device)"),
        Cell::plain(this.daemon_version.clone()),
        Cell::plain(if this.checkouts_error.is_some() {
            "(unreadable)".to_string()
        } else {
            checkouts(&this.checkouts)
        }),
        Cell::plain(""),
    ]];
    for device in &report.devices {
        let heard = device.last_heard_unix_ms.map_or_else(
            || "never".to_string(),
            |ms| crate::commands::daemon::format_age(u64::try_from(ms).unwrap_or_default()),
        );
        let mut notes = Vec::new();
        if device.stale {
            notes.push("stale".to_string());
        }
        match device.stale_after_ms {
            None => notes.push("staleness off".to_string()),
            Some(ms) if ms != vulcan_core::config::DEFAULT_STALE_AFTER_MS => {
                notes.push(format!("stale after {}", duration_label(ms)));
            }
            Some(_) => {}
        }
        if !device.token {
            notes.push("no token".to_string());
        } else if device.last_heard_unix_ms.is_none() {
            if let Some(created) = device.token_created_unix_ms {
                notes.push(format!(
                    "token made {}",
                    crate::commands::daemon::format_age(created)
                ));
            }
        }
        rows.push(vec![
            Cell::plain(device.device.clone()),
            Cell::plain(heard),
            Cell::plain(
                device
                    .daemon_version
                    .clone()
                    .unwrap_or_else(|| "-".to_string()),
            ),
            Cell::plain(checkouts(&device.checkouts)),
            Cell::plain(notes.join(", ")),
        ]);
    }
    let palette = crate::AnsiPalette::new(
        cli.output == OutputFormat::Human
            && crate::resolve_use_color(cli.color, std::io::stdout().is_terminal()),
    );
    let mut out = String::new();
    render_table(
        &mut out,
        &["DEVICE", "LAST HEARD", "VERSION", "CHECKOUTS", ""],
        &rows,
        cli.no_header,
        palette,
    );
    print!("{out}");
    if let Some(error) = &this.checkouts_error {
        println!("\nThis device's checkouts cannot be read, so it sends no heartbeat: {error}");
    }
    if report.devices.is_empty() && !cli.no_header {
        println!(
            "\nNo device forwards here. `vulcan vault token create <vault> --forward --device <name> --person <person>` makes a device token."
        );
    }
}

/// A `stale_after` as it was likely written: days, hours or minutes.
fn duration_label(ms: i64) -> String {
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    if ms % DAY == 0 {
        format!("{}d", ms / DAY)
    } else if ms % HOUR == 0 {
        format!("{}h", ms / HOUR)
    } else {
        format!("{}m", ms / MINUTE)
    }
}

/// `vulcan notify forward test`.
fn notify_forward_test(
    cli: &Cli,
    context: &DaemonProcessContext,
    config: &DaemonConfig,
    dry_run: bool,
) -> Result<(), CliError> {
    let forward = config.notifications.forward.as_ref().ok_or_else(|| {
        CliError::operation(
            "this device forwards nothing: add `[notifications.forward]` to daemon.toml",
        )
    })?;
    let report =
        vulcan_daemon::forward::forward_test(forward, config, &context.state_root, dry_run)
            .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        print_json(&report)?;
    } else if dry_run {
        println!(
            "Would send {} and a test notice as `{}` to {}.",
            report.heartbeat.as_ref().map_or_else(
                || "no heartbeat (heartbeats are off)".to_string(),
                |beat| format!("a heartbeat ({} checkouts)", beat.checkouts.len())
            ),
            report.device,
            report.url
        );
    } else if report.ok {
        println!(
            "The collector took the heartbeat and the test notice from `{}`; it shows in `vulcan notify devices` there and the notice reaches the digest.",
            report.device
        );
    } else {
        println!(
            "The collector answered {} to the heartbeat and {} to the test notice.",
            report
                .heartbeat_status
                .map_or_else(|| "nothing (off)".to_string(), |status| status.to_string()),
            report.notice_status.unwrap_or_default()
        );
    }
    if report.ok || dry_run {
        Ok(())
    } else {
        Err(CliError::operation(format!(
            "forwarding failed: {}",
            report.hint.as_deref().unwrap_or("the collector refused it")
        )))
    }
}
