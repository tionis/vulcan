//! `vulcan hub channel`: the stdio loop around the hub's Claude Code channel
//! server (`vulcan_app::hub::channel`).

use std::io::{BufRead as _, Write as _};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use vulcan_app::hub::channel::{ChannelServer, ChannelSource, LocalChannelSource};
use vulcan_app::hub::Hub;
use vulcan_core::VaultPaths;

use super::hub::{caller, hub_error};
use crate::cli::{Cli, HubCommand};
use crate::CliError;

pub(crate) fn run(cli: &Cli, paths: &VaultPaths, command: &HubCommand) -> Result<(), CliError> {
    let HubCommand::Channel {
        actor,
        remote,
        token_env,
        remote_vault,
        interval,
        relay_permissions,
    } = command
    else {
        unreachable!("run serves `hub channel`")
    };
    let interval = Duration::from_secs(*interval);
    if let Some(endpoint) = remote {
        return remote_channel(
            endpoint,
            token_env.as_deref(),
            remote_vault.as_ref(),
            actor,
            interval,
            relay_permissions.as_deref(),
        );
    }
    let config = vulcan_core::load_vault_config(paths).config.hub;
    let hub = Hub::open(paths, &config).map_err(hub_error)?;
    let caller = caller(cli, paths, &config, actor)?;
    if let Some(approver) = relay_permissions {
        if !config.humans.contains_key(approver) {
            return Err(CliError::operation(format!(
                "--relay-permissions names `{approver}`, who is not declared in [hub.humans]"
            )));
        }
    }
    if caller.human.is_none() {
        // So that posts can be addressed to this grant (and its session)
        // before it has posted anything.
        hub.note_grant_name(
            &caller.grant_key,
            &caller.grant_name,
            jiff::Timestamp::now(),
        )
        .map_err(hub_error)?;
    }
    let vault = paths.vault_root().file_name().map_or_else(
        || "vault".to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    serve(
        LocalChannelSource { hub, caller, vault },
        interval,
        relay_permissions.as_deref(),
    )
}

#[cfg(feature = "web")]
fn remote_channel(
    endpoint: &str,
    token_env: Option<&str>,
    vault: Option<&String>,
    actor: &crate::cli::HubActorArgs,
    interval: Duration,
    relay_permissions: Option<&str>,
) -> Result<(), CliError> {
    if actor.as_human.is_some() {
        return Err(CliError::operation(
            "--as-human acts locally; a --remote channel acts as its token's connection",
        ));
    }
    let name = token_env.unwrap_or_default();
    let token =
        std::env::var(name).map_err(|_| CliError::operation(format!("{name} is not set")))?;
    let source = vulcan_app::hub::channel::RemoteChannelSource::new(
        endpoint,
        token,
        vault.cloned(),
        actor.session.clone(),
    )
    .map_err(CliError::operation)?;
    serve(source, interval, relay_permissions)
}

#[cfg(not(feature = "web"))]
fn remote_channel(
    _endpoint: &str,
    _token_env: Option<&str>,
    _vault: Option<&String>,
    _actor: &crate::cli::HubActorArgs,
    _interval: Duration,
    _relay_permissions: Option<&str>,
) -> Result<(), CliError> {
    Err(CliError::operation(
        "--remote needs a Vulcan built with the `web` feature",
    ))
}

/// Reads JSON-RPC lines from standard input and writes answers and channel
/// notifications to standard output until the client closes the stream.
fn serve<S: ChannelSource>(
    source: S,
    interval: Duration,
    relay_permissions: Option<&str>,
) -> Result<(), CliError> {
    let (sender, receiver) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut server = match relay_permissions {
        Some(approver) => ChannelServer::with_permission_relay(source, approver),
        None => ChannelServer::new(source),
    };
    let mut next_poll = Instant::now();
    let mut last_error: Option<String> = None;
    loop {
        match receiver.recv_timeout(next_poll.saturating_duration_since(Instant::now())) {
            Ok(line) if line.trim().is_empty() => {}
            Ok(line) => {
                let answer = match serde_json::from_str::<Value>(&line) {
                    Ok(message) => server.handle(&message),
                    Err(error) => Some(json!({
                        "jsonrpc": "2.0", "id": null,
                        "error": { "code": -32700, "message": format!("parse error: {error}") }
                    })),
                };
                if let Some(answer) = answer {
                    write_line(&answer)?;
                }
                for problem in server.take_problems() {
                    eprintln!("vulcan hub channel: {problem}");
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        if Instant::now() >= next_poll {
            match server.poll() {
                Ok(notifications) => {
                    last_error = None;
                    for notification in notifications {
                        write_line(&notification)?;
                    }
                }
                // Say each new problem once, on standard error, which
                // Claude Code keeps out of the conversation.
                Err(error) if last_error.as_ref() != Some(&error) => {
                    eprintln!("vulcan hub channel: {error}");
                    last_error = Some(error);
                }
                Err(_) => {}
            }
            next_poll = Instant::now() + interval;
        }
    }
}

fn write_line(message: &Value) -> Result<(), CliError> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, message)
        .map_err(|error| CliError::operation(error.to_string()))?;
    stdout
        .write_all(b"\n")
        .and_then(|()| stdout.flush())
        .map_err(|error| CliError::operation(error.to_string()))
}
