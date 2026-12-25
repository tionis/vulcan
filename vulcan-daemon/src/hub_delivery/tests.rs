use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::*;
use crate::registry::{AddWikiRequest, WikiId};

/// A received request's headers and body.
type Received = (BTreeMap<String, String>, String);

/// A webhook endpoint that refuses its first request and records the rest.
#[derive(Clone, Default)]
struct Endpoint(Arc<Mutex<Vec<Received>>>);

impl Endpoint {
    fn serve(&self) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::clone(&self.0);
        let mut refused = false;
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut headers = BTreeMap::new();
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    let trimmed = line.trim_end();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = trimmed.split_once(':') {
                        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
                    }
                }
                let length = headers
                    .get("content-length")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let status = if refused {
                    requests
                        .lock()
                        .unwrap()
                        .push((headers, String::from_utf8(body).unwrap()));
                    "200 OK"
                } else {
                    refused = true;
                    "503 Service Unavailable"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });
        format!("http://{address}/hook")
    }

    fn wait_for(&self, count: usize) -> Vec<Received> {
        let start = Instant::now();
        loop {
            let requests = self.0.lock().unwrap().clone();
            if requests.len() >= count {
                return requests;
            }
            assert!(
                start.elapsed() < vulcan_test_support::patient(Duration::from_secs(30)),
                "timed out waiting for {count} deliveries; got {requests:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn post(paths: &VaultPaths, sender: &str, body: &str) {
    let hub = Hub::open(paths, &load_vault_config(paths).config.hub).unwrap();
    hub.post(
        &HubCaller::human(sender),
        &vulcan_app::hub::PostRequest {
            to: Some("human:eric".parse().unwrap()),
            title: Some("Release".to_string()),
            body: body.to_string(),
            expects_reply: true,
            ..vulcan_app::hub::PostRequest::default()
        },
        jiff::Timestamp::now(),
    )
    .unwrap();
}

#[test]
fn a_person_s_posts_reach_their_webhook_signed_once_accepted() {
    let temporary = tempfile::tempdir().unwrap();
    let vault = temporary.path().join("vault");
    std::fs::create_dir_all(vault.join(".vulcan")).unwrap();
    std::fs::write(
        vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.humans.eric]\ndelivery = [\"webhook:phone\"]\n\n[hub.humans.bob]\n",
    )
    .unwrap();
    let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
    registry
        .add(
            &AddWikiRequest {
                source: None,
                profile: None,
                id: WikiId::parse("notes").unwrap(),
                path: vault.clone(),
                groups: vec![],
                git_dir: None,
                permissions_profile: Some("unrestricted".to_string()),
                sync_backend: Some("none".to_string()),
                platform_profile: None,
            },
            false,
        )
        .unwrap();
    let endpoint = Endpoint::default();
    std::env::set_var("VULCAN_TEST_HUB_HOOK_SECRET", "s3cret");
    registry
        .set_notification_webhook(
            DaemonWebhookNotificationConfig {
                name: "phone".to_string(),
                url: endpoint.serve(),
                format: DaemonWebhookFormat::Json,
                token_env: None,
                secret_env: Some("VULCAN_TEST_HUB_HOOK_SECRET".to_string()),
                events: vec![NotificationEvent::Hub],
                hub_human: Some("eric".to_string()),
            },
            false,
        )
        .unwrap();
    let paths = VaultPaths::new(&vault);
    post(&paths, "bob", "Before the worker started.");

    let state = temporary.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let stop = Arc::new(ShutdownSignal::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let state = state.clone();
        std::thread::spawn(move || run_hub_delivery(&registry, &state, &stop))
    };
    // The first round settles at the hub's end.
    let start = Instant::now();
    while !state.join(STATE_FILE).exists() {
        assert!(start.elapsed() < vulcan_test_support::patient(Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(20));
    }
    let settled = std::fs::read(state.join(STATE_FILE)).unwrap();
    post(&paths, "bob", "Ship it?");

    // Refused once, then delivered: nothing is lost or sent twice.
    endpoint.wait_for(1);
    // The delivery's position is saved right after the request.
    let start = Instant::now();
    while std::fs::read(state.join(STATE_FILE)).unwrap() == settled {
        assert!(start.elapsed() < vulcan_test_support::patient(Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(20));
    }
    // Idle rounds leave the state file alone (a save replaces it by a
    // rename, giving it a new inode).
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let inode = || std::fs::metadata(state.join(STATE_FILE)).unwrap().ino();
        let saved = inode();
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(inode(), saved);
    }
    stop.cancel();
    worker.join().unwrap().unwrap();
    let requests = endpoint.0.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let (headers, body) = &requests[0];
    let payload: Value = serde_json::from_str(body).unwrap();
    assert_eq!(payload["type"], HUB_DELIVERY_TYPE);
    assert_eq!(payload["data"]["human"], "eric");
    assert_eq!(payload["data"]["event"]["body"], "Ship it?");
    assert!(headers["idempotency-key"].starts_with("vulcan-hub-notes-eric-"));
    let signature = &headers["vulcan-signature"];
    let timestamp: u64 = signature
        .strip_prefix("t=")
        .and_then(|rest| rest.split(',').next())
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        signature,
        &crate::rest_integrations::sign_webhook(b"s3cret", body.as_bytes(), timestamp)
    );
}

#[test]
fn ntfy_messages_carry_the_sender_title_and_priority() {
    let event = FeedEvent {
        position: 3,
        kind: "post.created".to_string(),
        data: json!({
            "body": "Merge?", "expects_reply": true, "priority": "urgent",
            "sender": {"display": "gandalf\n(claude)"}, "thread_title": "Release",
        }),
    };
    let (title, body, priority) = ntfy_message("notes", &event);
    assert_eq!(title, "gandalf (claude) · Release");
    assert_eq!(body, "Merge?\n\n(asks for a reply)");
    assert_eq!(priority, "urgent");
}

#[test]
#[allow(clippy::too_many_lines)] // one registration, ring, and its checks
fn an_agent_s_webhook_is_rung_with_a_signed_doorbell_and_no_content() {
    let temporary = tempfile::tempdir().unwrap();
    let vault = temporary.path().join("vault");
    std::fs::create_dir_all(vault.join(".vulcan")).unwrap();
    std::fs::write(
        vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.topics.coordination]\ndescription = \"x\"\n\n[hub.humans.eric]\n\n[hub.webhooks]\nallowed_hosts = [\"127.0.0.1\"]\n",
    )
    .unwrap();
    let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
    registry
        .add(
            &AddWikiRequest {
                source: None,
                profile: None,
                id: WikiId::parse("notes").unwrap(),
                path: vault.clone(),
                groups: vec![],
                git_dir: None,
                permissions_profile: Some("unrestricted".to_string()),
                sync_backend: Some("none".to_string()),
                platform_profile: None,
            },
            false,
        )
        .unwrap();
    assert!(hub_delivery_needed(&registry.poll().unwrap()));
    let paths = VaultPaths::new(&vault);
    let hub = Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let agent = HubCaller {
        grant_key: "01AGENT".to_string(),
        grant_name: "hub-sprite".to_string(),
        session: Some("dispatcher".to_string()),
        human: None,
        access: vulcan_core::HubGrant::from_config(&vulcan_core::HubPermissionConfig::post_all()),
        read_paths: None,
        read_profiles: Vec::new(),
        read_hooked: false,
    };
    let now = jiff::Timestamp::now();
    let started = hub
        .post(
            &agent,
            &vulcan_app::hub::PostRequest {
                to: Some("topic:coordination".parse().unwrap()),
                body: "Standing by.".to_string(),
                ..vulcan_app::hub::PostRequest::default()
            },
            now,
        )
        .unwrap();
    let endpoint = Endpoint::default();
    let webhook = hub
        .register_webhook(
            &agent,
            &vulcan_app::hub::webhooks::WebhookRequest {
                url: endpoint.serve(),
                secret: "a-doorbell-secret-0123".to_string(),
                ttl: None,
            },
            now,
        )
        .unwrap();

    let state = temporary.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let stop = Arc::new(ShutdownSignal::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let state = state.clone();
        std::thread::spawn(move || run_hub_delivery(&registry, &state, &stop))
    };
    let reply = hub
        .post(
            &HubCaller::human("eric"),
            &vulcan_app::hub::PostRequest {
                thread: Some(started.thread.id.clone()),
                body: "A secret plan.".to_string(),
                ..vulcan_app::hub::PostRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .unwrap();

    // Refused once, then rung once for the reply.
    endpoint.wait_for(1);
    std::thread::sleep(Duration::from_millis(600));
    stop.cancel();
    worker.join().unwrap().unwrap();
    let requests = endpoint.0.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let (headers, body) = &requests[0];
    assert!(!body.contains("secret plan"), "{body}");
    let payload: Value = serde_json::from_str(body).unwrap();
    assert_eq!(payload["type"], HUB_DOORBELL_TYPE);
    assert_eq!(payload["data"]["recipient"], webhook.owner);
    assert_eq!(payload["data"]["position"], reply.post.position);
    assert_eq!(
        headers["idempotency-key"],
        format!(
            "vulcan-hub-doorbell-notes-{}-{}",
            webhook.id, reply.post.position
        )
    );
    let signature = &headers["vulcan-signature"];
    let timestamp: u64 = signature
        .strip_prefix("t=")
        .and_then(|rest| rest.split(',').next())
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        signature,
        &crate::rest_integrations::sign_webhook(
            b"a-doorbell-secret-0123",
            body.as_bytes(),
            timestamp
        )
    );

    // Operators see how it went: the refusal, then a ring that cleared it.
    let statuses = doorbell_statuses(&state);
    let status = &statuses[&format!("notes/{}", webhook.id)];
    assert!(status.last_rung_at.is_some(), "{status:?}");
    assert!(status.last_failed_at.is_some(), "{status:?}");
    assert!(status.last_error.is_some(), "{status:?}");
    assert_eq!(status.failures, 0);
}

#[test]
fn only_public_addresses_pass_for_wildcard_hosts() {
    for private in [
        "127.0.0.1",
        "10.1.2.3",
        "192.168.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "::1",
        "fd00::1",
        "fe80::1",
        "::ffff:10.0.0.1",
    ] {
        assert!(!is_public(private.parse().unwrap()), "{private}");
    }
    for public in ["1.1.1.1", "2606:4700:4700::1111"] {
        assert!(is_public(public.parse().unwrap()), "{public}");
    }
}

#[test]
fn the_worker_posts_due_reminders_of_tasks_for_agents() {
    let temporary = tempfile::tempdir().unwrap();
    let vault = temporary.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let paths = VaultPaths::new(&vault);
    vulcan_core::initialize_vulcan_dir(&paths).unwrap();
    std::fs::write(
        paths.config_file(),
        "[tasks.reminders]\ntimezone = \"UTC\"\n\n[hub]\nenabled = true\n\n[hub.roles]\ndispatcher = [\"grant:hub-sprite\"]\n\n[hub.reminders]\nenabled = true\n\n[hub.reminders.recipients]\nagent = \"@dispatcher\"\n",
    )
    .unwrap();
    let scheduled = jiff::Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_mins(2))
        .unwrap()
        .strftime("%Y-%m-%dT%H:%M:%SZ");
    std::fs::create_dir_all(vault.join("Tasks")).unwrap();
    std::fs::write(
        vault.join("Tasks/Deploy.md"),
        format!(
            "---\ntitle: Deploy\nstatus: open\ntags: [task]\nowner: agent\nscheduled: {scheduled}\n\
             dateCreated: 2026-01-01T00:00:00Z\nreminders:\n  - id: r\n    type: relative\n\
             \x20   relatedTo: scheduled\n    offset: -PT0M\n---\n"
        ),
    )
    .unwrap();
    vulcan_core::scan_vault_with_progress(&paths, vulcan_core::ScanMode::Full, |_| {}).unwrap();
    let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
    registry
        .add(
            &AddWikiRequest {
                source: None,
                profile: None,
                id: WikiId::parse("notes").unwrap(),
                path: vault.clone(),
                groups: vec![],
                git_dir: None,
                permissions_profile: Some("unrestricted".to_string()),
                sync_backend: Some("none".to_string()),
                platform_profile: None,
            },
            false,
        )
        .unwrap();
    assert!(hub_delivery_needed(&registry.poll().unwrap()));

    let state = temporary.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let stop = Arc::new(ShutdownSignal::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || run_hub_delivery(&registry, &state, &stop))
    };
    let hub = Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let sprite = HubCaller {
        grant_key: "01S".to_string(),
        grant_name: "hub-sprite".to_string(),
        session: None,
        human: None,
        access: vulcan_core::HubGrant::from_config(&vulcan_core::HubPermissionConfig::post_all()),
        read_paths: None,
        read_profiles: Vec::new(),
        read_hooked: false,
    };
    let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(30));
    // The worker writes the stream concurrently, so a read can fail
    // transiently (a busy store) on a loaded machine: retry until the deadline.
    let inbox = loop {
        match hub.inbox(&sprite, None, 10, jiff::Timestamp::now()) {
            Ok(inbox) if !inbox.items.is_empty() || Instant::now() > deadline => break inbox,
            Err(error) if Instant::now() > deadline => panic!("inbox read failed: {error}"),
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    stop.cancel();
    worker.join().unwrap().unwrap();
    assert_eq!(inbox.items.len(), 1, "{inbox:?}");
    assert_eq!(inbox.items[0].thread_title, "Reminder: Deploy");
}

#[test]
fn statuses_of_webhooks_that_are_gone_are_dropped() {
    let temporary = tempfile::tempdir().unwrap();
    let vault = temporary.path().join("vault");
    std::fs::create_dir_all(vault.join(".vulcan")).unwrap();
    std::fs::write(
        vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.webhooks]\nallowed_hosts = [\"127.0.0.1\"]\n",
    )
    .unwrap();
    let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
    registry
        .add(
            &AddWikiRequest {
                source: None,
                profile: None,
                id: WikiId::parse("notes").unwrap(),
                path: vault,
                groups: vec![],
                git_dir: None,
                permissions_profile: None,
                sync_backend: Some("none".to_string()),
                platform_profile: None,
            },
            false,
        )
        .unwrap();
    let registration = registry
        .show(&WikiId::parse("notes").unwrap())
        .unwrap()
        .registration;
    let path = temporary.path().join(STATE_FILE);
    let mut state = DeliveryState::default();
    state
        .doorbells
        .insert("notes/01GONE".to_string(), DoorbellStatus::default());
    state
        .doorbells
        .insert("other/01KEPT".to_string(), DoorbellStatus::default());
    ring_doorbells(&registration, &mut state, &mut BTreeMap::new(), &path);
    assert_eq!(state.doorbells.keys().collect::<Vec<_>>(), ["other/01KEPT"]);
    assert_eq!(doorbell_statuses(temporary.path()).len(), 1);
}

#[test]
fn the_host_applies_ask_deadlines_while_nobody_calls() {
    let temporary = tempfile::tempdir().unwrap();
    let vault = temporary.path().join("vault");
    std::fs::create_dir_all(vault.join(".vulcan")).unwrap();
    std::fs::write(
        vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.humans.eric]\n",
    )
    .unwrap();
    let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
    let id = WikiId::parse("notes").unwrap();
    registry
        .add(
            &AddWikiRequest {
                source: None,
                profile: None,
                id: id.clone(),
                path: vault.clone(),
                groups: vec![],
                git_dir: None,
                permissions_profile: Some("unrestricted".to_string()),
                sync_backend: Some("none".to_string()),
                platform_profile: None,
            },
            false,
        )
        .unwrap();
    assert!(hub_delivery_needed(&registry.poll().unwrap()));
    let paths = VaultPaths::new(&vault);
    let hub = Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let asked_at = jiff::Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_mins(2))
        .unwrap();
    let asked = hub
        .ask(
            &HubCaller::human("anna"),
            &vulcan_app::hub::AskRequest {
                to: Some("human:eric".parse().unwrap()),
                kind: Some(vulcan_app::hub::AskType::Question),
                title: "Soon?".to_string(),
                deadline: Some("1m".to_string()),
                ..vulcan_app::hub::AskRequest::default()
            },
            asked_at,
        )
        .unwrap();
    let expired = |hub: &Hub| {
        hub.store()
            .read(0, 100)
            .unwrap()
            .records
            .iter()
            .any(|(_, record)| record.id.starts_with(&format!("{}.expired.", asked.ask.id)))
    };
    assert!(!expired(&hub));
    apply_due_asks(&registry.show(&id).unwrap().registration, temporary.path());
    assert!(expired(&hub));
}
