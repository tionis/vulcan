//! Webhooks as the agent hub's push adapter (`docs/specs/agent-hub.md` §11).
//!
//! A notification webhook with the `hub` event and a `hub_human` receives
//! that person's push feed (`Hub::feed`, so loop protection applies) for each
//! registered vault whose `[hub.humans.<name>] delivery` lists
//! `webhook:<sink name>`. Delivery is at least once and in order: a position
//! advances only after the endpoint accepts the event, and a failing sink
//! retries with backoff without holding back the others. The vault's
//! registration profile must allow the sink's URL (network permission).
//!
//! The same worker rings the doorbells agents register for their own feed
//! (`subscribe` with `webhook`): one signed request, without post content,
//! when something new reaches the agent's inbox, coalescing what arrived
//! since the last ring. A doorbell goes only to a host still on the vault's
//! `[hub.webhooks] allowed_hosts`; a host allowed through a wildcard must
//! resolve to public addresses, and the request goes to the address that
//! was checked.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use vulcan_app::hub::{FeedEvent, Hub, HubCaller};
use vulcan_core::{
    load_vault_config, resolve_device_permission_profile, PermissionGuard as _,
    ProfilePermissionGuard, VaultPaths,
};

use crate::registry::{
    DaemonWebhookFormat, DaemonWebhookNotificationConfig, NotificationEvent, WikiRegistration,
    WikiRegistry,
};
use crate::shutdown::ShutdownSignal;

const ROUND_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 5_000 });
const BATCH: usize = 20;
const TIMEOUT: Duration = Duration::from_secs(10);
const BACKOFF_BASE: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5_000 });
const MAX_BACKOFF: Duration = Duration::from_secs(300);
const STATE_FILE: &str = "hub-delivery.json";
/// The type of a delivered feed event, in a `CloudEvents` envelope.
pub const HUB_DELIVERY_TYPE: &str = "dev.tionis.vulcan.hub.delivery.v1";
/// The type of an agent's doorbell.
pub const HUB_DOORBELL_TYPE: &str = "dev.tionis.vulcan.hub.doorbell.v1";
/// How often each vault's reminders for agents are checked.
const REMINDER_INTERVAL: Duration = Duration::from_secs(30);
/// Feed pages read for one doorbell before it rings with what it has.
const DOORBELL_PAGES: usize = 10;

/// Positions per `<sink>/<vault>/<person>`; device state, rebuilt from the
/// hub's end when lost.
#[derive(Debug, Default, Serialize, Deserialize)]
struct DeliveryState {
    #[serde(default)]
    positions: BTreeMap<String, u64>,
    /// How each agent webhook's doorbell went, per `<vault>/<webhook id>`,
    /// for operators. Only live webhooks are kept.
    #[serde(default)]
    doorbells: BTreeMap<String, DoorbellStatus>,
}

/// How an agent webhook's doorbell went: when it last rang and last failed
/// (RFC 3339), why it failed, and how many attempts in a row have.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoorbellStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_rung_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub failures: u32,
}

/// The doorbell status of every live agent webhook on this device, per
/// `<vault>/<webhook id>`, as the delivery worker last saved it.
#[must_use]
pub fn doorbell_statuses(state_root: &Path) -> BTreeMap<String, DoorbellStatus> {
    DeliveryState::load(&state_root.join(STATE_FILE)).doorbells
}

impl DeliveryState {
    fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(temporary, path)
    }
}

/// Whether any configured webhook delivers the hub.
#[must_use]
pub fn hub_webhooks(sinks: &[DaemonWebhookNotificationConfig]) -> bool {
    sinks.iter().any(is_hub_sink)
}

/// Whether the delivery worker has work: a webhook that delivers the hub,
/// or a registered vault whose hub this device hosts, whose ask deadlines
/// and other timed transitions it applies (`docs/specs/hub-attention.md`
/// §4.1 rule 4).
#[must_use]
pub fn hub_delivery_needed(config: &crate::registry::DaemonConfig) -> bool {
    hub_webhooks(&config.notifications.webhooks)
        || config.vaults.iter().any(|vault| {
            let hub = load_vault_config(&VaultPaths::new(&vault.path)).config.hub;
            hub.enabled && hub.remote.is_none()
        })
}

fn is_hub_sink(sink: &DaemonWebhookNotificationConfig) -> bool {
    sink.hub_human.is_some() && sink.events.contains(&NotificationEvent::Hub)
}

struct Backoff {
    failures: u32,
    until: Instant,
}

/// Delivers until `stop`; reads the registry each round, so sinks and
/// vaults added later are picked up.
pub fn run_hub_delivery(
    registry: &WikiRegistry,
    state_root: &Path,
    stop: &ShutdownSignal,
) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(TIMEOUT)
        .timeout(TIMEOUT)
        .build()
        .map_err(|error| format!("HTTP client: {error}"))?;
    let path = state_root.join(STATE_FILE);
    let mut state = DeliveryState::load(&path);
    let mut backoff: BTreeMap<String, Backoff> = BTreeMap::new();
    let mut reminders_checked: BTreeMap<String, Instant> = BTreeMap::new();
    loop {
        if let Ok(config) = registry.poll() {
            let sinks = config
                .notifications
                .webhooks
                .iter()
                .filter(|sink| is_hub_sink(sink))
                .collect::<Vec<_>>();
            for sink in sinks {
                for vault in &config.vaults {
                    let key = format!(
                        "{}/{}/{}",
                        sink.name,
                        vault.id,
                        sink.hub_human.as_deref().unwrap_or_default()
                    );
                    if backoff
                        .get(&key)
                        .is_some_and(|entry| Instant::now() < entry.until)
                    {
                        continue;
                    }
                    let before = state.positions.get(&key).copied();
                    match deliver_vault(&client, sink, vault, &key, &mut state) {
                        Ok(()) => {
                            backoff.remove(&key);
                        }
                        Err(reason) => {
                            let entry = backoff.entry(key.clone()).or_insert(Backoff {
                                failures: 0,
                                until: Instant::now(),
                            });
                            entry.failures = entry.failures.saturating_add(1);
                            let delay = BACKOFF_BASE
                                .saturating_mul(1 << entry.failures.min(6))
                                .min(MAX_BACKOFF);
                            entry.until = Instant::now() + delay;
                            if entry.failures == 1 || entry.failures.is_multiple_of(10) {
                                eprintln!(
                                    "level=warning event=hub_delivery_failed sink={} vault={} reason={reason} attempts={}",
                                    sink.name, vault.id, entry.failures
                                );
                            }
                        }
                    }
                    // Saved only when a position moved: rewriting it every
                    // round replaced a file every 5 s per sink and vault.
                    if state.positions.get(&key).copied() != before {
                        let _ = state.save(&path);
                    }
                }
            }
            for vault in &config.vaults {
                ring_doorbells(vault, &mut state, &mut backoff, &path);
                let due = reminders_checked
                    .get(vault.id.as_str())
                    .is_none_or(|last| last.elapsed() >= REMINDER_INTERVAL);
                if due {
                    reminders_checked.insert(vault.id.to_string(), Instant::now());
                    post_reminders(vault);
                    apply_due_asks(vault, state_root);
                }
            }
        }
        if stop.wait_timeout(ROUND_INTERVAL) {
            return Ok(());
        }
    }
}

/// Sends the sink's person the events of one vault since its position.
fn deliver_vault(
    client: &reqwest::blocking::Client,
    sink: &DaemonWebhookNotificationConfig,
    vault: &WikiRegistration,
    key: &str,
    state: &mut DeliveryState,
) -> Result<(), &'static str> {
    let Some(human) = sink.hub_human.as_deref() else {
        return Ok(());
    };
    let paths = VaultPaths::new(&vault.path);
    let config = load_vault_config(&paths).config.hub;
    let entry = format!("webhook:{}", sink.name);
    // A hub on another device is delivered by that device.
    let opted_in = config.enabled
        && config.remote.is_none()
        && config
            .humans
            .get(human)
            .is_some_and(|person| person.delivery.contains(&entry));
    if !opted_in {
        return Ok(());
    }
    let selection = resolve_device_permission_profile(&paths, vault.permissions_profile.as_deref())
        .map_err(|_| "permission_profile_invalid")?;
    ProfilePermissionGuard::new(&paths, selection)
        .check_network(&sink.url)
        .map_err(|_| "network_permission_denied")?;
    let hub = Hub::open(&paths, &config).map_err(|_| "hub_unavailable")?;
    let Some(&after) = state.positions.get(key) else {
        // Start at the hub's end, not its history.
        let bounds = hub.store().bounds().map_err(|_| "hub_unavailable")?;
        state
            .positions
            .insert(key.to_string(), bounds.next.saturating_sub(1));
        return Ok(());
    };
    let own = vulcan_app::hub::person_profile(&paths, &config, human)
        .map_err(|_| "permission_profile_invalid")?;
    let limits: Vec<(&str, &vulcan_core::PermissionProfile)> = own
        .iter()
        .map(|(name, profile)| (name.as_str(), profile))
        .collect();
    let caller = HubCaller::for_person(&config, human, "webhook", &limits)
        .map_err(|_| "permission_profile_invalid")?;
    let page = hub
        .feed(&caller, after, BATCH, jiff::Timestamp::now())
        .map_err(|_| "hub_unavailable")?;
    for event in &page.events {
        send(client, sink, vault.id.as_str(), human, event)?;
        state.positions.insert(key.to_string(), event.position);
    }
    // Past what loop protection held back as well.
    state.positions.insert(key.to_string(), page.next);
    Ok(())
}

/// Applies what came due in `vault`'s hub when this device hosts its store:
/// ask deadlines, lapsed Allows, ended channel sessions and asks of revoked
/// askers. Hub calls on the device apply them too; the daemon makes them
/// happen while nobody calls.
fn apply_due_asks(vault: &WikiRegistration, state_root: &Path) {
    let paths = VaultPaths::new(&vault.path);
    let config = load_vault_config(&paths).config.hub;
    if !config.enabled || config.remote.is_some() {
        return;
    }
    let Ok(hub) = Hub::open(&paths, &config) else {
        return;
    };
    let now = jiff::Timestamp::now();
    // Connections revoked anywhere (the web app, declarative apply, token
    // checks): the hub withdraws their pending asks.
    let store = crate::mcp_state::McpAuthorizationStore::at(state_root);
    if let Ok(grants) = store.list_grants(None) {
        for grant in grants
            .iter()
            .filter(|grant| grant.wiki_id == vault.id && grant.revoked_at.is_some())
        {
            let key = grant.id.to_string();
            if hub.grant_known_active(&key, now).unwrap_or(false) {
                let _ = hub.note_grant_revoked(&key, now);
            }
        }
    }
    if let Err(error) = hub.apply_due(now) {
        eprintln!(
            "level=warning event=hub_timers_failed vault={} reason={error}",
            vault.id
        );
    }
}

/// Posts the due reminders of `vault`'s tasks for agents.
fn post_reminders(vault: &WikiRegistration) {
    let paths = VaultPaths::new(&vault.path);
    let config = load_vault_config(&paths).config.hub;
    if !config.enabled || !config.reminders.enabled {
        return;
    }
    let Ok(hub) = Hub::open(&paths, &config) else {
        return;
    };
    match vulcan_app::hub::reminders::deliver_hub_reminders(
        &paths,
        &hub,
        &config.reminders,
        jiff::Timestamp::now(),
    ) {
        Ok(report) => {
            if !report.posted.is_empty() || report.rate_limited {
                eprintln!(
                    "level=info event=hub_reminders vault={} posted={} rate_limited={}",
                    vault.id,
                    report.posted.len(),
                    report.rate_limited
                );
            }
        }
        Err(error) => eprintln!(
            "level=warning event=hub_reminders_failed vault={} reason={error}",
            vault.id
        ),
    }
}

/// Rings the doorbell of each live webhook of `vault` that has something
/// new, each with its own position and backoff.
fn ring_doorbells(
    vault: &WikiRegistration,
    state: &mut DeliveryState,
    backoff: &mut BTreeMap<String, Backoff>,
    path: &Path,
) {
    let paths = VaultPaths::new(&vault.path);
    let config = load_vault_config(&paths).config.hub;
    if !config.enabled || config.webhooks.allowed_hosts.is_empty() {
        return;
    }
    let Ok(hub) = Hub::open(&paths, &config) else {
        return;
    };
    let now = jiff::Timestamp::now();
    let Ok(webhooks) = hub.active_webhooks(now) else {
        return;
    };
    // Statuses of webhooks that are gone go with them.
    let prefix = format!("{}/", vault.id);
    let live = webhooks
        .iter()
        .map(|webhook| format!("{prefix}{}", webhook.id))
        .collect::<std::collections::BTreeSet<_>>();
    let before_prune = state.doorbells.len();
    state
        .doorbells
        .retain(|key, _| !key.starts_with(&prefix) || live.contains(key));
    let mut changed = state.doorbells.len() != before_prune;
    for webhook in webhooks {
        let key = format!("doorbell/{}/{}", vault.id, webhook.id);
        if backoff
            .get(&key)
            .is_some_and(|entry| Instant::now() < entry.until)
        {
            continue;
        }
        let status_key = format!("{prefix}{}", webhook.id);
        let before = state.positions.get(&key).copied();
        let now = jiff::Timestamp::now().to_string();
        match ring(&hub, &config.webhooks, vault.id.as_str(), &webhook, before) {
            Ok((position, rung)) => {
                backoff.remove(&key);
                state.positions.insert(key.clone(), position);
                let status = state.doorbells.entry(status_key).or_default();
                if rung || status.failures > 0 {
                    if rung {
                        status.last_rung_at = Some(now);
                    }
                    status.failures = 0;
                    changed = true;
                }
            }
            Err(reason) => {
                let entry = backoff.entry(key.clone()).or_insert(Backoff {
                    failures: 0,
                    until: Instant::now(),
                });
                entry.failures = entry.failures.saturating_add(1);
                let delay = BACKOFF_BASE
                    .saturating_mul(1 << entry.failures.min(6))
                    .min(MAX_BACKOFF);
                entry.until = Instant::now() + delay;
                let status = state.doorbells.entry(status_key).or_default();
                status.last_failed_at = Some(now);
                status.last_error = Some(reason.to_string());
                status.failures = entry.failures;
                changed = true;
                if entry.failures == 1 || entry.failures.is_multiple_of(10) {
                    eprintln!(
                        "level=warning event=hub_doorbell_failed vault={} webhook={} reason={reason} attempts={}",
                        vault.id, webhook.id, entry.failures
                    );
                }
            }
        }
        changed |= state.positions.get(&key).copied() != before;
    }
    if changed {
        let _ = state.save(path);
    }
}

/// Reads the webhook's feed after its position (its registration when it
/// has none) and rings once when anything arrived; returns the position to
/// keep and whether it rang.
fn ring(
    hub: &Hub,
    allowlist: &vulcan_core::HubWebhooksConfig,
    vault: &str,
    webhook: &vulcan_app::hub::webhooks::ActiveWebhook,
    after: Option<u64>,
) -> Result<(u64, bool), &'static str> {
    let mut position = after.unwrap_or(webhook.since).max(webhook.since);
    let mut latest = None;
    for _ in 0..DOORBELL_PAGES {
        let page = hub
            .feed(&webhook.caller, position, BATCH, jiff::Timestamp::now())
            .map_err(|_| "hub_unavailable")?;
        if let Some(event) = page.events.last() {
            latest = Some(event.position);
        }
        position = page.next.max(position);
        if !page.has_more {
            break;
        }
    }
    let Some(latest) = latest else {
        return Ok((position, false));
    };
    send_doorbell(allowlist, vault, webhook, latest)?;
    Ok((position, true))
}

fn send_doorbell(
    allowlist: &vulcan_core::HubWebhooksConfig,
    vault: &str,
    webhook: &vulcan_app::hub::webhooks::ActiveWebhook,
    position: u64,
) -> Result<(), &'static str> {
    // The allowlist may have changed since the registration.
    let url = vulcan_app::hub::webhooks::check_webhook_url(allowlist, &webhook.url)
        .map_err(|_| "host_not_allowed")?;
    let host = url.host_str().ok_or("host_not_allowed")?.to_string();
    let bare = host.trim_matches(['[', ']']).to_string();
    let mut builder = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(TIMEOUT)
        .timeout(TIMEOUT);
    if allowlist.allows(&bare) == Some(false) {
        // Allowed only through a wildcard: whatever the name resolves to
        // must be public, and the request goes to the checked address.
        let port = url.port_or_known_default().ok_or("host_not_allowed")?;
        let address = std::net::ToSocketAddrs::to_socket_addrs(&(bare.as_str(), port))
            .map_err(|_| "dns_error")?
            .find(|address| is_public(address.ip()))
            .ok_or("host_not_public")?;
        builder = builder.resolve(&bare, address);
    }
    let client = builder.build().map_err(|_| "transport_error")?;
    let body = serde_json::to_vec(&doorbell_payload(vault, webhook, position))
        .map_err(|_| "serialization_error")?;
    let now = u64::try_from(jiff::Timestamp::now().as_millisecond()).unwrap_or_default();
    let response = client
        .post(url)
        .header("User-Agent", "vulcan-daemon/1")
        .header("Content-Type", "application/json")
        .header(
            "Idempotency-Key",
            format!("vulcan-hub-doorbell-{vault}-{}-{position}", webhook.id),
        )
        .header(
            "Vulcan-Signature",
            crate::rest_integrations::sign_webhook(webhook.secret.as_bytes(), &body, now),
        )
        .body(body)
        .send()
        .map_err(|_| "transport_error")?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err("http_status")
    }
}

/// Whether an address is on the public internet: not loopback, private,
/// link-local, shared (CGNAT), unique-local, multicast or unspecified.
fn is_public(address: std::net::IpAddr) -> bool {
    match address {
        std::net::IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || (a == 100 && (64..128).contains(&b))
                || a == 0)
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(std::net::IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80)
        }
    }
}

/// The doorbell: who has mail and up to which position. No post content.
fn doorbell_payload(
    vault: &str,
    webhook: &vulcan_app::hub::webhooks::ActiveWebhook,
    position: u64,
) -> Value {
    json!({
        "specversion": "1.0",
        "type": HUB_DOORBELL_TYPE,
        "source": format!("vulcan:{vault}"),
        "id": format!("{vault}-{}-{position}", webhook.id),
        "time": jiff::Timestamp::now().to_string(),
        "datacontenttype": "application/json",
        "data": {
            "vault": vault,
            "recipient": webhook.owner,
            "webhook": webhook.id,
            "position": position,
        },
    })
}

fn send(
    client: &reqwest::blocking::Client,
    sink: &DaemonWebhookNotificationConfig,
    vault: &str,
    human: &str,
    event: &FeedEvent,
) -> Result<(), &'static str> {
    let mut request = client
        .post(&sink.url)
        .header("User-Agent", "vulcan-daemon/1")
        .header(
            "Idempotency-Key",
            format!("vulcan-hub-{vault}-{human}-{}", event.position),
        );
    if let Some(name) = &sink.token_env {
        let token = std::env::var(name).map_err(|_| "credential_unavailable")?;
        request = request.bearer_auth(token);
    }
    let body = match sink.format {
        DaemonWebhookFormat::Json => {
            request = request.header("Content-Type", "application/json");
            serde_json::to_vec(&json_payload(vault, human, event))
                .map_err(|_| "serialization_error")?
        }
        DaemonWebhookFormat::Ntfy => {
            let (title, body, priority) = ntfy_message(vault, event);
            request = request
                .header("Title", title)
                .header("Priority", priority)
                .header("Tags", "speech_balloon,vulcan");
            body.into_bytes()
        }
    };
    if let Some(name) = &sink.secret_env {
        let secret = std::env::var(name).map_err(|_| "credential_unavailable")?;
        let now = u64::try_from(jiff::Timestamp::now().as_millisecond()).unwrap_or_default();
        request = request.header(
            "Vulcan-Signature",
            crate::rest_integrations::sign_webhook(secret.as_bytes(), &body, now),
        );
    }
    let response = request.body(body).send().map_err(|_| "transport_error")?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err("http_status")
    }
}

/// A `CloudEvents` envelope around the feed event.
fn json_payload(vault: &str, human: &str, event: &FeedEvent) -> Value {
    json!({
        "specversion": "1.0",
        "type": HUB_DELIVERY_TYPE,
        "source": format!("vulcan:{vault}"),
        "id": format!("{vault}-{human}-{}", event.position),
        "time": jiff::Timestamp::now().to_string(),
        "datacontenttype": "application/json",
        "data": {
            "vault": vault,
            "human": human,
            "position": event.position,
            "kind": event.kind,
            "event": event.data,
        },
    })
}

/// Header-safe text: one line, bounded, control characters dropped.
fn header_text(text: &str, limit: usize) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(limit)
        .collect()
}

fn ntfy_message(vault: &str, event: &FeedEvent) -> (String, String, &'static str) {
    let data = &event.data;
    if event.kind != "post.created" {
        let changes = data["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .take(20)
            .map(|change| {
                format!(
                    "{} {}",
                    change["change"].as_str().unwrap_or("changed"),
                    change["path"].as_str().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        return (
            header_text(&format!("Changes in {vault}"), 200),
            changes,
            "default",
        );
    }
    let title = format!(
        "{} · {}",
        data["sender"]["display"].as_str().unwrap_or("someone"),
        data["thread_title"].as_str().unwrap_or_default()
    );
    let mut body = data["body"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(3_000)
        .collect::<String>();
    if data["expects_reply"].as_bool() == Some(true) {
        body.push_str("\n\n(asks for a reply)");
    }
    let priority = match data["priority"].as_str() {
        Some("urgent") => "urgent",
        Some("high") => "high",
        Some("low") => "low",
        _ => "default",
    };
    (header_text(&title, 200), body, priority)
}

#[cfg(test)]
mod tests;
