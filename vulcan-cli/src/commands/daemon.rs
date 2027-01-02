use crate::cli::{ColorMode, NetworkNotificationModeArg, NotificationEventArg};
use crate::output::print_json;
use crate::{
    Cli, CliError, DaemonAgentKindArg, DaemonCommand, DaemonCompanionCommand, DaemonConfigCommand,
    DaemonWebhookFormatArg, OutputFormat,
};
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vulcan_app::obsidian_companion::{
    install_obsidian_companion, ObsidianCompanionInstallReport, ObsidianCompanionInstallRequest,
};
use vulcan_core::verbosity::{Verbosity, VERBOSITY_ENV};
use vulcan_daemon::alert_delivery::{
    alert_delivery_status, AlertDeliveryStatus, RecentAlertTarget,
};
use vulcan_daemon::auto_commit_worker::{auto_commit_status_report, AutoCommitStatusReport};
use vulcan_daemon::conflict_worker::{load_conflict_worker_status, ConflictWorkerStatus};
use vulcan_daemon::credentials::CompanionCredentialStore;
use vulcan_daemon::daemon_host::DAEMON_READINESS_TIMEOUT;
use vulcan_daemon::environment::load_daemon_environment;
use vulcan_daemon::host::ServiceRegistration;
use vulcan_daemon::mutation_scheduler::MutationScheduler;
#[cfg(test)]
use vulcan_daemon::mutation_scheduler::MutationSchedulerConfig;
use vulcan_daemon::process::{
    daemon_status, request_daemon_shutdown, run_daemon_foreground_with_services,
    DaemonProcessContext, DaemonStatusReport,
};
use vulcan_daemon::registry::{
    DaemonAgentConfig, DaemonAgentKind, DaemonAutoCommitAgentConfig, DaemonBotUser,
    DaemonCommandNotificationConfig, DaemonConfig, DaemonConflictWorkerConfig, DaemonWebhookFormat,
    DaemonWebhookNotificationConfig, NetworkNotificationMode, NotificationEvent, WikiId,
};
use vulcan_daemon::service::{
    apply_daemon_service, inspect_daemon_service, plan_daemon_service, DaemonServiceAction,
    DaemonServicePlan, DaemonServicePlatform, DaemonServiceReport, DaemonServiceUser,
};
use vulcan_daemon::status::{DaemonSyncStatusSource, SyncState};
use vulcan_daemon::telegram_bot::{telegram_bot_report, TelegramBotReport};

const DAEMON_READINESS_POLL_INTERVAL: Duration = Duration::from_millis(50);
const DAEMON_LOG_TAIL_BYTES: u64 = 8 * 1024;

#[derive(Debug, Serialize)]
struct DaemonStartReport<'a> {
    version: u32,
    detached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    child_pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_path: Option<&'a std::path::Path>,
    status: &'a DaemonStatusReport,
}

#[derive(Debug, Serialize)]
struct DaemonCompanionReport {
    version: u32,
    base_url: String,
    credential_id: String,
    allowed_origins: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

pub(crate) fn handle_daemon_command(cli: &Cli, command: &DaemonCommand) -> Result<(), CliError> {
    let context = DaemonProcessContext::user_default().map_err(CliError::operation)?;
    match command {
        DaemonCommand::Install { dry_run } => {
            manage_service(cli.output, &context, DaemonServiceAction::Install, *dry_run)
        }
        DaemonCommand::Uninstall { dry_run } => manage_service(
            cli.output,
            &context,
            DaemonServiceAction::Uninstall,
            *dry_run,
        ),
        DaemonCommand::Start { detach, child } => {
            let mut context = context.clone();
            context.verbosity = daemon_verbosity(cli, &context)?;
            if *detach {
                start_detached(cli, &context)
            } else {
                start_foreground(cli, &context, *child)
            }
        }
        DaemonCommand::Plan { .. } | DaemonCommand::Apply { .. } => {
            super::daemon_apply::run(cli, &context, command)
        }
        DaemonCommand::Status => {
            let mut status = daemon_status(&context).map_err(CliError::operation)?;
            if DaemonServicePlatform::native().is_ok() {
                let plan = native_service_plan(&context, DaemonServiceAction::Install)?;
                status.service = inspect_daemon_service(&plan)
                    .map_err(CliError::operation)?
                    .map(|service| service.with_daemon_running(status.running));
            }
            print_status(cli.output, &status)
        }
        DaemonCommand::ConflictStatus => {
            let status = load_conflict_worker_status(&context.state_root)
                .map_err(CliError::operation)?
                .ok_or_else(|| {
                    CliError::operation("the conflict worker has not completed a pass")
                })?;
            print_conflict_worker_status(cli.output, &status)
        }
        DaemonCommand::AutoCommitStatus => {
            let status =
                auto_commit_status_report(&context.registry, context.sync_state_store().root())
                    .map_err(CliError::operation)?;
            print_auto_commit_status(cli.output, &status)
        }
        DaemonCommand::AlertStatus => {
            let config = context.registry.load().map_err(CliError::operation)?;
            let status = alert_delivery_status(
                &config.notifications,
                vulcan_daemon::alert_delivery::telegram_alert_sink(&config),
                &context.state_root,
            )
            .map_err(CliError::operation)?;
            print_alert_delivery_status(cli.output, &status)
        }
        DaemonCommand::BotStatus => {
            // The daemon reads the token from daemon.env too.
            if let Some(directory) = context.registry.path().parent() {
                load_daemon_environment(directory).map_err(CliError::operation)?;
            }
            let config = context.registry.load().map_err(CliError::operation)?;
            let report =
                telegram_bot_report(&config, &context.state_root).map_err(CliError::operation)?;
            print_bot_status(cli.output, &report)
        }
        DaemonCommand::Stop => {
            let status = request_daemon_shutdown(&context).map_err(CliError::operation)?;
            print_status(cli.output, &status)
        }
        DaemonCommand::Companion {
            command,
            reveal_token,
        } => match command {
            Some(DaemonCompanionCommand::Install { wiki, dry_run }) => {
                if *reveal_token {
                    return Err(CliError::operation(
                        "--reveal-token cannot be combined with companion install",
                    ));
                }
                install_companion(cli, &context, wiki.as_deref(), *dry_run)
            }
            None => print_companion(cli.output, &context, *reveal_token),
        },
        DaemonCommand::Config { command } => handle_config(cli.output, &context, command),
    }
}

fn install_companion(
    cli: &Cli,
    context: &DaemonProcessContext,
    wiki: Option<&str>,
    dry_run: bool,
) -> Result<(), CliError> {
    let registration = match wiki {
        Some(wiki) => {
            let id = WikiId::parse(wiki).map_err(CliError::operation)?;
            context
                .registry
                .show(&id)
                .map_err(CliError::operation)?
                .registration
        }
        None => context
            .registry
            .find_by_path(&cli.vault_root()?)
            .map_err(CliError::operation)?,
    };
    let config = context.registry.load().map_err(CliError::operation)?;
    let base_url = format!("http://{}", config.bind);
    let report = install_obsidian_companion(&ObsidianCompanionInstallRequest {
        vault_root: &registration.path,
        base_url: &base_url,
        wiki_id: registration.id.as_str(),
        dry_run,
    })
    .map_err(CliError::operation)?;
    print_companion_install(cli.output, &report)
}

fn print_companion_install(
    output: OutputFormat,
    report: &ObsidianCompanionInstallReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    if report.dry_run {
        if report.changed {
            println!(
                "Would install or update Vulcan Companion {} in {}",
                report.plugin_version,
                report.plugin_directory.display()
            );
        } else {
            println!(
                "Vulcan Companion {} is already current in {}",
                report.plugin_version,
                report.plugin_directory.display()
            );
        }
    } else if report.changed {
        println!(
            "Installed Vulcan Companion {} in {}",
            report.plugin_version,
            report.plugin_directory.display()
        );
    } else {
        println!(
            "Vulcan Companion {} is already current in {}",
            report.plugin_version,
            report.plugin_directory.display()
        );
    }
    if !report.changed_files.is_empty() {
        println!("Files: {}", report.changed_files.join(", "));
    }
    println!("Daemon endpoint: {}", report.base_url);
    println!("Registered wiki: {}", report.wiki_id);
    println!(
        "Enable the plugin in Obsidian, then store the token from `vulcan daemon companion --reveal-token` in its settings."
    );
    Ok(())
}

fn print_bot_status(output: OutputFormat, report: &TelegramBotReport) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    let print_hints = || {
        for hint in &report.hints {
            println!("Hint: {hint}");
        }
    };
    let Some(token_env) = &report.token_env else {
        println!("Telegram bot: not configured (see `vulcan daemon config set-telegram-bot`)");
        print_hints();
        return Ok(());
    };
    println!(
        "Telegram bot: token {} {}",
        token_env,
        if report.token_set { "set" } else { "NOT set" }
    );
    if let Some(transcription) = &report.transcription {
        println!(
            "Transcription: {} at {}{}",
            transcription.model,
            transcription.base_url,
            transcription
                .api_key_env
                .as_deref()
                .map_or_default(|name| format!(
                    ", key {name} {}",
                    if transcription.api_key_set {
                        "set"
                    } else {
                        "NOT set"
                    }
                ))
        );
    }
    if report.users.is_empty() {
        println!("Users: none");
    } else {
        println!("Users:");
        for user in &report.users {
            println!(
                "  {} -> {} (profile {}{}{}{}{})",
                user.telegram_id,
                user.vaults.join(", "),
                user.profile,
                user.default_vault
                    .as_deref()
                    .map_or_default(|vault| format!(", default {vault}")),
                if user.reminders { ", reminders" } else { "" },
                if user.alerts { ", alerts" } else { "" },
                user.digest
                    .as_deref()
                    .map_or_default(|time| format!(", digest {time}")),
            );
        }
    }
    let Some(status) = &report.status else {
        println!("State: never started");
        print_hints();
        return Ok(());
    };
    println!(
        "State: {}{}",
        status.state,
        status
            .bot_username
            .as_deref()
            .map_or_default(|name| format!(" as @{name}"))
    );
    if let Some(at) = status.last_poll_ms {
        println!(
            "Last poll: {}",
            format_age(u64::try_from(at).unwrap_or_default())
        );
    }
    println!("Handled updates: {}", status.handled_updates);
    println!("Reminders sent: {}", status.reminders_sent);
    if !report.reminders.is_empty() {
        let counts = report
            .reminders
            .iter()
            .map(|(state, count)| format!("{state} {count}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!("Reminder ledger: {counts}");
    }
    if let Some(error) = &status.last_error {
        println!("Last error: {error}");
    }
    for (id, count) in &status.rejected_users {
        println!("Ignored messages from user {id}: {count}");
    }
    print_hints();
    Ok(())
}

fn print_alert_delivery_status(
    output: OutputFormat,
    status: &AlertDeliveryStatus,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(status);
    }
    println!(
        "Desktop notifications: {}",
        if status.desktop {
            "enabled"
        } else {
            "disabled"
        }
    );
    println!(
        "Network failure notices (every sink): {} (count {}, duration {} min)",
        format!("{:?}", status.network_mode).to_ascii_lowercase(),
        status.network_failure_count,
        status.network_failure_minutes,
    );
    println!(
        "Other sync problems: notify after {} min unless they need you at once; daily reminders {}",
        status.transient_minutes,
        if status.reminders { "on" } else { "off" },
    );
    if status.configured_sinks.is_empty() {
        println!("Remote/command sinks: none");
    } else {
        println!("Remote/command sinks:");
        for sink in &status.configured_sinks {
            let events = sink
                .events
                .iter()
                .map(|event| event.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let signed = if sink.signed { ", signed" } else { "" };
            println!("  {} ({}{signed}): {events}", sink.name, sink.kind);
        }
    }
    println!("Retained alert events: {}", status.retained_events);
    print_alert_deliveries(status);
    if !status.recent_events.is_empty() {
        println!();
        println!("Recent alerts (newest first):");
        for event in &status.recent_events {
            let age = event
                .recorded_unix_ms
                .map_or_else(|| "earlier".to_string(), format_age);
            println!("  {age}  {}  {}", event.wiki_id, event.title);
            if let (Some(notice), Some(job)) = (&event.notice_id, &event.job_id) {
                println!("    notice {notice}, job {job}");
            }
            println!("    {}", event.body);
            let outcomes = if event.targets.is_empty() {
                "no sink took it".to_string()
            } else {
                event
                    .targets
                    .iter()
                    .map(|target| {
                        format!("{} {}", sink_label(&target.sink), target_outcome(target))
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            println!("    {outcomes}");
        }
    }
    Ok(())
}

/// The pending and abandoned deliveries of `daemon alert-status`.
fn print_alert_deliveries(status: &AlertDeliveryStatus) {
    println!("Pending deliveries: {}", status.pending_deliveries.len());
    for pending in &status.pending_deliveries {
        let notice = pending.notice_id.as_ref().map_or(String::new(), |id| {
            format!(" [notice {id}, job {}]", pending.job_id)
        });
        println!(
            "  {} {}{notice} -> {} (attempts {}, next retry {}{})",
            pending.event,
            pending.wiki_id,
            pending.sink,
            pending.attempts,
            format_until(pending.next_attempt_unix_ms),
            pending
                .last_failure
                .as_deref()
                .map_or(String::new(), |reason| format!(", last failure {reason}"))
        );
    }
    if !status.abandoned_deliveries.is_empty() {
        println!(
            "Abandoned deliveries: {} (no longer retried; check the sink's configuration)",
            status.abandoned_deliveries.len()
        );
        for abandoned in &status.abandoned_deliveries {
            println!(
                "  {} {} -> {} (after {} attempts{})",
                abandoned.event,
                abandoned.wiki_id,
                abandoned.sink,
                abandoned.attempts,
                abandoned
                    .last_failure
                    .as_deref()
                    .map_or(String::new(), |reason| format!(", last failure {reason}"))
            );
        }
    }
}

/// How one sink fared with a recent alert, as `daemon alert-status` shows it.
fn target_outcome(target: &RecentAlertTarget) -> String {
    let attempts = |verb: &str| {
        format!(
            "{verb} after {} attempt{}{}",
            target.attempts,
            if target.attempts == 1 { "" } else { "s" },
            target
                .last_failure
                .as_deref()
                .map_or(String::new(), |reason| format!(": {reason}"))
        )
    };
    if target.delivered {
        "delivered".to_string()
    } else if target.abandoned {
        attempts("abandoned")
    } else if target.attempts == 0 {
        "queued".to_string()
    } else {
        attempts("retrying")
    }
}

fn print_auto_commit_status(
    output: OutputFormat,
    status: &AutoCommitStatusReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(status);
    }
    for vault in &status.vaults {
        let mode = match (vault.auto_commit, vault.strategy) {
            (false, _) => "auto-commit off".to_string(),
            (true, vulcan_core::GitCommitStrategy::PerWrite) => "per-write commits".to_string(),
            (true, vulcan_core::GitCommitStrategy::Batched) => format!(
                "batched every {} s, {:?} messages{}",
                vault.batch_interval_seconds,
                vault.batch_messages,
                if vault.agent_consent {
                    ", agent allowed"
                } else {
                    ""
                }
            ),
        };
        println!("{}: {mode}", vault.wiki_id);
        if let Some(latest) = &vault.latest {
            if let Some(report) = &latest.report {
                println!(
                    "  last batch: {:?}, {} commit(s){}",
                    report.status,
                    report.commits.len(),
                    report
                        .fallback
                        .as_deref()
                        .map_or_default(|reason| format!("; fell back: {reason}"))
                );
            } else if let Some(error) = &latest.error {
                println!("  last batch failed: {error}");
            }
        }
        if let Some(error) = &vault.error {
            println!("  status unreadable: {error}");
        }
    }
    Ok(())
}

fn print_conflict_worker_status(
    output: OutputFormat,
    status: &ConflictWorkerStatus,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(status);
    }
    println!("Conflict worker checked at {} ms", status.checked_unix_ms);
    for entry in &status.entries {
        if let Some(error) = &entry.error {
            println!("{}: error ({error})", entry.wiki_id);
        } else if let Some(detail) = &entry.skipped {
            println!("{}: {detail}", entry.wiki_id);
        }
    }
    Ok(())
}

fn manage_service(
    output: OutputFormat,
    context: &DaemonProcessContext,
    action: DaemonServiceAction,
    dry_run: bool,
) -> Result<(), CliError> {
    let plan = native_service_plan(context, action)?;
    let report = apply_daemon_service(plan, dry_run).map_err(CliError::operation)?;
    print_service_report(output, &report)
}

pub(crate) fn native_service_plan(
    context: &DaemonProcessContext,
    action: DaemonServiceAction,
) -> Result<DaemonServicePlan, CliError> {
    let executable = std::env::current_exe().map_err(CliError::operation)?;
    let config_directory = context.registry.path().parent().ok_or_else(|| {
        CliError::operation("daemon registry path has no configuration directory")
    })?;
    let home_directory = service_home_directory()?;
    let platform = DaemonServicePlatform::native().map_err(CliError::operation)?;
    let user = match service_windows_user_sid()? {
        Some(sid) => DaemonServiceUser::windows(sid),
        None => DaemonServiceUser::unix(service_user_id()?),
    };
    plan_daemon_service(
        action,
        platform,
        &executable,
        config_directory,
        &context.state_root,
        &home_directory,
        &user,
    )
    .map_err(CliError::operation)
}

fn service_home_directory() -> Result<PathBuf, CliError> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| CliError::operation("cannot determine the user home directory"))
}

#[cfg(target_os = "macos")]
fn service_user_id() -> Result<u32, CliError> {
    let output = Command::new("/usr/bin/id")
        .arg("-u")
        .output()
        .map_err(CliError::operation)?;
    if !output.status.success() {
        return Err(CliError::operation(
            "failed to determine the logged-in macOS user id with `/usr/bin/id -u`",
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(CliError::operation)?
        .trim()
        .parse()
        .map_err(CliError::operation)
}

#[cfg(not(target_os = "macos"))]
// Keep one fallible call shape at the platform-neutral planner boundary.
#[allow(clippy::unnecessary_wraps)]
fn service_user_id() -> Result<u32, CliError> {
    Ok(0)
}

#[cfg(windows)]
fn service_windows_user_sid() -> Result<Option<String>, CliError> {
    let output = Command::new("whoami.exe")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .map_err(CliError::operation)?;
    if !output.status.success() {
        return Err(CliError::operation(format!(
            "failed to determine the current Windows user SID with `whoami.exe /user`: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let stdout = String::from_utf8(output.stdout).map_err(CliError::operation)?;
    parse_windows_user_sid(&stdout).map(Some).ok_or_else(|| {
        CliError::operation("`whoami.exe /user` did not report a valid current-user SID")
    })
}

#[cfg(not(windows))]
// Keep one fallible call shape at the platform-neutral planner boundary.
#[allow(clippy::unnecessary_wraps)]
fn service_windows_user_sid() -> Result<Option<String>, CliError> {
    Ok(None)
}

#[cfg(any(windows, test))]
fn parse_windows_user_sid(output: &str) -> Option<String> {
    let start = output.find("S-1-")?;
    let sid: String = output[start..]
        .chars()
        .take_while(|character| {
            character.is_ascii_digit() || *character == '-' || *character == 'S'
        })
        .collect();
    (sid.len() <= 184 && sid.split('-').skip(1).all(|part| !part.is_empty())).then_some(sid)
}

fn print_service_report(
    output: OutputFormat,
    report: &DaemonServiceReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    let action = match report.plan.action {
        DaemonServiceAction::Install => "install",
        DaemonServiceAction::Restart => "restart",
        DaemonServiceAction::Uninstall => "uninstall",
    };
    if report.dry_run {
        println!(
            "Would {action} the {:?} per-user daemon service",
            report.plan.platform
        );
    } else if report.changed {
        println!(
            "Vulcan {:?} per-user daemon service {action} completed",
            report.plan.platform
        );
    } else {
        println!("Vulcan daemon service was already uninstalled");
    }
    if let Some(path) = &report.plan.definition_path {
        println!("Definition: {}", path.display());
    }
    Ok(())
}

fn print_companion(
    output: OutputFormat,
    context: &DaemonProcessContext,
    reveal_token: bool,
) -> Result<(), CliError> {
    let status = daemon_status(context).map_err(CliError::operation)?;
    let runtime = status.runtime.filter(|_| status.running).ok_or_else(|| {
        CliError::operation("the Vulcan daemon must be running to provision a companion client")
    })?;
    let credential = CompanionCredentialStore::at(&context.state_root)
        .load()
        .map_err(CliError::operation)?;
    if credential.id != runtime.credential_id {
        return Err(CliError::operation(
            "daemon runtime credential identity does not match device state",
        ));
    }
    let report = DaemonCompanionReport {
        version: 1,
        base_url: format!("http://{}", runtime.bind),
        credential_id: credential.id,
        allowed_origins: credential.allowed_origins,
        token: reveal_token.then_some(credential.token),
    };
    if output == OutputFormat::Json {
        return print_json(&report);
    }
    println!("Companion endpoint: {}", report.base_url);
    println!("Credential ID: {}", report.credential_id);
    println!("Allowed origins: {}", report.allowed_origins.join(", "));
    if let Some(token) = report.token {
        println!("Bearer token: {token}");
        println!("Store this token only in device-local client storage.");
    } else {
        println!("Bearer token: [REDACTED] (pass --reveal-token for explicit transfer)");
    }
    Ok(())
}

fn handle_config(
    output: OutputFormat,
    context: &DaemonProcessContext,
    command: &DaemonConfigCommand,
) -> Result<(), CliError> {
    if matches!(command, DaemonConfigCommand::Show) {
        let config = context.registry.load().map_err(CliError::operation)?;
        return print_config(output, &config);
    }
    let before = std::fs::read_to_string(context.registry.path()).ok();
    let config = mutate_config(context, command)?;
    if output == OutputFormat::Json {
        return print_json(&config);
    }
    print_config_change(&context.registry, before.as_deref(), &config)
}

/// What a config command changed in `daemon.toml`, or would change under
/// `--dry-run`: the file diff, not the whole effective configuration.
fn print_config_change(
    registry: &vulcan_daemon::registry::WikiRegistry,
    before: Option<&str>,
    config: &DaemonConfig,
) -> Result<(), CliError> {
    let path = registry.path().display().to_string();
    let after = registry
        .render_file(before, config)
        .map_err(CliError::operation)?;
    if before == Some(after.as_str()) {
        println!("No change to {path}");
        return Ok(());
    }
    let written = std::fs::read_to_string(registry.path()).ok();
    print!(
        "{}",
        vulcan_app::helix_config::line_diff(&path, before.unwrap_or_default(), &after)
    );
    if written.as_deref() != Some(after.as_str()) {
        println!("Dry run: nothing was written.");
    }
    Ok(())
}

fn mutate_config(
    context: &DaemonProcessContext,
    command: &DaemonConfigCommand,
) -> Result<DaemonConfig, CliError> {
    if let Some(config) = handle_notification_config(context, command) {
        return config;
    }
    if let Some(config) = handle_worker_config(context, command) {
        return config;
    }
    if let Some(config) = handle_bot_config(context, command) {
        return config;
    }
    let config = match command {
        DaemonConfigCommand::Show => unreachable!("show is handled by handle_config"),
        DaemonConfigCommand::SetBind { bind, dry_run } => context
            .registry
            .set_bind(bind, *dry_run)
            .map_err(CliError::operation)?,
        DaemonConfigCommand::SetAutomaticSync {
            network,
            power,
            defer_on_unknown,
            dry_run,
        } => {
            use crate::cli::{AutomaticSyncPowerArg, UpdateNetworkArg};
            use vulcan_app::background_policy::{
                BackgroundPolicy, NetworkRequirement, PowerRequirement, UnknownBehavior,
            };
            let policy = BackgroundPolicy {
                network: match network {
                    UpdateNetworkArg::Any => NetworkRequirement::Any,
                    UpdateNetworkArg::Unmetered => NetworkRequirement::Unmetered,
                },
                power: match power {
                    AutomaticSyncPowerArg::Any => PowerRequirement::Any,
                    AutomaticSyncPowerArg::BatteryNotLow => PowerRequirement::BatteryNotLow,
                    AutomaticSyncPowerArg::Charging => PowerRequirement::Charging,
                    AutomaticSyncPowerArg::BatteryNotLowAndCharging => {
                        PowerRequirement::BatteryNotLowAndCharging
                    }
                },
                unknown: if *defer_on_unknown {
                    UnknownBehavior::Defer
                } else {
                    UnknownBehavior::Allow
                },
            };
            context
                .registry
                .set_automatic_sync_policy(policy, *dry_run)
                .map_err(CliError::operation)?
        }
        DaemonConfigCommand::SetAgent {
            kind,
            base_url,
            model,
            api_key_env,
            dry_run,
        } => context
            .registry
            .set_agent(
                daemon_agent_kind(*kind),
                DaemonAgentConfig {
                    base_url: base_url.clone(),
                    model: model.clone(),
                    api_key_env: api_key_env.clone(),
                },
                *dry_run,
            )
            .map_err(CliError::operation)?,
        DaemonConfigCommand::ClearAgent { kind, dry_run } => context
            .registry
            .clear_agent(daemon_agent_kind(*kind), *dry_run)
            .map_err(CliError::operation)?,
        DaemonConfigCommand::SetConflictWorker { .. }
        | DaemonConfigCommand::ClearConflictWorker { .. }
        | DaemonConfigCommand::SetAutoCommitAgent { .. }
        | DaemonConfigCommand::ClearAutoCommitAgent { .. } => {
            unreachable!("worker configuration is dispatched above")
        }
        DaemonConfigCommand::SetTelegramBot { .. }
        | DaemonConfigCommand::ClearTelegramBot { .. }
        | DaemonConfigCommand::SetTranscription { .. }
        | DaemonConfigCommand::ClearTranscription { .. }
        | DaemonConfigCommand::SetBotUser { .. }
        | DaemonConfigCommand::RemoveBotUser { .. } => {
            unreachable!("bot configuration is dispatched above")
        }
        DaemonConfigCommand::SetNotifications { .. }
        | DaemonConfigCommand::SetNotificationWebhook { .. }
        | DaemonConfigCommand::SetNotificationCommand { .. }
        | DaemonConfigCommand::RemoveNotificationSink { .. } => {
            unreachable!("notification configuration is dispatched above")
        }
    };
    Ok(config)
}

fn parse_worker_wikis(wiki: &[String]) -> Result<Vec<WikiId>, CliError> {
    wiki.iter()
        .map(|id| WikiId::parse(id.clone()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(CliError::operation)
}

fn handle_worker_config(
    context: &DaemonProcessContext,
    command: &DaemonConfigCommand,
) -> Option<Result<DaemonConfig, CliError>> {
    let result = match command {
        DaemonConfigCommand::SetConflictWorker {
            wiki,
            poll_seconds,
            dry_run,
        } => context.registry.set_conflict_worker(
            DaemonConflictWorkerConfig {
                wikis: match parse_worker_wikis(wiki) {
                    Ok(wikis) => wikis,
                    Err(error) => return Some(Err(error)),
                },
                poll_seconds: *poll_seconds,
            },
            *dry_run,
        ),
        DaemonConfigCommand::ClearConflictWorker { dry_run } => {
            context.registry.clear_conflict_worker(*dry_run)
        }
        DaemonConfigCommand::SetAutoCommitAgent { wiki, dry_run } => {
            context.registry.set_auto_commit_agent(
                DaemonAutoCommitAgentConfig {
                    wikis: match parse_worker_wikis(wiki) {
                        Ok(wikis) => wikis,
                        Err(error) => return Some(Err(error)),
                    },
                },
                *dry_run,
            )
        }
        DaemonConfigCommand::ClearAutoCommitAgent { dry_run } => {
            context.registry.clear_auto_commit_agent(*dry_run)
        }
        _ => return None,
    };
    Some(result.map_err(CliError::operation))
}

fn handle_bot_config(
    context: &DaemonProcessContext,
    command: &DaemonConfigCommand,
) -> Option<Result<DaemonConfig, CliError>> {
    let registry = &context.registry;
    let result = match command {
        DaemonConfigCommand::SetTelegramBot {
            token_env,
            api_base,
            dry_run,
        } => registry
            .set_telegram_bot(token_env.clone(), api_base.clone(), *dry_run)
            .map_err(CliError::operation),
        DaemonConfigCommand::ClearTelegramBot { dry_run } => registry
            .clear_telegram_bot(*dry_run)
            .map_err(CliError::operation),
        DaemonConfigCommand::SetTranscription {
            base_url,
            model,
            api_key_env,
            language,
            dry_run,
        } => registry
            .set_transcription(
                vulcan_daemon::registry::DaemonTranscriptionConfig {
                    base_url: base_url.clone(),
                    model: model.clone(),
                    api_key_env: api_key_env.clone(),
                    language: language.clone(),
                },
                *dry_run,
            )
            .map_err(CliError::operation),
        DaemonConfigCommand::ClearTranscription { dry_run } => registry
            .clear_transcription(*dry_run)
            .map_err(CliError::operation),
        DaemonConfigCommand::SetBotUser {
            telegram_id,
            wiki,
            default_wiki,
            profile,
            reminders,
            alerts,
            digest,
            hub_human,
            quiet_hours,
            dry_run,
        } => bot_user(
            *telegram_id,
            wiki,
            default_wiki.as_deref(),
            profile,
            BotUserDeliveries {
                reminders: *reminders,
                alerts: *alerts,
                digest: digest.clone(),
                hub_human: hub_human.clone(),
                quiet_hours: quiet_hours.clone(),
            },
        )
        .and_then(|user| {
            registry
                .set_bot_user(user, *dry_run)
                .map_err(CliError::operation)
        }),
        DaemonConfigCommand::RemoveBotUser {
            telegram_id,
            dry_run,
        } => registry
            .remove_bot_user(*telegram_id, *dry_run)
            .map_err(CliError::operation),
        _ => return None,
    };
    Some(result)
}

/// What the bot sends a user unprompted.
struct BotUserDeliveries {
    reminders: bool,
    alerts: bool,
    digest: Option<String>,
    hub_human: Option<String>,
    quiet_hours: Option<String>,
}

fn bot_user(
    telegram_id: i64,
    wiki: &[String],
    default_wiki: Option<&str>,
    profile: &str,
    deliveries: BotUserDeliveries,
) -> Result<DaemonBotUser, CliError> {
    Ok(DaemonBotUser {
        telegram_id,
        vaults: parse_worker_wikis(wiki)?,
        default_vault: default_wiki
            .map(WikiId::parse)
            .transpose()
            .map_err(CliError::operation)?,
        profile: profile.to_string(),
        reminders: deliveries.reminders,
        alerts: deliveries.alerts,
        digest: deliveries.digest,
        hub_human: deliveries.hub_human,
        quiet_hours: deliveries.quiet_hours,
    })
}

fn handle_notification_config(
    context: &DaemonProcessContext,
    command: &DaemonConfigCommand,
) -> Option<Result<DaemonConfig, CliError>> {
    let result = match command {
        DaemonConfigCommand::SetNotifications {
            desktop,
            network_mode,
            network_count,
            network_minutes,
            transient_minutes,
            reminders,
            dry_run,
        } => context.registry.set_notification_policy(
            vulcan_daemon::registry::NotificationPolicyChange {
                desktop: *desktop,
                network_mode: network_mode.map(|mode| match mode {
                    NetworkNotificationModeArg::Immediate => NetworkNotificationMode::Immediate,
                    NetworkNotificationModeArg::Ignore => NetworkNotificationMode::Ignore,
                    NetworkNotificationModeArg::Count => NetworkNotificationMode::Count,
                    NetworkNotificationModeArg::Duration => NetworkNotificationMode::Duration,
                }),
                network_failure_count: *network_count,
                network_failure_minutes: *network_minutes,
                transient_minutes: *transient_minutes,
                reminders: *reminders,
            },
            *dry_run,
        ),
        DaemonConfigCommand::SetNotificationWebhook {
            name,
            url,
            format,
            token_env,
            secret_env,
            events,
            hub_human,
            dry_run,
        } => context.registry.set_notification_webhook(
            DaemonWebhookNotificationConfig {
                name: name.clone(),
                url: url.clone(),
                format: match format {
                    DaemonWebhookFormatArg::Json => DaemonWebhookFormat::Json,
                    DaemonWebhookFormatArg::Ntfy => DaemonWebhookFormat::Ntfy,
                },
                token_env: token_env.clone(),
                secret_env: secret_env.clone(),
                events: webhook_events(events, hub_human.is_some()),
                hub_human: hub_human.clone(),
            },
            *dry_run,
        ),
        DaemonConfigCommand::SetNotificationCommand {
            name,
            program,
            args,
            events,
            dry_run,
        } => context.registry.set_notification_command(
            DaemonCommandNotificationConfig {
                name: name.clone(),
                program: program.clone(),
                args: args.clone(),
                events: notification_events(events),
            },
            *dry_run,
        ),
        DaemonConfigCommand::RemoveNotificationSink { name, dry_run } => {
            context.registry.remove_notification_sink(name, *dry_run)
        }
        _ => return None,
    };
    Some(result.map_err(CliError::operation))
}

/// A webhook's events: with a hub person, the hub event (alone unless
/// others are named) is added.
fn webhook_events(events: &[NotificationEventArg], hub: bool) -> Vec<NotificationEvent> {
    if !hub {
        return notification_events(events);
    }
    let mut selected = if events.is_empty() {
        Vec::new()
    } else {
        notification_events(events)
    };
    if !selected.contains(&NotificationEvent::Hub) {
        selected.push(NotificationEvent::Hub);
    }
    selected
}

/// The events a sink receives: those named, or sync alerts by default.
fn notification_events(events: &[NotificationEventArg]) -> Vec<NotificationEvent> {
    if events.is_empty() {
        return vec![NotificationEvent::Sync];
    }
    let mut selected = Vec::new();
    for event in events {
        let event = match event {
            NotificationEventArg::Sync => NotificationEvent::Sync,
            NotificationEventArg::IntegrationRouteCompleted => {
                NotificationEvent::IntegrationRouteCompleted
            }
            NotificationEventArg::IntegrationRouteFailed => {
                NotificationEvent::IntegrationRouteFailed
            }
            NotificationEventArg::Hub => NotificationEvent::Hub,
        };
        if !selected.contains(&event) {
            selected.push(event);
        }
    }
    selected
}

const fn daemon_agent_kind(kind: DaemonAgentKindArg) -> DaemonAgentKind {
    match kind {
        DaemonAgentKindArg::Resolution => DaemonAgentKind::Resolution,
        DaemonAgentKindArg::Semantic => DaemonAgentKind::Semantic,
    }
}

fn print_config(output: OutputFormat, config: &DaemonConfig) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(config);
    }
    print!(
        "{}",
        toml::to_string_pretty(config).map_err(CliError::operation)?
    );
    Ok(())
}

fn start_foreground(
    cli: &Cli,
    context: &DaemonProcessContext,
    child: bool,
) -> Result<(), CliError> {
    let daemon_context = context.clone();
    let (sender, receiver) = mpsc::channel();
    let daemon = thread::spawn(move || {
        let result = run_daemon_foreground_with_services(&daemon_context, &resident_mcp_services);
        let _ = sender.send(result);
    });
    let status = wait_until_ready(context, &receiver)?;
    if !child {
        print_start(cli.output, false, None, None, &status)?;
    }
    daemon
        .join()
        .map_err(|_| CliError::operation("daemon process runtime panicked"))?;
    receiver
        .recv()
        .map_err(CliError::operation)?
        .map_err(CliError::operation)
}

fn resident_mcp_services(
    context: &DaemonProcessContext,
    config: &DaemonConfig,
    scheduler: &Arc<MutationScheduler>,
) -> Result<Vec<ServiceRegistration>, String> {
    #[cfg(feature = "oauth")]
    {
        if config.mcp_remotes.is_empty() {
            return Ok(Vec::new());
        }
        crate::mcp::resident_named_mcp_service(
            context,
            &config.mcp_remotes,
            Arc::clone(scheduler),
            tokio::runtime::Handle::current(),
        )
        .map(|service| service.into_iter().collect())
        .map_err(|error| error.message)
    }
    #[cfg(not(feature = "oauth"))]
    {
        let _ = (context, scheduler);
        if config.mcp_remotes.is_empty() {
            Ok(Vec::new())
        } else {
            Err(
                "resident named MCP remotes require a build with the `oauth` feature enabled"
                    .to_string(),
            )
        }
    }
}

fn start_detached(cli: &Cli, context: &DaemonProcessContext) -> Result<(), CliError> {
    let (pid, log_path, status) = spawn_detached(cli, context)?;
    print_start(cli.output, true, Some(pid), Some(&log_path), &status)
}

/// Starts the daemon in the background and waits until it is ready.
pub(crate) fn spawn_detached(
    cli: &Cli,
    context: &DaemonProcessContext,
) -> Result<(u32, PathBuf, DaemonStatusReport), CliError> {
    let current = daemon_status(context).map_err(CliError::operation)?;
    if current.running {
        return Err(CliError::operation("the Vulcan daemon is already running"));
    }
    let daemon_dir = context.state_root.join("daemon");
    fs::create_dir_all(&daemon_dir).map_err(CliError::operation)?;
    let log_path = daemon_dir.join("daemon.log");
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(CliError::operation)?;
    let error_log = log.try_clone().map_err(CliError::operation)?;
    let executable = std::env::current_exe().map_err(CliError::operation)?;
    let mut command = Command::new(executable);
    command
        .args(detached_child_args(context.verbosity, cli.color))
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(error_log));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        // Keep the long-running child independent of the invoking console and
        // its captured process group. These are the Win32 DETACHED_PROCESS and
        // CREATE_NEW_PROCESS_GROUP flags, respectively.
        command.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    let mut child = command.spawn().map_err(CliError::operation)?;
    let status = wait_until_ready_child(context, &mut child, &log_path)?;
    Ok((child.id(), log_path, status))
}

fn wait_until_ready(
    context: &DaemonProcessContext,
    result: &mpsc::Receiver<Result<(), vulcan_daemon::process::DaemonProcessError>>,
) -> Result<DaemonStatusReport, CliError> {
    let deadline = Instant::now() + DAEMON_READINESS_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(result) = result.try_recv() {
            return result
                .map(|()| unreachable!("daemon stopped before readiness"))
                .map_err(CliError::operation);
        }
        if let Ok(status) = daemon_status(context) {
            if status.running {
                return Ok(status);
            }
        }
        thread::sleep(DAEMON_READINESS_POLL_INTERVAL);
    }
    Err(CliError::operation(format!(
        "daemon did not become ready within {} seconds",
        DAEMON_READINESS_TIMEOUT.as_secs()
    )))
}

fn wait_until_ready_child(
    context: &DaemonProcessContext,
    child: &mut std::process::Child,
    log_path: &Path,
) -> Result<DaemonStatusReport, CliError> {
    let deadline = Instant::now() + DAEMON_READINESS_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().map_err(CliError::operation)? {
            let log = read_log_tail(log_path);
            let detail = if log.is_empty() {
                String::new()
            } else {
                format!("\ndaemon log:\n{log}")
            };
            return Err(CliError::operation(format!(
                "detached daemon exited before readiness with {status}{detail}"
            )));
        }
        if let Ok(status) = daemon_status(context) {
            if status.running {
                return Ok(status);
            }
        }
        thread::sleep(DAEMON_READINESS_POLL_INTERVAL);
    }
    Err(CliError::operation(format!(
        "detached daemon did not become ready within {} seconds",
        DAEMON_READINESS_TIMEOUT.as_secs()
    )))
}

/// Reads the tail of the detached daemon log so a premature child exit reports
/// the daemon's own startup error instead of only the exit status.
fn read_log_tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(metadata) = fs::metadata(path) else {
        return String::new();
    };
    let start = metadata.len().saturating_sub(DAEMON_LOG_TAIL_BYTES);
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buffer = Vec::new();
    if file.read_to_end(&mut buffer).is_err() {
        return String::new();
    }
    // The bounded seek can land inside a multibyte UTF-8 character. Drop only
    // leading continuation bytes, then preserve any other malformed log bytes
    // lossily so diagnostics are never discarded wholesale.
    let valid_start = buffer
        .iter()
        .position(|byte| byte & 0b1100_0000 != 0b1000_0000)
        .unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[valid_start..])
        .trim_end()
        .to_string()
}

fn print_start(
    output: OutputFormat,
    detached: bool,
    child_pid: Option<u32>,
    log_path: Option<&std::path::Path>,
    status: &DaemonStatusReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(&DaemonStartReport {
            version: status.version,
            detached,
            child_pid,
            log_path,
            status,
        });
    }
    let runtime = status
        .runtime
        .as_ref()
        .ok_or_else(|| CliError::operation("daemon became ready without runtime metadata"))?;
    if detached {
        println!(
            "Vulcan daemon started in the background on {}",
            runtime.bind
        );
        if let Some(path) = log_path {
            println!("Log: {}", path.display());
        }
    } else {
        println!(
            "Vulcan daemon running on {} (press Ctrl-C or use `vulcan daemon stop`)",
            runtime.bind
        );
    }
    Ok(())
}

fn print_missing_vault(path: &Path) {
    if !path.is_dir() {
        println!(
            "    Missing: the directory does not exist; run `vulcan daemon apply` to clone it from its `source`"
        );
    }
}

fn print_status(output: OutputFormat, status: &DaemonStatusReport) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(status);
    }
    if status.running {
        let runtime = status
            .runtime
            .as_ref()
            .ok_or_else(|| CliError::operation("running daemon has no runtime metadata"))?;
        println!(
            "Vulcan daemon is running on {} (pid {}, {} registered wikis)",
            runtime.bind,
            runtime.pid,
            status.registered_wikis.len()
        );
    } else if let Some(runtime) = &status.runtime {
        println!(
            "Vulcan daemon runtime exists on {} (pid {}) but did not answer the authenticated capability probe",
            runtime.bind, runtime.pid
        );
        if let Some(error) = &status.capability_probe_error {
            println!("Probe error: {error}");
        }
    } else {
        println!("Vulcan daemon is stopped");
    }
    if let Some(service) = &status.service {
        if let Some(repair) = &service.repair_command {
            println!(
                "Daemon service definition is missing or stale at {}; repair with `{repair}`",
                service.definition_path.display()
            );
        }
    }
    print_hosted_services(&status.services);
    if status.wiki_statuses.is_empty() {
        println!("Registered wikis: none");
        return Ok(());
    }
    println!("Registered wikis:");
    for wiki in &status.wiki_statuses {
        println!("  {}", wiki.wiki_id);
        println!("    Path: {}", wiki.path.display());
        print_missing_vault(&wiki.path);
        let cache_age = wiki
            .cache
            .completed_unix_ms
            .map_or_else(|| "never completed".to_string(), format_age);
        println!(
            "    Cache: {} (generation {}, {cache_age})",
            cache_freshness_name(wiki.cache.state),
            wiki.cache.generation
        );
        if let Some(error) = &wiki.cache.error {
            println!("    Cache error: {error}");
        }
        if let Some(sync) = &wiki.sync {
            println!(
                "    Sync: {} (source: {})",
                sync_state_name(sync.status.state),
                sync_status_source_name(sync.source)
            );
            let last_attempt = sync
                .last_attempt_unix_ms
                .map_or_else(|| "never attempted by this daemon".to_string(), format_age);
            println!("    Last daemon attempt: {last_attempt}");
            if sync.recovery_required {
                println!("    Recovery required: yes");
            }
            if sync.status.unresolved_conflicts > 0 {
                println!(
                    "    Unresolved conflicts: {}",
                    sync.status.unresolved_conflicts
                );
            }
            if let Some(detail) = &sync.status.detail {
                // Parse errors quote source lines; keep them inside the block.
                println!("    Detail: {}", detail.replace('\n', "\n            "));
            }
        } else {
            println!(
                "    Sync: unavailable ({})",
                wiki.sync_error.as_deref().unwrap_or("unknown error")
            );
        }
    }
    Ok(())
}

const fn cache_freshness_name(
    state: vulcan_daemon::scan_runtime::CacheFreshnessState,
) -> &'static str {
    use vulcan_daemon::scan_runtime::CacheFreshnessState::{
        Dirty, Disabled, Error, Following, Fresh, Unknown,
    };
    match state {
        Disabled => "disabled",
        Unknown => "unknown",
        Dirty => "dirty",
        Fresh => "fresh",
        Following => "following",
        Error => "error",
    }
}

fn print_hosted_services(services: &[vulcan_daemon::host::ServiceStatus]) {
    if services.is_empty() {
        return;
    }
    println!("Hosted services:");
    for service in services {
        println!(
            "  {}: {}{} (starts {}, restarts {})",
            service.id,
            hosted_service_state_name(service.state),
            if service.required { ", required" } else { "" },
            service.start_count,
            service.restart_count
        );
        if let Some(reason) = &service.disabled_reason {
            println!("    Disabled: {reason}");
        }
        if let Some(failure) = &service.last_failure {
            println!(
                "    Last failure [{}]: {}",
                failure.category, failure.detail
            );
        }
    }
}

const fn hosted_service_state_name(
    state: vulcan_daemon::host::ServiceLifecycleState,
) -> &'static str {
    use vulcan_daemon::host::ServiceLifecycleState::{
        Degraded, Disabled, Failed, Ready, Restarting, Starting, Stopped, Stopping,
    };
    match state {
        Disabled => "disabled",
        Starting => "starting",
        Ready => "ready",
        Degraded => "degraded",
        Restarting => "restarting",
        Failed => "failed",
        Stopping => "stopping",
        Stopped => "stopped",
    }
}

fn sync_state_name(state: SyncState) -> &'static str {
    match state {
        SyncState::Clean => "clean",
        SyncState::Dirty => "dirty",
        SyncState::CapturePending => "capture pending",
        SyncState::Capturing => "capturing",
        SyncState::CapturedUnpushed => "captured, not pushed",
        SyncState::Fetching => "fetching",
        SyncState::Fetched => "fetched",
        SyncState::Merging => "merging",
        SyncState::Pushing => "pushing",
        SyncState::Applying => "applying",
        SyncState::Conflicted => "conflicted",
        SyncState::Paused => "paused",
        SyncState::Offline => "offline",
        SyncState::Error => "error",
        SyncState::External => "external",
    }
}

fn sync_status_source_name(source: DaemonSyncStatusSource) -> &'static str {
    match source {
        DaemonSyncStatusSource::Job => "daemon job",
        DaemonSyncStatusSource::Journal => "recovery journal",
        DaemonSyncStatusSource::ApplyMarker => "apply marker",
        DaemonSyncStatusSource::Conflict => "conflict records",
        DaemonSyncStatusSource::Registration => "registration",
        DaemonSyncStatusSource::Idle => "no retained activity",
    }
}

/// `webhook:n8n` as `n8n (webhook)`, the way the sink list names sinks.
fn sink_label(sink_id: &str) -> String {
    match sink_id.split_once(':') {
        Some((kind, name)) => format!("{name} ({kind})"),
        None => sink_id.to_string(),
    }
}

/// A future unix-millisecond time as `now` or `in 5m`.
fn format_until(timestamp_ms: u64) -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(timestamp_ms);
    let seconds = timestamp_ms.saturating_sub(now_ms) / 1_000;
    match seconds {
        0 => "now".to_string(),
        1..=59 => format!("in {seconds}s"),
        60..=3_599 => format!("in {}m", seconds / 60),
        3_600..=86_399 => format!("in {}h", seconds / 3_600),
        _ => format!("in {}d", seconds / 86_400),
    }
}

pub(crate) fn format_age(timestamp_ms: u64) -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(timestamp_ms);
    let seconds = now_ms.saturating_sub(timestamp_ms) / 1_000;
    match seconds {
        0..=59 => format!("{seconds}s ago"),
        60..=3_599 => format!("{}m ago", seconds / 60),
        3_600..=86_399 => format!("{}h ago", seconds / 3_600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

/// The daemon's diagnostic level. Without `-v`/`-q` the level may come from
/// `VULCAN_VERBOSITY` in `daemon.env`, which is only loaded here, after CLI
/// parsing, so installed services on every platform can set it there.
fn daemon_verbosity(cli: &Cli, context: &DaemonProcessContext) -> Result<Verbosity, CliError> {
    if cli.verbose > 0 || cli.quiet || cli.verbosity_default.is_some() {
        return Ok(cli.verbosity());
    }
    let config_directory = context.registry.path().parent().ok_or_else(|| {
        CliError::operation("daemon registry path has no configuration directory")
    })?;
    load_daemon_environment(config_directory).map_err(CliError::operation)?;
    verbosity_from_environment(cli, std::env::var(VERBOSITY_ENV).ok().as_deref())
}

fn verbosity_from_environment(cli: &Cli, value: Option<&str>) -> Result<Verbosity, CliError> {
    let Some(value) = value else {
        return Ok(cli.verbosity());
    };
    let fallback = value
        .parse::<Verbosity>()
        .map_err(|error| CliError::operation(format!("{VERBOSITY_ENV}: {error}")))?;
    Ok(Verbosity::from_flags(cli.verbose, cli.quiet, fallback))
}

/// Arguments for the detached daemon child. The inherited globals must
/// precede the subcommand so the child logs at the same level and color.
fn detached_child_args(verbosity: Verbosity, color: ColorMode) -> Vec<String> {
    let mut args = crate::inherited_global_args(verbosity, color);
    args.extend(["daemon", "start", "--child"].map(String::from));
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_without_named_remotes_adds_no_mcp_listener() {
        let temporary = tempfile::tempdir().expect("temporary state");
        let context = DaemonProcessContext {
            registry: vulcan_daemon::registry::WikiRegistry::at(
                temporary.path().join("daemon.toml"),
            ),
            state_root: temporary.path().join("state"),
            device_identity: vulcan_app::device_identity::DeviceIdentityStore::at(
                temporary.path().join("state/sync/device-identity"),
            ),
            verbosity: Verbosity::Normal,
        };
        let scheduler = Arc::new(
            MutationScheduler::new(MutationSchedulerConfig::default()).expect("scheduler"),
        );
        assert!(
            resident_mcp_services(&context, &DaemonConfig::default(), &scheduler)
                .expect("empty remote registry")
                .is_empty()
        );
    }

    #[test]
    fn daemon_environment_supplies_the_level_only_without_flags() {
        let cli = |args: &[&str]| {
            <Cli as clap::Parser>::try_parse_from(
                [&["vulcan"], args, &["daemon", "start"]].concat(),
            )
            .expect("cli should parse")
        };
        let plain = cli(&[]);
        assert_eq!(
            verbosity_from_environment(&plain, Some("debug")).expect("valid level"),
            Verbosity::Debug
        );
        assert_eq!(
            verbosity_from_environment(&cli(&["-q"]), Some("debug")).expect("valid level"),
            Verbosity::Quiet
        );
        assert!(verbosity_from_environment(&plain, Some("loud")).is_err());
    }

    #[test]
    fn detached_child_preserves_verbose_logging() {
        assert_eq!(
            detached_child_args(Verbosity::Normal, ColorMode::Auto),
            ["daemon", "start", "--child"]
        );
        assert_eq!(
            detached_child_args(Verbosity::Debug, ColorMode::Auto),
            ["-vv", "daemon", "start", "--child"]
        );
        assert_eq!(
            detached_child_args(Verbosity::Quiet, ColorMode::Never),
            ["--quiet", "--color", "never", "daemon", "start", "--child"]
        );
    }

    #[test]
    fn daemon_sync_states_use_readable_human_names() {
        assert_eq!(
            sync_state_name(SyncState::CapturePending),
            "capture pending"
        );
        assert_eq!(
            sync_state_name(SyncState::CapturedUnpushed),
            "captured, not pushed"
        );
        assert_eq!(
            sync_status_source_name(DaemonSyncStatusSource::ApplyMarker),
            "apply marker"
        );
    }

    #[test]
    fn reads_the_tail_of_a_daemon_log_and_tolerates_missing_files() {
        let temporary = tempfile::tempdir().expect("temp dir");
        let log = temporary.path().join("daemon.log");
        assert_eq!(read_log_tail(&log), "");
        std::fs::write(&log, "first line\nlast line\n").expect("log write");
        assert_eq!(read_log_tail(&log), "first line\nlast line");

        let tail_bytes = usize::try_from(DAEMON_LOG_TAIL_BYTES).expect("tail byte length");
        let oversized = format!("{}\nlast", "x".repeat(tail_bytes * 2));
        std::fs::write(&log, oversized).expect("oversized log write");
        let tail = read_log_tail(&log);
        assert!(tail.len() <= tail_bytes);
        assert!(tail.ends_with("last"));

        // Make the bounded seek land on the continuation byte of `é`.
        let split_unicode = format!("é{}", "x".repeat(tail_bytes - 1));
        std::fs::write(&log, split_unicode).expect("split Unicode log write");
        let tail = read_log_tail(&log);
        assert_eq!(tail.len(), tail_bytes - 1);
        assert!(tail.bytes().all(|byte| byte == b'x'));
    }

    #[test]
    fn parses_current_user_sid_from_whoami_csv_output() {
        assert_eq!(
            parse_windows_user_sid("\"WORKSTATION\\alice\",\"S-1-5-21-111-222-333-1001\"\r\n")
                .as_deref(),
            Some("S-1-5-21-111-222-333-1001")
        );
        assert!(parse_windows_user_sid("malformed output").is_none());
        assert!(parse_windows_user_sid("\"user\",\"S-1--5\"").is_none());
    }
}
