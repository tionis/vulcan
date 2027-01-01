//! `vulcan hub channel`: the stdio loop around the hub's Claude Code channel
//! server (`vulcan_app::hub::channel`).

use std::io::{BufRead as _, Write as _};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use vulcan_app::hub::channel::{
    ChannelServer, ChannelSource, LocalChannelSource, PollError, DEFAULT_REPLAY,
};
use vulcan_app::hub::Hub;
use vulcan_core::VaultPaths;

use super::hub::{caller, hub_error, remote_hub};
use crate::cli::{Cli, HubCommand};
use crate::CliError;

pub(crate) fn run(cli: &Cli, paths: &VaultPaths, command: &HubCommand) -> Result<(), CliError> {
    let HubCommand::Channel {
        actor,
        target,
        interval,
        relay_permissions,
        replay,
    } = command
    else {
        unreachable!("run serves `hub channel`")
    };
    let interval = Duration::from_secs(*interval);
    let replay = usize::try_from(*replay).unwrap_or(DEFAULT_REPLAY);
    let config = vulcan_core::load_vault_config(paths).config.hub;
    if let Some(remote) = remote_hub(&config, target)? {
        if actor.as_human.is_some() {
            return Err(CliError::operation(
                "--as-human acts locally; a remote channel acts as its token's connection (use --local)",
            ));
        }
        let source =
            vulcan_app::hub::channel::RemoteChannelSource::from_hub(remote, actor.session.clone());
        return serve(source, interval, relay_permissions.as_deref(), replay);
    }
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
        LocalChannelSource::new(hub, caller, vault),
        interval,
        relay_permissions.as_deref(),
        replay,
    )
}

/// Reads JSON-RPC lines from standard input and writes answers and channel
/// notifications to standard output until the client closes the stream.
fn serve<S: ChannelSource>(
    source: S,
    interval: Duration,
    relay_permissions: Option<&str>,
    replay: usize,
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
    // The cursor of `docs/design/hub-channel-replay.md`, device-local.
    match vulcan_core::paths::vulcan_user_state_dir() {
        Some(state) if replay > 0 => {
            server = server.with_replay(state.join("hub-channel"), replay);
        }
        Some(_) => {}
        None => eprintln!(
            "vulcan hub channel: no user state directory; posts sent while it is down are not replayed"
        ),
    }
    // Where delivery starts is fixed now, before the client initializes,
    // so nothing posted during start-up is skipped.
    if let Err(error) = server.start(jiff::Timestamp::now()) {
        eprintln!("vulcan hub channel: {error}");
    }
    for problem in server.take_problems() {
        eprintln!("vulcan hub channel: {problem}");
    }
    let mut next_poll = Instant::now();
    let mut last_error: Option<String> = None;
    loop {
        match receiver.recv_timeout(next_poll.saturating_duration_since(Instant::now())) {
            Ok(line) if line.trim().is_empty() => {}
            Ok(line) => {
                let was_initialized = server.is_initialized();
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
                if !was_initialized && server.is_initialized() {
                    next_poll = Instant::now();
                }
                for problem in server.take_problems() {
                    eprintln!("vulcan hub channel: {problem}");
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        if Instant::now() >= next_poll {
            match server.poll_into(&mut |notification| write_message(notification)) {
                Ok(()) => last_error = None,
                Err(PollError::Output(error)) => {
                    return Err(CliError::operation(error.to_string()))
                }
                // Say each new problem once, on standard error, which
                // Claude Code keeps out of the conversation.
                Err(PollError::Source(error)) if last_error.as_ref() != Some(&error) => {
                    eprintln!("vulcan hub channel: {error}");
                    last_error = Some(error);
                }
                Err(PollError::Source(_)) => {}
            }
            for problem in server.take_problems() {
                eprintln!("vulcan hub channel: {problem}");
            }
            next_poll = Instant::now() + interval;
        }
    }
}

fn write_line(message: &Value) -> Result<(), CliError> {
    write_message(message).map_err(|error| CliError::operation(error.to_string()))
}

/// Writes one message and flushes it, so a saved cursor never runs ahead of
/// what reached the client's pipe.
fn write_message(message: &Value) -> std::io::Result<()> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, message)?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}
