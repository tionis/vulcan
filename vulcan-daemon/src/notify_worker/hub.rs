//! The hub producers (`docs/design/notifications.md`, slice 3): on the
//! vault's `[notifications] sender`, each person who routes `ask`,
//! `message` or `watch` has their push feed (`Hub::feed`) read into
//! records, minus what their mutes hold back; asks whose records are still
//! open are checked against the hub, so an ask answered, expired, withdrawn
//! or forwarded anywhere settles its records on every channel.
//!
//! The sender must hold the hub store: a vault whose hub is on another
//! device (`[hub.remote]`) gets nothing here, and `vulcan doctor` says so.
//! Presses act as the person through `via = home_assistant`, bounded by the
//! vault registration's profile and the person's own, with the same hub
//! calls and checks as answering on the hub.

use super::{enqueue_for_person, is_sender, log_failure, LocalOwner};
use crate::registry::{DaemonConfig, WikiRegistration};
use crate::telegram_bot::hub::AppLinks;
use vulcan_app::hub::{AnswerInput, FeedEvent, Hub, HubCaller, HubError, PostRequest};
use vulcan_app::notify::hub::{
    ask_key, ask_key_prefix, event_ask, feed_kind, hub_record, muted, Mute, MuteKind, HUB_KINDS,
    MUTE_MS,
};
use vulcan_app::notify::outbox::Outbox;
use vulcan_app::notify::NotificationPersonConfig;
use vulcan_core::{load_vault_config, HubAccess, HubConfig, VaultPaths};

/// Feed events read per person and vault per page.
const PAGE: usize = 20;
/// Pages read per person and vault per round.
const PAGES: usize = 10;

/// Where the feed position of `person` in `vault` is kept in the outbox.
fn position_key(vault: &str, person: &str) -> String {
    format!("hub:{vault}:{person}")
}

/// Whether `person` routes any hub kind.
fn routes_hub(person: &NotificationPersonConfig) -> bool {
    HUB_KINDS
        .iter()
        .any(|kind| person.channels_for(*kind).next().is_some())
}

/// `person` in the hub of `registration`, acting through `via`, bounded by
/// the registration's permission profile and the person's own profile.
/// Refused for a hub on another device.
pub(crate) fn person_caller(
    paths: &VaultPaths,
    hub: &HubConfig,
    registration: &WikiRegistration,
    person: &str,
    via: &str,
) -> Result<HubCaller, String> {
    if !hub.enabled {
        return Err(format!("Vault {} has no hub.", registration.id));
    }
    if hub.remote.is_some() {
        return Err(format!(
            "Vault {} uses a hub on another device ([hub.remote]).",
            registration.id
        ));
    }
    let device = vulcan_core::resolve_device_permission_profile(
        paths,
        registration.permissions_profile.as_deref(),
    )
    .map_err(|error| error.to_string())?;
    let own =
        vulcan_app::hub::person_profile(paths, hub, person).map_err(|error| error.to_string())?;
    let mut limits = vec![(device.name.as_str(), &device.profile)];
    limits.extend(own.as_ref().map(|(name, profile)| (name.as_str(), profile)));
    let caller =
        HubCaller::for_person(hub, person, via, &limits).map_err(|error| error.to_string())?;
    if caller.access.access < HubAccess::Read {
        return Err(format!(
            "`{person}` may not read the hub of {}.",
            registration.id
        ));
    }
    Ok(caller)
}

/// The hub producers: for each vault this device sends for whose hub it
/// holds, every person who routes a hub kind gets the records of their
/// feed since the last round, and their open asks are settled where the
/// hub settled them.
pub fn produce_hub(outbox: &mut Outbox, config: &DaemonConfig, now: i64, local: &LocalOwner) {
    for registration in &config.vaults {
        let paths = VaultPaths::new(&registration.path);
        let vault_config = load_vault_config(&paths).config;
        let notifications = vault_config.notifications;
        let hub_config = vault_config.hub;
        if !is_sender(&notifications, local)
            || !hub_config.enabled
            || hub_config.remote.is_some()
            || !notifications.people.values().any(routes_hub)
        {
            continue;
        }
        let hub = match Hub::open(&paths, &hub_config) {
            Ok(hub) => hub,
            Err(error) => {
                log_failure("hub", &error.to_string());
                continue;
            }
        };
        let vault = registration.id.as_str();
        let links = AppLinks::for_vault(config, vault);
        let open_asks = outbox
            .open_settle_keys(&ask_key_prefix(vault))
            .unwrap_or_else(|error| {
                log_failure("outbox", &error.to_string());
                Vec::new()
            });
        for (name, person) in &notifications.people {
            if !routes_hub(person) || !hub_config.humans.contains_key(name) {
                continue;
            }
            // Read as a Home Assistant press would answer, so a permission
            // ask the person may answer is an ask whichever channel carries
            // it.
            let caller =
                match person_caller(&paths, &hub_config, registration, name, "home_assistant") {
                    Ok(caller) => caller,
                    Err(error) => {
                        log_failure("hub", &error);
                        continue;
                    }
                };
            if let Err(error) = read_feed(outbox, &hub, &caller, &links, vault, name, person, now) {
                log_failure("hub", &error);
            }
            let asks = open_asks
                .iter()
                .filter(|(owner, _)| owner == name)
                .map(|(_, key)| key.as_str());
            settle_asks(outbox, &hub, &caller, vault, asks, now);
        }
    }
}

/// Records the person's feed after the kept position, minus kinds they do
/// not route and what their mutes hold back. The first round starts at the
/// hub's end, not its history.
#[allow(clippy::too_many_arguments)]
fn read_feed(
    outbox: &mut Outbox,
    hub: &Hub,
    caller: &HubCaller,
    links: &AppLinks,
    vault: &str,
    name: &str,
    person: &NotificationPersonConfig,
    now: i64,
) -> Result<(), String> {
    let key = position_key(vault, name);
    let stamp = jiff::Timestamp::from_millisecond(now).unwrap_or_else(|_| jiff::Timestamp::now());
    let kept = outbox
        .state(&key)
        .map_err(|error| error.to_string())?
        .and_then(|value| value.parse::<u64>().ok());
    let Some(mut after) = kept else {
        let tail = hub
            .store()
            .bounds()
            .map_err(|error| error.to_string())?
            .next
            .saturating_sub(1);
        return outbox
            .set_state(&key, &tail.to_string())
            .map_err(|error| error.to_string());
    };
    let mutes = outbox
        .mutes(Some(name), now)
        .map_err(|error| error.to_string())?;
    for _ in 0..PAGES {
        let page = hub
            .feed(caller, after, PAGE, stamp)
            .map_err(|error| error.to_string())?;
        for event in &page.events {
            let routed =
                feed_kind(event).is_some_and(|kind| person.channels_for(kind).next().is_some());
            if routed && !muted(event, vault, &mutes) {
                if let Some(record) =
                    hub_record(vault, name, event, event_link(links, vault, event))
                {
                    // Not recorded: the next round starts here again.
                    enqueue_for_person(outbox, person, &record, now)?;
                }
            }
            after = event.position;
            outbox
                .set_state(&key, &after.to_string())
                .map_err(|error| error.to_string())?;
        }
        // Past posts loop protection held back as well.
        after = after.max(page.next);
        outbox
            .set_state(&key, &after.to_string())
            .map_err(|error| error.to_string())?;
        if !page.has_more {
            break;
        }
    }
    Ok(())
}

/// The web app's page of what `event` is about.
fn event_link(links: &AppLinks, vault: &str, event: &FeedEvent) -> Option<String> {
    if let Some(ask) = event_ask(event) {
        return links.ask(vault, &ask.id);
    }
    match event.data["id"].as_str() {
        Some(post) if event.kind == "post.created" => links.post(vault, post),
        _ => links.vault_home(vault),
    }
}

/// Settles the records of asks in `keys` the person can no longer answer:
/// answered, expired, withdrawn or forwarded anywhere, or gone from their
/// sight.
fn settle_asks<'a>(
    outbox: &Outbox,
    hub: &Hub,
    caller: &HubCaller,
    vault: &str,
    keys: impl Iterator<Item = &'a str>,
    now: i64,
) {
    let prefix = ask_key_prefix(vault);
    let stamp = jiff::Timestamp::from_millisecond(now).unwrap_or_else(|_| jiff::Timestamp::now());
    for key in keys {
        let Some(id) = key.strip_prefix(&prefix) else {
            continue;
        };
        let closed = match hub.ask_detail(caller, id, stamp) {
            Ok(ask) => ask.state != "pending" || !ask.answerable,
            Err(HubError::NotFound(_) | HubError::PermissionDenied(_)) => true,
            Err(_) => false,
        };
        if closed {
            if let Err(error) = outbox.settle(key, now) {
                log_failure("outbox", &error.to_string());
            }
        }
    }
}

/// What a hub press does, with the person's hub and caller.
pub(crate) struct HubPress<'a> {
    pub registration: &'a WikiRegistration,
    pub person: &'a str,
}

impl HubPress<'_> {
    fn open(&self) -> Result<(Hub, HubCaller), String> {
        let paths = VaultPaths::new(&self.registration.path);
        let hub_config = load_vault_config(&paths).config.hub;
        let caller = person_caller(
            &paths,
            &hub_config,
            self.registration,
            self.person,
            "home_assistant",
        )?;
        let hub = Hub::open(&paths, &hub_config).map_err(|error| error.to_string())?;
        Ok((hub, caller))
    }

    /// Answers `ask` with `input` as the person; the hub refuses what the
    /// person may not answer on the hub either. The ask's records settle
    /// on every channel.
    pub fn answer(
        &self,
        outbox: &Outbox,
        ask: &str,
        input: &AnswerInput,
        now: i64,
    ) -> Result<String, String> {
        let (hub, caller) = self.open()?;
        let stamp =
            jiff::Timestamp::from_millisecond(now).unwrap_or_else(|_| jiff::Timestamp::now());
        let outcome = hub
            .answer_ask(&caller, ask, input, stamp)
            .map_err(|error| error.to_string())?;
        outbox
            .settle(&ask_key(self.registration.id.as_str(), ask), now)
            .map_err(|error| error.to_string())?;
        Ok(outcome
            .ask
            .answer
            .and_then(|answer| answer.choice)
            .map_or_else(
                || "Answered.".to_string(),
                |choice| format!("Answered “{choice}”."),
            ))
    }

    /// Posts `text` in reply to `post` in `thread` as the person.
    pub fn reply(&self, thread: &str, post: &str, text: &str, now: i64) -> Result<String, String> {
        let (hub, caller) = self.open()?;
        if caller.access.access < HubAccess::Post {
            return Err(format!(
                "`{}` may not post in the hub of {}.",
                self.person, self.registration.id
            ));
        }
        let stamp =
            jiff::Timestamp::from_millisecond(now).unwrap_or_else(|_| jiff::Timestamp::now());
        hub.post(
            &caller,
            &PostRequest {
                thread: Some(thread.to_string()),
                reply_to: Some(post.to_string()),
                body: text.to_string(),
                ..PostRequest::default()
            },
            stamp,
        )
        .map(|outcome| format!("Posted to “{}”.", outcome.thread.title))
        .map_err(|error| error.to_string())
    }
}

/// Mutes `value` (a thread or a sender) for the person in `vault` for 7
/// days.
pub(crate) fn mute(
    outbox: &Outbox,
    person: &str,
    vault: &str,
    kind: MuteKind,
    value: &str,
    label: &str,
    now: i64,
) -> Result<String, String> {
    outbox
        .put_mute(&Mute {
            person: person.to_string(),
            vault: vault.to_string(),
            kind,
            value: value.to_string(),
            label: label.to_string(),
            until_ms: now + MUTE_MS,
        })
        .map_err(|error| error.to_string())?;
    Ok(match kind {
        MuteKind::Thread => format!("Muted “{label}” for 7 days."),
        MuteKind::Sender => format!("Muted {label} for 7 days."),
    })
}
