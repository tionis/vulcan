//! Loop prevention for webhook-triggered routes (Roadmap 15.7): decide
//! whether an incoming webhook could need a route run, so a route is never
//! started only because the remote reports the state the route itself just
//! wrote or already holds.

use crate::AppError;
use serde::Serialize;
use serde_json::Value;
use vulcan_core::config::VaultConfig;
use vulcan_core::VaultPaths;

/// Seconds a webhook waits for more before its run starts, unless the
/// route sets `webhook_debounce_seconds`.
pub const DEFAULT_WEBHOOK_DEBOUNCE_SECONDS: u64 = 10;

/// Whether a webhook should start its route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum WebhookDecision {
    Run,
    /// The event cannot need a run, for the stated reason.
    Ignore {
        reason: String,
    },
}

fn ignore(reason: impl Into<String>) -> WebhookDecision {
    WebhookDecision::Ignore {
        reason: reason.into(),
    }
}

/// The remote state of one document as an event reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportedDocument<'a> {
    pub id: &'a str,
    pub content_hash: String,
    pub title: Option<&'a str>,
    /// `None` when the event does not say; `Some(None)` for a top-level
    /// document.
    pub parent_id: Option<Option<&'a str>>,
}

impl ReportedDocument<'_> {
    /// Whether this is the state a route recorded: the same content, and
    /// the same title and parent where the event reports them.
    #[must_use]
    pub fn matches(&self, content_hash: &str, title: &str, parent_id: Option<&str>) -> bool {
        self.content_hash == content_hash
            && self.title.is_none_or(|reported| reported == title)
            && self.parent_id.is_none_or(|reported| reported == parent_id)
    }
}

/// Classifies the body of a webhook for route `name`.
///
/// Bodies that are not Outline events (no `event` and `payload`) always
/// run: Vulcan cannot tell what they report. Outline events are ignored
/// when they concern something other than documents, a document in
/// another collection, or a document whose reported text, title, and
/// parent are what the route's publish mapping or pull bindings recorded,
/// which is what the route's own writes look like when Outline reports
/// them back. Anything else runs.
pub fn classify_route_webhook(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    body: &[u8],
) -> Result<WebhookDecision, AppError> {
    let Ok(Value::Object(event)) = serde_json::from_slice::<Value>(body) else {
        return Ok(WebhookDecision::Run);
    };
    let (Some(kind), Some(payload)) = (
        event.get("event").and_then(Value::as_str),
        event.get("payload").and_then(Value::as_object),
    ) else {
        return Ok(WebhookDecision::Run);
    };
    if !kind.starts_with("documents.") {
        return Ok(ignore(format!("`{kind}` events do not change documents")));
    }
    let Some(model) = payload.get("model").and_then(Value::as_object) else {
        return Ok(WebhookDecision::Run);
    };
    let Some(route) = config.integrations.routes.get(name) else {
        return Err(AppError::operation(format!(
            "unknown integration route `{name}`"
        )));
    };
    let collection_id = config
        .publish
        .outline
        .profiles
        .get(&route.profile)
        .and_then(|profile| profile.collection_id.as_deref())
        .unwrap_or_default();
    if let Some(reported) = model.get("collectionId").and_then(Value::as_str) {
        if !collection_id.is_empty() && reported != collection_id {
            return Ok(ignore("the event concerns another collection"));
        }
    }
    let Some(id) = model
        .get("id")
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str)
    else {
        return Ok(WebhookDecision::Run);
    };
    let Some(text) = model.get("text").and_then(Value::as_str) else {
        return Ok(WebhookDecision::Run);
    };
    if !matches!(
        kind,
        "documents.create" | "documents.update" | "documents.publish"
    ) {
        return Ok(WebhookDecision::Run);
    }
    let reported = ReportedDocument {
        id,
        content_hash: blake3::hash(text.as_bytes()).to_hex().to_string(),
        title: model.get("title").and_then(Value::as_str),
        parent_id: model.get("parentDocumentId").map(|parent| parent.as_str()),
    };
    if collection_id.is_empty() {
        return Ok(WebhookDecision::Run);
    }
    if route_holds(paths, name, &route.profile, collection_id, &reported)? {
        return Ok(ignore(format!(
            "the route already holds this state of document `{id}`"
        )));
    }
    Ok(WebhookDecision::Run)
}

/// Whether the route's publish mapping or pull bindings recorded exactly
/// the reported state of the document.
fn route_holds(
    paths: &VaultPaths,
    route: &str,
    profile: &str,
    collection_id: &str,
    reported: &ReportedDocument<'_>,
) -> Result<bool, AppError> {
    // State written for another collection says nothing about this one.
    if crate::publish::outline::outline_state_collection_id(paths, profile)?
        .is_some_and(|recorded| recorded == collection_id)
    {
        let state = crate::publish::outline::load_outline_state(paths, profile, collection_id)?;
        let published = state.documents.values().any(|mapping| {
            mapping.remote_document_id == reported.id
                && mapping.last_observed_remote.as_ref().is_some_and(|remote| {
                    reported.matches(
                        &remote.content_hash,
                        &remote.title,
                        remote.parent_document_id.as_deref(),
                    )
                })
        });
        if published {
            return Ok(true);
        }
    }
    let pulled = crate::pull::outline::load_outline_pulled_bindings(paths, route, collection_id)
        .unwrap_or_default()
        .into_iter()
        .any(|binding| {
            binding.remote_document_id == reported.id
                && reported.matches(
                    &binding.last_remote_source_hash,
                    &binding.last_remote_title,
                    binding.last_remote_parent_id.as_deref(),
                )
        });
    Ok(pulled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publish::outline::{
        load_outline_state, lock_outline_state, OutlineDocumentMapping, OutlineRemoteSnapshot,
    };
    use serde_json::json;
    use vulcan_core::config::{IntegrationRouteConfig, OutlinePublishProfileConfig};

    fn config() -> VaultConfig {
        let mut config = VaultConfig::default();
        config.publish.outline.profiles.insert(
            "wiki".into(),
            OutlinePublishProfileConfig {
                collection_id: Some("collection".into()),
                ..OutlinePublishProfileConfig::default()
            },
        );
        config.integrations.routes.insert(
            "wiki".into(),
            IntegrationRouteConfig {
                profile: "wiki".into(),
                ..IntegrationRouteConfig::default()
            },
        );
        config
    }

    #[allow(clippy::needless_pass_by_value)]
    fn event(kind: &str, model: Value) -> Vec<u8> {
        json!({ "id": "delivery", "event": kind, "payload": { "id": model["id"], "model": model } })
            .to_string()
            .into_bytes()
    }

    #[test]
    fn webhooks_echoing_the_routes_own_writes_do_not_start_it() {
        let temp_dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temp_dir.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        let config = config();
        let classify = |body: &[u8]| classify_route_webhook(&paths, &config, "wiki", body).unwrap();

        // Senders other than Outline, and unparsable bodies, always run.
        assert_eq!(classify(b"ping"), WebhookDecision::Run);
        assert_eq!(classify(br#"{"ref":"main"}"#), WebhookDecision::Run);
        assert!(matches!(
            classify(&event("users.signin", json!({ "id": "user" }))),
            WebhookDecision::Ignore { .. }
        ));
        assert_eq!(
            classify(&event(
                "documents.update",
                json!({ "id": "doc", "collectionId": "elsewhere", "text": "x", "title": "T" })
            )),
            ignore("the event concerns another collection")
        );
        let published = |text: &str, title: &str| {
            event(
                "documents.update",
                json!({
                    "id": "doc", "collectionId": "collection", "text": text,
                    "title": title, "parentDocumentId": null
                }),
            )
        };
        // Nothing recorded yet: a run is needed.
        assert_eq!(classify(&published("Body", "Plan")), WebhookDecision::Run);

        let mut lock = lock_outline_state(&paths, "wiki").unwrap();
        let mut state = load_outline_state(&paths, "wiki", "collection").unwrap();
        state.documents.insert(
            "Wiki/Plan.md".into(),
            OutlineDocumentMapping {
                source_path: "Wiki/Plan.md".into(),
                source_document_id: "source".into(),
                remote_document_id: "doc".into(),
                last_published_content_hash: "local".into(),
                last_published_title: "Plan".into(),
                remote_parent_id: None,
                last_observed_remote: Some(OutlineRemoteSnapshot {
                    content_hash: blake3::hash(b"Body").to_hex().to_string(),
                    title: "Plan".into(),
                    parent_document_id: None,
                }),
                pending_create: false,
                pending_archive: false,
                attachments: std::collections::BTreeMap::default(),
            },
        );
        lock.save(&mut state).unwrap();
        drop(lock);

        // Outline reporting what the route just published is an echo.
        assert_eq!(
            classify(&published("Body", "Plan")),
            ignore("the route already holds this state of document `doc`")
        );
        // A different body or title is someone else's edit.
        assert_eq!(classify(&published("Edited", "Plan")), WebhookDecision::Run);
        assert_eq!(
            classify(&published("Body", "Renamed")),
            WebhookDecision::Run
        );
        // Deletions and moves are not compared; they run.
        assert_eq!(
            classify(&event(
                "documents.delete",
                json!({ "id": "doc", "collectionId": "collection", "text": "Body" })
            )),
            WebhookDecision::Run
        );
    }

    #[test]
    fn reported_documents_compare_only_what_the_event_reports() {
        let reported = ReportedDocument {
            id: "doc",
            content_hash: "hash".into(),
            title: None,
            parent_id: None,
        };
        assert!(reported.matches("hash", "Any title", Some("parent")));
        assert!(!reported.matches("other", "Any title", None));
        let top_level = ReportedDocument {
            title: Some("Plan"),
            parent_id: Some(None),
            ..reported
        };
        assert!(top_level.matches("hash", "Plan", None));
        assert!(!top_level.matches("hash", "Plan", Some("parent")));
        assert!(!top_level.matches("hash", "Other", None));
    }
}
