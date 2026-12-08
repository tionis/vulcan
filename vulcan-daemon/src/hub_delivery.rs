//! Webhooks as the agent hub's push adapter (`docs/specs/agent-hub.md` §11).
//!
//! A notification webhook with the `hub` event and a `hub_human` receives
//! that person's push feed (`Hub::feed`, so loop protection applies) for each
//! registered vault whose `[hub.humans.<name>] delivery` lists
//! `webhook:<sink name>`. Delivery is at least once and in order: a position
//! advances only after the endpoint accepts the event, and a failing sink
//! retries with backoff without holding back the others. The vault's
//! registration profile must allow the sink's URL (network permission).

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

/// Positions per `<sink>/<vault>/<person>`; device state, rebuilt from the
/// hub's end when lost.
#[derive(Debug, Default, Serialize, Deserialize)]
struct DeliveryState {
    #[serde(default)]
    positions: BTreeMap<String, u64>,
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
    let opted_in = config.enabled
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
    let caller = HubCaller::human_via(human, "webhook");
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
