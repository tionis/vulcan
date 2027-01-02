use crate::cli::ManagedDirectoryProfileArg;
use crate::output::print_json;
use crate::output::{close_matches, did_you_mean, render_markdown_table, render_table, Cell};
use crate::{Cli, CliError, ClonePlatformArg, OutputFormat, VaultCommand};
use serde::Serialize;
use std::io::IsTerminal as _;
use std::path::Path;
use vulcan_app::sync::GitPlatformProfile;
use vulcan_app::sync_device_files::{ignore_device_files_at_setup, IgnoreDeviceFilesReport};
use vulcan_core::vault_discovery::VAULT_POINTER_FILE_NAME;
use vulcan_core::VaultPaths;
use vulcan_daemon::clone::{
    clone_registered_wiki_with_ssh_command, recover_registered_wiki_git, CloneWikiReport,
    CloneWikiRequest, RecoverWikiGitReport, RecoverWikiGitRequest,
};
use vulcan_daemon::registry::{
    AddWikiRequest, ManagedDirectoryProfile, UpdateWikiRequest, WikiId, WikiRegistration,
    WikiRegistrationStatus, WikiRegistry,
};
use vulcan_daemon::vault_health::{vault_health, VaultHealth, VaultHealthState};

#[derive(Debug, Serialize)]
struct VaultMutationReport<'a> {
    action: &'static str,
    dry_run: bool,
    registry_path: &'a Path,
    wiki: &'a WikiRegistration,
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<vulcan_daemon::registry::ManagedDirectoryCapabilities>,
    #[serde(flatten)]
    setup: &'a SetupSteps,
}

#[derive(Debug, Serialize)]
struct RemovalReport<'a> {
    action: &'static str,
    dry_run: bool,
    registry_path: &'a Path,
    wiki: &'a WikiRegistration,
    removal: &'a RemovalImpact,
}

/// What a removed registration carried on this device.
#[derive(Debug, Serialize)]
struct RemovalImpact {
    /// Whether the generated identities were discarded (`--forget`).
    identities_forgotten: bool,
    /// API tokens issued for the registration.
    api_tokens: usize,
    /// The address the vault's own MCP remote listened on.
    #[serde(skip_serializing_if = "Option::is_none")]
    served_remote: Option<String>,
}

impl RemovalImpact {
    fn of(wiki: &WikiRegistration, forget: bool) -> Self {
        let api_tokens = vulcan_daemon::process::DaemonProcessContext::user_default()
            .ok()
            .and_then(|context| {
                vulcan_daemon::api_tokens::ApiTokenStore::at(&context.state_root)
                    .list()
                    .ok()
            })
            .map_or(0, |tokens| {
                tokens
                    .iter()
                    .filter(|token| token.registration_id == wiki.registration_id)
                    .count()
            });
        Self {
            identities_forgotten: forget,
            api_tokens,
            served_remote: wiki.mcp_remote.as_ref().map(|remote| remote.bind.clone()),
        }
    }

    fn print(&self, id: &str) {
        if let Some(bind) = &self.served_remote {
            println!("It served its MCP remote on {bind}; that listener stops.");
        }
        if self.identities_forgotten {
            if self.api_tokens > 0 {
                println!(
                    "Its identity is forgotten: {} API token(s) and its remote's keys and grants no longer work.",
                    self.api_tokens
                );
            }
            return;
        }
        // Only mention what re-adding would actually bring back.
        let mut kept = Vec::new();
        if self.api_tokens > 0 {
            kept.push(format!("{} API token(s)", self.api_tokens));
        }
        if self.served_remote.is_some() {
            kept.push("its MCP remote's keys and grants".to_string());
        }
        if !kept.is_empty() {
            println!(
                "Its identity stays on this device: `vulcan vault add {id} <path>` brings back {}; `vulcan vault remove {id} --forget` or `vulcan daemon apply --prune` discards it.",
                kept.join(" and ")
            );
        }
        if let Some(bind) = &self.served_remote {
            println!("Re-adding does not serve the remote again; also run `vulcan vault set {id} --serve-remote {bind}`.");
        }
    }
}

#[derive(Debug, Serialize)]
struct GitInitReport {
    path: std::path::PathBuf,
    initialized: bool,
    dry_run: bool,
}

/// The steps that follow registering a vault for sync. None of them fails
/// the add or clone; an error is reported next to the registration.
#[derive(Debug, Default, Serialize)]
struct SetupSteps {
    /// `--git-init`: whether a repository was created (or, in a dry run,
    /// would be).
    #[serde(skip_serializing_if = "Option::is_none")]
    git_init: Option<GitInitReport>,
    /// A Git-sync registration whose directory is not a repository yet;
    /// enrollment is skipped until it is one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    not_a_git_repository: bool,
    /// No backend was asked for and the directory is not a Git repository,
    /// so it was registered without Vulcan sync.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    registered_without_sync: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    enroll: Option<vulcan_app::vault_enroll::EnrollReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    enroll_error: Option<String>,
    /// `.gitignore` entries for Obsidian's per-device files.
    #[serde(skip_serializing_if = "Option::is_none")]
    device_files: Option<IgnoreDeviceFilesReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_files_error: Option<String>,
}

impl SetupSteps {
    /// Ignores Obsidian's per-device files in a vault that is set up for Git
    /// sync, unless `keep` asks to go on syncing them. Setting up sync is the
    /// explicit moment for this; later syncs never edit the `.gitignore`.
    fn ignore_device_files(&mut self, wiki: &WikiRegistration, keep: bool, dry_run: bool) {
        if keep || wiki.sync_backend.as_deref() != Some("git") {
            return;
        }
        match ignore_device_files_at_setup(&VaultPaths::new(&wiki.path), dry_run) {
            Ok(report) => self.device_files = report,
            Err(error) => self.device_files_error = Some(error.to_string()),
        }
    }

    fn print(&self, wiki: &str) {
        if let Some(report) = &self.git_init {
            match (report.initialized, report.dry_run) {
                (true, false) => println!("Created a Git repository at {}.", report.path.display()),
                (true, true) => println!(
                    "Would create a Git repository at {}.",
                    report.path.display()
                ),
                (false, _) => println!("{} is already in a Git repository.", report.path.display()),
            }
        }
        if self.registered_without_sync {
            println!("Not a Git repository, so Vulcan does not sync it; another tool such as Syncthing may replicate it.");
            println!("To sync it with Git, create a repository with an `origin` remote, then run `vulcan vault set {wiki} --sync-backend git` and `vulcan vault enroll {wiki}`.");
        }
        if self.not_a_git_repository {
            println!("Not a Git repository yet, so Git sync cannot run and the device key was not enrolled.");
            println!("Create one (`git init`, or `vault add --git-init` next time), add the `origin` remote, then run `vulcan vault enroll {wiki}`.");
        }
        print_enrollment(self.enroll.as_ref(), self.enroll_error.as_deref(), wiki);
        if let Some(report) = self.device_files.as_ref().filter(|r| !r.added.is_empty()) {
            println!(
                "{} {} to {} so each device keeps its own Obsidian layout (--keep-device-files skips this).",
                if report.dry_run { "Would add" } else { "Added" },
                report.added.join(", "),
                report.gitignore
            );
        }
        if let Some(report) = self
            .device_files
            .as_ref()
            .filter(|r| !r.untracked.is_empty())
        {
            println!(
                "{} {} from the index; commit the change to stop sharing {}.",
                if report.dry_run {
                    "Would remove"
                } else {
                    "Removed"
                },
                report.untracked.join(", "),
                if report.untracked.len() == 1 {
                    "it"
                } else {
                    "them"
                }
            );
        }
        if let Some(error) = &self.device_files_error {
            println!("Could not ignore per-device Obsidian files: {error}");
            println!("Run `vulcan sync doctor {wiki} --fix` to retry.");
        }
    }
}

#[derive(Debug, Serialize)]
struct VaultListReport<'a> {
    registry_path: &'a Path,
    group: Option<&'a str>,
    /// Whether a daemon answered; without one, health comes from durable
    /// state alone.
    daemon_running: bool,
    wikis: Vec<VaultWithHealth<'a>>,
}

#[derive(Debug, Serialize)]
struct VaultWithHealth<'a> {
    #[serde(flatten)]
    wiki: &'a WikiRegistrationStatus,
    health: VaultHealth,
}

/// Each registration's health, read from the daemon's operational status:
/// live from a running daemon, otherwise reconstructed from its ledger and
/// sync state. When even that cannot be read, health rests on the
/// registration alone.
fn registration_health(wikis: &[WikiRegistrationStatus]) -> (bool, Vec<VaultHealth>) {
    let status = vulcan_daemon::process::DaemonProcessContext::user_default()
        .ok()
        .and_then(|context| vulcan_daemon::process::daemon_status(&context).ok());
    let running = status.as_ref().is_some_and(|status| status.running);
    let failures = vulcan_app::sync_failures::SyncFailureLog::user_default()
        .and_then(|log| log.read().ok())
        .unwrap_or_default();
    let health = wikis
        .iter()
        .map(|wiki| {
            let operational = status.as_ref().and_then(|status| {
                status
                    .wiki_statuses
                    .iter()
                    .find(|candidate| candidate.wiki_id == wiki.registration.id.as_str())
            });
            let mut health = vault_health(wiki, operational);
            health.attach_last_failure(wiki.registration.id.as_str(), &failures);
            health
        })
        .collect();
    (running, health)
}

fn health_label(health: &VaultHealth) -> String {
    let state = serde_json::to_value(health.state)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
        .replace('_', " ");
    if health.unresolved_conflicts > 0 {
        format!("{state} ({} conflicts)", health.unresolved_conflicts)
    } else {
        state
    }
}

pub(crate) fn handle_vault_command(cli: &Cli, command: &VaultCommand) -> Result<(), CliError> {
    let registry = WikiRegistry::user_default().map_err(CliError::operation)?;
    let existing_id = match command {
        VaultCommand::Show { id }
        | VaultCommand::Set { id, .. }
        | VaultCommand::Remove { id, .. }
        | VaultCommand::RecoverGit { id, .. }
        | VaultCommand::Enroll { id: Some(id), .. }
        | VaultCommand::Token(
            crate::cli::VaultTokenCommand::Create { id, .. }
            | crate::cli::VaultTokenCommand::List { id: Some(id) },
        ) => Some(id),
        _ => None,
    };
    if let Some(id) = existing_id {
        ensure_registered(&registry, id)?;
    }
    match command {
        VaultCommand::Clone { .. } => handle_clone(cli, &registry, command),
        VaultCommand::Enroll { .. } => {
            crate::commands::enroll::handle_vault_enroll(cli, &registry, command)
        }
        VaultCommand::RecoverGit {
            id,
            remote,
            dry_run,
        } => {
            let report = recover_registered_wiki_git(
                &registry,
                &RecoverWikiGitRequest {
                    id: parse_id(id)?,
                    source: remote.clone(),
                },
                *dry_run,
            )
            .map_err(CliError::operation)?;
            print_recovery(cli.output, &report)
        }
        VaultCommand::Add { .. } => handle_add(cli, &registry, command),
        VaultCommand::List { group } => {
            let wikis = registry
                .list(group.as_deref())
                .map_err(CliError::operation)?;
            print_list(cli, &registry, group.as_deref(), &wikis)
        }
        VaultCommand::Discover { dirs } => {
            let report = vulcan_daemon::vault_scan::discover_vaults(&registry, dirs)
                .map_err(CliError::operation)?;
            print_discovery(cli.output, &registry, dirs.is_empty(), &report)
        }
        VaultCommand::ScanDir(command) => handle_scan_dir_command(cli, &registry, command),
        VaultCommand::Show { id } => {
            let wiki = registry.show(&parse_id(id)?).map_err(CliError::operation)?;
            print_show(cli, &wiki)
        }
        VaultCommand::Set { .. } => handle_set(cli, &registry, command),
        VaultCommand::Token(command) => handle_token_command(cli, &registry, command),
        VaultCommand::Remove {
            id,
            forget,
            dry_run,
        } => {
            let wiki = registry
                .remove(&parse_id(id)?, *dry_run, *forget)
                .map_err(CliError::operation)?;
            let impact = RemovalImpact::of(&wiki, *forget);
            if cli.output == OutputFormat::Json {
                return print_json(&RemovalReport {
                    action: "remove",
                    dry_run: *dry_run,
                    registry_path: registry.path(),
                    wiki: &wiki,
                    removal: &impact,
                });
            }
            print_mutation(
                cli.output,
                "remove",
                *dry_run,
                &registry,
                &wiki,
                &SetupSteps::default(),
            )?;
            impact.print(&wiki.id.to_string());
            Ok(())
        }
    }
}

/// A token in a listing, with the wiki it serves now.
#[derive(Debug, serde::Serialize)]
struct TokenListing {
    #[serde(flatten)]
    token: vulcan_daemon::api_tokens::ApiTokenSummary,
    /// The registration this token was issued for no longer exists.
    orphaned: bool,
}

fn handle_token_command(
    cli: &Cli,
    registry: &WikiRegistry,
    command: &crate::cli::VaultTokenCommand,
) -> Result<(), CliError> {
    use crate::cli::VaultTokenCommand;
    use vulcan_daemon::api_tokens::{ApiTokenScope, ApiTokenStore};

    let context = vulcan_daemon::process::DaemonProcessContext::user_default()
        .map_err(CliError::operation)?;
    let store = ApiTokenStore::at(&context.state_root);
    match command {
        VaultTokenCommand::Create {
            id,
            label,
            feed,
            read_only,
            notify,
            forward,
            device,
            replace,
            person,
            may_alert,
            per_hour,
            dry_run,
        } => {
            let wiki = registry.show(&parse_id(id)?).map_err(CliError::operation)?;
            if (person.is_some() || *may_alert) && !*notify && !*forward {
                return Err(CliError::operation(
                    "`--person` and `--may-alert` apply to `--notify` and `--forward` tokens",
                ));
            }
            let kind = match (*notify, *forward, person.as_deref(), device.as_deref()) {
                (true, _, Some(person), _) => TokenKind::Notify {
                    person,
                    may_alert: *may_alert,
                    per_hour: *per_hour,
                },
                (_, true, Some(person), Some(device)) => TokenKind::Forward {
                    device,
                    person,
                    may_alert: *may_alert,
                    replace: *replace,
                },
                _ if *feed => TokenKind::Plain(ApiTokenScope::Feed),
                _ if *read_only => TokenKind::Plain(ApiTokenScope::Read),
                _ => TokenKind::Plain(ApiTokenScope::Vault),
            };
            let (scope, created, replaced) = issue_token(
                &store,
                &wiki.registration,
                label.as_deref(),
                &kind,
                *dry_run,
            )?;
            if cli.output == OutputFormat::Json {
                return print_json(&vulcan_daemon::api_tokens::CreatedForwardToken {
                    created,
                    replaced,
                });
            }
            print_created_token(scope, &created, wiki.registration.id.as_str());
            print_replaced_tokens(&replaced, *dry_run);
            Ok(())
        }
        VaultTokenCommand::List { id } => list_tokens(cli, registry, &store, id.as_deref()),
        VaultTokenCommand::Revoke {
            scope: Some(scope),
            dry_run,
            ..
        } => revoke_token_scope(cli, &store, *scope, *dry_run),
        VaultTokenCommand::Revoke {
            token_id: Some(token_id),
            dry_run,
            ..
        } => {
            let id = ulid::Ulid::from_string(token_id).map_err(|error| {
                CliError::operation(format!("invalid API token ID `{token_id}`: {error}"))
            })?;
            let revoked = store.revoke(id, *dry_run).map_err(CliError::operation)?;
            if cli.output == OutputFormat::Json {
                return print_json(&serde_json::json!({
                    "revoked": revoked,
                    "dry_run": dry_run,
                }));
            }
            if *dry_run {
                println!(
                    "Would revoke API token {} for `{}`.",
                    revoked.id, revoked.wiki_id
                );
            } else {
                println!(
                    "Revoked API token {} for `{}`.",
                    revoked.id, revoked.wiki_id
                );
            }
            print_forget_hint(std::slice::from_ref(&revoked));
            Ok(())
        }
        VaultTokenCommand::Revoke { .. } => {
            Err(CliError::operation("give a token ID or `--scope`"))
        }
    }
}

/// `vault token revoke --scope`: every token of one scope, in every vault.
fn revoke_token_scope(
    cli: &Cli,
    store: &vulcan_daemon::api_tokens::ApiTokenStore,
    scope: crate::cli::ApiTokenScopeArg,
    dry_run: bool,
) -> Result<(), CliError> {
    use crate::cli::ApiTokenScopeArg;
    use vulcan_daemon::api_tokens::ApiTokenScope;
    let scope = match scope {
        ApiTokenScopeArg::Vault => ApiTokenScope::Vault,
        ApiTokenScopeArg::Read => ApiTokenScope::Read,
        ApiTokenScopeArg::Feed => ApiTokenScope::Feed,
        ApiTokenScopeArg::Notify => ApiTokenScope::Notify,
        ApiTokenScopeArg::Forward => ApiTokenScope::Forward,
    };
    let revoked = store
        .revoke_scope(scope, dry_run)
        .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&serde_json::json!({
            "revoked": revoked,
            "dry_run": dry_run,
        }));
    }
    let verb = if dry_run { "Would revoke" } else { "Revoked" };
    println!(
        "{verb} {} {} token{}.",
        revoked.len(),
        scope.as_str(),
        if revoked.len() == 1 { "" } else { "s" }
    );
    for token in &revoked {
        println!("  {} for `{}`", token.id, token.wiki_id);
    }
    print_forget_hint(&revoked);
    Ok(())
}

/// After revoking device tokens for good: the devices' state stays on this
/// device until forgotten.
fn print_forget_hint(revoked: &[vulcan_daemon::api_tokens::ApiTokenSummary]) {
    for forward in revoked.iter().filter_map(|token| token.forward.as_ref()) {
        println!(
            "Device `{0}` keeps its state here; `vulcan notify devices forget {0}` removes it.",
            forward.device
        );
    }
}

/// The device tokens a `--replace` revoked, or would revoke.
fn print_replaced_tokens(replaced: &[vulcan_daemon::api_tokens::ApiTokenSummary], dry_run: bool) {
    for token in replaced {
        println!(
            "{} the device's previous token {}.",
            if dry_run { "Would revoke" } else { "Revoked" },
            token.id
        );
    }
}

/// Tells a person the token `vault token create` made, or would make.
fn print_created_token(
    scope: vulcan_daemon::api_tokens::ApiTokenScope,
    created: &vulcan_daemon::api_tokens::CreatedApiToken,
    wiki_id: &str,
) {
    use vulcan_daemon::api_tokens::ApiTokenScope;
    match &created.token {
        Some(token) => {
            println!(
                "Created {} token {} for `{}`.",
                scope_noun(scope),
                created.summary.id,
                wiki_id
            );
            println!("{token}");
            println!("This is the only time the token is shown; store it in the client now.");
            if scope == ApiTokenScope::Feed {
                println!(
                    "Subscribe to /{wiki_id}/tasks.ics?token=<token> on the daemon, or give the token as the password."
                );
            }
            if scope == ApiTokenScope::Notify {
                println!(
                    "Send notifications to POST <endpoint>/notify/{wiki_id} on the MCP listener with `Authorization: Bearer <token>`."
                );
            }
            if scope == ApiTokenScope::Forward {
                println!(
                    "On the device, put the token in daemon.env and name it in `[notifications.forward]` of daemon.toml (vault = \"{wiki_id}\")."
                );
            }
        }
        None => println!(
            "Would create {} token for `{}`.",
            match scope {
                ApiTokenScope::Feed => "a feed",
                ApiTokenScope::Notify => "a notify",
                ApiTokenScope::Forward => "a device",
                ApiTokenScope::Read => "a read-only",
                ApiTokenScope::Vault => "an API",
            },
            wiki_id
        ),
    }
}

/// The kind of token `vault token create` makes.
enum TokenKind<'a> {
    /// A `vault`, `read` or `feed` token.
    Plain(vulcan_daemon::api_tokens::ApiTokenScope),
    Notify {
        person: &'a str,
        may_alert: bool,
        per_hour: Option<u32>,
    },
    Forward {
        device: &'a str,
        person: &'a str,
        may_alert: bool,
        replace: bool,
    },
}

/// A token `issue_token` made, with the device tokens it replaced.
type IssuedToken = (
    vulcan_daemon::api_tokens::ApiTokenScope,
    vulcan_daemon::api_tokens::CreatedApiToken,
    Vec<vulcan_daemon::api_tokens::ApiTokenSummary>,
);

fn issue_token(
    store: &vulcan_daemon::api_tokens::ApiTokenStore,
    registration: &vulcan_daemon::registry::WikiRegistration,
    label: Option<&str>,
    kind: &TokenKind<'_>,
    dry_run: bool,
) -> Result<IssuedToken, CliError> {
    use vulcan_daemon::api_tokens::{
        ApiTokenScope, ForwardTokenSettings, NotifyTokenSettings, DEFAULT_NOTIFY_PER_HOUR,
    };
    match kind {
        TokenKind::Forward {
            device,
            person,
            may_alert,
            replace,
        } => {
            check_notify_person(&registration.path, person)?;
            store
                .create_forward(
                    registration.registration_id,
                    registration.id.as_str(),
                    label,
                    ForwardTokenSettings {
                        device: (*device).to_string(),
                        person: (*person).to_string(),
                        may_alert: *may_alert,
                    },
                    *replace,
                    dry_run,
                )
                .map(|created| (ApiTokenScope::Forward, created.created, created.replaced))
                .map_err(CliError::operation)
        }
        TokenKind::Notify {
            person,
            may_alert,
            per_hour,
        } => {
            let label =
                label.ok_or_else(|| CliError::operation("a notify token needs `--label`"))?;
            check_notify_person(&registration.path, person)?;
            store
                .create_notify(
                    registration.registration_id,
                    registration.id.as_str(),
                    label,
                    NotifyTokenSettings {
                        person: (*person).to_string(),
                        may_alert: *may_alert,
                        per_hour: per_hour.unwrap_or(DEFAULT_NOTIFY_PER_HOUR),
                    },
                    dry_run,
                )
                .map(|created| (ApiTokenScope::Notify, created, Vec::new()))
                .map_err(CliError::operation)
        }
        TokenKind::Plain(scope) => store
            .create(
                registration.registration_id,
                registration.id.as_str(),
                label,
                *scope,
                dry_run,
            )
            .map(|created| (*scope, created, Vec::new()))
            .map_err(CliError::operation),
    }
}

fn list_tokens(
    cli: &Cli,
    registry: &WikiRegistry,
    store: &vulcan_daemon::api_tokens::ApiTokenStore,
    id: Option<&str>,
) -> Result<(), CliError> {
    use vulcan_daemon::api_tokens::ApiTokenSummary;

    let registrations = registry.load().map_err(CliError::operation)?.vaults;
    let only = id.map(parse_id).transpose()?;
    let tokens = store
        .list()
        .map_err(CliError::operation)?
        .iter()
        .map(|record| {
            let current = registrations
                .iter()
                .find(|wiki| wiki.registration_id == record.registration_id);
            let mut token = ApiTokenSummary::from(record);
            if let Some(current) = current {
                token.wiki_id = current.id.to_string();
            }
            TokenListing {
                token,
                orphaned: current.is_none(),
            }
        })
        .filter(|listing| {
            only.as_ref()
                .is_none_or(|id| listing.token.wiki_id == id.as_str())
        })
        .collect::<Vec<_>>();
    if cli.output == OutputFormat::Json {
        return print_json(&tokens);
    }
    if tokens.is_empty() {
        match id {
            Some(id) => println!(
                "No API tokens for `{id}`. Create one with `vulcan vault token create {id}`."
            ),
            None => println!("No API tokens. Create one with `vulcan vault token create <id>`."),
        }
        return Ok(());
    }
    let palette = crate::AnsiPalette::new(
        cli.output == OutputFormat::Human
            && crate::resolve_use_color(cli.color, std::io::stdout().is_terminal()),
    );
    let rows = tokens
        .iter()
        .map(|listing| {
            let vault = if listing.orphaned {
                format!("{} (removed)", listing.token.wiki_id)
            } else {
                listing.token.wiki_id.clone()
            };
            vec![
                Cell::plain(listing.token.id.to_string()),
                Cell {
                    styled: if listing.orphaned {
                        palette.yellow(&vault)
                    } else {
                        vault.clone()
                    },
                    text: vault,
                },
                Cell::plain(match listing.token.scope {
                    vulcan_daemon::api_tokens::ApiTokenScope::Vault => "api",
                    vulcan_daemon::api_tokens::ApiTokenScope::Read => "read",
                    vulcan_daemon::api_tokens::ApiTokenScope::Feed => "feed",
                    vulcan_daemon::api_tokens::ApiTokenScope::Notify => "notify",
                    vulcan_daemon::api_tokens::ApiTokenScope::Forward => "forward",
                }),
                Cell::plain(crate::commands::daemon::format_age(
                    listing.token.created_unix_ms,
                )),
                Cell::plain(
                    listing
                        .token
                        .label
                        .clone()
                        .unwrap_or_else(|| "-".to_string()),
                ),
            ]
        })
        .collect::<Vec<_>>();
    let mut out = String::new();
    render_table(
        &mut out,
        &["ID", "VAULT", "SCOPE", "CREATED", "LABEL"],
        &rows,
        cli.no_header,
        palette,
    );
    print!("{out}");
    if !cli.no_header && tokens.iter().any(|listing| listing.orphaned) {
        println!(
            "\nTokens of removed vaults work again if the vault is re-added; `vulcan vault token revoke <id>` removes one."
        );
    }
    Ok(())
}

fn scope_noun(scope: vulcan_daemon::api_tokens::ApiTokenScope) -> &'static str {
    match scope {
        vulcan_daemon::api_tokens::ApiTokenScope::Vault => "API",
        vulcan_daemon::api_tokens::ApiTokenScope::Read => "read-only API",
        vulcan_daemon::api_tokens::ApiTokenScope::Feed => "feed",
        vulcan_daemon::api_tokens::ApiTokenScope::Notify => "notify",
        vulcan_daemon::api_tokens::ApiTokenScope::Forward => "device",
    }
}

/// A notify or forward token's person must be declared in the vault's
/// `[notifications.people]`, or nothing it sends would reach anyone.
fn check_notify_person(vault: &std::path::Path, person: &str) -> Result<(), CliError> {
    let people = vulcan_core::load_vault_config(&vulcan_core::VaultPaths::new(vault))
        .config
        .notifications
        .people;
    if people.contains_key(person.trim()) {
        return Ok(());
    }
    Err(CliError::operation(format!(
        "`{person}` is not a person in the vault's `[notifications.people]`"
    )))
}

fn print_recovery(output: OutputFormat, report: &RecoverWikiGitReport) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    if report.dry_run {
        println!(
            "Would recreate the detached Git directory for vault `{}` after preserving {}",
            report.wiki.id,
            report.wiki.work_tree().display()
        );
    } else if let Some(recovery) = &report.recovery {
        println!(
            "Recovered vault `{}`; preserved the materialized vault at {}",
            report.wiki.id, recovery.recovery_ref
        );
    }
    println!("Warning: {}", report.warning);
    Ok(())
}

/// A registration's profile is this device's limit for the vault, so it must
/// resolve from built-ins and the vault's `config.local.toml` alone.
fn check_device_profile(vault: &std::path::Path, name: &str) -> Result<(), CliError> {
    vulcan_core::resolve_device_permission_profile(&vulcan_core::VaultPaths::new(vault), Some(name))
        .map(|_| ())
        .map_err(CliError::operation)
}

fn handle_set(cli: &Cli, registry: &WikiRegistry, command: &VaultCommand) -> Result<(), CliError> {
    let VaultCommand::Set {
        id,
        profile,
        group,
        remove_group,
        permissions_profile,
        clear_permissions_profile,
        serve_remote,
        no_serve_remote,
        sync_backend,
        no_sync,
        path,
        new_id,
        dry_run,
    } = command
    else {
        unreachable!("set handler requires a set command")
    };
    if let Some(path) = path {
        relocate(cli, registry, &parse_id(id)?, path, *dry_run)?;
    }
    let mcp_remote = remote_opt_in(serve_remote.as_deref(), *no_serve_remote)?;
    let permissions = if *clear_permissions_profile {
        Some(None)
    } else {
        permissions_profile.clone().map(Some)
    };
    if let Some(name) = permissions_profile.as_deref() {
        let wiki = registry.show(&parse_id(id)?).map_err(CliError::operation)?;
        check_device_profile(&wiki.registration.path, name)?;
    }
    let wiki = registry
        .update(
            &parse_id(id)?,
            &UpdateWikiRequest {
                sync_backend: if *no_sync {
                    Some("none".to_string())
                } else {
                    sync_backend.clone()
                },
                groups_to_add: group.clone(),
                groups_to_remove: remove_group.clone(),
                permissions_profile: permissions,
                sync_paused: None,
                profile: profile.map(managed_profile),
                execution_trust: None,
                mcp_remote,
            },
            *dry_run,
        )
        .map_err(CliError::operation)?;
    let wiki = match new_id {
        Some(new_id) => registry
            .rename(&wiki.id, &parse_id(new_id)?, *dry_run)
            .map_err(CliError::operation)?,
        None => wiki,
    };
    print_mutation(
        cli.output,
        "set",
        *dry_run,
        registry,
        &wiki,
        &SetupSteps::default(),
    )
}

/// Points a registration at the directory its vault moved to and carries
/// this device's state for it along, checking both before changing either.
fn relocate(
    cli: &Cli,
    registry: &WikiRegistry,
    id: &vulcan_daemon::registry::WikiId,
    path: &Path,
    dry_run: bool,
) -> Result<(), CliError> {
    let state =
        vulcan_app::sync_state::SyncStateStore::user_default().map_err(CliError::operation)?;
    let (before, after) = registry
        .relocate(id, path, true)
        .map_err(CliError::operation)?;
    let relocation = |dry_run| {
        state
            .relocate_vault(&before.path, before.work_tree(), &after.path, dry_run)
            .map_err(CliError::operation)
    };
    relocation(true)?;
    if dry_run {
        return Ok(());
    }
    registry
        .relocate(id, path, false)
        .map_err(CliError::operation)?;
    let moved = relocation(false)?;
    if cli.output != OutputFormat::Json {
        println!(
            "Moved vault `{id}` from {} to {}{}.",
            before.path.display(),
            after.path.display(),
            if moved.moved_vault_local {
                ", with its transport binding"
            } else {
                ""
            }
        );
    }
    Ok(())
}

/// Warns when Git sync would cover a Syncthing folder, or only notes it when
/// the folder keeps `.git` out of Syncthing.
fn report_syncthing_overlap(path: &Path) {
    let Some(folder) = vulcan_app::sync::syncthing_folder_root(path) else {
        return;
    };
    if vulcan_app::sync::syncthing_ignores_git(&folder, path) {
        eprintln!(
            "note: {}",
            vulcan_app::sync::syncthing_git_ignored_note(&folder)
        );
    } else {
        eprintln!(
            "warning: {}",
            vulcan_app::sync::syncthing_overlap_warning(&folder)
        );
    }
}

fn handle_add(cli: &Cli, registry: &WikiRegistry, command: &VaultCommand) -> Result<(), CliError> {
    let VaultCommand::Add {
        id,
        path,
        profile,
        group,
        git_dir,
        git_init,
        permissions_profile,
        sync_backend,
        no_sync,
        no_device_key,
        keep_device_files,
        login,
        dry_run,
    } = command
    else {
        unreachable!("add handler requires an add command")
    };
    if let Some(name) = permissions_profile.as_deref() {
        check_device_profile(path, name)?;
    }
    let mut registered_without_sync = false;
    let request = AddWikiRequest {
        // Recorded so the daemon.toml entry can clone the vault elsewhere.
        source: vulcan_core::git::git_remote_url(path, git_dir.as_deref(), "origin"),
        id: parse_id(id)?,
        path: path.clone(),
        profile: Some(managed_profile(*profile)),
        groups: group.clone(),
        git_dir: git_dir.clone(),
        permissions_profile: permissions_profile.clone(),
        sync_backend: Some(if *no_sync {
            "none".to_string()
        } else if let Some(backend) = sync_backend {
            backend.clone()
        } else if *git_init || git_dir.is_some() || vulcan_core::is_git_repo(path) {
            "git".to_string()
        } else {
            // A plain folder is often replicated by another tool (Syncthing,
            // a cloud drive); registering it for Git sync would only fail.
            registered_without_sync = true;
            "none".to_string()
        }),
        platform_profile: None,
    };
    let mut setup = SetupSteps {
        registered_without_sync,
        ..SetupSteps::default()
    };
    // The repository is created only once the registration is known to be
    // valid, and before it is written, so a failed init registers nothing.
    if *git_init {
        let initialized = if *dry_run {
            !vulcan_core::is_git_repo(path)
        } else {
            registry.add(&request, true).map_err(CliError::operation)?;
            vulcan_core::git::git_init(path).map_err(CliError::operation)?
        };
        setup.git_init = Some(GitInitReport {
            path: std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()),
            initialized,
            dry_run: *dry_run,
        });
    }
    let wiki = registry
        .add(&request, *dry_run)
        .map_err(CliError::operation)?;
    let git_sync = wiki.sync_backend.as_deref() == Some("git");
    if git_sync {
        report_syncthing_overlap(path);
    }
    setup.not_a_git_repository = git_sync
        && !setup
            .git_init
            .as_ref()
            .is_some_and(|report| report.initialized)
        && !WikiRegistrationStatus::from_registration(&wiki).git_repository;
    // A registered Git vault is enrolled with the device key when policy
    // says so; this never fails the add.
    if !(*dry_run || *no_device_key || !git_sync || setup.not_a_git_repository) {
        match crate::commands::enroll::enroll_registered(
            cli,
            &wiki,
            &vulcan_app::vault_enroll::EnrollRequest {
                wiki: wiki.id.to_string(),
                remote: vulcan_app::sync::GitRemote::parse("origin")
                    .map_err(CliError::operation)?,
                no_device_key: false,
                login: crate::commands::enroll::login_policy(*login),
                switch_to_ssh: false,
                dry_run: false,
            },
        ) {
            Ok(report) => setup.enroll = Some(report),
            Err(error) => setup.enroll_error = Some(error.to_string()),
        }
    }
    setup.ignore_device_files(&wiki, *keep_device_files, *dry_run);
    print_mutation(cli.output, "add", *dry_run, registry, &wiki, &setup)
}

fn handle_clone(
    cli: &Cli,
    registry: &WikiRegistry,
    command: &VaultCommand,
) -> Result<(), CliError> {
    let VaultCommand::Clone {
        remote,
        path,
        id,
        profile,
        group,
        git_dir,
        platform,
        permissions_profile,
        no_device_key,
        keep_device_files,
        login,
        dry_run,
    } = command
    else {
        unreachable!("clone handler requires a clone command")
    };
    let id = id.as_deref().map_or_else(
        || {
            path.file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| {
                    CliError::operation("cannot derive a vault ID from the destination; pass --id")
                })
                .and_then(parse_id)
        },
        parse_id,
    )?;
    clone_wiki(
        cli,
        registry,
        CloneCliRequest {
            id,
            profile: managed_profile(*profile),
            remote,
            path,
            groups: group,
            git_dir: git_dir.as_deref(),
            platform: match platform {
                ClonePlatformArg::Native => GitPlatformProfile::native(),
                ClonePlatformArg::AndroidShared => GitPlatformProfile::AndroidShared,
            },
            permissions_profile: permissions_profile.as_deref(),
            no_device_key: *no_device_key,
            keep_device_files: *keep_device_files,
            login: *login,
            dry_run: *dry_run,
        },
    )
}

#[allow(clippy::struct_excessive_bools)] // Mirrors the clone command's flags.
pub(crate) struct CloneCliRequest<'a> {
    pub(crate) id: WikiId,
    pub(crate) profile: ManagedDirectoryProfile,
    pub(crate) remote: &'a str,
    pub(crate) path: &'a Path,
    pub(crate) groups: &'a [String],
    pub(crate) git_dir: Option<&'a Path>,
    pub(crate) platform: GitPlatformProfile,
    pub(crate) permissions_profile: Option<&'a str>,
    /// Treat the transport policy as ambient for this clone.
    pub(crate) no_device_key: bool,
    /// Go on syncing Obsidian's per-device files.
    pub(crate) keep_device_files: bool,
    pub(crate) login: bool,
    pub(crate) dry_run: bool,
}

pub(crate) fn clone_wiki(
    cli: &Cli,
    registry: &WikiRegistry,
    request: CloneCliRequest<'_>,
) -> Result<(), CliError> {
    use crate::commands::enroll::{enroll_registered, login_policy, prepare_clone};
    use vulcan_app::vault_enroll::{CloneTransportRequest, EnrollRequest};
    let wiki_id = request.id.to_string();
    let login = login_policy(request.login);

    // 1. Decide how to authenticate the clone. This never blocks the clone: any
    //    trouble means the user's own credentials are used, as before.
    let transport = if request.no_device_key {
        None
    } else {
        match prepare_clone(
            cli,
            &CloneTransportRequest {
                source: request.remote,
                wiki: &wiki_id,
                no_device_key: false,
                login,
                dry_run: request.dry_run,
            },
            request.path,
            request.permissions_profile,
        ) {
            Ok(report) => Some(report),
            Err(error) => {
                eprintln!(
                    "note: could not prepare device-key transport ({error}); cloning with your own credentials"
                );
                None
            }
        }
    };
    let ssh_command = transport
        .as_ref()
        .and_then(|report| report.ssh_command.clone());

    // 2. Clone and register, with the device key when it is accepted.
    let report = clone_registered_wiki_with_ssh_command(
        registry,
        &CloneWikiRequest {
            id: request.id,
            profile: request.profile,
            source: request.remote.to_string(),
            work_tree: request.path.to_path_buf(),
            git_dir: request.git_dir.map(Path::to_path_buf),
            platform: request.platform,
            groups: request.groups.to_vec(),
            permissions_profile: request.permissions_profile.map(str::to_string),
        },
        request.dry_run,
        ssh_command.as_deref(),
    )
    .map_err(CliError::operation)?;

    // 3. Finish enrollment (bind, register) or report what is pending. A failure
    //    here never undoes the clone.
    let mut setup = SetupSteps::default();
    if !request.dry_run && !request.no_device_key {
        if let Some(wiki) = &report.wiki {
            match enroll_registered(
                cli,
                wiki,
                &EnrollRequest {
                    wiki: wiki_id.clone(),
                    remote: vulcan_app::sync::GitRemote::parse("origin")
                        .map_err(CliError::operation)?,
                    no_device_key: false,
                    login,
                    switch_to_ssh: false,
                    dry_run: false,
                },
            ) {
                Ok(done) => setup.enroll = Some(done),
                Err(error) => setup.enroll_error = Some(error.to_string()),
            }
        }
    }
    // 4. Ignore Obsidian's per-device files. A dry run has no checkout to inspect.
    if let Some(wiki) = report.wiki.as_ref().filter(|_| !request.dry_run) {
        setup.ignore_device_files(wiki, request.keep_device_files, false);
    }
    print_clone(cli.output, &report, transport.as_ref(), &setup)
}

#[derive(Serialize)]
struct CloneOutput<'a> {
    #[serde(flatten)]
    clone: &'a CloneWikiReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    transport: Option<&'a vulcan_app::vault_enroll::CloneTransportReport>,
    #[serde(flatten)]
    setup: &'a SetupSteps,
}

/// Human output for an enrollment that ran after a clone or add: quiet when
/// there was nothing to do, otherwise the steps and what is left.
fn print_enrollment(
    enroll: Option<&vulcan_app::vault_enroll::EnrollReport>,
    enroll_error: Option<&str>,
    wiki: &str,
) {
    use vulcan_app::vault_enroll::EnrollState;
    if let Some(error) = enroll_error {
        println!("Device-key enrollment did not finish: {error}");
        println!("Re-run it with: vulcan vault enroll {wiki}");
    }
    if let Some(report) = enroll.filter(|report| report.state != EnrollState::Skipped) {
        crate::commands::enroll::print_report(report);
    }
}

fn print_clone(
    output: OutputFormat,
    report: &CloneWikiReport,
    transport: Option<&vulcan_app::vault_enroll::CloneTransportReport>,
    setup: &SetupSteps,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(&CloneOutput {
            clone: report,
            transport,
            setup,
        });
    }
    let verb = if report.dry_run {
        "Would clone and register"
    } else {
        "Cloned and registered"
    };
    let path = report
        .wiki
        .as_ref()
        .map_or(&report.proposed_registration.path, |wiki| &wiki.path);
    println!(
        "{verb} vault `{}` at {}",
        report.proposed_registration.id,
        path.display()
    );
    if let Some(wiki) = &report.wiki {
        print_work_tree(wiki);
    } else {
        println!(
            "A {VAULT_POINTER_FILE_NAME} in the cloned repository will select its vault directory."
        );
    }
    if let Some(git_dir) = &report.proposed_registration.git_dir {
        println!("Git directory: {}", git_dir.display());
    }
    if let Some(transport) = transport {
        if transport.device_key {
            println!(
                "{} with the device key.",
                if report.dry_run {
                    "Would clone"
                } else {
                    "Cloned"
                }
            );
        }
        for next in &transport.next_steps {
            println!("  next: {next}");
        }
    }
    setup.print(&report.proposed_registration.id.to_string());
    Ok(())
}

fn print_list(
    cli: &Cli,
    registry: &WikiRegistry,
    group: Option<&str>,
    wikis: &[WikiRegistrationStatus],
) -> Result<(), CliError> {
    let (daemon_running, health) = registration_health(wikis);
    if cli.output == OutputFormat::Json {
        return print_json(&VaultListReport {
            registry_path: registry.path(),
            group,
            daemon_running,
            wikis: wikis
                .iter()
                .zip(health)
                .map(|(wiki, health)| VaultWithHealth { wiki, health })
                .collect(),
        });
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let palette = crate::AnsiPalette::new(
        cli.output == OutputFormat::Human
            && crate::resolve_use_color(cli.color, std::io::stdout().is_terminal()),
    );
    print!(
        "{}",
        render_vault_list(
            wikis,
            &health,
            &VaultListStyle {
                markdown: cli.output == OutputFormat::Markdown,
                no_header: cli.no_header,
                palette,
                home: home.as_deref(),
                group,
                daemon_running,
            },
        )
    );
    Ok(())
}

/// How `vault list` renders for people.
struct VaultListStyle<'a> {
    markdown: bool,
    no_header: bool,
    palette: crate::AnsiPalette,
    home: Option<&'a Path>,
    group: Option<&'a str>,
    daemon_running: bool,
}

fn render_vault_list(
    wikis: &[WikiRegistrationStatus],
    health: &[VaultHealth],
    style: &VaultListStyle<'_>,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if wikis.is_empty() {
        if let Some(group) = style.group {
            let _ = writeln!(out, "No vaults in group `{group}`.");
        } else {
            out.push_str("No vaults registered on this device.\n");
            out.push_str(
                "Register one with `vulcan vault add <id> <path>`, clone one with `vulcan vault clone <url> <path>`, or find some with `vulcan vault discover`.\n",
            );
        }
        return out;
    }
    let headers = [
        "ID",
        "KIND",
        "SYNC",
        "STATUS",
        "LAST SYNC",
        "GROUPS",
        "PATH",
    ];
    let rows = wikis
        .iter()
        .zip(health)
        .map(|(wiki, health)| {
            let status = health_label(health);
            vec![
                Cell::plain(wiki.registration.id.as_str()),
                Cell::plain(kind_label(wiki)),
                Cell::plain(sync_label(wiki)),
                Cell {
                    styled: color_health(style.palette, health.state, &status),
                    text: status,
                },
                Cell::plain(
                    health
                        .last_sync_attempt_unix_ms
                        .map_or_else(|| "-".to_string(), crate::commands::daemon::format_age),
                ),
                Cell::plain(if wiki.registration.groups.is_empty() {
                    "-".to_string()
                } else {
                    wiki.registration.groups.join(",")
                }),
                // Piped (`--no-header`) output keeps absolute paths.
                Cell::plain(if style.no_header {
                    wiki.registration.path.display().to_string()
                } else {
                    display_path(&wiki.registration.path, style.home)
                }),
            ]
        })
        .collect::<Vec<_>>();
    if style.markdown {
        render_markdown_table(&mut out, &headers, &rows);
    } else {
        render_table(&mut out, &headers, &rows, style.no_header, style.palette);
    }
    if style.no_header {
        return out;
    }
    let attention = wikis
        .iter()
        .zip(health)
        .filter_map(|(wiki, health)| next_step(wiki, health).map(|step| (wiki, step)))
        .collect::<Vec<_>>();
    out.push('\n');
    let _ = writeln!(
        out,
        "{} vault{}{}; daemon {}.",
        wikis.len(),
        if wikis.len() == 1 { "" } else { "s" },
        style
            .group
            .map_or_else(String::new, |group| format!(" in group `{group}`")),
        if style.daemon_running {
            "running"
        } else {
            "not running, so sync status is from the last recorded run"
        }
    );
    for (wiki, step) in attention {
        let _ = writeln!(out, "  {}: {step}", wiki.registration.id);
    }
    out
}

fn kind_label(wiki: &WikiRegistrationStatus) -> &'static str {
    match wiki.registration.profile {
        ManagedDirectoryProfile::Knowledge => "notes",
        ManagedDirectoryProfile::FilesOnly => "files",
    }
}

fn sync_label(wiki: &WikiRegistrationStatus) -> String {
    let backend = match wiki.registration.sync_backend.as_deref() {
        // Registered with --no-sync: another tool replicates it, if any.
        Some("none") => return "external".to_string(),
        Some(backend) => backend,
        None => "-",
    };
    if wiki.registration.sync_paused {
        format!("{backend}, paused")
    } else {
        backend.to_string()
    }
}

fn color_health(palette: crate::AnsiPalette, state: VaultHealthState, label: &str) -> String {
    match state {
        VaultHealthState::Healthy => palette.green(label),
        VaultHealthState::Syncing => palette.cyan(label),
        VaultHealthState::Paused | VaultHealthState::Offline | VaultHealthState::Unindexed => {
            palette.yellow(label)
        }
        VaultHealthState::Missing
        | VaultHealthState::Conflicted
        | VaultHealthState::RecoveryRequired
        | VaultHealthState::Failing => palette.red(label),
    }
}

/// `path` with the home directory shortened to `~`.
fn display_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// What to run next for a vault that needs attention.
fn next_step(wiki: &WikiRegistrationStatus, health: &VaultHealth) -> Option<String> {
    let id = wiki.registration.id.as_str();
    Some(match health.state {
        VaultHealthState::Healthy | VaultHealthState::Syncing => return None,
        VaultHealthState::Missing => format!(
            "its directory is gone; restore it, or `vulcan vault remove {id}` if it moved for good"
        ),
        VaultHealthState::Unindexed => format!("not indexed yet; run `vulcan --vault {id} scan`"),
        VaultHealthState::Conflicted => format!(
            "{} conflict(s) to resolve; see `vulcan --vault {id} sync conflicts`",
            health.unresolved_conflicts
        ),
        VaultHealthState::RecoveryRequired
        | VaultHealthState::Failing
        | VaultHealthState::Offline
            if health.last_failure.is_some() =>
        {
            let failure = health.last_failure.as_ref().expect("checked above");
            let age = failure.recorded_at_unix_ms.map_or_else(String::new, |ms| {
                format!(" ({})", crate::commands::daemon::format_age(ms))
            });
            let next = if health.state == VaultHealthState::RecoveryRequired {
                format!(", then `vulcan sync doctor {id}`")
            } else {
                String::new()
            };
            format!(
                "last sync failed{age}: {}; see `vulcan sync failures {id}`{next}",
                failure.summary.trim_end_matches('.')
            )
        }
        VaultHealthState::RecoveryRequired => {
            format!("an interrupted sync needs recovery; see `vulcan sync doctor {id}`")
        }
        VaultHealthState::Paused => {
            format!("automatic sync is paused; `vulcan sync resume {id}` restarts it")
        }
        VaultHealthState::Failing => format!(
            "{}; see `vulcan sync status {id}`",
            health
                .detail
                .as_deref()
                .unwrap_or("the last sync or scan failed")
        ),
        VaultHealthState::Offline => {
            format!("the remote was unreachable; see `vulcan sync status {id}`")
        }
    })
}

#[derive(Debug, Serialize)]
struct ScanDirReport<'a> {
    action: &'static str,
    dry_run: bool,
    registry_path: &'a Path,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a Path>,
    scan_dirs: Vec<std::path::PathBuf>,
}

fn handle_scan_dir_command(
    cli: &Cli,
    registry: &WikiRegistry,
    command: &crate::cli::VaultScanDirCommand,
) -> Result<(), CliError> {
    use crate::cli::VaultScanDirCommand;
    let (action, dry_run, path) = match command {
        VaultScanDirCommand::List => ("list", false, None),
        VaultScanDirCommand::Add { path, dry_run } => (
            "add",
            *dry_run,
            Some(
                registry
                    .add_scan_dir(path, *dry_run)
                    .map_err(CliError::operation)?,
            ),
        ),
        VaultScanDirCommand::Remove { path, dry_run } => (
            "remove",
            *dry_run,
            Some(
                registry
                    .remove_scan_dir(path, *dry_run)
                    .map_err(CliError::operation)?,
            ),
        ),
    };
    let mut scan_dirs = registry.load().map_err(CliError::operation)?.scan_dirs;
    // A dry run reports the list as it would be.
    if dry_run {
        match (action, &path) {
            ("add", Some(path)) if !scan_dirs.contains(path) => {
                scan_dirs.push(path.clone());
                scan_dirs.sort();
            }
            ("remove", Some(path)) => scan_dirs.retain(|dir| dir != path),
            _ => {}
        }
    }
    if cli.output == OutputFormat::Json {
        return print_json(&ScanDirReport {
            action,
            dry_run,
            registry_path: registry.path(),
            path: path.as_deref(),
            scan_dirs,
        });
    }
    let verb = match (action, dry_run) {
        ("add", false) => Some("Remembered"),
        ("add", true) => Some("Would remember"),
        ("remove", false) => Some("Forgot"),
        ("remove", true) => Some("Would forget"),
        _ => None,
    };
    if let (Some(verb), Some(path)) = (verb, &path) {
        println!("{verb} scan directory {}", path.display());
    }
    if scan_dirs.is_empty() {
        println!("No scan directories.");
    } else if action == "list" {
        for dir in &scan_dirs {
            println!("{}", dir.display());
        }
    }
    Ok(())
}

fn print_discovery(
    output: OutputFormat,
    registry: &WikiRegistry,
    remembered: bool,
    report: &vulcan_daemon::vault_scan::VaultDiscoveryReport,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    if report.scan_dirs.is_empty() {
        println!(
            "No scan directories in {}. Pass directories, or remember one with `vulcan vault scan-dir add <dir>`.",
            registry.path().display()
        );
        return Ok(());
    }
    if remembered {
        println!(
            "Scanning {}.",
            report
                .scan_dirs
                .iter()
                .map(|dir| dir.path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    for dir in &report.scan_dirs {
        if let Some(error) = &dir.error {
            println!("Could not read {}: {error}", dir.path.display());
        }
    }
    let mut new = 0;
    for vault in report.unregistered() {
        new += 1;
        match &vault.suggested_id {
            Some(id) => println!(
                "{}\n  vulcan vault add {id} {}",
                vault.path.display(),
                shell_quote(&vault.path.display().to_string())
            ),
            None => println!(
                "{}\n  vulcan vault add <id> {}  (choose an ID; the name gives none)",
                vault.path.display(),
                shell_quote(&vault.path.display().to_string())
            ),
        }
    }
    for vault in report.vaults.iter().filter(|vault| vault.error.is_some()) {
        println!(
            "{}: cannot be registered: {}",
            vault.path.display(),
            vault.error.as_deref().unwrap_or_default()
        );
    }
    let registered = report
        .vaults
        .iter()
        .filter(|vault| vault.registered_as.is_some())
        .count();
    if new == 0 {
        println!("No unregistered vaults found.");
    }
    if registered > 0 {
        println!("{registered} already registered (`vulcan vault list`).");
    }
    Ok(())
}

/// Quotes `value` for a POSIX shell when it holds anything but safe
/// characters.
fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%".contains(c))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn print_show(cli: &Cli, wiki: &WikiRegistrationStatus) -> Result<(), CliError> {
    let (daemon_running, health) = registration_health(std::slice::from_ref(wiki));
    let health = health.into_iter().next().expect("one registration");
    if cli.output == OutputFormat::Json {
        return print_json(&VaultWithHealth { wiki, health });
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let palette = crate::AnsiPalette::new(
        cli.output == OutputFormat::Human
            && crate::resolve_use_color(cli.color, std::io::stdout().is_terminal()),
    );
    print!(
        "{}",
        render_vault_show(
            wiki,
            &health,
            api_token_count(wiki),
            daemon_running,
            palette,
            home.as_deref()
        )
    );
    Ok(())
}

fn api_token_count(wiki: &WikiRegistrationStatus) -> usize {
    vulcan_daemon::process::DaemonProcessContext::user_default()
        .ok()
        .and_then(|context| {
            vulcan_daemon::api_tokens::ApiTokenStore::at(&context.state_root)
                .list()
                .ok()
        })
        .map_or(0, |tokens| {
            tokens
                .iter()
                .filter(|token| token.registration_id == wiki.registration.registration_id)
                .count()
        })
}

/// The Sync line of `vault show`: the backend, the engine's state (left out
/// when external, which the label already says), the last attempt, and
/// whether the daemon runs.
fn sync_field(wiki: &WikiRegistrationStatus, health: &VaultHealth, daemon_running: bool) -> String {
    use std::fmt::Write as _;
    let mut sync = sync_label(wiki);
    if let Some(state) = health
        .sync_state
        .filter(|state| *state != vulcan_daemon::status::SyncState::External)
    {
        if let Some(state) = serde_json::to_value(state)
            .ok()
            .and_then(|value| value.as_str().map(|state| state.replace('_', " ")))
        {
            let _ = write!(sync, ", {state}");
        }
    }
    if let Some(at) = health.last_sync_attempt_unix_ms {
        let _ = write!(
            sync,
            ", last attempt {}",
            crate::commands::daemon::format_age(at)
        );
    }
    if !daemon_running && wiki.registration.sync_backend.as_deref() != Some("none") {
        sync.push_str(" (daemon not running)");
    }
    sync
}

fn render_vault_show(
    wiki: &WikiRegistrationStatus,
    health: &VaultHealth,
    api_tokens: usize,
    daemon_running: bool,
    palette: crate::AnsiPalette,
    home: Option<&Path>,
) -> String {
    use std::fmt::Write as _;
    let registration = &wiki.registration;
    let status = health_label(health);
    let mut out = format!(
        "{}  {}\n",
        palette.bold(registration.id.as_str()),
        color_health(palette, health.state, &status)
    );
    let mut fields: Vec<(&str, String)> = Vec::new();
    if let Some(detail) = &health.detail {
        fields.push(("Detail", detail.clone()));
    }
    fields.push(("Path", display_path(&registration.path, home)));
    if !wiki.available {
        fields.push(("", "the directory does not exist".to_string()));
    }
    if let Some(work_tree) = &registration.work_tree {
        fields.push(("Work tree", display_path(work_tree, home)));
    }
    if let Some(git_dir) = &registration.git_dir {
        fields.push(("Git dir", display_path(git_dir, home)));
    }
    let kind = match registration.profile {
        ManagedDirectoryProfile::Knowledge => match health.cache {
            Some(cache) => format!(
                "notes, indexed (cache {})",
                serde_json::to_value(cache)
                    .ok()
                    .and_then(|value| value.as_str().map(|state| state.replace('_', " ")))
                    .unwrap_or_default()
            ),
            None if wiki.indexed => "notes, indexed".to_string(),
            None => "notes, not indexed".to_string(),
        },
        ManagedDirectoryProfile::FilesOnly => "files only (no Markdown index)".to_string(),
    };
    fields.push(("Kind", kind));
    fields.push((
        "Groups",
        if registration.groups.is_empty() {
            "-".to_string()
        } else {
            registration.groups.join(", ")
        },
    ));
    fields.push(("Sync", sync_field(wiki, health, daemon_running)));
    if let Some(source) = &registration.source {
        fields.push(("Remote", source.clone()));
    }
    if health.unresolved_conflicts > 0 {
        fields.push(("Conflicts", health.unresolved_conflicts.to_string()));
    }
    if let Some(remote) = &registration.mcp_remote {
        fields.push(("MCP remote", remote.bind.clone()));
    }
    if let Some(profile) = &registration.permissions_profile {
        fields.push(("Permissions", profile.clone()));
    }
    if let Some(platform) = &registration.platform_profile {
        fields.push(("Platform", platform.replace('_', "-")));
    }
    if api_tokens > 0 {
        fields.push(("API tokens", api_tokens.to_string()));
    }
    fields.push(("Registration", registration.registration_id.to_string()));
    let width = fields
        .iter()
        .map(|(label, _)| label.len())
        .max()
        .unwrap_or(0);
    for (label, value) in fields {
        let _ = writeln!(
            out,
            "  {}  {value}",
            palette.dim(&format!("{label:<width$}"))
        );
    }
    if let Some(step) = next_step(wiki, health) {
        let _ = writeln!(out, "\nNext: {step}");
    }
    out
}

/// Fails with the closest registered IDs when `id` is not registered.
fn ensure_registered(registry: &WikiRegistry, id: &str) -> Result<(), CliError> {
    let registered = registry.list(None).map_err(CliError::operation)?;
    let ids = registered
        .iter()
        .map(|wiki| wiki.registration.id.as_str())
        .collect::<Vec<_>>();
    if ids.contains(&id) {
        return Ok(());
    }
    Err(CliError::operation(unknown_vault_message(id, &ids)))
}

fn unknown_vault_message(id: &str, registered: &[&str]) -> String {
    use std::fmt::Write as _;
    let mut message = format!("no vault `{id}` is registered on this device");
    let close = close_matches(id, registered.iter().copied());
    if let Some(suggestion) = did_you_mean(&close) {
        let _ = write!(message, "; {suggestion}");
    } else if registered.is_empty() {
        message.push_str("; none are (register one with `vulcan vault add <id> <path>`)");
    } else {
        message.push_str("; `vulcan vault list` shows the registered ones");
    }
    message
}

fn parse_id(id: &str) -> Result<WikiId, CliError> {
    WikiId::parse(id).map_err(CliError::operation)
}

pub(crate) fn managed_profile(profile: ManagedDirectoryProfileArg) -> ManagedDirectoryProfile {
    match profile {
        ManagedDirectoryProfileArg::Knowledge => ManagedDirectoryProfile::Knowledge,
        ManagedDirectoryProfileArg::FilesOnly => ManagedDirectoryProfile::FilesOnly,
    }
}

fn print_work_tree(wiki: &WikiRegistration) {
    if let Some(work_tree) = &wiki.work_tree {
        println!(
            "Vault is nested in the Git work tree {}; sync replicates the whole work tree.",
            work_tree.display()
        );
    }
}

fn print_mutation(
    output: OutputFormat,
    action: &'static str,
    dry_run: bool,
    registry: &WikiRegistry,
    wiki: &WikiRegistration,
    setup: &SetupSteps,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(&VaultMutationReport {
            action,
            dry_run,
            registry_path: registry.path(),
            wiki,
            capabilities: (wiki.profile == ManagedDirectoryProfile::FilesOnly)
                .then(|| wiki.capabilities()),
            setup,
        }),
        OutputFormat::Human | OutputFormat::Markdown => {
            let path = wiki.path.display();
            match (action, dry_run) {
                ("add", false) => println!("Registered vault `{}` at {path}.", wiki.id),
                ("add", true) => println!("Would register vault `{}` at {path}.", wiki.id),
                ("remove", false) => println!(
                    "Unregistered vault `{}`; its files at {path} are untouched.",
                    wiki.id
                ),
                ("remove", true) => println!(
                    "Would unregister vault `{}`; its files at {path} would stay untouched.",
                    wiki.id
                ),
                (_, false) => println!("Updated vault `{}` ({path}).", wiki.id),
                (_, true) => println!("Would update vault `{}` ({path}).", wiki.id),
            }
            print_work_tree(wiki);
            setup.print(&wiki.id.to_string());
            Ok(())
        }
    }
}

/// Clones a vault that `daemon.toml` already declares from its `source`,
/// for `vulcan daemon apply`: the same transport, enrollment and
/// device-file steps as `vault clone`, without registering it again.
pub(crate) fn clone_declared_wiki(
    cli: &Cli,
    wiki: &WikiRegistration,
) -> Result<serde_json::Value, CliError> {
    use crate::commands::enroll::{enroll_registered, login_policy, prepare_clone};
    use vulcan_app::vault_enroll::{CloneTransportRequest, EnrollRequest};
    let source = wiki
        .source
        .as_deref()
        .ok_or_else(|| CliError::operation(format!("vault `{}` has no source", wiki.id)))?;
    let wiki_id = wiki.id.to_string();
    let login = login_policy(false);
    let transport = match prepare_clone(
        cli,
        &CloneTransportRequest {
            source,
            wiki: &wiki_id,
            no_device_key: false,
            login,
            dry_run: false,
        },
        &wiki.path,
        wiki.permissions_profile.as_deref(),
    ) {
        Ok(report) => Some(report),
        Err(error) => {
            eprintln!(
                "note: could not prepare device-key transport for `{wiki_id}` ({error}); cloning with your own credentials"
            );
            None
        }
    };
    let platform = match wiki.platform_profile.as_deref() {
        Some("android_shared") => GitPlatformProfile::AndroidShared,
        _ => GitPlatformProfile::native(),
    };
    let clone = vulcan_app::sync::clone_git_vault_with_ssh_command(
        &vulcan_app::sync::GitCloneRequest {
            source: source.to_string(),
            work_tree: wiki.work_tree().to_path_buf(),
            git_dir: wiki.git_dir.clone(),
            platform,
        },
        transport
            .as_ref()
            .and_then(|report| report.ssh_command.as_deref()),
    )
    .map_err(CliError::operation)?;
    let mut setup = SetupSteps::default();
    match enroll_registered(
        cli,
        wiki,
        &EnrollRequest {
            wiki: wiki_id,
            remote: vulcan_app::sync::GitRemote::parse("origin").map_err(CliError::operation)?,
            no_device_key: false,
            login,
            switch_to_ssh: false,
            dry_run: false,
        },
    ) {
        Ok(done) => setup.enroll = Some(done),
        Err(error) => setup.enroll_error = Some(error.to_string()),
    }
    setup.ignore_device_files(wiki, false, false);
    Ok(serde_json::json!({ "clone": clone, "setup": setup }))
}

/// `vault set --serve-remote <bind>` / `--no-serve-remote`; `Some(None)`
/// stops serving, as in `UpdateWikiRequest`.
#[allow(clippy::option_option)]
fn remote_opt_in(
    bind: Option<&str>,
    stop: bool,
) -> Result<Option<Option<vulcan_daemon::vault_remotes::VaultRemoteOptIn>>, CliError> {
    if stop {
        return Ok(Some(None));
    }
    let Some(bind) = bind else {
        return Ok(None);
    };
    bind.parse::<std::net::SocketAddr>().map_err(|error| {
        CliError::operation(format!("invalid listen address `{bind}`: {error}"))
    })?;
    Ok(Some(Some(vulcan_daemon::vault_remotes::VaultRemoteOptIn {
        bind: bind.to_string(),
        trusted_proxies: Vec::new(),
        pairing: None,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_ids_suggest_close_registered_ones() {
        let ids = ["saga", "grimoire", "mimir", "music"];
        assert_eq!(
            unknown_vault_message("sag", &ids),
            "no vault `sag` is registered on this device; did you mean `saga`?"
        );
        assert!(unknown_vault_message("grimor", &ids).ends_with("did you mean `grimoire`?"));
        assert!(unknown_vault_message("misic", &ids).contains("`music`"));
        assert!(unknown_vault_message("xyzzy", &ids)
            .ends_with("`vulcan vault list` shows the registered ones"));
        assert!(unknown_vault_message("saga", &[]).contains("vulcan vault add"));
    }

    #[test]
    fn paths_under_home_are_shortened() {
        let home = Path::new("/home/eric");
        assert_eq!(
            display_path(Path::new("/home/eric/wikis/saga"), Some(home)),
            "~/wikis/saga"
        );
        assert_eq!(display_path(Path::new("/home/eric"), Some(home)), "~");
        assert_eq!(
            display_path(Path::new("/home/erica/x"), Some(home)),
            "/home/erica/x"
        );
        assert_eq!(display_path(Path::new("/srv/wiki"), None), "/srv/wiki");
    }
}
