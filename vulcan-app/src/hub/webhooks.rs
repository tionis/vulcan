//! Webhooks agents register for their own feed (`docs/specs/agent-hub.md`
//! §11): a doorbell the device that delivers the hub rings when something
//! reaches the agent's inbox, so a sleeping agent is woken instead of
//! polling.
//!
//! A registration holds a URL, a shared secret and a lease. Registering the
//! same URL again renews the lease; an expired one is dropped. The URL's host
//! must be on `[hub.webhooks] allowed_hosts`, so registering cannot make the
//! hub request arbitrary or internal addresses. The doorbell carries no post
//! content: the woken agent reads its inbox through the authenticated
//! endpoint.

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use super::index::sql;
use super::record::{
    format_time, HubRecord, WebhookCaller, WebhookData, WebhookRemovedData, TYPE_WEBHOOK_REMOVED,
    TYPE_WEBHOOK_SET,
};
use super::{Hub, HubCaller, HubError};

/// The lease when a registration names none.
pub const DEFAULT_WEBHOOK_TTL: &str = "7d";
/// The longest lease.
pub const MAX_WEBHOOK_TTL_DAYS: i64 = 30;
/// Webhooks one owner may hold.
pub const MAX_WEBHOOKS: usize = 4;
const MIN_SECRET: usize = 16;
const MAX_SECRET: usize = 256;
const MAX_URL: usize = 2_048;

/// A webhook to register or renew.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookRequest {
    pub url: String,
    pub secret: String,
    /// The lease, such as `7d` or `36h`; default 7 days, at most 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

/// A registered webhook as its owner sees it: never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookView {
    pub id: String,
    pub owner: String,
    pub url: String,
    pub expires_at: String,
}

/// A registered webhook as an operator sees it: whose it is and the host
/// it rings, but neither its secret nor the rest of its URL, whose path
/// may itself be a credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorWebhookView {
    pub id: String,
    pub owner: String,
    /// The registering connection's name in the hub.
    pub grant: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub host: String,
    pub expires_at: String,
}

/// A live webhook with what delivery needs.
#[derive(Debug, Clone)]
pub struct ActiveWebhook {
    pub id: String,
    pub owner: String,
    pub url: String,
    pub secret: String,
    /// The stream position of its registration: delivery starts after it.
    pub since: u64,
    /// The feed is read as this caller.
    pub caller: HubCaller,
}

impl Hub {
    /// Registers a webhook for the caller's own feed, or renews the lease of
    /// the one with the same URL.
    pub fn register_webhook(
        &self,
        caller: &HubCaller,
        request: &WebhookRequest,
        now: jiff::Timestamp,
    ) -> Result<WebhookView, HubError> {
        Self::require_read(caller)?;
        if caller.human.is_some() {
            return Err(HubError::Invalid(
                "webhooks are for agents; a person's notifications are set in daemon.toml"
                    .to_string(),
            ));
        }
        let url = check_webhook_url(&self.config.webhooks, &request.url)?;
        let secret = request.secret.trim();
        if !(MIN_SECRET..=MAX_SECRET).contains(&secret.chars().count()) {
            return Err(HubError::argument(
                "webhook_secret",
                format!("the secret must be {MIN_SECRET} to {MAX_SECRET} characters"),
            ));
        }
        let ttl = webhook_ttl(request.ttl.as_deref())?;
        let owner = caller.reader();
        let id = webhook_id(&owner, url.as_str());
        let connection = self.connection(now)?;
        let held = live_webhooks(&connection, Some(&owner), now)?;
        if held.len() >= MAX_WEBHOOKS && !held.iter().any(|(webhook, _)| webhook.id == id) {
            return Err(HubError::Invalid(format!(
                "you hold {} webhooks, the most allowed; remove one first",
                held.len()
            )));
        }
        let expires_at = format_time(
            now.saturating_add(ttl)
                .map_err(|error| HubError::Internal(format!("lease end out of range: {error}")))?,
        );
        let data = WebhookData {
            id: id.clone(),
            owner: owner.clone(),
            caller: WebhookCaller {
                grant_key: caller.grant_key.clone(),
                grant_name: caller.grant_name.clone(),
                session: caller.session.clone(),
                access: caller.access.clone(),
                read_paths: caller.read_paths.clone(),
                policy_hook: caller.read_hooked
                    || caller
                        .read_profiles
                        .iter()
                        .any(|(_, profile)| profile.policy_hook.is_some()),
            },
            url: url.to_string(),
            secret: secret.to_string(),
            expires_at: expires_at.clone(),
        };
        self.append(&[HubRecord::new(TYPE_WEBHOOK_SET, None, &data, now)?], now)?;
        Ok(WebhookView {
            id,
            owner,
            url: url.to_string(),
            expires_at,
        })
    }

    /// Drops one of the caller's webhooks.
    pub fn remove_webhook(
        &self,
        caller: &HubCaller,
        id: &str,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        Self::require_read(caller)?;
        let owner = caller.reader();
        let connection = self.connection(now)?;
        if !live_webhooks(&connection, Some(&owner), now)?
            .iter()
            .any(|(webhook, _)| webhook.id == id)
        {
            return Err(HubError::argument(
                "remove_webhook",
                format!("no webhook `{id}` of yours"),
            ));
        }
        let record = HubRecord::new(
            TYPE_WEBHOOK_REMOVED,
            None,
            &WebhookRemovedData {
                id: id.to_string(),
                owner,
            },
            now,
        )?;
        self.append(&[record], now)
    }

    /// The caller's live webhooks.
    pub fn webhooks(
        &self,
        caller: &HubCaller,
        now: jiff::Timestamp,
    ) -> Result<Vec<WebhookView>, HubError> {
        Self::require_read(caller)?;
        if caller.human.is_some() {
            return Ok(Vec::new());
        }
        let connection = self.connection(now)?;
        Ok(live_webhooks(&connection, Some(&caller.reader()), now)?
            .into_iter()
            .map(|(webhook, _)| WebhookView {
                id: webhook.id,
                owner: webhook.owner,
                url: webhook.url,
                expires_at: webhook.expires_at,
            })
            .collect())
    }

    /// Every live webhook, for operators. Only operators may list them.
    pub fn operator_webhooks(
        &self,
        caller: &HubCaller,
        config: &vulcan_core::HubConfig,
        now: jiff::Timestamp,
    ) -> Result<Vec<OperatorWebhookView>, HubError> {
        if !caller
            .human
            .as_deref()
            .is_some_and(|human| crate::hub::is_operator(config, human))
        {
            return Err(HubError::PermissionDenied(
                "the webhook list is for operators".to_string(),
            ));
        }
        let connection = self.connection(now)?;
        Ok(live_webhooks(&connection, None, now)?
            .into_iter()
            .map(|(webhook, _)| OperatorWebhookView {
                host: url::Url::parse(&webhook.url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_string))
                    .unwrap_or_default(),
                id: webhook.id,
                owner: webhook.owner,
                grant: webhook.caller.grant_name,
                session: webhook.caller.session,
                expires_at: webhook.expires_at,
            })
            .collect())
    }

    /// Every live webhook, for delivery.
    pub fn active_webhooks(&self, now: jiff::Timestamp) -> Result<Vec<ActiveWebhook>, HubError> {
        let connection = self.connection(now)?;
        Ok(live_webhooks(&connection, None, now)?
            .into_iter()
            .map(|(webhook, since)| ActiveWebhook {
                caller: HubCaller {
                    grant_key: webhook.caller.grant_key,
                    grant_name: webhook.caller.grant_name,
                    session: webhook.caller.session,
                    human: None,
                    access: webhook.caller.access,
                    read_paths: webhook.caller.read_paths,
                    read_profiles: Vec::new(),
                    read_hooked: webhook.caller.policy_hook,
                },
                id: webhook.id,
                owner: webhook.owner,
                url: webhook.url,
                secret: webhook.secret,
                since,
            })
            .collect())
    }
}

/// Webhooks whose lease has not ended, of `owner` or of everyone, with the
/// position of their registration.
fn live_webhooks(
    connection: &Connection,
    owner: Option<&str>,
    now: jiff::Timestamp,
) -> Result<Vec<(WebhookData, u64)>, HubError> {
    let mut statement = connection
        .prepare(
            "SELECT data, since FROM webhooks
             WHERE expires_at > ?1 AND (?2 IS NULL OR owner = ?2) ORDER BY id",
        )
        .map_err(sql)?;
    let rows = statement
        .query_map(params![format_time(now), owner], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
        })
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    Ok(rows
        .into_iter()
        .filter_map(|(data, since)| {
            serde_json::from_str::<WebhookData>(&data)
                .ok()
                .map(|webhook| (webhook, since))
        })
        .collect())
}

/// The same owner and URL always make the same id, so registering again
/// renews the lease.
pub(super) fn webhook_id(owner: &str, url: &str) -> String {
    let hash = blake3::hash(format!("{owner}\n{url}").as_bytes());
    format!("wh_{}", &hash.to_hex()[..20])
}

fn webhook_ttl(ttl: Option<&str>) -> Result<jiff::SignedDuration, HubError> {
    let text = ttl.unwrap_or(DEFAULT_WEBHOOK_TTL).trim();
    let millis = vulcan_core::expression::functions::parse_duration_string(text)
        .filter(|millis| *millis > 0)
        .ok_or_else(|| {
            HubError::argument(
                "webhook_ttl",
                format!("`{text}` is not a duration such as 7d or 36h"),
            )
        })?;
    let max = MAX_WEBHOOK_TTL_DAYS * 24 * 60 * 60 * 1_000;
    if millis > max {
        return Err(HubError::argument(
            "webhook_ttl",
            format!("a lease lasts at most {MAX_WEBHOOK_TTL_DAYS} days; renew it instead"),
        ));
    }
    Ok(jiff::SignedDuration::from_millis(millis))
}

/// The URL when it may be registered: HTTPS (HTTP only to a loopback
/// address), no credentials, and a host on the allowlist.
pub fn check_webhook_url(
    config: &vulcan_core::HubWebhooksConfig,
    url: &str,
) -> Result<url::Url, HubError> {
    let bad = |message: String| HubError::argument("webhook_url", message);
    if url.len() > MAX_URL {
        return Err(bad(format!("the URL is longer than {MAX_URL} bytes")));
    }
    let parsed = url::Url::parse(url.trim()).map_err(|error| bad(format!("`{url}`: {error}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| bad("the URL has no host".to_string()))?
        .trim_matches(['[', ']'])
        .to_string();
    let loopback = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    match parsed.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => return Err(bad("the URL must use HTTPS".to_string())),
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(bad("the URL must not hold credentials".to_string()));
    }
    if config.allowed_hosts.is_empty() {
        return Err(HubError::PermissionDenied(
            "this hub takes no webhooks ([hub.webhooks] allowed_hosts is empty)".to_string(),
        ));
    }
    if config.allows(&host).is_none() {
        return Err(HubError::PermissionDenied(format!(
            "`{host}` is not on this hub's webhook allowlist ([hub.webhooks] allowed_hosts)"
        )));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allow(hosts: &[&str]) -> vulcan_core::HubWebhooksConfig {
        vulcan_core::HubWebhooksConfig {
            allowed_hosts: hosts.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn urls_need_https_an_allowed_host_and_no_credentials() {
        let config = allow(&["*.sprites.app", "127.0.0.1"]);
        assert!(check_webhook_url(&config, "https://hub.sprites.app/wake").is_ok());
        assert!(check_webhook_url(&config, "http://127.0.0.1:9/wake").is_ok());
        for (url, code) in [
            ("http://hub.sprites.app/wake", "invalid_argument"),
            ("https://user:pw@hub.sprites.app/", "invalid_argument"),
            ("https://sprites.app/", "permission_denied"),
            ("https://10.0.0.1/", "permission_denied"),
            ("https://hub.sprites.app.evil/", "permission_denied"),
            ("file:///etc/passwd", "invalid_argument"),
        ] {
            let error = check_webhook_url(&config, url).unwrap_err();
            assert_eq!(error.code(), code, "{url}: {error}");
        }
        let error = check_webhook_url(&allow(&[]), "https://hub.sprites.app/").unwrap_err();
        assert!(error.to_string().contains("takes no webhooks"));
    }

    #[test]
    fn leases_default_to_a_week_and_are_capped() {
        assert_eq!(
            webhook_ttl(None).unwrap(),
            jiff::SignedDuration::from_hours(7 * 24)
        );
        assert_eq!(
            webhook_ttl(Some("36h")).unwrap(),
            jiff::SignedDuration::from_hours(36)
        );
        assert!(webhook_ttl(Some("31d")).is_err());
        assert!(webhook_ttl(Some("soon")).is_err());
        assert_eq!(
            webhook_id("grant:a", "https://x/"),
            webhook_id("grant:a", "https://x/")
        );
        assert_ne!(
            webhook_id("grant:a", "https://x/"),
            webhook_id("grant:b", "https://x/")
        );
    }
}
