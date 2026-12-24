use crate::output::print_json;
use crate::{
    mcp, Cli, CliError, McpCommand, McpConnectionsCommand, McpRemoteCommand, McpRequestFilters,
    McpRequestsCommand, OutputFormat,
};
use serde::Serialize;
use std::collections::BTreeSet;
use std::net::{SocketAddr, TcpListener};
use std::time::{SystemTime, UNIX_EPOCH};
use ulid::Ulid;
use vulcan_core::{resolve_permission_profile, PermissionGrant, VaultPaths};
use vulcan_daemon::mcp_credentials::{McpRemoteCredentialReferences, McpRemoteCredentials};
use vulcan_daemon::mcp_remote::{
    AddMcpRemoteRequest, McpRemoteAuthentication, McpRemoteDefinition, McpRemoteId, McpRemoteVault,
    UpdateMcpRemoteRequest,
};
use vulcan_daemon::mcp_remote_runtime::{
    GrantReapproval, NamedMcpRuntime, NamedMcpVaultRuntime, NamedServiceTokenCreation,
};
use vulcan_daemon::mcp_state::{
    ConnectionGrantReport, ConnectionKind, McpAuthorizationStore, ServiceTokenSecret,
};
use vulcan_daemon::process::DaemonProcessContext;
use vulcan_daemon::registry::{WikiId, WikiRegistration};

#[derive(Debug, Serialize)]
struct RemoteMutationReport {
    dry_run: bool,
    remote: McpRemoteDefinition,
    credential_references: McpRemoteCredentialReferences,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    revoked_connections: Vec<ConnectionGrantReport>,
}

pub(crate) fn handle_mcp_command(cli: &Cli, command: &McpCommand) -> Result<(), CliError> {
    let context = DaemonProcessContext::user_default().map_err(CliError::operation)?;
    match command {
        McpCommand::Remote { command } => handle_remote(cli, &context, command),
        McpCommand::Connections { command } => handle_connections(cli, &context, command),
        McpCommand::Requests {
            command,
            filters,
            limit,
        } => {
            let log = vulcan_app::request_log::LocalRequestLog::at(
                context.state_root.join("request-log"),
            );
            match command {
                Some(McpRequestsCommand::Status) => return print_forward_status(cli, &log),
                Some(McpRequestsCommand::Stats { filters }) => {
                    return print_request_stats(cli, &log, filters)
                }
                Some(McpRequestsCommand::Show { id }) => {
                    let record = log.show(id).map_err(CliError::operation)?.ok_or_else(|| {
                        CliError::operation(format!("no logged MCP request `{id}`"))
                    })?;
                    return if cli.output == OutputFormat::Json {
                        print_json(&record)
                    } else {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&record).map_err(CliError::operation)?
                        );
                        Ok(())
                    };
                }
                None => {}
            }
            let records = log
                .query(&request_query(filters, *limit))
                .map_err(CliError::operation)?;
            if cli.output == OutputFormat::Json {
                return print_json(&records);
            }
            if records.is_empty() {
                println!("No logged MCP requests.");
            }
            for record in records {
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}ms",
                    record.id,
                    record.time,
                    record.grant_name.as_deref().unwrap_or("-"),
                    record.tool.as_deref().unwrap_or(&record.method),
                    record.outcome,
                    record.profile,
                    record.latency_ms
                );
            }
            Ok(())
        }
    }
}

fn request_query(
    filters: &McpRequestFilters,
    limit: usize,
) -> vulcan_app::request_log::RequestQuery {
    vulcan_app::request_log::RequestQuery {
        grant: filters.grant.clone(),
        tool: filters.tool.clone(),
        outcome: filters.outcome.clone(),
        since: filters.since.clone(),
        until: filters.until.clone(),
        limit,
    }
}

fn print_request_stats(
    cli: &Cli,
    log: &vulcan_app::request_log::LocalRequestLog,
    filters: &McpRequestFilters,
) -> Result<(), CliError> {
    use crate::output::{render_table_for, Cell};
    use std::io::IsTerminal as _;
    use vulcan_app::request_log::{CallStats, GroupStats};

    let stats = log
        .stats(&request_query(filters, 0))
        .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&stats);
    }
    let (Some(first), Some(last)) = (&stats.first, &stats.last) else {
        println!("No logged MCP requests.");
        return Ok(());
    };
    let palette = crate::AnsiPalette::new(
        cli.output == OutputFormat::Human
            && crate::resolve_use_color(cli.color, std::io::stdout().is_terminal()),
    );
    let cells = |name: &str, stats: &CallStats| {
        let outcomes = stats
            .outcomes
            .iter()
            .map(|(outcome, count)| format!("{outcome} {count}"))
            .collect::<Vec<_>>()
            .join(", ");
        vec![
            Cell::plain(name),
            Cell::plain(stats.calls.to_string()),
            if stats.errors > 0 {
                Cell::styled(stats.errors.to_string(), |text| palette.red(text))
            } else {
                Cell::plain("0")
            },
            Cell::plain(format!("{}ms", stats.latency_ms.median)),
            Cell::plain(format!("{}ms", stats.latency_ms.p95)),
            Cell::plain(format!("{}ms", stats.latency_ms.max)),
            Cell::plain(stats.truncated.to_string()),
            Cell::plain(stats.paged.to_string()),
            Cell::plain(outcomes),
        ]
    };
    let rows = |groups: &[GroupStats]| {
        groups
            .iter()
            .map(|group| cells(&group.name, &group.stats))
            .chain(std::iter::once(cells("(all)", &stats.total)))
            .collect::<Vec<_>>()
    };
    let headers = |first: &'static str| {
        [
            first,
            "CALLS",
            "ERRORS",
            "MEDIAN",
            "P95",
            "MAX",
            "TRUNCATED",
            "PAGED",
            "ERROR OUTCOMES",
        ]
    };
    let mut out = format!("{} requests from {first} to {last}\n\n", stats.total.calls);
    render_table_for(
        cli.output,
        &mut out,
        &headers("TOOL"),
        &rows(&stats.tools),
        palette,
    );
    out.push('\n');
    render_table_for(
        cli.output,
        &mut out,
        &headers("GRANT"),
        &rows(&stats.grants),
        palette,
    );
    print!("{out}");
    Ok(())
}

fn print_forward_status(
    cli: &Cli,
    log: &vulcan_app::request_log::LocalRequestLog,
) -> Result<(), CliError> {
    let status = log.forward_status().map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&serde_json::json!({ "forwarding": status }));
    }
    let Some(status) = status else {
        println!("The request log is not forwarded to a stream on this device ([request_log] in daemon.toml).");
        return Ok(());
    };
    println!("Stream:        {}", status.stream);
    println!("Since:         {}", status.started);
    println!("Appended:      {}", status.appended);
    println!("Failed:        {}", status.failed);
    println!("Dropped:       {}", status.dropped);
    if let Some(time) = &status.last_appended {
        println!("Last appended: {time}");
    }
    if let Some(error) = &status.last_error {
        println!(
            "Last error:    {error} ({})",
            status.last_error_time.as_deref().unwrap_or("-")
        );
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn handle_remote(
    cli: &Cli,
    context: &DaemonProcessContext,
    command: &McpRemoteCommand,
) -> Result<(), CliError> {
    match command {
        McpRemoteCommand::MigrateCredentials { name, dry_run } => {
            let remote = show_remote(context, name)?;
            let _runtime_lock = if *dry_run {
                None
            } else {
                Some(mcp::acquire_named_remote_runtime_lock(
                    &context
                        .state_root
                        .join("mcp-remotes")
                        .join(remote.id.as_str()),
                    &remote,
                )?)
            };
            if context
                .registry
                .show_mcp_remote(&remote.id)
                .map_err(CliError::operation)?
                != remote
            {
                return Err(CliError::operation(
                    "named MCP definition changed while preparing credential migration; retry",
                ));
            }
            let report = McpRemoteCredentials::at(&context.state_root, &remote)
                .migrate(*dry_run)
                .map_err(CliError::operation)?;
            if cli.output == OutputFormat::Json {
                return print_json(&report);
            }
            println!(
                "{} credential custody for remote `{}`",
                if *dry_run {
                    "Would migrate"
                } else {
                    "Migrated"
                },
                remote.id
            );
            println!("Legacy issuer files are retained as inactive protected recovery material; no vault content or grants were changed.");
            Ok(())
        }
        McpRemoteCommand::Init {
            name,
            public_url,
            identity,
            wiki,
            bind,
            ceiling_profile,
            default_profile,
            redirect_host,
            dry_run,
        } => {
            let registration = resolve_registration(cli, context, wiki.as_deref())?;
            validate_profiles(&registration, ceiling_profile, default_profile)?;
            let id = McpRemoteId::parse(name).map_err(CliError::operation)?;
            let bind = match bind {
                Some(bind) => bind.clone(),
                None => choose_available_bind(context)?,
            };
            let remote = context
                .registry
                .add_mcp_remote(
                    AddMcpRemoteRequest {
                        id,
                        bind,
                        public_url: public_url.clone(),
                        authentication: McpRemoteAuthentication::IndieAuth {
                            identity: identity.clone(),
                        },
                        vaults: vec![McpRemoteVault {
                            wiki_id: registration.id,
                            ceiling_profile: ceiling_profile.clone(),
                            default_profile: default_profile.clone(),
                        }],
                        redirect_hosts: redirect_host.clone(),
                    },
                    *dry_run,
                )
                .map_err(CliError::operation)?;
            print_remote_mutation(cli.output, *dry_run, "initialize", remote, Vec::new())
        }
        McpRemoteCommand::List => {
            let remotes = context
                .registry
                .list_mcp_remotes()
                .map_err(CliError::operation)?;
            if cli.output == OutputFormat::Json {
                return print_json(&remotes);
            }
            if remotes.is_empty() {
                println!("No named MCP remotes configured.");
            }
            for remote in remotes {
                println!("{}\t{}\t{}", remote.id, remote.bind, remote.public_url);
            }
            Ok(())
        }
        McpRemoteCommand::Show { name } => {
            let remote = show_remote(context, name)?;
            print_remote(cli.output, &remote)
        }
        McpRemoteCommand::Set {
            name,
            wiki,
            add_wiki,
            remove_wiki,
            bind,
            public_url,
            identity,
            ceiling_profile,
            default_profile,
            redirect_host,
            any_redirect,
            dry_run,
        } => {
            let id = McpRemoteId::parse(name).map_err(CliError::operation)?;
            let redirect_hosts = if *any_redirect {
                Some(Vec::new())
            } else if redirect_host.is_empty() {
                None
            } else {
                Some(redirect_host.clone())
            };
            let _runtime_lock = if *dry_run {
                None
            } else {
                Some(mcp::acquire_named_remote_runtime_lock(
                    &context.state_root.join("mcp-remotes").join(id.as_str()),
                    &context
                        .registry
                        .show_mcp_remote(&id)
                        .map_err(CliError::operation)?,
                )?)
            };
            let existing = context
                .registry
                .show_mcp_remote(&id)
                .map_err(CliError::operation)?;
            let mut vaults = existing.vaults.clone();
            let changing_vault_policy = ceiling_profile.is_some() || default_profile.is_some();
            let removed_wiki = remove_wiki
                .as_ref()
                .map(WikiId::parse)
                .transpose()
                .map_err(CliError::operation)?;
            if let Some(removed) = removed_wiki.as_ref() {
                if changing_vault_policy
                    || wiki.is_some()
                    || add_wiki.is_some()
                    || bind.is_some()
                    || public_url.is_some()
                    || identity.is_some()
                    || redirect_hosts.is_some()
                {
                    return Err(CliError::operation(
                        "--remove-wiki must be a separate remote set operation",
                    ));
                }
                if vaults.len() == 1 {
                    return Err(CliError::operation(
                        "a named remote must expose at least one wiki; use `mcp remote remove` to remove the instance",
                    ));
                }
                let before = vaults.len();
                vaults.retain(|vault| &vault.wiki_id != removed);
                if vaults.len() == before {
                    return Err(CliError::operation(format!(
                        "wiki `{removed}` is not exposed by remote `{id}`"
                    )));
                }
            } else if let Some(added) = add_wiki.as_ref() {
                let registration = resolve_registration(cli, context, Some(added))?;
                if vaults.iter().any(|vault| vault.wiki_id == registration.id) {
                    return Err(CliError::operation(format!(
                        "wiki `{}` is already exposed by remote `{id}`",
                        registration.id
                    )));
                }
                let ceiling = ceiling_profile.as_deref().unwrap_or("readonly");
                let default = default_profile.as_deref().unwrap_or("readonly");
                validate_profiles(&registration, ceiling, default)?;
                vaults.push(McpRemoteVault {
                    wiki_id: registration.id,
                    ceiling_profile: ceiling.to_string(),
                    default_profile: default.to_string(),
                });
            } else if changing_vault_policy || wiki.is_some() {
                let selected = match wiki {
                    Some(wiki) => WikiId::parse(wiki).map_err(CliError::operation)?,
                    None if vaults.len() == 1 => vaults[0].wiki_id.clone(),
                    None => {
                        return Err(CliError::operation(
                            "multi-vault remote policy updates require --wiki <id>",
                        ));
                    }
                };
                let vault = vaults
                    .iter_mut()
                    .find(|vault| vault.wiki_id == selected)
                    .ok_or_else(|| {
                        CliError::operation(format!(
                            "wiki `{selected}` is not exposed by remote `{id}`"
                        ))
                    })?;
                if let Some(profile) = ceiling_profile {
                    vault.ceiling_profile.clone_from(profile);
                }
                if let Some(profile) = default_profile {
                    vault.default_profile.clone_from(profile);
                }
                let registration = context
                    .registry
                    .show(&selected)
                    .map_err(CliError::operation)?
                    .registration;
                validate_profiles(
                    &registration,
                    &vault.ceiling_profile,
                    &vault.default_profile,
                )?;
            }
            let update = UpdateMcpRemoteRequest {
                bind: bind.clone(),
                public_url: public_url.clone(),
                authentication: identity.as_ref().map(|identity| {
                    McpRemoteAuthentication::IndieAuth {
                        identity: identity.clone(),
                    }
                }),
                vaults: Some(vaults),
                redirect_hosts,
            };
            context
                .registry
                .update_mcp_remote(&id, update.clone(), true)
                .map_err(CliError::operation)?;
            let revoked = if let Some(removed) = removed_wiki.as_ref() {
                McpAuthorizationStore::at(&context.state_root)
                    .revoke_remote_wiki_grants(&id, removed, unix_timestamp()?, *dry_run)
                    .map_err(CliError::operation)?
            } else {
                Vec::new()
            };
            let remote = context
                .registry
                .update_mcp_remote(&id, update, *dry_run)
                .map_err(CliError::operation)?;
            print_remote_mutation(cli.output, *dry_run, "update", remote, revoked)
        }
        McpRemoteCommand::Run { name } => {
            let remote = show_remote(context, name)?;
            mcp::run_named_mcp_remote(context, &remote)
        }
        McpRemoteCommand::Remove {
            name,
            preserve_grants,
            dry_run,
        } => {
            let id = McpRemoteId::parse(name).map_err(CliError::operation)?;
            let _runtime_lock = if *dry_run {
                None
            } else {
                Some(mcp::acquire_named_remote_runtime_lock(
                    &context.state_root.join("mcp-remotes").join(id.as_str()),
                    &context
                        .registry
                        .show_mcp_remote(&id)
                        .map_err(CliError::operation)?,
                )?)
            };
            let remote = context
                .registry
                .show_mcp_remote(&id)
                .map_err(CliError::operation)?;
            let revoked = if *preserve_grants {
                Vec::new()
            } else {
                McpAuthorizationStore::at(&context.state_root)
                    .revoke_remote_grants(&id, unix_timestamp()?, *dry_run)
                    .map_err(CliError::operation)?
            };
            context
                .registry
                .remove_mcp_remote(&id, *dry_run)
                .map_err(CliError::operation)?;
            print_remote_mutation(cli.output, *dry_run, "remove", remote, revoked)
        }
    }
}

fn revoke_connection(
    cli: &Cli,
    context: &DaemonProcessContext,
    store: &McpAuthorizationStore,
    id: &str,
    dry_run: bool,
) -> Result<(), CliError> {
    let id = parse_ulid(id, "connection")?;
    let report = store
        .revoke_grant(id, unix_timestamp()?, dry_run)
        .map_err(CliError::operation)?;
    if !dry_run {
        // Its pending asks are withdrawn ("asker revoked"); the
        // daemon also catches revocations made elsewhere.
        note_revoked_in_hub(context, &report);
    }
    if cli.output == OutputFormat::Json {
        print_json(&serde_json::json!({"dry_run": dry_run, "connection": report}))
    } else {
        println!(
            "{} connection {}",
            if dry_run { "Would revoke" } else { "Revoked" },
            report.id
        );
        Ok(())
    }
}

fn list_connections(
    cli: &Cli,
    store: &McpAuthorizationStore,
    remote: Option<&String>,
) -> Result<(), CliError> {
    let remote = remote
        .map(McpRemoteId::parse)
        .transpose()
        .map_err(CliError::operation)?;
    let reports = store
        .list_grants(remote.as_ref())
        .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&reports);
    }
    if reports.is_empty() {
        println!("No approved MCP connections.");
    }
    let now = unix_timestamp()?;
    for report in reports {
        println!(
            "{}\t{}\t{}\t{}\t{}",
            report.id,
            report.remote_id,
            report.subject,
            report.permission_profile,
            connection_state(&report, now)
        );
    }
    Ok(())
}

fn handle_connections(
    cli: &Cli,
    context: &DaemonProcessContext,
    command: &McpConnectionsCommand,
) -> Result<(), CliError> {
    let store = McpAuthorizationStore::at(&context.state_root);
    match command {
        McpConnectionsCommand::List { remote } => list_connections(cli, &store, remote.as_ref()),
        McpConnectionsCommand::Show { id } => show_connection(cli, &store, id),
        McpConnectionsCommand::Rebind {
            id,
            to,
            revoke_old,
            dry_run,
        } => rebind_connection(cli, context, &store, id, to, *revoke_old, *dry_run),
        McpConnectionsCommand::Unbind { id, dry_run } => {
            unbind_connection(cli, context, &store, id, *dry_run)
        }
        McpConnectionsCommand::Reapprove {
            id,
            all,
            remote,
            yes,
            dry_run,
        } => reapprove_connections(
            cli,
            context,
            &store,
            &Reapproval {
                id: id.as_deref(),
                all: *all,
                remote: remote.as_deref(),
                yes: *yes,
                dry_run: *dry_run,
            },
        ),
        McpConnectionsCommand::Revoke { id, dry_run } => {
            revoke_connection(cli, context, &store, id, *dry_run)
        }
        McpConnectionsCommand::Sessions { remote } => {
            list_web_sessions(cli, &store, remote.as_ref())
        }
        McpConnectionsCommand::EndSession { id, dry_run } => {
            let id = parse_ulid(id, "web session")?;
            let report = store
                .revoke_web_session(id, *dry_run, |_| true)
                .map_err(CliError::operation)?
                .ok_or_else(|| CliError::operation(format!("no web session `{id}`")))?;
            if cli.output == OutputFormat::Json {
                print_json(&serde_json::json!({"dry_run": dry_run, "session": report}))
            } else {
                println!(
                    "{} web session {} of {}",
                    if *dry_run { "Would end" } else { "Ended" },
                    report.id,
                    report.subject
                );
                Ok(())
            }
        }
        McpConnectionsCommand::Rename {
            id,
            name,
            clear,
            dry_run,
        } => rename_connection(cli, &store, id, name.as_deref(), *clear, *dry_run),
        McpConnectionsCommand::CreateToken {
            name,
            replace,
            remote,
            wiki,
            profile,
            expires,
            dry_run,
        } => create_service_token(
            cli,
            context,
            &ServiceTokenArgs {
                name: name.as_deref(),
                replace: replace.as_deref(),
                remote: remote.as_deref(),
                wiki: wiki.as_deref(),
                profile: profile.as_deref(),
                expires,
                dry_run: *dry_run,
            },
        ),
    }
}

/// Print the live web sessions, most recently used first.
fn list_web_sessions(
    cli: &Cli,
    store: &McpAuthorizationStore,
    remote: Option<&String>,
) -> Result<(), CliError> {
    let remote = remote
        .map(McpRemoteId::parse)
        .transpose()
        .map_err(CliError::operation)?;
    let sessions = store
        .list_web_sessions(remote.as_ref(), unix_timestamp()?)
        .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&sessions);
    }
    if sessions.is_empty() {
        println!("No web sessions.");
    }
    for session in sessions {
        println!(
            "{}\t{}\t{}\tlast used {}\tends {}",
            session.id,
            session.remote_id,
            session.subject,
            unix_time(session.last_used_at),
            unix_time(session.expires_at)
        );
    }
    Ok(())
}

struct ServiceTokenArgs<'a> {
    name: Option<&'a str>,
    replace: Option<&'a str>,
    remote: Option<&'a str>,
    wiki: Option<&'a str>,
    profile: Option<&'a str>,
    expires: &'a str,
    dry_run: bool,
}

/// The connection `--replace` names, and the hub that binds its successor.
fn replaced_connection(
    context: &DaemonProcessContext,
    old: &str,
) -> Result<(ConnectionGrantReport, Option<vulcan_app::hub::Hub>), CliError> {
    let old = parse_ulid(old.strip_prefix("grant:").unwrap_or(old), "connection")?;
    let report = McpAuthorizationStore::at(&context.state_root)
        .show_grant(old)
        .map_err(CliError::operation)?;
    let hub = local_hub(context, &report)?;
    Ok((report, hub))
}

/// The connection's vault hub on this device; `None` when the vault has
/// no hub or uses one on another device, where there is nothing to bind.
fn local_hub(
    context: &DaemonProcessContext,
    report: &ConnectionGrantReport,
) -> Result<Option<vulcan_app::hub::Hub>, CliError> {
    let registration = context
        .registry
        .show(&report.wiki_id)
        .map_err(CliError::operation)?;
    let paths = VaultPaths::new(&registration.registration.path);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    if !config.enabled || config.remote.is_some() {
        return Ok(None);
    }
    vulcan_app::hub::Hub::open(&paths, &config)
        .map(Some)
        .map_err(|error| CliError::operation(format!("agent hub: {error}")))
}

/// Binds the replacing token's id `new` to the principal of the connection
/// it replaces, before the store revokes the old one: the hub drops a
/// revoked grant's read positions, which binding carries over. Returns the
/// principal (the one it would bind to, on a dry run).
fn bind_replacement(
    hub: &vulcan_app::hub::Hub,
    old: &ConnectionGrantReport,
    new: Ulid,
    name: &str,
    dry_run: bool,
) -> Result<String, CliError> {
    let now = jiff::Timestamp::now();
    let old_key = old.id.to_string();
    let bound = if dry_run {
        hub.principal(&old_key, now)
    } else {
        let new_key = new.to_string();
        hub.note_grant_name(&new_key, name, now).and_then(|()| {
            hub.bind_principal(
                &new_key,
                &old_key,
                &vulcan_app::hub::fixed_grant_name("cli"),
                now,
            )
        })
    };
    bound.map_err(|error| CliError::operation(format!("agent hub: {error}; nothing was changed")))
}

/// Takes back a binding whose token was then not created: the grant is
/// unbound and recorded revoked, so it holds nothing of the old one's.
fn undo_binding(hub: &vulcan_app::hub::Hub, new: Ulid) {
    let now = jiff::Timestamp::now();
    let key = new.to_string();
    if let Err(error) = hub
        .unbind_principal(&key, &vulcan_app::hub::fixed_grant_name("cli"), now)
        .and_then(|()| hub.note_grant_revoked(&key, now))
    {
        eprintln!("warning: agent hub: could not take back the binding of {key}: {error}");
    }
}

/// The named remote a service token is for: `name`, or the device's only
/// one.
fn token_remote(
    context: &DaemonProcessContext,
    name: Option<&str>,
) -> Result<McpRemoteDefinition, CliError> {
    if let Some(name) = name {
        return show_remote(context, name);
    }
    let mut remotes = context
        .registry
        .list_mcp_remotes()
        .map_err(CliError::operation)?;
    if remotes.len() != 1 {
        return Err(CliError::operation(
            "choose the named remote with --remote (see `vulcan mcp remote list`)",
        ));
    }
    Ok(remotes.remove(0))
}

/// Create a service token on a named remote and print it once.
fn create_service_token(
    cli: &Cli,
    context: &DaemonProcessContext,
    args: &ServiceTokenArgs<'_>,
) -> Result<(), CliError> {
    // A replacement keeps the old connection's remote, wiki, profile and
    // name unless the command names others, and needs the hub to bind it.
    let replaced = args
        .replace
        .map(|old| replaced_connection(context, old))
        .transpose()?;
    let old = replaced.as_ref().map(|(report, _)| report);
    let old_name = old.and_then(|report| report.name.clone());
    let Some(name) = args.name.or(old_name.as_deref()) else {
        return Err(CliError::operation(
            "the connection to replace has no name: give the new token one",
        ));
    };
    let old_wiki = old.map(|report| report.wiki_id.to_string());
    let old_profile = old.map(|report| report.permission_profile.clone());
    let remote_name = args
        .remote
        .map(str::to_string)
        .or_else(|| old.map(|report| report.remote_id.to_string()));
    let remote = token_remote(context, remote_name.as_deref())?;
    let runtime = remote_runtime(context, &remote)?;
    let wiki = args
        .wiki
        .or(old_wiki.as_deref())
        .map(WikiId::parse)
        .transpose()
        .map_err(CliError::operation)?;
    let McpRemoteAuthentication::IndieAuth { identity } = &remote.authentication;
    // A replacement is bound in the hub first, under an id allocated here,
    // and the old token revoked after.
    let new_id = replaced.as_ref().map(|_| Ulid::new());
    let bound_hub = match (&replaced, new_id) {
        (Some((old, Some(hub))), Some(new)) => {
            Some((hub, bind_replacement(hub, old, new, name, args.dry_run)?))
        }
        _ => None,
    };
    let created = runtime.create_service_token(
        &NamedServiceTokenCreation {
            remote_instance_id: remote.instance_id,
            subject: identity,
            audience: &remote.public_url,
            wiki_id: wiki.as_ref(),
            name,
            permission_profile: args.profile.or(old_profile.as_deref()),
            expires: args.expires,
            now: unix_timestamp()?,
            replaces: replaced.as_ref().map(|(old, _)| old.id),
            id: new_id,
        },
        args.dry_run,
    );
    let (report, token) = match created {
        Ok(created) => created,
        Err(error) => {
            if let (Some((hub, _)), Some(new), false) = (&bound_hub, new_id, args.dry_run) {
                undo_binding(hub, new);
            }
            return Err(CliError::operation(error));
        }
    };
    if !args.dry_run {
        if let Some((old, Some(_))) = &replaced {
            note_revoked_in_hub(context, old);
        }
    }
    let principal = bound_hub.map(|(_, principal)| principal);
    let created = CreatedServiceToken {
        dry_run: args.dry_run,
        name,
        report,
        token,
        replaced: replaced.as_ref().map(|(old, _)| old.id),
        principal,
    };
    print_service_token(cli, created)
}

/// The grant policy of one named remote, as the daemon applies it.
fn remote_runtime(
    context: &DaemonProcessContext,
    remote: &McpRemoteDefinition,
) -> Result<NamedMcpRuntime, CliError> {
    let mut vaults = std::collections::BTreeMap::new();
    for vault in &remote.vaults {
        let registration = context
            .registry
            .show(&vault.wiki_id)
            .map_err(CliError::operation)?
            .registration;
        vaults.insert(
            vault.wiki_id.clone(),
            NamedMcpVaultRuntime {
                paths: VaultPaths::new(registration.path),
                ceiling_profile: vault.ceiling_profile.clone(),
                default_profile: vault.default_profile.clone(),
            },
        );
    }
    Ok(NamedMcpRuntime {
        remote_id: remote.id.clone(),
        vaults,
        authorization_store: McpAuthorizationStore::at(&context.state_root),
    })
}

struct Reapproval<'a> {
    id: Option<&'a str>,
    all: bool,
    remote: Option<&'a str>,
    yes: bool,
    dry_run: bool,
}

#[derive(Serialize)]
struct SkippedReapproval {
    id: Ulid,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    reason: String,
}

/// Re-approves voided connections at what their profiles allow now, after
/// showing what that adds and, unless `--yes`, asking in a terminal.
fn reapprove_connections(
    cli: &Cli,
    context: &DaemonProcessContext,
    store: &McpAuthorizationStore,
    args: &Reapproval<'_>,
) -> Result<(), CliError> {
    let now = unix_timestamp()?;
    let candidates = if let Some(id) = args.id {
        let id = parse_ulid(id.strip_prefix("grant:").unwrap_or(id), "connection")?;
        vec![store.show_grant(id).map_err(CliError::operation)?]
    } else {
        let remote = args
            .remote
            .map(McpRemoteId::parse)
            .transpose()
            .map_err(CliError::operation)?;
        store
            .list_grants(remote.as_ref())
            .map_err(CliError::operation)?
            .into_iter()
            .filter(|report| report.revoked_at.is_none() && now < report.expires_at)
            .collect()
    };
    let mut runtimes = std::collections::BTreeMap::<String, NamedMcpRuntime>::new();
    let mut voided = Vec::new();
    let mut skipped = Vec::new();
    for report in candidates {
        let key = report.remote_id.to_string();
        let skip = |reason: String| SkippedReapproval {
            id: report.id,
            name: report.name.clone(),
            reason,
        };
        if !runtimes.contains_key(&key) {
            // A remote removed with its grants kept, or a vault no longer
            // registered: refused for one ID, skipped under --all.
            match show_remote(context, &key).and_then(|remote| remote_runtime(context, &remote)) {
                Ok(runtime) => {
                    runtimes.insert(key.clone(), runtime);
                }
                Err(error) if args.id.is_some() => return Err(error),
                Err(error) => {
                    skipped.push(skip(format!("remote `{key}`: {error}")));
                    continue;
                }
            }
        }
        match runtimes[&key].reapproval(report.id, now) {
            Ok(reapproval) if !reapproval.voided => {}
            // Another person's app is approved one at a time, by its ID.
            Ok(_) if args.all && report.kind == ConnectionKind::Oauth => skipped.push(skip(
                "an OAuth connection: re-approve it by its ID".to_string(),
            )),
            Ok(reapproval) => voided.push(reapproval),
            Err(error) if args.id.is_some() => return Err(CliError::operation(error)),
            Err(error) => skipped.push(skip(error)),
        }
    }
    let human = cli.output != OutputFormat::Json;
    if human {
        print_reapprovals(&voided, &skipped);
    }
    if !args.dry_run && !voided.is_empty() && !args.yes && !confirm_reapproval(human, voided.len())?
    {
        return Err(CliError::operation("nothing was re-approved"));
    }
    apply_reapprovals(human, args.dry_run, &runtimes, &voided, &skipped, now)
}

/// Re-approves each previewed connection, prints the report, and fails
/// when one failed or, outside a dry run, one was skipped.
fn apply_reapprovals(
    human: bool,
    dry_run: bool,
    runtimes: &std::collections::BTreeMap<String, NamedMcpRuntime>,
    voided: &[GrantReapproval],
    skipped: &[SkippedReapproval],
    now: u64,
) -> Result<(), CliError> {
    // Each connection is approved at exactly what was shown above; one whose
    // profile changed since is refused. An error stops the run and names
    // the connections already approved.
    let mut done = Vec::new();
    let mut failed = None;
    for reapproval in voided {
        let key = reapproval.connection.remote_id.to_string();
        match runtimes[&key].reapprove(reapproval, now, dry_run) {
            Ok(report) => done.push(report),
            Err(error) => {
                failed = Some((reapproval.connection.id, error));
                break;
            }
        }
    }
    if !human {
        print_json(&serde_json::json!({
            "dry_run": dry_run,
            "reapproved": done,
            "skipped": skipped,
            "failed": failed.as_ref().map(|(id, error)| serde_json::json!({
                "id": id,
                "error": error,
            })),
        }))?;
    } else if failed.is_none() {
        match (done.len(), dry_run) {
            (0, _) => println!("No connection needs re-approval."),
            (count, true) => println!("Would re-approve {count} connection(s)."),
            (count, false) => println!("Re-approved {count} connection(s)."),
        }
    }
    // The JSON report names the failure and the skipped itself.
    let partial = failed.is_some() || (!dry_run && !skipped.is_empty());
    if !human && partial {
        return Err(CliError::reported_failure());
    }
    if let Some((id, error)) = failed {
        let approved = done
            .iter()
            .map(|report| report.connection.id.to_string())
            .collect::<Vec<_>>();
        return Err(CliError::operation(if dry_run || approved.is_empty() {
            format!("re-approving {id} failed: {error}; nothing was re-approved")
        } else {
            format!(
                "re-approving {id} failed: {error}; already re-approved: {}",
                approved.join(", ")
            )
        }));
    }
    if !dry_run && !skipped.is_empty() {
        return Err(CliError::operation(format!(
            "{} connection(s) skipped and not re-approved; see the reasons above",
            skipped.len()
        )));
    }
    Ok(())
}

/// Each voided connection with what re-approving it adds, then the skipped.
fn print_reapprovals(voided: &[GrantReapproval], skipped: &[SkippedReapproval]) {
    for reapproval in voided {
        let connection = &reapproval.connection;
        println!(
            "{} {} ({}, profile `{}`, remote `{}`)",
            connection.id,
            connection.name.as_deref().unwrap_or("(unnamed)"),
            match connection.kind {
                ConnectionKind::Oauth => "OAuth",
                ConnectionKind::ServiceToken => "service token",
            },
            connection.permission_profile,
            connection.remote_id
        );
        for change in &reapproval.changes {
            println!("  {}: {} -> {}", change.path, change.approved, change.now);
        }
    }
    for skipped in skipped {
        println!(
            "skipped {} {}: {}",
            skipped.id,
            skipped.name.as_deref().unwrap_or("(unnamed)"),
            skipped.reason
        );
    }
}

/// Asks on the terminal whether to re-approve `count` connections; without
/// a terminal (or with JSON output) refuses, since `--yes` is required there.
fn confirm_reapproval(human: bool, count: usize) -> Result<bool, CliError> {
    use std::io::{BufRead, IsTerminal, Write};
    if !human || !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Err(CliError::operation(
            "re-approving lets a connection do more than its consent approved: review it with --dry-run, then pass --yes",
        ));
    }
    eprint!("Re-approve {count} connection(s) at what their profiles allow now? [y/N] ");
    std::io::stderr().flush().map_err(CliError::operation)?;
    let mut answer = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(CliError::operation)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "Yes"))
}

struct CreatedServiceToken<'a> {
    dry_run: bool,
    name: &'a str,
    report: ConnectionGrantReport,
    token: Option<ServiceTokenSecret>,
    replaced: Option<Ulid>,
    principal: Option<String>,
}

fn print_service_token(cli: &Cli, created: CreatedServiceToken<'_>) -> Result<(), CliError> {
    let CreatedServiceToken {
        dry_run,
        name,
        report,
        token,
        replaced,
        principal,
    } = created;
    if cli.output == OutputFormat::Json {
        return print_json(&serde_json::json!({
            "dry_run": dry_run,
            "connection": report,
            "token": token.as_ref().map(ServiceTokenSecret::expose),
            "replaced": replaced.map(|old| old.to_string()),
            "principal": principal,
        }));
    }
    let replacing = replaced.map_or_else(String::new, |old| format!(", replacing {old}"));
    if dry_run {
        println!(
            "Would create service token `{name}` for {} with profile {}, expiring {}{replacing}",
            report.wiki_id,
            report.permission_profile,
            unix_time(report.expires_at)
        );
        return Ok(());
    }
    println!(
        "Created service token `{name}` ({}) for {} with profile {}, expiring {}{replacing}",
        report.id,
        report.wiki_id,
        report.permission_profile,
        unix_time(report.expires_at)
    );
    if let Some(principal) = &principal {
        println!("It acts as {principal} in the agent hub.");
    }
    if let Some(token) = token {
        println!("{}", token.expose());
    }
    eprintln!("Store the token now: it is not shown again. Send it as `Authorization: Bearer`.");
    Ok(())
}

fn show_connection(cli: &Cli, store: &McpAuthorizationStore, id: &str) -> Result<(), CliError> {
    let id = parse_ulid(id, "connection")?;
    let report = store.show_grant(id).map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        print_json(&report)
    } else {
        println!("Connection: {}", report.id);
        if let Some(name) = &report.name {
            println!("Name: {name}");
        }
        println!(
            "Kind: {}",
            match report.kind {
                ConnectionKind::Oauth => "OAuth",
                ConnectionKind::ServiceToken => "service token",
            }
        );
        println!("Remote: {}", report.remote_id);
        println!("Subject: {}", report.subject);
        println!("Vault: {}", report.wiki_id);
        println!("Permission profile: {}", report.permission_profile);
        println!("Scopes: {}", report.scopes.join(" "));
        println!("Approved: {}", unix_time(report.created_at));
        println!("Expires: {}", unix_time(report.expires_at));
        println!(
            "Last used: {}",
            report
                .last_used_at
                .map_or_else(|| "never".to_string(), unix_time)
        );
        if let Some(revoked_at) = report.revoked_at {
            println!("Revoked: {}", unix_time(revoked_at));
        }
        println!("State: {}", connection_state(&report, unix_timestamp()?));
        Ok(())
    }
}

fn rename_connection(
    cli: &Cli,
    store: &McpAuthorizationStore,
    id: &str,
    name: Option<&str>,
    clear: bool,
    dry_run: bool,
) -> Result<(), CliError> {
    let id = parse_ulid(id, "connection")?;
    if name.is_none() && !clear {
        return Err(CliError::operation(
            "give the connection's new name, or --clear to remove it",
        ));
    }
    let report = store
        .rename_grant(id, name.map(str::to_string), unix_timestamp()?, dry_run)
        .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&serde_json::json!({"dry_run": dry_run, "connection": report}));
    }
    match &report.name {
        Some(name) => println!(
            "{} connection {} `{name}`",
            if dry_run { "Would name" } else { "Named" },
            report.id
        ),
        None => println!(
            "{} connection {}",
            if dry_run { "Would unname" } else { "Unnamed" },
            report.id
        ),
    }
    Ok(())
}

/// The hub of the wiki a connection belongs to, if it has one here.
fn connection_hub(
    context: &DaemonProcessContext,
    report: &ConnectionGrantReport,
) -> Result<vulcan_app::hub::Hub, CliError> {
    let registration = context
        .registry
        .show(&report.wiki_id)
        .map_err(CliError::operation)?;
    let paths = VaultPaths::new(&registration.registration.path);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    if config.remote.is_some() {
        return Err(CliError::operation(format!(
            "the hub of wiki `{}` is on another device; rebind there",
            report.wiki_id
        )));
    }
    vulcan_app::hub::Hub::open(&paths, &config)
        .map_err(|error| CliError::operation(format!("agent hub: {error}")))
}

fn note_revoked_in_hub(context: &DaemonProcessContext, report: &ConnectionGrantReport) {
    if let Ok(hub) = connection_hub(context, report) {
        if let Err(error) = hub.note_grant_revoked(&report.id.to_string(), jiff::Timestamp::now()) {
            eprintln!("warning: could not tell the agent hub about the revocation: {error}");
        }
    }
}

fn rebind_connection(
    cli: &Cli,
    context: &DaemonProcessContext,
    store: &McpAuthorizationStore,
    id: &str,
    to: &str,
    revoke_old: bool,
    dry_run: bool,
) -> Result<(), CliError> {
    let id = parse_ulid(id, "connection")?;
    let old = parse_ulid(to.strip_prefix("grant:").unwrap_or(to), "connection")?;
    if id == old {
        return Err(CliError::operation("a connection cannot take over itself"));
    }
    let new_report = store.show_grant(id).map_err(CliError::operation)?;
    let old_report = store.show_grant(old).map_err(CliError::operation)?;
    if new_report.wiki_id != old_report.wiki_id {
        return Err(CliError::operation(format!(
            "connection {id} is for wiki `{}` and {old} for `{}`; only connections of one wiki share a principal",
            new_report.wiki_id, old_report.wiki_id
        )));
    }
    if new_report.revoked_at.is_some() {
        return Err(CliError::operation(format!("connection {id} is revoked")));
    }
    if old_report.revoked_at.is_none() && !revoke_old {
        return Err(CliError::operation(format!(
            "connection {old} is still active: revoke it first, or pass --revoke-old"
        )));
    }
    let hub = connection_hub(context, &new_report)?;
    let now = jiff::Timestamp::now();
    let principal = hub
        .principal(&old.to_string(), now)
        .map_err(|error| CliError::operation(format!("agent hub: {error}")))?;
    if !dry_run {
        // Bind first: the hub drops a revoked grant's read positions, which
        // binding carries over to the new connection. Name the new
        // connection too, so the hub knows it as active before the old one
        // is revoked and keeps the old one's pending asks.
        let by = vulcan_app::hub::fixed_grant_name("cli");
        let name = new_report
            .name
            .clone()
            .unwrap_or_else(|| vulcan_app::hub::unnamed_grant(&id.to_string()));
        hub.note_grant_name(&id.to_string(), &name, now)
            .and_then(|()| hub.bind_principal(&id.to_string(), &old.to_string(), &by, now))
            .map_err(|error| CliError::operation(format!("agent hub: {error}")))?;
        if old_report.revoked_at.is_none() {
            // Two active grants must not share a principal: a revocation
            // that fails takes the binding back.
            let revoked = store
                .revoke_grant(old, unix_timestamp()?, false)
                .map_err(|error| {
                    if let Err(undo) = hub.unbind_principal(&id.to_string(), &by, now) {
                        eprintln!("warning: agent hub: could not take back the binding: {undo}");
                    }
                    CliError::operation(error)
                })?;
            note_revoked_in_hub(context, &revoked);
        }
    }
    if cli.output == OutputFormat::Json {
        return print_json(&serde_json::json!({
            "dry_run": dry_run,
            "connection": id.to_string(),
            "principal": principal,
            "revoked": (old_report.revoked_at.is_none()).then(|| old.to_string()),
        }));
    }
    println!(
        "{} connection {id} as {principal}{}",
        if dry_run { "Would bind" } else { "Bound" },
        if old_report.revoked_at.is_none() {
            format!(", revoking {old}")
        } else {
            String::new()
        }
    );
    Ok(())
}

fn unbind_connection(
    cli: &Cli,
    context: &DaemonProcessContext,
    store: &McpAuthorizationStore,
    id: &str,
    dry_run: bool,
) -> Result<(), CliError> {
    let id = parse_ulid(id, "connection")?;
    let report = store.show_grant(id).map_err(CliError::operation)?;
    let hub = connection_hub(context, &report)?;
    let now = jiff::Timestamp::now();
    let principal = hub
        .principal(&id.to_string(), now)
        .map_err(|error| CliError::operation(format!("agent hub: {error}")))?;
    let bound = principal != format!("grant:{id}");
    if bound && !dry_run {
        hub.unbind_principal(
            &id.to_string(),
            &vulcan_app::hub::fixed_grant_name("cli"),
            now,
        )
        .map_err(|error| CliError::operation(format!("agent hub: {error}")))?;
    }
    if cli.output == OutputFormat::Json {
        return print_json(&serde_json::json!({
            "dry_run": dry_run,
            "connection": id.to_string(),
            "was": principal,
            "changed": bound,
        }));
    }
    if bound {
        println!(
            "{} connection {id} from {principal}",
            if dry_run { "Would unbind" } else { "Unbound" }
        );
    } else {
        println!("Connection {id} is its own principal already.");
    }
    Ok(())
}

/// A connection's state at `now`: revoked, expired, or active.
fn connection_state(report: &ConnectionGrantReport, now: u64) -> &'static str {
    state_at(report.revoked_at.is_some(), report.expires_at, now)
}

fn state_at(revoked: bool, expires_at: u64, now: u64) -> &'static str {
    if revoked {
        "revoked"
    } else if expires_at <= now {
        "expired"
    } else {
        "active"
    }
}

/// Seconds since the Unix epoch as an RFC 3339 UTC time.
fn unix_time(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| jiff::Timestamp::from_second(seconds).ok())
        .map_or_else(|| seconds.to_string(), |time| format!("{time:.0}"))
}

fn show_remote(
    context: &DaemonProcessContext,
    name: &str,
) -> Result<McpRemoteDefinition, CliError> {
    let id = McpRemoteId::parse(name).map_err(CliError::operation)?;
    context
        .registry
        .show_mcp_remote(&id)
        .map_err(CliError::operation)
}

fn resolve_registration(
    cli: &Cli,
    context: &DaemonProcessContext,
    wiki: Option<&str>,
) -> Result<WikiRegistration, CliError> {
    match wiki {
        Some(wiki) => context
            .registry
            .show(&WikiId::parse(wiki).map_err(CliError::operation)?)
            .map(|report| report.registration)
            .map_err(CliError::operation),
        None => context
            .registry
            .find_by_path(&cli.vault_root()?)
            .map_err(|_| {
                CliError::operation(
                    "the current vault is not registered; run `vulcan vault add <id> <path>` or pass --wiki",
                )
            }),
    }
}

fn validate_profiles(
    registration: &WikiRegistration,
    ceiling: &str,
    default: &str,
) -> Result<(), CliError> {
    if ceiling == "unrestricted" {
        return Err(CliError::operation(
            "named MCP remote ceilings cannot be `unrestricted`",
        ));
    }
    let paths = VaultPaths::new(&registration.path);
    let ceiling = vulcan_core::resolve_device_permission_profile(&paths, Some(ceiling))
        .map_err(CliError::operation)?;
    let default = resolve_permission_profile(&paths, Some(default)).map_err(CliError::operation)?;
    let default_grant = PermissionGrant::from_profile(&default.profile);
    let ceiling_grant = PermissionGrant::from_profile(&ceiling.profile);
    if !default_grant.is_subset_of(&ceiling_grant) {
        return Err(CliError::operation(format!(
            "default permission profile `{}` exceeds remote ceiling `{}`",
            default.name, ceiling.name
        )));
    }
    Ok(())
}

fn choose_available_bind(context: &DaemonProcessContext) -> Result<String, CliError> {
    let used = context
        .registry
        .list_mcp_remotes()
        .map_err(CliError::operation)?
        .into_iter()
        .map(|remote| remote.bind)
        .collect::<BTreeSet<_>>();
    for port in 8765..=8865 {
        let bind = format!("127.0.0.1:{port}");
        if used.contains(&bind) {
            continue;
        }
        let address = bind.parse::<SocketAddr>().expect("generated bind is valid");
        if TcpListener::bind(address).is_ok() {
            return Ok(bind);
        }
    }
    Err(CliError::operation(
        "no available loopback MCP port found in 8765-8865; pass --bind",
    ))
}

fn print_remote(output: OutputFormat, remote: &McpRemoteDefinition) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        #[derive(Serialize)]
        struct RemoteInspection<'a> {
            #[serde(flatten)]
            remote: &'a McpRemoteDefinition,
            credential_references: McpRemoteCredentialReferences,
        }
        return print_json(&RemoteInspection {
            remote,
            credential_references: McpRemoteCredentialReferences::for_instance(remote.instance_id),
        });
    }
    println!("Remote: {}", remote.id);
    println!("MCP URL: {}", remote.public_url);
    println!("Bind: {}", remote.bind);
    println!("Instance: {}", remote.instance_id);
    for vault in &remote.vaults {
        println!("Vault: {}", vault.wiki_id);
        println!("Ceiling: {}", vault.ceiling_profile);
        println!("Default consent: {}", vault.default_profile);
    }
    Ok(())
}

fn print_remote_mutation(
    output: OutputFormat,
    dry_run: bool,
    action: &str,
    remote: McpRemoteDefinition,
    revoked_connections: Vec<ConnectionGrantReport>,
) -> Result<(), CliError> {
    let report = RemoteMutationReport {
        dry_run,
        credential_references: McpRemoteCredentialReferences::for_instance(remote.instance_id),
        remote,
        revoked_connections,
    };
    if output == OutputFormat::Json {
        return print_json(&report);
    }
    let action = match (dry_run, action) {
        (true, "initialize") => "Would initialize",
        (false, "initialize") => "Initialized",
        (true, "update") => "Would update",
        (false, "update") => "Updated",
        (true, "remove") => "Would remove",
        (false, "remove") => "Removed",
        _ => "Changed",
    };
    println!("{action} named MCP remote `{}`", report.remote.id);
    println!("MCP URL: {}", report.remote.public_url);
    if !report.revoked_connections.is_empty() {
        println!("Revoked connections: {}", report.revoked_connections.len());
    }
    Ok(())
}

fn parse_ulid(value: &str, label: &str) -> Result<Ulid, CliError> {
    value
        .parse::<Ulid>()
        .map_err(|error| CliError::operation(format!("invalid {label} ID `{value}`: {error}")))
}

fn unix_timestamp() -> Result<u64, CliError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(CliError::operation)
}

#[cfg(test)]
mod tests {
    use super::{state_at, unix_time};

    #[test]
    fn connection_times_read_as_rfc3339_and_lapsed_ones_as_expired() {
        assert_eq!(unix_time(1_798_300_638), "2026-12-26T15:57:18Z");
        assert_eq!(unix_time(u64::MAX), u64::MAX.to_string());
        assert_eq!(state_at(false, 200, 100), "active");
        assert_eq!(state_at(false, 100, 100), "expired");
        assert_eq!(state_at(true, 200, 100), "revoked");
    }
}
