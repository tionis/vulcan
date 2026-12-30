//! Ingress for other services (design §3.5): `POST <endpoint>/notify/<vault>`
//! on the MCP listener takes Vulcan's own JSON or Alertmanager's webhook
//! JSON and records `external` notifications for the one person its
//! `notify` token names.
//!
//! An ingress record never carries hub authority: its kind is always
//! `external`, it has no target, and it offers only Open and Acknowledge.
//! Its level is capped at `notify` unless the token may alert. A source
//! takes a bounded number of records per rolling hour; resolutions and
//! duplicates are not counted.
//!
//! The daemon authenticates the token and bounds the request; this module
//! parses the payload and writes the outbox.

use super::outbox::Outbox;
use super::{
    cut, plan_deliveries, Notification, NotificationAction, NotificationKind, NotificationLevel,
    NotificationPersonConfig,
};
use crate::AppError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// The largest request body the ingress reads.
pub const MAX_INGRESS_BODY_BYTES: usize = 256 * 1024;
/// The most alerts one Alertmanager request may carry.
pub const MAX_INGRESS_ALERTS: usize = 100;
/// The longest body a record keeps, in characters.
const MAX_BODY_CHARS: usize = 16 * 1024;
/// The longest `dedupe` key a sender may give, in characters.
const MAX_KEY_CHARS: usize = 200;
const HOUR_MS: i64 = 60 * 60 * 1_000;

/// Who sends: a `notify` token and its settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressSource {
    /// The token's ID, which keys its records.
    pub token: String,
    /// The token's label, shown with its records.
    pub name: String,
    pub person: String,
    pub may_alert: bool,
    pub per_hour: u32,
}

impl IngressSource {
    /// The prefix of every key of this source's records.
    fn key_prefix(&self) -> String {
        format!("ingress:{}:", self.token)
    }
}

/// One notification an ingress request asks for, or the end of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressItem {
    /// What a later resolution names: the sender's `dedupe` key or the
    /// alert's fingerprint.
    pub key: String,
    /// This occurrence, within `key`: the alert's start. A record is a
    /// duplicate while an unsettled record of the same key and occurrence
    /// exists.
    pub occurrence: Option<String>,
    pub subject: String,
    pub body: String,
    pub level: NotificationLevel,
    pub link: Option<String>,
    /// Ends the earlier records of `key` instead of making one.
    pub resolved: bool,
}

/// Why a request was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressError {
    /// The payload is not one the ingress takes (400).
    Invalid(String),
    /// The token's person is not in the vault's `[notifications.people]`
    /// (409).
    UnknownPerson(String),
    /// The outbox could not be written (500).
    Outbox(String),
}

impl std::fmt::Display for IngressError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::Outbox(message) => formatter.write_str(message),
            Self::UnknownPerson(person) => write!(
                formatter,
                "`{person}` is not a person in the vault's `[notifications.people]`"
            ),
        }
    }
}

impl From<AppError> for IngressError {
    fn from(error: AppError) -> Self {
        Self::Outbox(error.to_string())
    }
}

/// What a request did, as the ingress answers it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IngressOutcome {
    /// Records made, by ID.
    pub recorded: Vec<String>,
    /// Requests that repeated a record still open.
    pub duplicates: usize,
    /// Earlier records a resolution ended.
    pub settled: usize,
    /// Notifications the person routes to no channel: nothing was kept.
    pub unrouted: usize,
    /// Notifications refused for the source's hourly limit.
    pub rate_limited: usize,
}

/// Vulcan's own ingress format.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VulcanPayload {
    subject: Option<String>,
    body: Option<String>,
    level: Option<String>,
    link: Option<String>,
    dedupe: Option<String>,
    #[serde(default)]
    resolved: bool,
}

/// Alertmanager's webhook payload (version 4); fields the ingress does not
/// read are ignored.
#[derive(Debug, Deserialize)]
struct AlertmanagerPayload {
    alerts: Vec<AlertmanagerAlert>,
}

#[derive(Debug, Deserialize)]
struct AlertmanagerAlert {
    status: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
    #[serde(default, rename = "startsAt")]
    starts_at: Option<String>,
    #[serde(default, rename = "generatorURL")]
    generator_url: Option<String>,
    #[serde(default)]
    fingerprint: Option<String>,
}

/// Parses a request body: Alertmanager's webhook JSON when it has an
/// `alerts` array, otherwise Vulcan's format.
pub fn parse_ingress(body: &[u8]) -> Result<Vec<IngressItem>, IngressError> {
    if body.len() > MAX_INGRESS_BODY_BYTES {
        return Err(IngressError::Invalid(format!(
            "the request body exceeds {MAX_INGRESS_BODY_BYTES} bytes"
        )));
    }
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|error| IngressError::Invalid(format!("the body is not JSON: {error}")))?;
    if value.get("alerts").is_some_and(serde_json::Value::is_array) {
        let payload: AlertmanagerPayload = serde_json::from_value(value).map_err(|error| {
            IngressError::Invalid(format!("not an Alertmanager webhook: {error}"))
        })?;
        return alertmanager_items(payload);
    }
    let payload: VulcanPayload = serde_json::from_value(value)
        .map_err(|error| IngressError::Invalid(format!("not a notification: {error}")))?;
    vulcan_item(payload).map(|item| vec![item])
}

fn vulcan_item(payload: VulcanPayload) -> Result<IngressItem, IngressError> {
    let key = payload.dedupe.map(|key| key.trim().to_string());
    if let Some(key) = &key {
        if key.is_empty()
            || key.chars().count() > MAX_KEY_CHARS
            || key.chars().any(char::is_control)
        {
            return Err(IngressError::Invalid(format!(
                "`dedupe` is 1 to {MAX_KEY_CHARS} characters without control characters"
            )));
        }
    }
    if payload.resolved {
        let key = key.ok_or_else(|| {
            IngressError::Invalid("`resolved` needs the `dedupe` key it resolves".to_string())
        })?;
        return Ok(IngressItem {
            key,
            occurrence: None,
            subject: String::new(),
            body: String::new(),
            level: NotificationLevel::Silent,
            link: None,
            resolved: true,
        });
    }
    let subject = payload
        .subject
        .map(|subject| subject.trim().to_string())
        .filter(|subject| !subject.is_empty())
        .ok_or_else(|| IngressError::Invalid("a notification needs a `subject`".to_string()))?;
    let level = match payload.level.as_deref() {
        None => NotificationLevel::Notify,
        Some(level) => NotificationLevel::parse(level)
            .filter(|level| *level != NotificationLevel::Feed)
            .ok_or_else(|| {
                IngressError::Invalid(format!(
                    "`level` is `alert`, `notify` or `silent`, not `{level}`"
                ))
            })?,
    };
    if let Some(link) = &payload.link {
        if !is_https(link) {
            return Err(IngressError::Invalid(
                "`link` must be an https URL".to_string(),
            ));
        }
    }
    Ok(IngressItem {
        // Without a key every request is a record of its own.
        key: key.unwrap_or_else(|| ulid::Ulid::new().to_string()),
        occurrence: None,
        subject,
        body: payload.body.unwrap_or_default(),
        level,
        link: payload.link,
        resolved: false,
    })
}

fn alertmanager_items(payload: AlertmanagerPayload) -> Result<Vec<IngressItem>, IngressError> {
    if payload.alerts.len() > MAX_INGRESS_ALERTS {
        return Err(IngressError::Invalid(format!(
            "a request carries at most {MAX_INGRESS_ALERTS} alerts"
        )));
    }
    Ok(payload
        .alerts
        .into_iter()
        .map(|alert| {
            let key = alert
                .fingerprint
                .as_deref()
                .map(str::trim)
                .filter(|fingerprint| {
                    !fingerprint.is_empty() && fingerprint.chars().count() <= MAX_KEY_CHARS
                })
                .map_or_else(|| labels_fingerprint(&alert.labels), str::to_string);
            let resolved = alert.status == "resolved";
            let alertname = alert.labels.get("alertname").map(String::as_str);
            let subject = alert
                .annotations
                .get("summary")
                .map(String::as_str)
                .or(alertname)
                .unwrap_or("Alert")
                .to_string();
            let mut body = String::new();
            if let Some(description) = alert.annotations.get("description") {
                body.push_str(description.trim());
                body.push_str("\n\n");
            } else if alert.annotations.contains_key("summary") {
                if let Some(alertname) = alertname {
                    body.push_str(alertname);
                    body.push_str("\n\n");
                }
            }
            for (name, value) in &alert.labels {
                let _ = writeln!(body, "- {name}: {value}");
            }
            IngressItem {
                key,
                occurrence: alert.starts_at.map(|start| cut(&start, 64)),
                subject,
                body,
                level: severity_level(alert.labels.get("severity").map(String::as_str)),
                link: alert.generator_url.filter(|link| is_https(link)),
                resolved,
            }
        })
        .collect())
}

/// An alert's level from its `severity` label.
fn severity_level(severity: Option<&str>) -> NotificationLevel {
    match severity.map(str::to_ascii_lowercase).as_deref() {
        Some("critical" | "page" | "emergency") => NotificationLevel::Alert,
        Some("info" | "informational" | "none" | "low") => NotificationLevel::Silent,
        _ => NotificationLevel::Notify,
    }
}

/// A stable key for an alert without a fingerprint: its labels.
fn labels_fingerprint(labels: &BTreeMap<String, String>) -> String {
    let mut hasher = blake3::Hasher::new();
    for (name, value) in labels {
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(value.as_bytes());
        hasher.update(b"\0");
    }
    hasher.finalize().to_hex()[..16].to_string()
}

fn is_https(link: &str) -> bool {
    url::Url::parse(link).is_ok_and(|url| url.scheme() == "https" && url.has_host())
}

/// Records `items` from `source` for its person in `vault`: a resolution
/// settles the earlier records of its key, anything else is an `external`
/// record unless it repeats an open one, the person routes `external`
/// nowhere, or the source has used its hourly limit.
pub fn record_ingress(
    outbox: &mut Outbox,
    person: Option<&NotificationPersonConfig>,
    vault: &str,
    source: &IngressSource,
    items: &[IngressItem],
    link: Option<&str>,
    now_ms: i64,
) -> Result<IngressOutcome, IngressError> {
    let person_config = person.ok_or_else(|| IngressError::UnknownPerson(source.person.clone()))?;
    let prefix = source.key_prefix();
    let mut outcome = IngressOutcome::default();
    let mut used = outbox.count_since(&prefix, now_ms - HOUR_MS)?;
    let limit = usize::try_from(source.per_hour).unwrap_or(usize::MAX);
    for item in items {
        let settles = format!("{prefix}{}", item.key);
        if item.resolved {
            outcome.settled += outbox.settle(&settles, now_ms)?;
            continue;
        }
        if used >= limit {
            outcome.rate_limited += 1;
            continue;
        }
        let level = if source.may_alert {
            item.level
        } else {
            item.level.max(NotificationLevel::Notify)
        };
        let dedupe = match &item.occurrence {
            Some(occurrence) => format!("{settles}@{occurrence}"),
            None => settles.clone(),
        };
        let mut body = cut(item.body.trim(), MAX_BODY_CHARS);
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        let _ = write!(body, "External ({})", source.name);
        let mut record = Notification::new(
            NotificationKind::External,
            level,
            &source.person,
            vault,
            dedupe,
            &format!("{}: {}", source.name, item.subject),
            body,
        )
        .linking(item.link.clone().or_else(|| link.map(str::to_string)))
        .settling(settles);
        record.actions = vec![NotificationAction::Open, NotificationAction::Acknowledge];
        record.created_ms = now_ms;
        let deliveries = plan_deliveries(&record, person_config, now_ms);
        if deliveries.is_empty() {
            outcome.unrouted += 1;
            continue;
        }
        if outbox.enqueue(&record, &deliveries, now_ms)? {
            used += 1;
            outcome.recorded.push(record.id);
        } else {
            outcome.duplicates += 1;
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person() -> NotificationPersonConfig {
        NotificationPersonConfig {
            email: Some("eric@example.org".to_string()),
            routes: BTreeMap::from([("external".to_string(), vec!["email".to_string()])]),
            ..NotificationPersonConfig::default()
        }
    }

    fn source(may_alert: bool, per_hour: u32) -> IngressSource {
        IngressSource {
            token: "01TOKEN".to_string(),
            name: "alertmanager".to_string(),
            person: "eric".to_string(),
            may_alert,
            per_hour,
        }
    }

    fn alertmanager(status: &str, severity: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "version": "4",
            "groupKey": "{}:{alertname=\"DiskFull\"}",
            "status": status,
            "receiver": "vulcan",
            "externalURL": "https://am.example.org",
            "alerts": [{
                "status": status,
                "labels": {"alertname": "DiskFull", "instance": "citadel", "severity": severity},
                "annotations": {"summary": "Disk almost full", "description": "/ is at 95 %"},
                "startsAt": "2026-12-30T10:00:00Z",
                "endsAt": "0001-01-01T00:00:00Z",
                "generatorURL": "https://prometheus.example.org/graph?g0.expr=up",
                "fingerprint": "c0ffee"
            }]
        }))
        .unwrap()
    }

    #[test]
    fn vulcan_payloads_are_checked() {
        let items = parse_ingress(
            br#"{"subject": "Backup done", "body": "All good.", "level": "silent",
                 "link": "https://n8n.example.org/run/1", "dedupe": "backup"}"#,
        )
        .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].key, "backup");
        assert_eq!(items[0].level, NotificationLevel::Silent);
        assert!(!items[0].resolved);
        for invalid in [
            &br#"{"body": "no subject"}"#[..],
            br#"{"subject": "x", "level": "feed"}"#,
            br#"{"subject": "x", "level": "loud"}"#,
            br#"{"subject": "x", "link": "http://example.org"}"#,
            br#"{"subject": "x", "kind": "ask"}"#,
            br#"{"subject": "x", "dedupe": ""}"#,
            br#"{"resolved": true}"#,
            b"not json",
        ] {
            assert!(
                matches!(parse_ingress(invalid), Err(IngressError::Invalid(_))),
                "{}",
                String::from_utf8_lossy(invalid)
            );
        }
        let resolved = parse_ingress(br#"{"dedupe": "backup", "resolved": true}"#).unwrap();
        assert!(resolved[0].resolved);
        let big = vec![b' '; MAX_INGRESS_BODY_BYTES + 1];
        assert!(parse_ingress(&big).is_err());
    }

    #[test]
    fn alertmanager_webhooks_become_one_item_per_alert() {
        let items = parse_ingress(&alertmanager("firing", "critical")).unwrap();
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.key, "c0ffee");
        assert_eq!(item.occurrence.as_deref(), Some("2026-12-30T10:00:00Z"));
        assert_eq!(item.subject, "Disk almost full");
        assert!(item.body.starts_with("/ is at 95 %"));
        assert!(item.body.contains("- instance: citadel"));
        assert_eq!(item.level, NotificationLevel::Alert);
        assert_eq!(
            item.link.as_deref(),
            Some("https://prometheus.example.org/graph?g0.expr=up")
        );
        let resolved = parse_ingress(&alertmanager("resolved", "warning")).unwrap();
        assert!(resolved[0].resolved);
        assert_eq!(severity_level(Some("info")), NotificationLevel::Silent);
        assert_eq!(severity_level(None), NotificationLevel::Notify);

        let many = serde_json::json!({
            "alerts": (0..=MAX_INGRESS_ALERTS)
                .map(|index| serde_json::json!({"status": "firing", "labels": {"n": index.to_string()}}))
                .collect::<Vec<_>>()
        });
        assert!(parse_ingress(&serde_json::to_vec(&many).unwrap()).is_err());
        // Without a fingerprint the labels key the alert.
        let bare =
            parse_ingress(br#"{"alerts": [{"status": "firing", "labels": {"a": "b"}}]}"#).unwrap();
        assert_eq!(bare[0].key.len(), 16);
        assert_eq!(bare[0].subject, "Alert");
    }

    #[test]
    fn records_are_external_capped_and_settled_by_resolution() {
        let temp = tempfile::tempdir().unwrap();
        let mut outbox = Outbox::open(temp.path()).unwrap();
        let person = person();
        let items = parse_ingress(&alertmanager("firing", "critical")).unwrap();
        let outcome = record_ingress(
            &mut outbox,
            Some(&person),
            "grimoire",
            &source(false, 30),
            &items,
            None,
            1_000,
        )
        .unwrap();
        assert_eq!(outcome.recorded.len(), 1);
        let due = outbox.due(1_000, 10).unwrap();
        assert_eq!(due.len(), 1);
        let record = &due[0].notification;
        assert_eq!(record.kind, NotificationKind::External);
        // The token may not alert: capped at notify.
        assert_eq!(record.level, NotificationLevel::Notify);
        assert_eq!(record.subject, "alertmanager: Disk almost full");
        assert!(record.body.ends_with("External (alertmanager)"));
        assert!(record.target.is_none());
        assert_eq!(
            record.actions,
            [NotificationAction::Open, NotificationAction::Acknowledge]
        );
        assert_eq!(record.settles.as_deref(), Some("ingress:01TOKEN:c0ffee"));

        // Alertmanager repeats a firing alert: a duplicate.
        let again = record_ingress(
            &mut outbox,
            Some(&person),
            "grimoire",
            &source(false, 30),
            &items,
            None,
            2_000,
        )
        .unwrap();
        assert_eq!(again.duplicates, 1);
        assert!(again.recorded.is_empty());

        let resolved = parse_ingress(&alertmanager("resolved", "critical")).unwrap();
        let outcome = record_ingress(
            &mut outbox,
            Some(&person),
            "grimoire",
            &source(false, 30),
            &resolved,
            None,
            3_000,
        )
        .unwrap();
        assert_eq!(outcome.settled, 1);
        assert!(outbox.due(3_000, 10).unwrap().is_empty());

        // A token that may alert keeps the level.
        let items = parse_ingress(br#"{"subject": "Down", "level": "alert"}"#).unwrap();
        record_ingress(
            &mut outbox,
            Some(&person),
            "grimoire",
            &source(true, 30),
            &items,
            Some("https://vulcan.example.org/app/"),
            4_000,
        )
        .unwrap();
        let due = outbox.due(4_000, 10).unwrap();
        assert_eq!(due[0].notification.level, NotificationLevel::Alert);
        assert_eq!(
            due[0].notification.link.as_deref(),
            Some("https://vulcan.example.org/app/")
        );
    }

    #[test]
    fn sources_are_rate_limited_and_unrouted_records_are_not_kept() {
        let temp = tempfile::tempdir().unwrap();
        let mut outbox = Outbox::open(temp.path()).unwrap();
        let person = person();
        let items = (0..3)
            .flat_map(|_| parse_ingress(br#"{"subject": "Ping"}"#).unwrap())
            .collect::<Vec<_>>();
        let outcome = record_ingress(
            &mut outbox,
            Some(&person),
            "grimoire",
            &source(false, 2),
            &items,
            None,
            10_000,
        )
        .unwrap();
        assert_eq!(outcome.recorded.len(), 2);
        assert_eq!(outcome.rate_limited, 1);
        // An hour later the limit has room again.
        let outcome = record_ingress(
            &mut outbox,
            Some(&person),
            "grimoire",
            &source(false, 2),
            &parse_ingress(br#"{"subject": "Ping"}"#).unwrap(),
            None,
            10_000 + HOUR_MS,
        )
        .unwrap();
        assert_eq!(outcome.recorded.len(), 1);

        let unrouted = NotificationPersonConfig {
            email: Some("eric@example.org".to_string()),
            ..NotificationPersonConfig::default()
        };
        let outcome = record_ingress(
            &mut outbox,
            Some(&unrouted),
            "grimoire",
            &source(false, 30),
            &items[..1],
            None,
            20_000,
        )
        .unwrap();
        assert_eq!(outcome.unrouted, 1);
        assert!(matches!(
            record_ingress(
                &mut outbox,
                None,
                "grimoire",
                &source(false, 30),
                &items,
                None,
                20_000
            ),
            Err(IngressError::UnknownPerson(_))
        ));
    }
}
