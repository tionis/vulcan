//! `vulcan hub`: the vault's agent hub from the terminal.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use vulcan_app::hub::{
    fixed_grant_name, Hub, HubCaller, HubError, InboxPage, PostRequest, Priority, ThreadList,
    ThreadPage, ThreadStateFilter, ThreadView,
};
use vulcan_core::{resolve_permission_profile, HubGrant, VaultPaths};

use crate::cli::{Cli, HubActorArgs, HubCommand};
use crate::output::print_json;
use crate::{CliError, OutputFormat};

pub(crate) fn handle_hub_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &HubCommand,
) -> Result<(), CliError> {
    if let HubCommand::Channel { .. } = command {
        return crate::commands::hub_channel::run(cli, paths, command);
    }
    let config = vulcan_core::load_vault_config(paths).config.hub;
    let hub = Hub::open(paths, &config).map_err(hub_error)?;
    let now = jiff::Timestamp::now();
    match command {
        HubCommand::Topics { actor } => {
            let caller = caller(cli, paths, &config, actor)?;
            let topics = hub.topics(&caller);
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
        HubCommand::Inbox {
            actor,
            mark_read_through,
            limit,
        } => {
            let caller = caller(cli, paths, &config, actor)?;
            let page = hub
                .inbox(&caller, *mark_read_through, *limit, now)
                .map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&page);
            }
            print_inbox(&page);
            Ok(())
        }
        HubCommand::Post { .. } => run_post(cli, &hub, paths, &config, command, now),
        HubCommand::Thread {
            actor,
            id,
            topic,
            state,
            after,
            before,
            limit,
        } => {
            let caller = caller(cli, paths, &config, actor)?;
            if let Some(id) = id {
                let page = hub
                    .thread(&caller, id, *after, *limit, now)
                    .map_err(hub_error)?;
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
            let list = hub
                .threads(&caller, topic.as_deref(), state, *before, *limit, now)
                .map_err(hub_error)?;
            if cli.output == OutputFormat::Json {
                return print_json(&list);
            }
            print_threads(&list);
            Ok(())
        }
        HubCommand::Subscribe { .. } => run_subscribe(cli, &hub, paths, &config, command, now),
        HubCommand::Rebuild => {
            let next = hub.rebuild(now).map_err(hub_error)?;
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
    }
}

/// `vulcan hub subscribe`.
fn run_subscribe(
    cli: &Cli,
    hub: &Hub,
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    command: &HubCommand,
    now: jiff::Timestamp,
) -> Result<(), CliError> {
    let HubCommand::Subscribe {
        actor,
        id,
        paths: globs,
        topics,
        threads,
        principals,
        remove,
    } = command
    else {
        unreachable!("run_subscribe serves `hub subscribe`")
    };
    let caller = caller(cli, paths, config, actor)?;
    let request = vulcan_app::hub::SubscribeRequest {
        id: id.clone(),
        paths: globs.clone(),
        topics: topics.clone(),
        threads: threads.clone(),
        principals: principals.clone(),
        remove: remove.clone(),
    };
    let list = hub.subscribe(&caller, &request, now).map_err(hub_error)?;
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
    Ok(())
}

/// `vulcan hub post`.
fn run_post(
    cli: &Cli,
    hub: &Hub,
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    command: &HubCommand,
    now: jiff::Timestamp,
) -> Result<(), CliError> {
    let HubCommand::Post {
        actor,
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
        idempotency_key,
        file,
        dry_run,
        body,
    } = command
    else {
        unreachable!("run_post serves `hub post`")
    };
    let caller = caller(cli, paths, config, actor)?;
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
        upload_attachments(hub, &caller, &files, now)?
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
        idempotency_key: idempotency_key.clone(),
    };
    if *dry_run {
        let plan = hub.check_post(&caller, &request, now).map_err(hub_error)?;
        if cli.output == OutputFormat::Json {
            return print_json(
                &serde_json::json!({"dry_run": true, "post": plan, "attachments": files.len()}),
            );
        }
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
        return Ok(());
    }
    let outcome = hub.post(&caller, &request, now).map_err(hub_error)?;
    if cli.output == OutputFormat::Json {
        return print_json(&outcome);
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
    Ok(())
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
    hub: &Hub,
    caller: &HubCaller,
    files: &[(&PathBuf, Vec<u8>)],
    now: jiff::Timestamp,
) -> Result<Vec<String>, CliError> {
    files
        .iter()
        .map(|(path, bytes)| {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            let media_type =
                vulcan_app::hub::blobs::media_type_for_name(name.as_deref().unwrap_or_default());
            hub.upload(caller, bytes, media_type, name.as_deref(), now)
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
        return Ok(HubCaller::human(human));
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
    })
}

fn read_body(file: &Path) -> Result<String, CliError> {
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

fn parse_priority(priority: &str) -> Priority {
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

fn where_label(topic: Option<&str>) -> String {
    topic.map_or_else(|| "direct".to_string(), |topic| format!("topic:{topic}"))
}

fn print_body(body: &str) {
    for line in body.lines() {
        println!("    {line}");
    }
}

fn print_inbox(page: &InboxPage) {
    if page.items.is_empty() && page.events.is_empty() {
        println!("Nothing unread.");
        return;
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
            where_label(item.topic.as_deref()),
            item.thread_title,
            post.thread,
            post.sender.display,
            post.kind
        );
        print_body(&post.body);
    }
    println!(
        "{} unread. Mark these read with --mark-read-through {}{}",
        page.unread,
        page.next_position,
        if page.has_more { "; more follow" } else { "" }
    );
}

fn print_thread_line(thread: &ThreadView) {
    println!(
        "{} {} [{}] \"{}\" ({} posts, last at {})",
        thread.id,
        where_label(thread.topic.as_deref()),
        thread.state,
        thread.title,
        thread.posts,
        thread.updated_at
    );
}

fn print_thread(page: &ThreadPage) {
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
