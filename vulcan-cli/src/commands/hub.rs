//! `vulcan hub`: the vault's agent hub from the terminal.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use vulcan_app::hub::{
    fixed_grant_name, Hub, HubCaller, HubClient, HubError, InboxPage, PostRequest, Priority,
    RemoteHub, ThreadList, ThreadPage, ThreadStateFilter, ThreadView,
};
use vulcan_core::{resolve_permission_profile, HubGrant, VaultPaths};

use crate::cli::{Cli, HubActorArgs, HubCommand, HubPairArgs, HubRemoteArgs};
use crate::output::print_json;
use crate::{CliError, OutputFormat};

fn print_topics(cli: &Cli, topics: &[vulcan_app::hub::TopicView]) -> Result<(), CliError> {
    if cli.output == OutputFormat::Json {
        return print_json(&topics);
    }
    if topics.is_empty() {
        println!("No topics you may read.");
    }
    for topic in topics {
        let kinds = if topic.kinds.is_empty() {
            String::new()
        } else {
            format!(" [{}]", topic.kinds.join(", "))
        };
        println!(
            "topic:{}{kinds}\n  {}",
            topic.name,
            topic.description.trim()
        );
    }
    Ok(())
}

fn print_roles(cli: &Cli, roles: &[vulcan_app::hub::RoleView]) -> Result<(), CliError> {
    if cli.output == OutputFormat::Json {
        return print_json(&roles);
    }
    if roles.is_empty() {
        println!("No roles you may post to.");
    }
    for role in roles {
        match &role.description {
            Some(description) => println!("@{}\n  {description}", role.name),
            None => println!("@{}", role.name),
        }
    }
    Ok(())
}

/// The shared hub views (`vulcan_app::hub::views`).
fn run_view(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    command: &HubCommand,
) -> Result<(), CliError> {
    match command {
        HubCommand::Addresses { actor, target } => {
            let client = hub_client(cli, paths, config, actor, target)?;
            let addresses = client.addresses().map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&addresses);
            }
            if addresses.is_empty() {
                println!("Nothing you may post to.");
            }
            for address in &addresses {
                match &address.description {
                    Some(description) => println!("{}\n  {description}", address.address),
                    None => println!("{}", address.address),
                }
            }
            Ok(())
        }
        HubCommand::Summary { actor, target } => {
            let client = hub_client(cli, paths, config, actor, target)?;
            let summary = client.summary().map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&summary);
            }
            println!(
                "{} unread, {} waiting on you, {} scheduled",
                summary.unread, summary.questions, summary.scheduled
            );
            Ok(())
        }
        HubCommand::Inbox {
            actor,
            target,
            limit,
            ..
        } => {
            let client = hub_client(cli, paths, config, actor, target)?;
            let threads = client.inbox_threads(*limit).map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&threads);
            }
            print_inbox_threads(&threads);
            Ok(())
        }
        HubCommand::Thread {
            actor,
            target,
            id: Some(id),
            tail: Some(tail),
            ..
        } => {
            let client = hub_client(cli, paths, config, actor, target)?;
            let tail = client.thread_tail(id, *tail).map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&tail);
            }
            print_thread_line(&tail.thread);
            if tail.earlier > 0 {
                println!("({} earlier posts)", tail.earlier);
            }
            for post in &tail.posts {
                println!(
                    "#{} {} [{}] {}",
                    post.position, post.sender.display, post.kind, post.time
                );
                print_body(&post.body);
            }
            Ok(())
        }
        _ => unreachable!("run_view handles the shared views only"),
    }
}

fn print_inbox_threads(threads: &vulcan_app::hub::InboxThreads) {
    if threads.is_empty() {
        println!("Nothing unread.");
        return;
    }
    println!("{} unread", threads.unread_items);
    for entry in &threads.threads {
        println!(
            "{} {} ({}): {} unread, last from {}",
            entry.thread.id,
            entry.thread.title,
            entry.thread.header(),
            entry.unread,
            entry.last_sender.display
        );
        if let Some(question) = &entry.question {
            println!("  waiting on you: {}", first_line(&question.body));
        }
    }
    let unlisted = threads
        .total_threads
        .saturating_sub(threads.threads.len() as u64);
    if unlisted > 0 {
        println!("{unlisted} more threads with unread messages.");
    }
    // Marking read clears these too, so they are named.
    if let Some(others) = threads.others_line() {
        println!("{others} (`vulcan hub inbox` without `--by-thread` lists them).");
    }
    println!(
        "Mark these read: vulcan hub inbox --mark-read-through {}",
        threads.read_through
    );
}

fn first_line(text: &str) -> &str {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
}

pub(crate) fn handle_hub_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &HubCommand,
) -> Result<(), CliError> {
    if let HubCommand::Channel { .. } = command {
        return crate::commands::hub_channel::run(cli, paths, command);
    }
    let config = vulcan_core::load_vault_config(paths).config.hub;
    match command {
        HubCommand::Topics { actor, target } => {
            let client = hub_client(cli, paths, &config, actor, target)?;
            print_topics(cli, &client.topics().map_err(hub_error)?)
        }
        HubCommand::Roles { actor, target } => {
            let client = hub_client(cli, paths, &config, actor, target)?;
            print_roles(cli, &client.roles().map_err(hub_error)?)
        }
        HubCommand::Addresses { .. }
        | HubCommand::Summary { .. }
        | HubCommand::Inbox {
            by_thread: true, ..
        }
        | HubCommand::Thread { tail: Some(_), .. } => run_view(cli, paths, &config, command),
        HubCommand::Inbox {
            actor,
            target,
            limit,
            expects_reply: true,
            ..
        } => {
            let client = hub_client(cli, paths, &config, actor, target)?;
            let awaiting = client.awaiting_reply(*limit).map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&awaiting);
            }
            print_awaiting(&awaiting);
            Ok(())
        }
        HubCommand::Inbox {
            actor,
            target,
            mark_read_through,
            limit,
            by_thread: false,
            expects_reply: false,
        } => {
            let client = hub_client(cli, paths, &config, actor, target)?;
            let page = client
                .inbox(*mark_read_through, *limit)
                .map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&page);
            }
            print_inbox(&page);
            Ok(())
        }
        HubCommand::Post { .. } => run_post(cli, paths, &config, command),
        HubCommand::Answer { .. } | HubCommand::Ask { .. } | HubCommand::Asks { .. } => {
            crate::commands::hub_asks::run(cli, paths, &config, command)
        }
        HubCommand::Scheduled { .. } => run_scheduled(cli, paths, &config, command),
        HubCommand::Thread { tail: None, .. } => run_thread(cli, paths, &config, command),
        HubCommand::Subscribe { .. } => run_subscribe(cli, paths, &config, command),
        HubCommand::Rebuild => {
            let hub = Hub::open(paths, &config).map_err(hub_error)?;
            let next = hub.rebuild(jiff::Timestamp::now()).map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&serde_json::json!({"rebuilt": true, "next_position": next}));
            }
            println!(
                "Rebuilt the hub index through position {}",
                next.saturating_sub(1)
            );
            Ok(())
        }
        HubCommand::Channel { .. } => unreachable!("served above"),
        HubCommand::Pair(args) => run_pair(cli, args),
    }
}

/// `vulcan hub pair`: ask a named remote for a service token, show the code
/// an operator enters on the Pair page, wait, and write the token file.
pub(crate) fn run_pair(cli: &Cli, args: &HubPairArgs) -> Result<(), CliError> {
    use vulcan_app::hub::pairing::{
        expand_token_file, prepare_token_file, printable, write_token_file, PairingClient,
        PairingRequest,
    };
    // `[hub.remote]` of the vault, when there is one, fills what is not given.
    let configured = cli
        .vault_root()
        .ok()
        .and_then(|root| {
            vulcan_core::load_vault_config(&VaultPaths::new(root))
                .config
                .hub
                .remote
        })
        .unwrap_or_default();
    let remote = args
        .remote
        .clone()
        .or_else(|| Some(configured.url.clone()).filter(|url| !url.is_empty()))
        .ok_or_else(|| {
            CliError::operation("name the remote with --remote, or set [hub.remote] url")
        })?;
    // `[hub.remote]`'s vault and token file belong to its hub, not to
    // another one `--remote` names.
    let same_hub = remote.trim_end_matches('/') == configured.url.trim_end_matches('/');
    let token_file = args
        .token_file
        .clone()
        .or_else(|| {
            same_hub
                .then(|| configured.token_file.as_deref().map(expand_token_file))
                .flatten()
        })
        .ok_or_else(|| {
            CliError::operation(
                "name the token file with --token-file, or set [hub.remote] token_file",
            )
        })?;
    // Before asking: a path found unwritable after approval would lose the
    // token and use up the name.
    if args.dry_run {
        vulcan_app::hub::pairing::check_token_file(&token_file).map_err(hub_error)?;
    } else {
        prepare_token_file(&token_file).map_err(hub_error)?;
    }
    let request = PairingRequest {
        name: args.name.trim().to_string(),
        profile: args.profile.trim().to_string(),
        vault: args
            .remote_vault
            .clone()
            .or_else(|| configured.vault.filter(|_| same_hub)),
        expiry: args.expires.clone(),
        host_label: args.host.clone().or_else(host_label),
    };
    if args.dry_run {
        let plan = serde_json::json!({
            "dry_run": true,
            "remote": remote,
            "request": request,
            "token_file": token_file,
        });
        if cli.output == OutputFormat::Json {
            return print_json(&plan);
        }
        println!(
            "Would ask {remote} for `{}` with profile `{}`, writing the token to {}",
            request.name,
            request.profile,
            token_file.display()
        );
        return Ok(());
    }
    let client = PairingClient::new(&remote).map_err(hub_error)?;
    let code = client.request(&request).map_err(hub_error)?;
    let page = code.verification_uri.as_deref().map_or_else(
        || format!("{}/app/pair", remote.trim_end_matches('/')),
        printable,
    );
    let user_code = printable(&code.user_code);
    announce_code(cli, &user_code, &page, code.expires_in)?;
    let token = client.wait(&code, std::thread::sleep).map_err(hub_error)?;
    write_token_file(&token_file, &token).map_err(|error| {
        CliError::operation(format!(
            "the grant `{}` was created, but its token could not be written ({error}); it is lost: ask an operator to revoke `{}` (the web app's Connections, or `vulcan mcp connections revoke` on the serving device) and pair again under a new name",
            request.name, request.name
        ))
    })?;
    if cli.output == OutputFormat::Json {
        println!(
            "{}",
            serde_json::json!({
                "event": "paired",
                "name": request.name,
                "token_file": token_file,
            })
        );
    } else {
        println!(
            "Paired `{}`: the token is in {} (owner-only).",
            request.name,
            token_file.display()
        );
    }
    Ok(())
}

/// Shows the code to enter and where: with `--output json` the first of
/// two line-delimited events.
fn announce_code(cli: &Cli, user_code: &str, page: &str, expires_in: u64) -> Result<(), CliError> {
    if cli.output == OutputFormat::Json {
        // Line-delimited: the code first, the outcome when decided.
        println!(
            "{}",
            serde_json::json!({
                "event": "code",
                "user_code": user_code,
                "verification_uri": page,
                "expires_in": expires_in,
            })
        );
    } else {
        println!("Enter this code on the Pair page: {user_code}");
        println!("  {page}");
        println!(
            "An operator of the vault approves it there; it expires in {} minutes. Waiting…",
            expires_in / 60
        );
    }
    std::io::Write::flush(&mut std::io::stdout()).map_err(|error| CliError::io(&error))
}

/// This host's name as a host label, when it is one.
fn host_label() -> Option<String> {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .and_then(|name| vulcan_daemon::mcp_state::suggested_grant_name(name.trim()))
}

/// `vulcan hub thread`: read one, change one (`--set`) or list threads.
fn run_thread(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    command: &HubCommand,
) -> Result<(), CliError> {
    match command {
        HubCommand::Thread {
            actor,
            target,
            id: Some(id),
            set,
            dry_run,
            ..
        } if !set.is_empty() => {
            let fields = parse_thread_set(set)?;
            let client = hub_client(cli, paths, config, actor, target)?;
            let outcome = client
                .set_thread_meta(id, &fields, *dry_run)
                .map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&outcome);
            }
            print_thread_meta(&outcome);
            Ok(())
        }
        HubCommand::Thread {
            actor,
            target,
            id,
            tail: None,
            topic,
            state,
            after,
            before,
            limit,
            project,
            archived,
            ..
        } => {
            let client = hub_client(cli, paths, config, actor, target)?;
            if let Some(id) = id {
                let page = client.thread(id, *after, *limit).map_err(hub_error)?;
                if cli.output == OutputFormat::Json {
                    return print_json(&page);
                }
                print_thread(&page);
                return Ok(());
            }
            let state = match state.as_str() {
                "resolved" => ThreadStateFilter::Resolved,
                "all" => ThreadStateFilter::All,
                _ => ThreadStateFilter::Open,
            };
            let archived = match archived.as_deref() {
                Some("only") => vulcan_app::hub::ArchivedFilter::Only,
                Some("include") => vulcan_app::hub::ArchivedFilter::Include,
                _ => vulcan_app::hub::ArchivedFilter::Exclude,
            };
            let list = client
                .thread_rows(&vulcan_app::hub::ThreadQuery {
                    topic: topic.clone(),
                    state,
                    before: *before,
                    limit: *limit,
                    project: project.clone(),
                    archived,
                })
                .map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&list);
            }
            print_threads(&list);
            Ok(())
        }
        _ => unreachable!("run_thread serves `hub thread`"),
    }
}

/// The remote hub a command goes to: `--remote`, else `[hub.remote]`,
/// unless `--local`.
pub(crate) fn remote_hub(
    config: &vulcan_core::HubConfig,
    target: &HubRemoteArgs,
) -> Result<Option<RemoteHub>, CliError> {
    if target.local {
        return Ok(None);
    }
    if let Some(url) = &target.remote {
        return RemoteHub::from_parts(
            url,
            target.token_env.as_deref().unwrap_or_default(),
            target.remote_vault.clone(),
        )
        .map(Some)
        .map_err(hub_error);
    }
    config
        .remote
        .as_ref()
        .map(RemoteHub::from_config)
        .transpose()
        .map_err(hub_error)
}

/// The hub a command calls and who calls it.
pub(crate) fn hub_client(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    actor: &HubActorArgs,
    target: &HubRemoteArgs,
) -> Result<HubClient, CliError> {
    if let Some(hub) = remote_hub(config, target)? {
        if actor.as_human.is_some() {
            return Err(CliError::operation(
                "--as-human acts on this device's hub; a remote hub acts as its token's connection (use --local)",
            ));
        }
        return Ok(HubClient::Remote {
            hub,
            session: actor.session.clone(),
        });
    }
    let hub = Hub::open(paths, config).map_err(hub_error)?;
    let caller = caller(cli, paths, config, actor)?;
    Ok(HubClient::Local {
        hub: Box::new(hub),
        caller,
    })
}

/// `vulcan hub subscribe`.
fn run_subscribe(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    command: &HubCommand,
) -> Result<(), CliError> {
    let HubCommand::Subscribe {
        actor,
        target,
        id,
        paths: globs,
        topics,
        threads,
        principals,
        remove,
        webhook,
        webhook_secret_env,
        webhook_ttl,
        remove_webhook,
    } = command
    else {
        unreachable!("run_subscribe serves `hub subscribe`")
    };
    let client = hub_client(cli, paths, config, actor, target)?;
    let webhook = match webhook {
        Some(url) => {
            let variable = webhook_secret_env.as_deref().unwrap_or_default();
            let secret = std::env::var(variable)
                .ok()
                .filter(|secret| !secret.trim().is_empty())
                .ok_or_else(|| {
                    CliError::operation(format!(
                        "--webhook-secret-env names `{variable}`, which is not set"
                    ))
                })?;
            Some(vulcan_app::hub::webhooks::WebhookRequest {
                url: url.clone(),
                secret,
                ttl: webhook_ttl.clone(),
            })
        }
        None => None,
    };
    let request = vulcan_app::hub::SubscribeRequest {
        id: id.clone(),
        paths: globs.clone(),
        topics: topics.clone(),
        threads: threads.clone(),
        principals: principals.clone(),
        remove: remove.clone(),
        webhook,
        remove_webhook: remove_webhook.clone(),
    };
    let list = client.subscribe(&request).map_err(hub_error)?;
    if cli.output == OutputFormat::Json {
        return print_json(&list);
    }
    if let Some(id) = &list.set {
        println!("Subscribed: {id}");
    }
    if let Some(id) = &list.removed {
        println!("Removed {id}");
    }
    if list.subscriptions.is_empty() {
        println!("No subscriptions.");
    }
    for subscription in &list.subscriptions {
        let terms: Vec<String> = subscription
            .topics
            .iter()
            .map(|topic| format!("topic:{topic}"))
            .chain(
                subscription
                    .threads
                    .iter()
                    .map(|thread| format!("thread {thread}")),
            )
            .chain(subscription.principals.iter().cloned())
            .chain(subscription.paths.iter().map(|glob| format!("path {glob}")))
            .collect();
        println!(
            "{} ({}): {}",
            subscription.id,
            subscription.owner,
            terms.join(", ")
        );
    }
    for webhook in &list.webhooks {
        println!(
            "webhook {} -> {} (lease ends {})",
            webhook.id, webhook.url, webhook.expires_at
        );
    }
    Ok(())
}

/// `vulcan hub post`.
fn run_post(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    command: &HubCommand,
) -> Result<(), CliError> {
    let HubCommand::Post {
        actor,
        target,
        to,
        thread,
        kind,
        title,
        expects_reply,
        priority,
        reply_to,
        resolve,
        reopen,
        refs,
        attach,
        choices,
        idempotency_key,
        not_before,
        task,
        project,
        thread_type,
        file,
        dry_run,
        body,
    } = command
    else {
        unreachable!("run_post serves `hub post`")
    };
    let client = hub_client(cli, paths, config, actor, target)?;
    let body = match (body, file) {
        (Some(body), _) => body.clone(),
        (None, Some(file)) => read_body(file)?,
        (None, None) => {
            return Err(CliError::operation(
                "give the post's body, or --file to read it",
            ))
        }
    };
    let files = read_attachments(attach)?;
    let attachments = if *dry_run {
        // Nothing is uploaded on a dry run, so the check leaves files out.
        Vec::new()
    } else {
        upload_attachments(&client, &files)?
    };
    let request = PostRequest {
        to: to
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(|message: String| CliError::operation(format!("--to: {message}")))?,
        thread: thread.clone(),
        kind: kind.clone(),
        body,
        title: title.clone(),
        expects_reply: *expects_reply,
        priority: priority.as_deref().map_or(Priority::Normal, parse_priority),
        reply_to: reply_to.clone(),
        resolve: if *resolve {
            Some(true)
        } else if *reopen {
            Some(false)
        } else {
            None
        },
        refs: refs.clone(),
        attachments,
        choices: choices.clone(),
        idempotency_key: idempotency_key.clone(),
        not_before: not_before.clone(),
        task: task.clone(),
        project: project.clone(),
        thread_type: thread_type.clone(),
        ..PostRequest::default()
    };
    if *dry_run {
        let plan = client.check_post(&request).map_err(hub_error)?;
        if cli.output == OutputFormat::Json {
            return print_json(
                &serde_json::json!({"dry_run": true, "post": plan, "attachments": files.len()}),
            );
        }
        print_plan(&plan);
        return Ok(());
    }
    let outcome = client.post(&request).map_err(hub_error)?;
    if cli.output == OutputFormat::Json {
        return print_json(&outcome);
    }
    print_posted(&outcome);
    print_hints(&outcome.hints);
    Ok(())
}

fn run_scheduled(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    command: &HubCommand,
) -> Result<(), CliError> {
    let HubCommand::Scheduled {
        actor,
        target,
        cancel,
        dry_run,
    } = command
    else {
        unreachable!("run_scheduled handles `hub scheduled`");
    };
    let client = hub_client(cli, paths, config, actor, target)?;
    let Some(post) = cancel else {
        let list = client.scheduled().map_err(hub_error)?;
        if cli.output == OutputFormat::Json {
            return print_json(&list);
        }
        if list.scheduled.is_empty() {
            println!("No delayed posts waiting.");
        }
        for outcome in &list.scheduled {
            println!(
                "{} {} for thread {} \"{}\" from {}\n  {}",
                outcome.not_before.as_deref().unwrap_or_default(),
                outcome.post.id,
                outcome.thread.id,
                outcome.thread.title,
                outcome.post.sender.display,
                outcome.post.body.lines().next().unwrap_or_default(),
            );
        }
        return Ok(());
    };
    if *dry_run {
        let list = client.scheduled().map_err(hub_error)?;
        let Some(outcome) = list.scheduled.into_iter().find(|o| o.post.id == *post) else {
            return Err(hub_error(HubError::NotFound(format!(
                "no delayed post `{post}` of yours waiting"
            ))));
        };
        if cli.output == OutputFormat::Json {
            return print_json(&serde_json::json!({ "dry_run": true, "cancel": outcome }));
        }
        println!(
            "Would call off {} for thread {} \"{}\", due at {}",
            outcome.post.id,
            outcome.thread.id,
            outcome.thread.title,
            outcome.not_before.as_deref().unwrap_or_default()
        );
        return Ok(());
    }
    let outcome = client.cancel_scheduled(post).map_err(hub_error)?;
    if cli.output == OutputFormat::Json {
        return print_json(&outcome);
    }
    println!(
        "{} {} for thread {} \"{}\"",
        if outcome.replayed {
            "Already called off"
        } else {
            "Called off"
        },
        outcome.post.id,
        outcome.thread.id,
        outcome.thread.title,
    );
    Ok(())
}

fn print_plan(plan: &vulcan_app::hub::PostPlan) {
    if plan.replay {
        println!("Would return the earlier post with this idempotency key");
    } else if plan.starts_thread {
        println!(
            "Would start thread {} ({}) for {}",
            plan.thread,
            plan.kind,
            plan.participants.join(", ")
        );
    } else {
        println!("Would reply in thread {} ({})", plan.thread, plan.kind);
    }
    print_hints(&plan.hints);
}

/// The hub's advice on a post, ask or change, such as valid projects.
pub(crate) fn print_hints(hints: &[String]) {
    for hint in hints {
        println!("Hint: {hint}");
    }
}

/// `--set key=value` pairs as thread fields; `null` clears a key.
fn parse_thread_set(pairs: &[String]) -> Result<vulcan_app::hub::ThreadMetaFields, CliError> {
    let mut fields = vulcan_app::hub::ThreadMetaFields::default();
    for pair in pairs {
        let (key, value) = pair.split_once('=').ok_or_else(|| {
            CliError::operation(format!(
                "--set `{pair}`: give `key=value` (`key=null` clears)"
            ))
        })?;
        let text = || (value != "null").then(|| value.to_string());
        let flag = || match value {
            "true" => Ok(true),
            "false" | "null" => Ok(false),
            _ => Err(CliError::operation(format!(
                "--set {key}: give true or false, not `{value}`"
            ))),
        };
        match key.trim() {
            "project" => fields.project = Some(text()),
            "type" => fields.thread_type = Some(text()),
            "title" => fields.title = Some(text()),
            "archived" => fields.archived = Some(flag()?),
            "pinned" => fields.pinned = Some(flag()?),
            other => {
                return Err(CliError::operation(format!(
                    "--set: unknown key `{other}`; use project, type, title, archived or pinned"
                )))
            }
        }
    }
    Ok(fields)
}

fn print_thread_meta(outcome: &vulcan_app::hub::ThreadMetaOutcome) {
    let verb = if outcome.dry_run {
        "Would change"
    } else {
        "Changed"
    };
    if outcome.changes.is_empty() {
        println!("Nothing to change in thread {}", outcome.thread.id);
    } else {
        let changes: Vec<String> = outcome
            .changes
            .iter()
            .map(|(key, value)| match value {
                serde_json::Value::Null => format!("{key} cleared"),
                serde_json::Value::String(text) => format!("{key} = {text}"),
                other => format!("{key} = {other}"),
            })
            .collect();
        println!(
            "{verb} thread {}: {}",
            outcome.thread.id,
            changes.join(", ")
        );
    }
    for skipped in &outcome.skipped {
        println!("Skipped {}: {}", skipped.key, skipped.reason);
    }
    print_hints(&outcome.hints);
    print_thread_line(&outcome.thread);
}

fn print_posted(outcome: &vulcan_app::hub::PostOutcome) {
    if let Some(due) = &outcome.not_before {
        println!(
            "{} {} for thread {} \"{}\", to be delivered at {due}",
            if outcome.replayed {
                "Already scheduled"
            } else {
                "Scheduled"
            },
            outcome.post.id,
            outcome.thread.id,
            outcome.thread.title,
        );
        return;
    }
    println!(
        "{} {} in thread {} \"{}\" at position {}",
        if outcome.replayed {
            "Already posted"
        } else {
            "Posted"
        },
        outcome.post.id,
        outcome.thread.id,
        outcome.thread.title,
        outcome.post.position
    );
}

fn read_attachments(paths: &[PathBuf]) -> Result<Vec<(&PathBuf, Vec<u8>)>, CliError> {
    paths
        .iter()
        .map(|path| {
            std::fs::read(path)
                .map(|bytes| (path, bytes))
                .map_err(|error| {
                    CliError::operation(format!("--attach {}: {error}", path.display()))
                })
        })
        .collect()
}

/// Uploads each file and returns the references a post attaches.
fn upload_attachments(
    client: &HubClient,
    files: &[(&PathBuf, Vec<u8>)],
) -> Result<Vec<String>, CliError> {
    files
        .iter()
        .map(|(path, bytes)| {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            let media_type =
                vulcan_app::hub::blobs::media_type_for_name(name.as_deref().unwrap_or_default());
            client
                .upload(bytes, media_type, name.as_deref())
                .map(|descriptor| format!("sha256:{}", descriptor.sha256))
                .map_err(hub_error)
        })
        .collect()
}

/// Who the CLI acts as: a declared person with `--as-human`, otherwise the
/// device's CLI grant under the `--permissions` profile.
pub(crate) fn caller(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    actor: &HubActorArgs,
) -> Result<HubCaller, CliError> {
    let selection = resolve_permission_profile(paths, cli.permissions.as_deref())
        .map_err(CliError::operation)?;
    let access = HubGrant::from_config(&selection.profile.hub);
    if let Some(human) = &actor.as_human {
        if !config.humans.contains_key(human) {
            return Err(CliError::operation(format!(
                "`{human}` is not a person this hub declares in [hub.humans]"
            )));
        }
        if access.access < vulcan_core::HubAccess::Post {
            return Err(CliError::operation(format!(
                "profile `{}` may not post in the hub, so it cannot act as a person",
                selection.name
            )));
        }
        let own = vulcan_app::hub::person_profile(paths, config, human).map_err(hub_error)?;
        let mut limits = vec![(selection.name.as_str(), &selection.profile)];
        limits.extend(own.as_ref().map(|(name, profile)| (name.as_str(), profile)));
        return HubCaller::for_person(config, human, "cli", &limits).map_err(hub_error);
    }
    let grant = fixed_grant_name("cli");
    Ok(HubCaller {
        grant_key: grant.clone(),
        grant_name: grant,
        session: actor.session.clone(),
        human: None,
        access,
        read_paths: Some(vulcan_core::PathPermission::from_config(
            &selection.profile.read,
        )),
        read_profiles: vec![(selection.name.clone(), selection.profile.clone())],
        read_hooked: false,
    })
}

pub(crate) fn read_body(file: &Path) -> Result<String, CliError> {
    if file == Path::new("-") {
        let mut body = String::new();
        std::io::stdin()
            .read_to_string(&mut body)
            .map_err(CliError::operation)?;
        Ok(body)
    } else {
        std::fs::read_to_string(file)
            .map_err(|error| CliError::operation(format!("{}: {error}", file.display())))
    }
}

pub(crate) fn parse_priority(priority: &str) -> Priority {
    match priority {
        "low" => Priority::Low,
        "high" => Priority::High,
        "urgent" => Priority::Urgent,
        _ => Priority::Normal,
    }
}

#[allow(clippy::needless_pass_by_value)] // shaped for `map_err(hub_error)`
pub(crate) fn hub_error(error: HubError) -> CliError {
    CliError::operation(error.to_string())
}

fn print_body(body: &str) {
    for line in body.lines() {
        println!("    {line}");
    }
}

fn print_inbox(page: &InboxPage) {
    if page.items.is_empty() && page.events.is_empty() && page.asks.is_empty() {
        println!("Nothing unread.");
        return;
    }
    for ask in &page.asks {
        println!(
            "#{} ask {} \"{}\" ({}): {}{}",
            ask.state_position,
            ask.kind.as_str(),
            ask.title,
            ask.thread,
            ask.state,
            ask.answer
                .as_ref()
                .and_then(|answer| answer.choice.as_deref().or(answer.text.as_deref()))
                .map_or_else(String::new, |answer| format!(": {}", first_line(answer)))
        );
    }
    for event in &page.events {
        println!(
            "#{} {} ({}){}",
            event.position,
            event.kind,
            event.time,
            event
                .commit
                .as_deref()
                .map_or_else(String::new, |commit| format!(" in {commit}"))
        );
        if let Some(source) = &event.source {
            println!(
                "    source {} at generation {}: {} added, {} changed, {} removed",
                source.source, source.generation, source.added, source.changed, source.removed
            );
        }
        for change in &event.changes {
            match &change.from {
                Some(from) => println!("    renamed {from} -> {}", change.path),
                None => println!(
                    "    {} {}",
                    format!("{:?}", change.change).to_lowercase(),
                    change.path
                ),
            }
        }
    }
    for item in &page.items {
        let post = &item.post;
        let ask = if post.expects_reply {
            ", expects a reply"
        } else {
            ""
        };
        println!(
            "#{} {} \"{}\" ({}): {} [{}{ask}]",
            post.position,
            item.header(),
            item.thread_title,
            post.thread,
            post.sender.display,
            post.kind
        );
        print_body(&post.body);
        print_choices(post);
    }
    println!(
        "{} unread. Mark these read with --mark-read-through {}{}",
        page.unread,
        page.next_position,
        if page.has_more { "; more follow" } else { "" }
    );
}

/// `vulcan hub inbox --expects-reply`.
fn print_awaiting(awaiting: &vulcan_app::hub::AwaitingReply) {
    if awaiting.items.is_empty() && awaiting.asks.is_empty() {
        println!("Nothing waits on your reply.");
        return;
    }
    for ask in &awaiting.asks {
        println!(
            "ask {} {} \"{}\" ({}) from {}",
            ask.id,
            ask.kind.as_str(),
            ask.title,
            ask.thread,
            ask.asker.display
        );
    }
    for item in &awaiting.items {
        let post = &item.post;
        println!(
            "#{} {} \"{}\" ({}): {} [{}]",
            post.position,
            item.header(),
            item.thread_title,
            post.thread,
            post.sender.display,
            post.kind
        );
        print_body(&post.body);
        print_choices(post);
    }
    if awaiting.has_more {
        println!("More follow; raise --limit.");
    }
}

/// A question's choices, for `vulcan hub answer`.
fn print_choices(post: &vulcan_app::hub::PostView) {
    if !post.choices.is_empty() {
        println!(
            "    choices: {} (answer with `vulcan hub answer {} {} <choice>`)",
            post.choices
                .iter()
                .map(|choice| format!("“{choice}”"))
                .collect::<Vec<_>>()
                .join(", "),
            post.thread,
            post.id
        );
    }
}

pub(crate) fn print_thread_line(thread: &ThreadView) {
    let marks = [(thread.pinned, ", pinned"), (thread.archived, ", archived")]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, mark)| *mark)
        .collect::<String>();
    println!(
        "{} {} [{}{marks}] \"{}\" ({} posts, last at {})",
        thread.id,
        thread.header(),
        thread.state,
        thread.title,
        thread.posts,
        thread.updated_at
    );
    if let Some(waiting) = &thread.waiting_on {
        println!("  Waiting on: {waiting}");
    } else if thread.no_owner {
        println!("  No owner");
    }
    if let Some(task) = &thread.task {
        println!("  Task: {}", task.label());
    }
}

pub(crate) fn print_thread(page: &ThreadPage) {
    print_thread_line(&page.thread);
    for post in &page.posts {
        let ask = if post.expects_reply {
            ", expects a reply"
        } else {
            ""
        };
        println!(
            "#{} {} [{}{ask}] {}",
            post.position, post.sender.display, post.kind, post.time
        );
        print_body(&post.body);
        print_choices(post);
    }
    if let Some(after) = page.next_after.filter(|_| page.has_more) {
        println!("More posts follow: --after {after}");
    }
}

fn print_threads(list: &ThreadList) {
    if list.threads.is_empty() {
        println!("No threads.");
    }
    for thread in &list.threads {
        print_thread_line(thread);
    }
    if let Some(before) = list.next_before.filter(|_| list.has_more) {
        println!("More threads follow: --before {before}");
    }
}
