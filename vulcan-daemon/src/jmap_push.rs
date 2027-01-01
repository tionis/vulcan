//! JMAP push for `CalDAV` and `CardDAV` sources: a wake-up signal for the source
//! watcher (RFC 8620 §7.3; `docs/specs/calendars-and-contacts.md`, "Live
//! refresh").
//!
//! One connection per JMAP account (session host and user), shared by every
//! source route on it. JMAP is only the signal: the data still comes through
//! CalDAV/CardDAV, and no JMAP data method is called. Every (re)connect is
//! followed by one refresh of the account's sources, so nothing that happened
//! while disconnected is missed, and while a connection is down the watcher
//! falls back to polling at its minimum interval.
//!
//! Off unless a route sets `push = "auto"` or `"jmap"`: the default stays
//! `off` until the spike against Stalwart is recorded in the spec.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use vulcan_app::pim::jmap::{concerns, JmapAccount, JmapSession, SseParser, StateChange};
use vulcan_app::pim::reference_routes;
use vulcan_core::config::{IntegrationConnectorConfig, IntegrationRoutePushConfig};
use vulcan_core::{load_vault_config, VaultPaths};

use crate::registry::WikiRegistry;
use crate::shutdown::ShutdownSignal;
use crate::source_watcher::SourceTriggers;
use crate::watcher_health::WatcherHealthRegistry;

const RECONCILE_EVERY: Duration = Duration::from_secs(5);
const SESSION_LIMIT_BYTES: usize = 1024 * 1024;
const COMPONENT: &str = "jmap-push";

/// Timing of one connection; tests shrink it.
#[derive(Debug, Clone, Copy)]
pub struct PushTiming {
    /// The `ping` interval asked of the server, in seconds.
    pub ping_seconds: u32,
    /// Silence longer than this (two missed pings) is a disconnect.
    pub silence: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// How long a server without a JMAP session is left alone.
    pub unsupported_retry: Duration,
    /// A connection that lasted this long resets the backoff.
    pub stable_after: Duration,
}

impl Default for PushTiming {
    fn default() -> Self {
        Self {
            ping_seconds: 60,
            silence: Duration::from_secs(2 * 60 + 10),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_mins(5),
            unsupported_retry: Duration::from_hours(1),
            stable_after: Duration::from_secs(30),
        }
    }
}

/// A source route one account serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RouteRef {
    pub vault_id: String,
    pub name: String,
    pub connector: IntegrationConnectorConfig,
}

/// One JMAP account to hold a connection for.
pub(crate) struct DesiredAccount {
    pub key: String,
    pub account: JmapAccount,
    pub routes: Vec<RouteRef>,
    /// Some route insists on push (`push = "jmap"`).
    pub required: bool,
}

/// The accounts the hosted vaults' routes want push for.
pub(crate) fn desired_accounts(
    registry: &WikiRegistry,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<DesiredAccount> {
    let Ok(config) = registry.poll() else {
        return Vec::new();
    };
    let mut accounts: BTreeMap<String, DesiredAccount> = BTreeMap::new();
    for vault in &config.vaults {
        let vault_config = load_vault_config(&VaultPaths::new(&vault.path)).config;
        for account in accounts_for(vault.id.as_str(), &vault_config, env) {
            match accounts.get_mut(&account.key) {
                Some(existing) => {
                    existing.required |= account.required;
                    existing.routes.extend(account.routes);
                }
                None => {
                    accounts.insert(account.key.clone(), account);
                }
            }
        }
    }
    accounts.into_values().collect()
}

/// One vault's accounts: its `CalDAV` and `CardDAV` routes that ask for push,
/// grouped by account.
pub(crate) fn accounts_for(
    vault_id: &str,
    config: &vulcan_core::VaultConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<DesiredAccount> {
    let mut accounts: BTreeMap<String, DesiredAccount> = BTreeMap::new();
    for (name, route) in reference_routes(config) {
        let push = route.push.unwrap_or_default();
        let dav = matches!(
            route.connector,
            IntegrationConnectorConfig::Caldav | IntegrationConnectorConfig::Carddav
        );
        if !route.enabled || !dav || push == IntegrationRoutePushConfig::Off {
            continue;
        }
        let Some(profile) = config.integrations.profiles.get(&route.profile) else {
            continue;
        };
        let Ok(account) = JmapAccount::for_profile(profile, env) else {
            continue;
        };
        let entry = accounts
            .entry(account.key())
            .or_insert_with(|| DesiredAccount {
                key: account.key(),
                account,
                routes: Vec::new(),
                required: false,
            });
        entry.required |= push == IntegrationRoutePushConfig::Jmap;
        entry.routes.push(RouteRef {
            vault_id: vault_id.to_string(),
            name: name.clone(),
            connector: route.connector,
        });
    }
    accounts.into_values().collect()
}

struct AccountTask {
    routes: Arc<Mutex<Vec<RouteRef>>>,
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

/// Holds the push connections of every hosted vault's sources until `stop`.
pub fn run_jmap_push(
    registry: &WikiRegistry,
    triggers: &Arc<SourceTriggers>,
    health: &WatcherHealthRegistry,
    runtime: &Handle,
    stop: &ShutdownSignal,
) -> Result<(), String> {
    run_jmap_push_with(
        &|| desired_accounts(registry, &|name| std::env::var(name).ok()),
        triggers,
        health,
        runtime,
        stop,
        PushTiming::default(),
    )
}

pub(crate) fn run_jmap_push_with(
    desired: &dyn Fn() -> Vec<DesiredAccount>,
    triggers: &Arc<SourceTriggers>,
    health: &WatcherHealthRegistry,
    runtime: &Handle,
    stop: &ShutdownSignal,
    timing: PushTiming,
) -> Result<(), String> {
    let mut tasks: BTreeMap<String, AccountTask> = BTreeMap::new();
    loop {
        let wanted = desired();
        let keys: BTreeSet<String> = wanted.iter().map(|account| account.key.clone()).collect();
        for (key, task) in &tasks {
            if !keys.contains(key) {
                task.cancel.store(true, Ordering::SeqCst);
                task.handle.abort();
                for route in lock(&task.routes).drain(..) {
                    triggers.set_pushed(&route.vault_id, &route.name, false);
                    health.stopped(&route.vault_id, COMPONENT);
                }
            }
        }
        tasks.retain(|key, _| keys.contains(key));
        for account in wanted {
            if let Some(task) = tasks.get(&account.key) {
                *lock(&task.routes) = account.routes;
                continue;
            }
            let routes = Arc::new(Mutex::new(account.routes));
            let cancel = Arc::new(AtomicBool::new(false));
            let handle = runtime.spawn(hold_account(
                account.account,
                account.required,
                Arc::clone(&routes),
                Arc::clone(triggers),
                health.clone(),
                Arc::clone(&cancel),
                timing,
            ));
            tasks.insert(
                account.key,
                AccountTask {
                    routes,
                    cancel,
                    handle,
                },
            );
        }
        if stop.wait_timeout(RECONCILE_EVERY) {
            for task in tasks.values() {
                task.cancel.store(true, Ordering::SeqCst);
                task.handle.abort();
            }
            return Ok(());
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

enum PushError {
    /// The server has no JMAP session (404, or no `eventSourceUrl`).
    Unsupported,
    /// Anything else, already free of URLs and credentials.
    Failed(String),
}

/// The connection loop of one account: connect, hold, back off, repeat.
async fn hold_account(
    account: JmapAccount,
    required: bool,
    routes: Arc<Mutex<Vec<RouteRef>>>,
    triggers: Arc<SourceTriggers>,
    health: WatcherHealthRegistry,
    cancel: Arc<AtomicBool>,
    timing: PushTiming,
) {
    let host = account.session_url().host_str().map(str::to_string);
    let policy = Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 || attempt.url().host_str().map(str::to_string) != host {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    let Ok(client) = Client::builder()
        .redirect(policy)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(timing.silence)
        .build()
    else {
        return;
    };
    let mut backoff = timing.backoff_min;
    while !cancel.load(Ordering::SeqCst) {
        let snapshot = lock(&routes).clone();
        match open_stream(&client, &account, &timing).await {
            Err(PushError::Unsupported) if !required => {
                // Remembered, so a server without JMAP is not asked again
                // for an hour.
                set_connected(&triggers, &health, &snapshot, false, None);
                pause(&cancel, timing.unsupported_retry).await;
            }
            Err(PushError::Unsupported) => {
                let detail = "the server offers no JMAP session, which `push = \"jmap\"` requires";
                set_connected(&triggers, &health, &snapshot, false, Some(detail));
                pause(&cancel, backoff).await;
                backoff = (backoff * 2).min(timing.backoff_max);
            }
            Err(PushError::Failed(detail)) => {
                set_connected(&triggers, &health, &snapshot, false, Some(&detail));
                pause(&cancel, backoff).await;
                backoff = (backoff * 2).min(timing.backoff_max);
            }
            Ok(response) => {
                let connected_at = Instant::now();
                set_connected(&triggers, &health, &snapshot, true, None);
                // Refresh once after every (re)connect: nothing that happened
                // while disconnected is missed.
                for route in &snapshot {
                    triggers.request(&route.vault_id, &route.name);
                }
                let detail = pump(response, &routes, &triggers, &cancel).await;
                let snapshot = lock(&routes).clone();
                set_connected(&triggers, &health, &snapshot, false, Some(&detail));
                if connected_at.elapsed() >= timing.stable_after {
                    backoff = timing.backoff_min;
                }
                pause(&cancel, backoff).await;
                backoff = (backoff * 2).min(timing.backoff_max);
            }
        }
    }
}

/// Sleeps up to `duration`, waking early when cancelled.
async fn pause(cancel: &AtomicBool, duration: Duration) {
    let deadline = Instant::now() + duration;
    while !cancel.load(Ordering::SeqCst) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        tokio::time::sleep(left.min(Duration::from_millis(200))).await;
    }
}

fn set_connected(
    triggers: &SourceTriggers,
    health: &WatcherHealthRegistry,
    routes: &[RouteRef],
    connected: bool,
    detail: Option<&str>,
) {
    for route in routes {
        triggers.set_pushed(&route.vault_id, &route.name, connected);
        match (connected, detail) {
            (true, _) => health.observe(&route.vault_id, COMPONENT, Some(true)),
            (false, Some(detail)) => health.exited(&route.vault_id, COMPONENT, detail),
            (false, None) => health.observe(&route.vault_id, COMPONENT, Some(false)),
        }
    }
}

/// Discovers the session and opens the event stream.
async fn open_stream(
    client: &Client,
    account: &JmapAccount,
    timing: &PushTiming,
) -> Result<reqwest::Response, PushError> {
    let failed = |error: reqwest::Error| {
        PushError::Failed(format!("JMAP request failed: {}", error.without_url()))
    };
    let response = account
        .authorize(client.get(account.session_url()))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(failed)?;
    match response.status() {
        StatusCode::NOT_FOUND | StatusCode::NOT_IMPLEMENTED => return Err(PushError::Unsupported),
        status if !status.is_success() => {
            return Err(PushError::Failed(format!(
                "the JMAP session request was answered with {status}"
            )))
        }
        _ => {}
    }
    let body = response.bytes().await.map_err(failed)?;
    if body.len() > SESSION_LIMIT_BYTES {
        return Err(PushError::Failed("the JMAP session is too large".into()));
    }
    let session =
        JmapSession::parse(&body).map_err(|error| PushError::Failed(error.to_string()))?;
    let Some(url) = session.event_source(timing.ping_seconds) else {
        return Err(PushError::Unsupported);
    };
    let url = reqwest::Url::parse(&url)
        .map_err(|_| PushError::Failed("the JMAP event source URL is not valid".into()))?;
    if !account.same_host(&url) {
        return Err(PushError::Failed(
            "the JMAP event source is on another host".into(),
        ));
    }
    let response = account
        .authorize(client.get(url))
        .header("Accept", "text/event-stream")
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .map_err(failed)?;
    if !response.status().is_success() {
        return Err(PushError::Failed(format!(
            "the JMAP event stream was answered with {}",
            response.status()
        )));
    }
    let is_stream = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"));
    if !is_stream {
        return Err(PushError::Failed(
            "the JMAP event stream is not a text/event-stream".into(),
        ));
    }
    Ok(response)
}

/// Reads the stream until it closes, falls silent for two pings, or the
/// account is cancelled. Returns why it ended.
async fn pump(
    mut response: reqwest::Response,
    routes: &Mutex<Vec<RouteRef>>,
    triggers: &SourceTriggers,
    cancel: &AtomicBool,
) -> String {
    let mut parser = SseParser::default();
    loop {
        if cancel.load(Ordering::SeqCst) {
            return "stopped".to_string();
        }
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return "the JMAP event stream was closed".to_string(),
            Err(error) => {
                return if error.is_timeout() {
                    "the JMAP event stream fell silent (two missed pings)".to_string()
                } else {
                    format!("the JMAP event stream failed: {}", error.without_url())
                };
            }
        };
        for event in parser.feed(&chunk) {
            if event.event != "state" {
                continue;
            }
            let Ok(change) = StateChange::parse(&event.data) else {
                continue;
            };
            let types = change.types();
            for route in lock(routes).iter() {
                if concerns(route.connector, &types) {
                    triggers.request(&route.vault_id, &route.name);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::net::SocketAddr;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
    use vulcan_core::config::IntegrationProfileConfig;

    use super::*;

    /// A one-account JMAP server: a session resource and event streams whose
    /// content the test controls (`Some(text)` is written, `None` ends the
    /// stream).
    struct FakeJmap {
        address: SocketAddr,
        heads: Arc<Mutex<Vec<String>>>,
    }

    struct FakeState {
        session: bool,
        streams: VecDeque<UnboundedReceiver<Option<String>>>,
    }

    impl FakeJmap {
        async fn start(
            session: bool,
            streams: usize,
        ) -> (Self, Vec<UnboundedSender<Option<String>>>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let heads = Arc::new(Mutex::new(Vec::new()));
            let mut senders = Vec::new();
            let mut receivers = VecDeque::new();
            for _ in 0..streams {
                let (sender, receiver) = unbounded_channel();
                senders.push(sender);
                receivers.push_back(receiver);
            }
            let state = Arc::new(Mutex::new(FakeState {
                session,
                streams: receivers,
            }));
            let recorded = Arc::clone(&heads);
            tokio::spawn(async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        return;
                    };
                    let state = Arc::clone(&state);
                    let recorded = Arc::clone(&recorded);
                    tokio::spawn(async move {
                        let mut head = Vec::new();
                        let mut chunk = [0_u8; 2048];
                        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                            let Ok(read) = socket.read(&mut chunk).await else {
                                return;
                            };
                            if read == 0 {
                                return;
                            }
                            head.extend_from_slice(&chunk[..read]);
                        }
                        let head = String::from_utf8_lossy(&head).to_string();
                        let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                        recorded.lock().unwrap().push(head);
                        if path == "/.well-known/jmap" {
                            let body = format!(
                                r#"{{"capabilities":{{}},"eventSourceUrl":"http://{address}/es?types={{types}}&closeafter={{closeafter}}&ping={{ping}}"}}"#
                            );
                            let reply = if state.lock().unwrap().session {
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                )
                            } else {
                                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                            };
                            let _ = socket.write_all(reply.as_bytes()).await;
                        } else if path.starts_with("/es?types=*&closeafter=no&ping=") {
                            let receiver = state.lock().unwrap().streams.pop_front();
                            let Some(mut receiver) = receiver else {
                                return;
                            };
                            let _ = socket
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")
                                .await;
                            while let Some(Some(text)) = receiver.recv().await {
                                if socket.write_all(text.as_bytes()).await.is_err() {
                                    return;
                                }
                            }
                        }
                    });
                }
            });
            (Self { address, heads }, senders)
        }

        fn requests(&self, path: &str) -> usize {
            self.heads
                .lock()
                .unwrap()
                .iter()
                .filter(|head| {
                    head.split_whitespace()
                        .nth(1)
                        .is_some_and(|got| got.starts_with(path))
                })
                .count()
        }
    }

    fn timing() -> PushTiming {
        PushTiming {
            ping_seconds: 1,
            silence: Duration::from_millis(400),
            backoff_min: Duration::from_millis(40),
            backoff_max: Duration::from_millis(200),
            unsupported_retry: Duration::from_secs(30),
            stable_after: Duration::from_secs(30),
        }
    }

    fn account(address: SocketAddr) -> JmapAccount {
        let profile = IntegrationProfileConfig {
            url: Some(format!("http://{address}/dav/me/")),
            username: Some("me".into()),
            password_env: Some("JMAP_TEST_PASSWORD".into()),
            ..IntegrationProfileConfig::default()
        };
        JmapAccount::for_profile(&profile, &|name| {
            (name == "JMAP_TEST_PASSWORD").then(|| "hunter2".to_string())
        })
        .unwrap()
    }

    fn routes() -> Vec<RouteRef> {
        vec![
            RouteRef {
                vault_id: "v".into(),
                name: "team".into(),
                connector: IntegrationConnectorConfig::Caldav,
            },
            RouteRef {
                vault_id: "v".into(),
                name: "people".into(),
                connector: IntegrationConnectorConfig::Carddav,
            },
        ]
    }

    struct Held {
        triggers: Arc<SourceTriggers>,
        health: WatcherHealthRegistry,
        cancel: Arc<AtomicBool>,
        handle: JoinHandle<()>,
    }

    fn hold(address: SocketAddr, required: bool) -> Held {
        let triggers = Arc::new(SourceTriggers::default());
        let health = WatcherHealthRegistry::default();
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = tokio::spawn(hold_account(
            account(address),
            required,
            Arc::new(Mutex::new(routes())),
            Arc::clone(&triggers),
            health.clone(),
            Arc::clone(&cancel),
            timing(),
        ));
        Held {
            triggers,
            health,
            cancel,
            handle,
        }
    }

    impl Held {
        async fn until(&self, what: &str, condition: impl Fn(&Self) -> bool) {
            let deadline =
                std::time::Instant::now() + vulcan_test_support::patient(Duration::from_secs(10));
            while std::time::Instant::now() < deadline {
                if condition(self) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("timed out waiting for {what}");
        }

        fn pushed(&self) -> usize {
            self.triggers.pushed_count()
        }

        fn stop(self) {
            self.cancel.store(true, Ordering::SeqCst);
            self.handle.abort();
        }
    }

    fn state(types: &str) -> String {
        format!(
            "event: state\ndata: {{\"@type\":\"StateChange\",\"changed\":{{\"a1\":{{{types}}}}}}}\n\n"
        )
    }

    fn keys(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| format!("v/{name}")).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_connection_refreshes_everything_once_then_only_what_changed() {
        let (server, streams) = FakeJmap::start(true, 1).await;
        let held = hold(server.address, false);
        held.until("the connection", |held| held.pushed() == 2)
            .await;

        // Connecting is followed by one refresh of every source, so nothing
        // that happened before is missed. The sources count as pushed just
        // before the refresh is requested, so wait for the requests too.
        held.until("the catch-up refresh", |held| {
            held.triggers.peek() == keys(&["team", "people"])
        })
        .await;
        assert_eq!(held.triggers.drain(), keys(&["team", "people"]));

        // After that each change wakes only the sources it concerns.
        streams[0]
            .send(Some(state(r#""CalendarEvent":"s1""#)))
            .unwrap();
        held.until("a calendar trigger", |held| {
            held.triggers.peek() == keys(&["team"])
        })
        .await;
        held.triggers.drain();
        streams[0]
            .send(Some(state(r#""ContactCard":"s1""#)))
            .unwrap();
        held.until("a contact trigger", |held| {
            held.triggers.peek() == keys(&["people"])
        })
        .await;
        held.triggers.drain();
        // Mail alone concerns neither; a type nobody knows concerns both.
        streams[0]
            .send(Some(state(r#""Email":"s1","Mailbox":"s1""#)))
            .unwrap();
        streams[0]
            .send(Some(": keep-alive\n\nevent: ping\ndata: {}\n\n".into()))
            .unwrap();
        streams[0]
            .send(Some(state(r#""ShinyNewThing":"s1""#)))
            .unwrap();
        held.until("both triggers", |held| {
            held.triggers.peek() == keys(&["team", "people"])
        })
        .await;

        // The credentials went to the session host, and only as an
        // Authorization header.
        let heads = server.heads.lock().unwrap().clone();
        assert!(heads
            .iter()
            .all(|head| head.to_ascii_lowercase().contains("authorization: basic")));
        assert!(heads.iter().all(|head| !head.contains("hunter2")));
        assert_eq!(server.requests("/.well-known/jmap"), 1);
        held.stop();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_closed_stream_falls_back_to_polling_and_reconnects_with_a_catch_up_refresh() {
        let (server, streams) = FakeJmap::start(true, 2).await;
        let held = hold(server.address, false);
        held.until("the connection", |held| {
            held.pushed() == 2 && held.triggers.peek() == keys(&["team", "people"])
        })
        .await;
        held.triggers.drain();

        streams[0].send(None).unwrap();
        held.until("the disconnect", |held| held.pushed() == 0)
            .await;
        let components = held.health.get("v").unwrap().components;
        assert!(components[COMPONENT]
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("closed")));

        // The reconnect finds the server again and refreshes once more.
        held.until("the reconnect", |held| {
            held.pushed() == 2 && held.triggers.peek() == keys(&["team", "people"])
        })
        .await;
        assert_eq!(held.triggers.drain(), keys(&["team", "people"]));
        assert_eq!(server.requests("/es"), 2);
        held.stop();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_missed_pings_count_as_a_disconnect() {
        let (server, _streams) = FakeJmap::start(true, 2).await;
        let held = hold(server.address, false);
        held.until("the connection", |held| held.pushed() == 2)
            .await;
        // The stream stays open but silent; the read times out.
        held.until("the silence to be noticed", |held| held.pushed() == 0)
            .await;
        let components = held.health.get("v").unwrap().components;
        assert!(components[COMPONENT]
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("silent")));
        held.stop();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn servers_without_jmap_are_left_alone_unless_push_is_required() {
        // `auto`: no session means polling, remembered, and no error.
        let (server, _streams) = FakeJmap::start(false, 0).await;
        let held = hold(server.address, false);
        held.until("the session probe", |_| {
            server.requests("/.well-known/jmap") == 1
        })
        .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(server.requests("/.well-known/jmap"), 1, "not asked again");
        assert_eq!(held.pushed(), 0);
        assert!(held
            .health
            .get("v")
            .is_none_or(|health| health.components[COMPONENT].last_error.is_none()));
        held.stop();

        // `jmap`: the missing session is an error, retried with backoff.
        let (server, _streams) = FakeJmap::start(false, 0).await;
        let held = hold(server.address, true);
        held.until("retries", |_| server.requests("/.well-known/jmap") >= 2)
            .await;
        let components = held.health.get("v").unwrap().components;
        assert!(components[COMPONENT]
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("requires")));
        held.stop();
    }

    #[test]
    fn only_routes_that_ask_for_push_get_a_connection() {
        use vulcan_core::config::{IntegrationRouteConfig, VaultConfig};
        let mut config = VaultConfig::default();
        config.integrations.profiles.insert(
            "dav".into(),
            IntegrationProfileConfig {
                url: Some("https://dav.example/".into()),
                ..IntegrationProfileConfig::default()
            },
        );
        for (name, connector, push) in [
            ("a", IntegrationConnectorConfig::Caldav, None),
            (
                "b",
                IntegrationConnectorConfig::Caldav,
                Some(IntegrationRoutePushConfig::Off),
            ),
            (
                "c",
                IntegrationConnectorConfig::Caldav,
                Some(IntegrationRoutePushConfig::Auto),
            ),
            (
                "d",
                IntegrationConnectorConfig::Carddav,
                Some(IntegrationRoutePushConfig::Jmap),
            ),
            (
                "e",
                IntegrationConnectorConfig::Webcal,
                Some(IntegrationRoutePushConfig::Auto),
            ),
        ] {
            config.integrations.routes.insert(
                name.into(),
                IntegrationRouteConfig {
                    connector,
                    profile: "dav".into(),
                    push,
                    ..IntegrationRouteConfig::default()
                },
            );
        }
        let accounts = accounts_for("v", &config, &|_| None);
        assert_eq!(accounts.len(), 1, "one connection serves both DAV routes");
        let names: Vec<&str> = accounts[0]
            .routes
            .iter()
            .map(|route| route.name.as_str())
            .collect();
        assert_eq!(names, ["c", "d"]);
        assert!(accounts[0].required);
    }
}
