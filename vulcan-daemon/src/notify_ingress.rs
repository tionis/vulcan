//! `POST <endpoint>/notify/<vault>` on the MCP listener: the notification
//! ingress for other services (`docs/design/notifications.md` §3.5).
//!
//! Only a vault API token with the `notify` or `forward` scope, sent as
//! `Authorization: Bearer`, is taken. A `notify` token names the person,
//! whether its notifications may alert, and its hourly limit; its body is
//! Vulcan's own JSON or Alertmanager's webhook JSON
//! ([`vulcan_app::notify::ingress`]). A `forward` token is a device's
//! (`docs/design/central-sync-notifications.md`): its body is the sync
//! notice event of the device's Webhook sink
//! ([`vulcan_app::notify::forward`]), and no other format. Bodies are
//! bounded. Records go to this device's outbox, which its daemon sends
//! from.

use serde_json::json;
use vulcan_app::notify::devices::record_heartbeat;
use vulcan_app::notify::forward::{
    parse_forward, record_forwarded, ForwardRequest, ForwardSource, MAX_FORWARD_BODY_BYTES,
};
use vulcan_app::notify::ingress::{
    parse_ingress, record_ingress, IngressError, IngressSource, MAX_INGRESS_BODY_BYTES,
};
use vulcan_app::notify::outbox::Outbox;
use vulcan_core::{load_vault_config, VaultPaths};

use crate::api_tokens::{looks_like_api_token, ApiTokenScope, ApiTokenStore};
use crate::hub_web::{json_error, json_response};
use crate::mcp_execution::McpRequestCore;
use crate::mcp_http_codec::{McpHttpRequest, McpHttpResponse};
use crate::mcp_http_driver::McpHttpDriver;
use crate::web_app_api::web_vaults;

/// How often the listener marks itself alive for staleness
/// (`docs/design/central-sync-notifications.md` §6.3).
pub const ALIVE_MARK_INTERVAL: std::time::Duration = std::time::Duration::from_mins(1);

/// Marks the ingress listener alive every minute in the outbox under
/// `state_root`, until `stop` or `done`. The server that answers
/// `/notify/<vault>` runs it beside its accept loop once it has bound, and
/// sets `done` when that loop ends, so the marks mean that server is up;
/// downtime between marks is not counted against forwarding devices. Only
/// a device with a notification channel keeps an outbox; the loop looks for
/// one every minute, so an outbox made after startup is marked from then
/// on, and keeps it open (with its busy timeout) once found.
pub fn run_alive_marks(
    state_root: &std::path::Path,
    stop: &crate::shutdown::ShutdownSignal,
    done: &std::sync::atomic::AtomicBool,
) {
    run_alive_marks_every(state_root, stop, done, ALIVE_MARK_INTERVAL);
}

fn run_alive_marks_every(
    state_root: &std::path::Path,
    stop: &crate::shutdown::ShutdownSignal,
    done: &std::sync::atomic::AtomicBool,
    interval: std::time::Duration,
) {
    let poll = interval.min(std::time::Duration::from_secs(1));
    let mut outbox = None;
    loop {
        if outbox.is_none() {
            outbox = Outbox::open_existing(state_root).ok().flatten();
        }
        if let Some(outbox) = &outbox {
            let now = vulcan_core::current_utc_timestamp_ms();
            if let Err(error) =
                outbox.mark_listener_alive(now, vulcan_app::notify::devices::ALIVE_GAP_MS)
            {
                eprintln!("level=warning event=notify_alive_mark_failed; {error}");
            }
        }
        // Wake often so a listener that stops is not held up.
        let started = std::time::Instant::now();
        while started.elapsed() < interval {
            if stop.wait_timeout(poll) || done.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
        }
    }
}

/// Handles one ingress request for the vault `vault`.
pub(crate) fn handle_notify_ingress<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    vault: &str,
) -> McpHttpResponse {
    match authorize(context, request, vault) {
        Ok(sender) => record(request, vault, &sender),
        Err(response) => response,
    }
}

/// An authorized request's sender and where its records go.
struct Sender {
    state_root: std::path::PathBuf,
    config: crate::registry::DaemonConfig,
    paths: VaultPaths,
    record: crate::api_tokens::ApiTokenRecord,
    settings: Settings,
}

/// What the sender's token is.
enum Settings {
    Notify(crate::api_tokens::NotifyTokenSettings),
    Forward(crate::api_tokens::ForwardTokenSettings),
}

impl Settings {
    /// The settings of a `notify` or `forward` token; `None` for any other.
    fn of(record: &crate::api_tokens::ApiTokenRecord) -> Option<Self> {
        match (record.scope, &record.notify, &record.forward) {
            (ApiTokenScope::Notify, Some(settings), _) => Some(Self::Notify(settings.clone())),
            (ApiTokenScope::Forward, _, Some(settings)) => Some(Self::Forward(settings.clone())),
            _ => None,
        }
    }

    fn person(&self) -> &str {
        match self {
            Self::Notify(settings) => &settings.person,
            Self::Forward(settings) => &settings.person,
        }
    }

    fn max_body_bytes(&self) -> usize {
        match self {
            Self::Notify(_) => MAX_INGRESS_BODY_BYTES,
            Self::Forward(_) => MAX_FORWARD_BODY_BYTES,
        }
    }
}

/// Checks the method, the token and its vault, and the body's bounds.
// The error is the response sent to the client as is.
#[allow(clippy::result_large_err)]
fn authorize<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    vault: &str,
) -> Result<Sender, McpHttpResponse> {
    if request.method != "POST" {
        let mut response = json_error(405, "method_not_allowed", "the ingress takes POST");
        response
            .extra_headers
            .push(("Allow".to_string(), "POST".to_string()));
        return Err(response);
    }
    let Some(token) = request
        .headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|token| looks_like_api_token(token))
    else {
        return Err(unauthorized());
    };
    let Some(process) = context.admin.process.as_ref() else {
        return Err(json_error(
            404,
            "not_found",
            "this listener has no device state to record notifications in",
        ));
    };
    let record = match ApiTokenStore::at(&process.state_root).authenticate(token) {
        Ok(Some(record)) => record,
        Ok(None) => return Err(unauthorized()),
        Err(error) => {
            return Err(json_error(
                500,
                "internal",
                &format!("cannot check the token: {error}"),
            ))
        }
    };
    let Some(settings) = Settings::of(&record) else {
        return Err(json_error(
            403,
            "forbidden",
            "only a token with the `notify` or `forward` scope may send notifications",
        ));
    };
    let config = match process.registry.load() {
        Ok(config) => config,
        Err(error) => return Err(json_error(500, "internal", &error.to_string())),
    };
    let Some(registration) = config
        .vaults
        .iter()
        .find(|wiki| wiki.registration_id == record.registration_id)
    else {
        return Err(unauthorized());
    };
    if registration.id.as_str() != vault {
        return Err(json_error(
            403,
            "forbidden",
            "the token belongs to another vault",
        ));
    }
    let paths = VaultPaths::new(&registration.path);
    // The registry keeps canonical paths; a listener may hold an alias
    // (`/var` and `/private/var` on macOS).
    let canonical =
        |path: &std::path::Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let root = canonical(paths.vault_root());
    if !web_vaults(context)
        .iter()
        .any(|served| canonical(served.paths.vault_root()) == root)
    {
        return Err(json_error(
            404,
            "not_found",
            "this listener does not serve the vault",
        ));
    }
    let max_body = settings.max_body_bytes();
    if request.body.len() > max_body {
        return Err(json_error(
            413,
            "payload_too_large",
            &format!("the request body exceeds {max_body} bytes"),
        ));
    }
    if let Some(content_type) = request.headers.get("content-type") {
        let media = content_type.split(';').next().unwrap_or_default().trim();
        if !media.eq_ignore_ascii_case("application/json") {
            return Err(json_error(
                415,
                "unsupported_media_type",
                "the ingress takes application/json",
            ));
        }
    }
    Ok(Sender {
        state_root: process.state_root.clone(),
        paths,
        record,
        settings,
        config,
    })
}

/// Records an authorized request's notifications.
fn record(request: &McpHttpRequest, vault: &str, sender: &Sender) -> McpHttpResponse {
    let loaded = load_vault_config(&sender.paths);
    // A config that cannot be read or parsed has no people: answering 409
    // would make the sender give its notices up for good, so it is told to
    // come back instead. An unknown key is only a warning.
    if let Some(problem) = unreadable_config(&loaded.diagnostics) {
        let mut response = json_error(
            503,
            "config_unavailable",
            &format!("the vault's configuration cannot be used right now: {problem}"),
        );
        response
            .extra_headers
            .push(("Retry-After".to_string(), "300".to_string()));
        return response;
    }
    let person = loaded
        .config
        .notifications
        .people
        .get(sender.settings.person())
        .cloned();
    let now = vulcan_core::current_utc_timestamp_ms();
    match &sender.settings {
        Settings::Notify(settings) => {
            let items = match parse_ingress(&request.body) {
                Ok(items) => items,
                Err(error) => return ingress_error(&error),
            };
            let record = &sender.record;
            let source = IngressSource {
                token: record.id.to_string(),
                name: record
                    .label
                    .clone()
                    .unwrap_or_else(|| record.id.to_string()),
                person: settings.person.clone(),
                may_alert: settings.may_alert,
                per_hour: settings.per_hour,
            };
            let link = crate::notify_worker::vault_link(&sender.config, vault);
            let outcome = Outbox::open(&sender.state_root)
                .map_err(IngressError::from)
                .and_then(|mut outbox| {
                    record_ingress(
                        &mut outbox,
                        person.as_ref(),
                        vault,
                        &source,
                        &items,
                        link.as_deref(),
                        now,
                    )
                });
            outcome_response(outcome, settings.per_hour as usize)
        }
        Settings::Forward(settings) => {
            let source = ForwardSource {
                device: settings.device.clone(),
                person: settings.person.clone(),
                may_alert: settings.may_alert,
            };
            let forwarded = match parse_forward(&request.body) {
                Ok(forwarded) => forwarded,
                Err(error) => return ingress_error(&error),
            };
            let mut outbox = match Outbox::open(&sender.state_root) {
                Ok(outbox) => outbox,
                Err(error) => return ingress_error(&IngressError::from(error)),
            };
            match forwarded {
                ForwardRequest::Heartbeat(heartbeat) => heartbeat_response(record_heartbeat(
                    &mut outbox,
                    person.as_ref(),
                    vault,
                    &source,
                    &heartbeat,
                    now,
                )),
                ForwardRequest::Notice(notice) => outcome_response(
                    record_forwarded(&mut outbox, person.as_ref(), vault, &source, &notice, now),
                    vulcan_app::notify::forward::FORWARD_PER_HOUR,
                ),
            }
        }
    }
}

/// Why the vault's own configuration (`.vulcan/config*.toml`) cannot be
/// used: it failed to parse or to be read.
fn unreadable_config(diagnostics: &[vulcan_core::config::ConfigDiagnostic]) -> Option<String> {
    diagnostics
        .iter()
        .find(|diagnostic| {
            let own = diagnostic
                .path
                .parent()
                .and_then(std::path::Path::file_name)
                .is_some_and(|name| name == ".vulcan");
            own && (diagnostic.kind == vulcan_core::config::ConfigDiagnosticKind::ParseFailure
                || diagnostic.message.starts_with("failed to read"))
        })
        .map(|diagnostic| diagnostic.message.clone())
}

/// The answer to recorded notifications: 429 when the source's hourly
/// limit refused everything.
fn outcome_response(
    outcome: Result<vulcan_app::notify::ingress::IngressOutcome, IngressError>,
    per_hour: usize,
) -> McpHttpResponse {
    match outcome {
        Ok(outcome)
            if outcome.rate_limited > 0 && outcome.recorded.is_empty() && outcome.settled == 0 =>
        {
            let mut response = json_response(
                429,
                &json!({
                    "error": {
                        "code": "rate_limited",
                        "message": format!("this token takes {per_hour} notifications an hour"),
                    },
                    "outcome": outcome,
                }),
            );
            response
                .extra_headers
                .push(("Retry-After".to_string(), "600".to_string()));
            response
        }
        Ok(outcome) => json_response(200, &json!(outcome)),
        Err(error) => ingress_error(&error),
    }
}

/// The answer to a heartbeat: 429 when the device sent one within the
/// last minute.
fn heartbeat_response(
    outcome: Result<vulcan_app::notify::devices::HeartbeatOutcome, IngressError>,
) -> McpHttpResponse {
    match outcome {
        Ok(outcome) if outcome.rate_limited => {
            let mut response = json_error(
                429,
                "rate_limited",
                "a device sends at most one heartbeat a minute",
            );
            response
                .extra_headers
                .push(("Retry-After".to_string(), "60".to_string()));
            response
        }
        Ok(outcome) => json_response(200, &json!(outcome)),
        Err(error) => ingress_error(&error),
    }
}

fn unauthorized() -> McpHttpResponse {
    let mut response = json_error(401, "unauthorized", "missing or invalid notify token");
    response
        .extra_headers
        .push(("WWW-Authenticate".to_string(), "Bearer".to_string()));
    response
}

fn ingress_error(error: &IngressError) -> McpHttpResponse {
    let (status, code) = match error {
        IngressError::Invalid(_) => (400, "invalid_request"),
        IngressError::UnknownPerson(_) => (409, "unknown_person"),
        IngressError::Outbox(_) => (500, "internal"),
    };
    json_error(status, code, &error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_tokens::NotifyTokenSettings;
    use crate::mcp_http_host::{McpHttpHost, McpHttpProtocolConfig};
    use crate::mcp_session::McpSessionRegistry;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;
    use ulid::Ulid;
    use vulcan_app::mcp_session_protocol::{McpProtocolCore, McpProtocolHost};

    #[allow(clippy::needless_pass_by_value)]
    fn factory(config: McpHttpProtocolConfig) -> Result<McpProtocolCore, String> {
        McpProtocolCore::new(
            &config.paths,
            config.permission_profile.as_deref(),
            McpProtocolHost {
                command_help: |_| Err("No host-specific help".into()),
                help_candidates: |_| Vec::new(),
                server_version: "test",
            },
        )
        .map_err(|error| error.to_string())
    }

    struct Fixture {
        _temporary: tempfile::TempDir,
        host: McpHttpHost<McpProtocolCore>,
        state_root: std::path::PathBuf,
        store: ApiTokenStore,
        registration: Ulid,
    }

    const CONFIG: &str = "[notifications.people.eric]\n\
        email = \"eric@example.org\"\n\
        [notifications.people.eric.routes]\n\
        external = [\"email\"]\n\
        sync = [\"email\"]\n";

    fn fixture() -> Fixture {
        let temporary = tempfile::tempdir().unwrap();
        let vault = temporary.path().join("notes");
        std::fs::create_dir_all(vault.join(".vulcan")).unwrap();
        std::fs::write(vault.join(".vulcan/config.toml"), CONFIG).unwrap();
        let registry = crate::registry::WikiRegistry::at(temporary.path().join("daemon.toml"));
        for (id, path) in [
            ("notes", vault.clone()),
            ("other", temporary.path().join("other")),
        ] {
            std::fs::create_dir_all(&path).unwrap();
            registry
                .add(
                    &crate::registry::AddWikiRequest {
                        source: None,
                        profile: None,
                        id: crate::registry::WikiId::parse(id).unwrap(),
                        path,
                        groups: vec![],
                        git_dir: None,
                        permissions_profile: None,
                        sync_backend: Some("none".into()),
                        platform_profile: None,
                    },
                    false,
                )
                .unwrap();
        }
        let registration = registry
            .show(&crate::registry::WikiId::parse("notes").unwrap())
            .unwrap()
            .registration
            .registration_id;
        let state_root = temporary.path().join("state");
        // The listener reaches the vault through an alias of the registered
        // (canonical) path, as `/var` and `/private/var` are on macOS.
        #[cfg(unix)]
        let vault = {
            let alias = temporary.path().join("alias");
            std::os::unix::fs::symlink(&vault, &alias).unwrap();
            alias
        };
        let paths = VaultPaths::new(&vault);
        let host = McpHttpHost {
            paths: paths.clone(),
            renders: Arc::new(vulcan_app::routed::render::RetainedRenders::new(&paths)),
            hub_web: Arc::default(),
            admin: crate::web_admin::AdminSource::at(crate::process::DaemonProcessContext {
                registry,
                state_root: state_root.clone(),
                device_identity: vulcan_app::device_identity::DeviceIdentityStore::at(
                    state_root.join("identity"),
                ),
                verbosity: vulcan_core::Verbosity::Normal,
            }),
            collab: Arc::new(vulcan_app::collab::service::CollabService::new("app", 128)),
            requested_profile: None,
            endpoint: "/mcp".into(),
            auth_token: Some("listener-secret".into()),
            bind_addr: "127.0.0.1:4321".parse().unwrap(),
            trusted_proxies: Vec::new(),
            instance_id: Ulid::new(),
            sessions: Arc::new(McpSessionRegistry::new()),
            operations: Arc::default(),
            request_timeout: Duration::from_secs(30),
            #[cfg(feature = "oauth")]
            oauth: None,
            #[cfg(feature = "oauth")]
            oauth_codes: Arc::default(),
            #[cfg(feature = "oauth")]
            oauth_clients: Arc::new(crate::mcp_oauth_clients::OAuthClientRegistry::ephemeral()),
            #[cfg(feature = "oauth")]
            oauth_pending_indieauth: Arc::default(),
            #[cfg(feature = "oauth")]
            oauth_pending_consent: Arc::default(),
            #[cfg(feature = "oauth")]
            oauth_dcr_enabled: false,
            #[cfg(feature = "oauth")]
            oauth_dcr_allowed_redirect_hosts: Vec::new(),
            #[cfg(feature = "oauth")]
            oauth_indieauth: None,
            #[cfg(feature = "oauth")]
            named_runtime: None,
        };
        Fixture {
            _temporary: temporary,
            host,
            store: ApiTokenStore::at(&state_root),
            state_root,
            registration,
        }
    }

    impl Fixture {
        fn notify_token(&self, per_hour: u32) -> String {
            self.store
                .create_notify(
                    self.registration,
                    "notes",
                    "alertmanager",
                    NotifyTokenSettings {
                        person: "eric".to_string(),
                        may_alert: false,
                        per_hour,
                    },
                    false,
                )
                .unwrap()
                .token
                .unwrap()
        }

        /// Sends `body` through the listener's routing, as a client would.
        fn post(&self, path: &str, token: Option<&str>, body: &[u8]) -> (u16, serde_json::Value) {
            let driver = McpHttpDriver {
                inner: &self.host,
                hosted: None,
                core_factory: factory,
                #[cfg(feature = "oauth")]
                indieauth_exchange: crate::mcp_oauth_authorize::default_indieauth_exchange,
            };
            let mut headers =
                BTreeMap::from([("content-type".to_string(), "application/json".to_string())]);
            if let Some(token) = token {
                headers.insert("authorization".to_string(), format!("Bearer {token}"));
            }
            let request = McpHttpRequest {
                peer: None,
                cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
                method: "POST".into(),
                path: path.into(),
                query: String::new(),
                headers,
                body: body.to_vec(),
            };
            let route = crate::mcp_http_routes::classify_mcp_http_route(
                &request, "/mcp", false, false, false,
            );
            let crate::mcp_http_routes::McpHttpRoute::NotifyIngress(vault) = route else {
                panic!("{path} is not the ingress: {route:?}");
            };
            let response = handle_notify_ingress(&driver, &request, vault);
            let body = serde_json::from_slice(&response.body).unwrap_or_default();
            (response.status, body)
        }

        fn forward_token(&self, device: &str, may_alert: bool) -> String {
            self.store
                .create_forward(
                    self.registration,
                    "notes",
                    None,
                    crate::api_tokens::ForwardTokenSettings {
                        device: device.to_string(),
                        person: "eric".to_string(),
                        may_alert,
                    },
                    true,
                    false,
                )
                .unwrap()
                .created
                .token
                .unwrap()
        }

        fn outbox(&self) -> Outbox {
            Outbox::open(&self.state_root).unwrap()
        }
    }

    #[test]
    fn a_notify_token_records_external_notifications() {
        let fixture = fixture();
        let token = fixture.notify_token(30);
        let (status, body) = fixture.post(
            "/mcp/notify/notes",
            Some(&token),
            br#"{"subject": "Backup failed", "level": "alert", "dedupe": "backup"}"#,
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["recorded"].as_array().unwrap().len(), 1);
        let due = fixture.outbox().due(i64::MAX, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].channel, "email");
        let record = &due[0].notification;
        assert_eq!(record.vault, "notes");
        assert_eq!(record.person, "eric");
        assert_eq!(record.kind.as_str(), "external");
        assert_eq!(record.level.as_str(), "notify");

        let (status, body) = fixture.post(
            "/mcp/notify/notes",
            Some(&token),
            br#"{"dedupe": "backup", "resolved": true}"#,
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["settled"], 1);
        assert!(fixture.outbox().due(i64::MAX, 10).unwrap().is_empty());
    }

    #[test]
    fn other_credentials_and_vaults_are_refused() {
        let fixture = fixture();
        let body = br#"{"subject": "x"}"#;
        let token = fixture.notify_token(30);
        assert_eq!(fixture.post("/mcp/notify/notes", None, body).0, 401);
        assert_eq!(
            fixture
                .post("/mcp/notify/notes", Some("listener-secret"), body)
                .0,
            401
        );
        let mut forged = token.clone();
        forged.pop();
        forged.push(if token.ends_with('A') { 'B' } else { 'A' });
        assert_eq!(
            fixture.post("/mcp/notify/notes", Some(&forged), body).0,
            401
        );
        for scope in [
            ApiTokenScope::Vault,
            ApiTokenScope::Read,
            ApiTokenScope::Feed,
        ] {
            let other = fixture
                .store
                .create(fixture.registration, "notes", None, scope, false)
                .unwrap()
                .token
                .unwrap();
            assert_eq!(
                fixture.post("/mcp/notify/notes", Some(&other), body).0,
                403,
                "{scope:?}"
            );
        }
        assert_eq!(fixture.post("/mcp/notify/other", Some(&token), body).0, 403);
        let (status, _) = fixture.post(
            "/mcp/notify/notes",
            Some(&token),
            &vec![b' '; MAX_INGRESS_BODY_BYTES + 1],
        );
        assert_eq!(status, 413);
        assert_eq!(
            fixture
                .post("/mcp/notify/notes", Some(&token), br#"{"subject": 1}"#)
                .0,
            400
        );
        assert!(fixture.outbox().due(i64::MAX, 10).unwrap().is_empty());
    }

    #[test]
    fn a_source_over_its_limit_gets_429() {
        let fixture = fixture();
        let token = fixture.notify_token(1);
        let body = br#"{"subject": "Ping"}"#;
        assert_eq!(fixture.post("/mcp/notify/notes", Some(&token), body).0, 200);
        let (status, body) = fixture.post("/mcp/notify/notes", Some(&token), body);
        assert_eq!(status, 429, "{body}");
        assert_eq!(body["outcome"]["rate_limited"], 1);
    }

    fn notice(event: &str, notice_id: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "event": event,
            "severity": "warning",
            "job_id": "job-1",
            "wiki_id": "grimoire",
            "state": "failed",
            "retryable": false,
            "notice_id": notice_id,
            "class": "needs-you",
            "cause": "branch-paused",
            "machine": "impostor",
            "title": "grimoire on impostor: the branch needs you",
            "body": "Run `git pull --rebase`.",
        }))
        .unwrap()
    }

    #[test]
    fn a_forward_token_records_its_devices_sync_notices() {
        let fixture = fixture();
        let token = fixture.forward_token("mako", true);
        let (status, body) = fixture.post(
            "/mcp/notify/notes",
            Some(&token),
            &notice("sync_branch_paused", "01PROB:opened"),
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["recorded"].as_array().unwrap().len(), 1);
        let (status, body) = fixture.post(
            "/mcp/notify/notes",
            Some(&token),
            &notice("sync_branch_paused", "01PROB:opened"),
        );
        assert_eq!((status, body["duplicates"].as_u64()), (200, Some(1)));
        let due = fixture.outbox().due(i64::MAX, 10).unwrap();
        assert_eq!(due.len(), 1);
        let record = &due[0].notification;
        assert_eq!(record.kind.as_str(), "sync");
        assert_eq!(record.level.as_str(), "alert");
        assert_eq!(record.subject, "grimoire on mako: the branch needs you");
        assert!(record.plain_text);

        // Rotating the token keeps the device's identity: the fix sent with
        // the new token settles the record made with the old one.
        let rotated = fixture.forward_token("mako", true);
        assert_eq!(
            fixture.post("/mcp/notify/notes", Some(&token), b"{}").0,
            401
        );
        let (status, body) = fixture.post(
            "/mcp/notify/notes",
            Some(&rotated),
            &notice("sync_recovered", "01PROB:fixed"),
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["settled"], 1);
        let due = fixture.outbox().due(i64::MAX, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].notification.level.as_str(), "silent");
    }

    #[test]
    fn forward_and_notify_tokens_keep_to_their_own_formats() {
        let fixture = fixture();
        let forward = fixture.forward_token("mako", true);
        let notify = fixture.notify_token(30);
        assert_eq!(
            fixture
                .post("/mcp/notify/notes", Some(&forward), br#"{"subject": "x"}"#)
                .0,
            400
        );
        assert_eq!(
            fixture
                .post(
                    "/mcp/notify/notes",
                    Some(&notify),
                    &notice("sync_failed", "01P:opened")
                )
                .0,
            400
        );
        assert_eq!(
            fixture
                .post(
                    "/mcp/notify/notes",
                    Some(&forward),
                    &vec![b' '; MAX_FORWARD_BODY_BYTES + 1]
                )
                .0,
            413
        );
        assert_eq!(
            fixture
                .post(
                    "/mcp/notify/other",
                    Some(&forward),
                    &notice("sync_failed", "01P:opened")
                )
                .0,
            403
        );
        assert!(fixture.outbox().due(i64::MAX, 10).unwrap().is_empty());
    }

    #[test]
    fn a_forward_token_is_no_mcp_credential() {
        let fixture = fixture();
        let token = fixture.forward_token("mako", true);
        let headers = BTreeMap::from([("authorization".to_string(), format!("Bearer {token}"))]);
        assert!(fixture.host.authenticate(&headers).is_err());
        let listener = BTreeMap::from([(
            "authorization".to_string(),
            "Bearer listener-secret".to_string(),
        )]);
        assert!(fixture.host.authenticate(&listener).is_ok());
    }

    #[test]
    fn a_forward_token_without_may_alert_never_alerts() {
        let fixture = fixture();
        let token = fixture.forward_token("mako", false);
        fixture.post(
            "/mcp/notify/notes",
            Some(&token),
            &notice("sync_branch_paused", "01P:opened"),
        );
        let due = fixture.outbox().due(i64::MAX, 10).unwrap();
        assert_eq!(due[0].notification.level.as_str(), "notify");
    }

    #[test]
    fn a_forward_token_sends_heartbeats() {
        let fixture = fixture();
        let token = fixture.forward_token("mako", true);
        let heartbeat = serde_json::to_vec(&serde_json::json!({
            "type": "heartbeat",
            "daemon_version": "0.7.2",
            "heartbeat_minutes": 15,
            "checkouts": [{"wiki": "grimoire", "state": "ok", "open_problems": []}],
        }))
        .unwrap();
        let (status, body) = fixture.post("/mcp/notify/notes", Some(&token), &heartbeat);
        assert_eq!(status, 200, "{body}");
        let (status, _) = fixture.post("/mcp/notify/notes", Some(&token), &heartbeat);
        assert_eq!(status, 429, "one a minute");
        let state = vulcan_app::notify::devices::load_device(&fixture.outbox(), "mako")
            .unwrap()
            .unwrap();
        assert_eq!(state.vault, "notes");
        assert_eq!(state.heartbeat_minutes, 15);
        assert!(fixture.outbox().due(i64::MAX, 10).unwrap().is_empty());
        let notify = fixture.notify_token(30);
        assert_eq!(
            fixture
                .post("/mcp/notify/notes", Some(&notify), &heartbeat)
                .0,
            400
        );
    }

    #[test]
    fn the_listener_marks_itself_alive_once_an_outbox_exists_and_stops_with_it() {
        let temporary = tempfile::tempdir().unwrap();
        let stop = crate::shutdown::ShutdownSignal::default();
        let done = std::sync::atomic::AtomicBool::new(false);
        let root = temporary.path().to_path_buf();
        std::thread::scope(|scope| {
            let marks = scope.spawn(|| {
                run_alive_marks_every(&root, &stop, &done, std::time::Duration::from_millis(20));
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(
                Outbox::open_existing(&root).unwrap().is_none(),
                "no outbox is made for the marks"
            );
            // An outbox made after the listener started is marked from then on.
            let outbox = Outbox::open(&root).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while outbox.listener_spans(0).unwrap().is_empty() {
                assert!(std::time::Instant::now() < deadline, "no mark arrived");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            // The server's loop ends: so do the marks.
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            marks.join().unwrap();
            let (_, end) = *outbox.listener_spans(0).unwrap().last().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
            let (_, after) = *outbox.listener_spans(0).unwrap().last().unwrap();
            assert_eq!(end, after, "no mark after the listener stopped");
        });
    }

    #[test]
    fn a_collector_config_that_does_not_parse_answers_503_not_409() {
        let fixture = fixture();
        let token = fixture.forward_token("mako", true);
        let config = fixture
            .state_root
            .parent()
            .unwrap()
            .join("notes/.vulcan/config.toml");
        std::fs::write(&config, format!("{CONFIG}[notifications\n")).unwrap();
        let (status, body) = fixture.post(
            "/mcp/notify/notes",
            Some(&token),
            &notice("sync_failed", "01P:opened"),
        );
        assert_eq!(status, 503, "{body}");
        // An unknown key is only a warning: the notice is taken.
        std::fs::write(&config, format!("{CONFIG}[mystery]\nkey = 1\n")).unwrap();
        let (status, body) = fixture.post(
            "/mcp/notify/notes",
            Some(&token),
            &notice("sync_failed", "01P:opened"),
        );
        assert_eq!(status, 200, "{body}");
    }
}
