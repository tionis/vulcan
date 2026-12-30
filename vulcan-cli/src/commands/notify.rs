//! `vulcan notify test|status`: the notification pipeline's operations
//! (`docs/design/notifications.md` §3.6).

use crate::output::print_json;
use crate::{Cli, CliError, NotifyChannelArg, NotifyCommand, OutputFormat};
use serde::Serialize;
use vulcan_app::notify::email::{EmailChannel, EmailChannelConfig};
use vulcan_app::notify::outbox::{Outbox, OutboxStatus};
use vulcan_app::notify::render::render_email;
use vulcan_app::notify::{
    Notification, NotificationKind, NotificationLevel, NotifyChannel, Rendered,
};
use vulcan_core::{load_vault_config, VaultPaths};
use vulcan_daemon::environment::load_daemon_environment;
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
    message_id: String,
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
    outbox: OutboxStatus,
}

#[derive(Debug, Serialize)]
struct PersonStatus {
    name: String,
    email: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    quiet_hours: Option<String>,
    /// Kind → channels.
    routes: std::collections::BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Serialize)]
struct ChannelsStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<EmailStatus>,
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
    }
}

/// This device's notification problems for `vulcan doctor`; none when the
/// device configuration cannot be read (doctor reports that elsewhere).
pub(crate) fn doctor_issues(paths: &VaultPaths) -> Vec<vulcan_core::DoctorDiagnosticIssue> {
    let Ok(context) = DaemonProcessContext::user_default() else {
        return Vec::new();
    };
    let Ok(config) = context.registry.load() else {
        return Vec::new();
    };
    vulcan_daemon::notify_worker::device_doctor_issues(
        &config,
        &context.state_root,
        &load_vault_config(paths).config.notifications,
        &vulcan_app::integrations::is_local_owner,
    )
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
    let NotifyChannelArg::Email = channel;
    let recipient = entry.email.clone().ok_or_else(|| {
        CliError::operation(format!(
            "`{person}` has no `email` in `[notifications.people]`"
        ))
    })?;
    let email = email_config(config)?;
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
    let rendered = Rendered {
        notification: &record,
        detail: entry.detail_for("email"),
        quiet: false,
        recipient: &recipient,
        follows_thread: false,
        actions: &[],
        fallback: false,
    };
    let mail = render_email(&rendered, &email.from_domain());
    let mut report = NotifyTestReport {
        person: person.to_string(),
        channel: "email".to_string(),
        kind: kind.as_str().to_string(),
        vault: vault.to_string(),
        recipient: recipient.clone(),
        subject: mail.subject.clone(),
        message_id: mail.message_id.clone(),
        dry_run,
        sent: false,
        text: None,
    };
    if dry_run {
        report.text = Some(mail.text);
        return Ok(report);
    }
    let outbox = Outbox::open(&context.state_root).map_err(CliError::operation)?;
    let now = vulcan_core::current_utc_timestamp_ms();
    match EmailChannel::new(email.clone()).send(&rendered) {
        Ok(_) => {
            outbox
                .record_channel_success("email", now)
                .map_err(CliError::operation)?;
            report.sent = true;
            Ok(report)
        }
        Err(error) => {
            outbox
                .record_channel_failure("email", &error, now)
                .map_err(CliError::operation)?;
            Err(CliError::operation(format!("sending failed: {error}")))
        }
    }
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
    let outbox = Outbox::open_existing(&context.state_root)
        .map_err(CliError::operation)?
        .map(|outbox| outbox.status(10))
        .transpose()
        .map_err(CliError::operation)?
        .unwrap_or_default();
    Ok(NotifyStatusReport {
        vault: vault.to_string(),
        sender: notifications.sender,
        is_sender,
        people,
        channels: ChannelsStatus { email },
        outbox,
    })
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
            if person.email { "" } else { " (no email)" },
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
    for channel in &report.outbox.channels {
        if let Some(error) = &channel.last_error {
            println!("  Last {} error: {error}", channel.channel);
        }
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
            row.subject,
            row.last_error
                .as_deref()
                .map_or_else(String::new, |error| format!(" ({error})"))
        );
    }
}
