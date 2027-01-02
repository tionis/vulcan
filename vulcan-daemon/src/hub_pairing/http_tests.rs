//! Hub pairing over HTTP: the requester's `/pair` and `/pair/token`, and the
//! Pair page's calls, against an in-process named listener.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use vulcan_app::request_log::{RequestLogSink, RequestRecord};

use crate::hub_pairing::Pairing;
use crate::mcp_http_codec::McpHttpRequest;
use crate::mcp_http_driver::tests::{
    factory, operator_listener, web_call, web_exchange, web_session,
};
use crate::mcp_http_driver::McpHttpDriver;
use crate::mcp_http_host::McpHttpHost;
use crate::mcp_http_routes::McpHttpRouteHandler;
use crate::mcp_remote::McpRemotePairing;
use vulcan_app::mcp_session_protocol::McpProtocolCore;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[derive(Default)]
struct MemoryLog(Mutex<Vec<RequestRecord>>);

impl RequestLogSink for MemoryLog {
    fn record(&self, record: &RequestRecord) -> Result<(), String> {
        self.0.lock().unwrap().push(record.clone());
        Ok(())
    }
}

type Settings = Arc<Mutex<Option<McpRemotePairing>>>;

struct Fixture {
    temporary: tempfile::TempDir,
    listener: McpHttpHost<McpProtocolCore>,
    settings: Settings,
    log: Arc<MemoryLog>,
}

const VAULT: &str = "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
     [hub.humans.eric]\nme = \"https://identity.example.test/me\"\n\n\
     [hub.humans.ana]\n\n\
     [hub.roles]\noperator = [\"human:eric\"]\nreviewers = [\"grant:old-agent\"]\n\n\
     [permissions.profiles.agent]\nread = \"all\"\nwrite = \"all\"\n\
     hub = { access = \"post\", topics = \"all\", address = [\"owner\"] }\n\n\
     [permissions.profiles.reader]\nread = \"all\"\n\
     hub = { access = \"read\", topics = \"all\" }\n\n\
     [permissions.profiles.loud]\nread = \"all\"\n\
     hub = { access = \"post\", topics = \"all\", urgent = true }\n";

fn fixture() -> Fixture {
    let temporary = tempfile::tempdir().unwrap();
    let mut listener = operator_listener(temporary.path());
    std::fs::write(temporary.path().join("vault/.vulcan/config.toml"), VAULT).unwrap();
    let settings: Settings = Arc::new(Mutex::new(Some(McpRemotePairing {
        enabled: true,
        profiles: vec!["agent".into(), "reader".into(), "loud".into()],
        max_expiry: Some("1y".into()),
    })));
    let log = Arc::new(MemoryLog::default());
    let named = listener.named_runtime.as_mut().unwrap();
    for vault in named.vaults.values_mut() {
        vault.ceiling_profile = "unrestricted".into();
    }
    let read = Arc::clone(&settings);
    named.pairing = Some(Arc::new(Pairing::new(
        Arc::new(move || read.lock().unwrap().clone()),
        "https://identity.example.test/me".into(),
        Some(Arc::clone(&log) as Arc<dyn RequestLogSink>),
    )));
    Fixture {
        temporary,
        listener,
        settings,
        log,
    }
}

fn driver(listener: &McpHttpHost<McpProtocolCore>) -> McpHttpDriver<'_, McpProtocolCore> {
    McpHttpDriver {
        inner: listener,
        hosted: None,
        core_factory: factory,
        indieauth_exchange: web_exchange,
    }
}

fn pair_request(
    rest: &str,
    body: &Value,
    peer: Option<&str>,
    forwarded: Option<&str>,
) -> McpHttpRequest {
    let mut headers =
        BTreeMap::from([("content-type".to_string(), "application/json".to_string())]);
    if let Some(forwarded) = forwarded {
        headers.insert("x-forwarded-for".into(), forwarded.into());
    }
    McpHttpRequest {
        peer: peer.map(|address| SocketAddr::new(address.parse::<IpAddr>().unwrap(), 40_000)),
        cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
        method: "POST".into(),
        path: format!("/mcp/pair{rest}"),
        query: String::new(),
        headers,
        body: serde_json::to_vec(body).unwrap(),
    }
}

fn call(driver: &McpHttpDriver<'_, McpProtocolCore>, request: &McpHttpRequest) -> (u16, Value) {
    let rest = request.path.strip_prefix("/mcp/pair").unwrap();
    let response = driver.pair(request, rest);
    assert!(
        response
            .extra_headers
            .iter()
            .any(|(key, value)| key == "Cache-Control" && value == "no-store"),
        "{:?}",
        response.extra_headers
    );
    (
        response.status,
        serde_json::from_slice(&response.body).unwrap_or(Value::Null),
    )
}

/// A request from an address of its own, so the per-address limit stays
/// out of tests about other things.
fn ask(driver: &McpHttpDriver<'_, McpProtocolCore>, body: &Value) -> (u16, Value) {
    use std::sync::atomic::{AtomicU8, Ordering};
    static NEXT: AtomicU8 = AtomicU8::new(1);
    let peer = format!("198.51.100.{}", NEXT.fetch_add(1, Ordering::Relaxed));
    call(driver, &pair_request("", body, Some(&peer), None))
}

fn poll(driver: &McpHttpDriver<'_, McpProtocolCore>, device_code: &str) -> (u16, Value) {
    call(
        driver,
        &pair_request(
            "/token",
            &serde_json::json!({ "device_code": device_code }),
            Some("198.51.100.7"),
            None,
        ),
    )
}

fn issued(driver: &McpHttpDriver<'_, McpProtocolCore>, name: &str) -> (String, String) {
    let (status, body) = ask(
        driver,
        &serde_json::json!({ "name": name, "profile": "agent", "host": "sprite-7" }),
    );
    assert_eq!(status, 200, "{body}");
    (
        body["device_code"].as_str().unwrap().to_string(),
        body["user_code"].as_str().unwrap().to_string(),
    )
}

#[test]
#[allow(clippy::too_many_lines)] // One request through every step.
fn a_request_is_claimed_narrowed_approved_and_redeemed_once_with_one_refetch() {
    let fixture = fixture();
    let driver = driver(&fixture.listener);
    let cookie = web_session(&driver);

    let (status, body) = ask(
        &driver,
        &serde_json::json!({ "name": "sprite-a", "profile": "agent", "host": "sprite-7" }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["verification_uri"],
        "https://mcp.example.test/mcp/app/pair"
    );
    assert_eq!(
        (body["expires_in"].as_u64(), body["interval"].as_u64()),
        (Some(600), Some(5))
    );
    let device_code = body["device_code"].as_str().unwrap().to_string();
    let user_code = body["user_code"].as_str().unwrap().to_string();
    assert_eq!(
        poll(&driver, &device_code).1["error"],
        "authorization_pending"
    );

    let (status, claimed) = web_call(
        &driver,
        &cookie,
        "POST",
        "pair/claim",
        &serde_json::json!({ "code": user_code.to_lowercase() }).to_string(),
    );
    assert_eq!(status, 200, "{claimed}");
    let request = &claimed["request"];
    assert_eq!(request["name"], "sprite-a");
    assert_eq!(request["profile"], "agent");
    assert_eq!(request["vault"], "personal");
    assert_eq!(request["expiry"], "90d");
    assert_eq!(request["host_label"], "sprite-7");
    assert!(
        request["source"]
            .as_str()
            .unwrap()
            .starts_with("198.51.100."),
        "{request}"
    );
    assert_eq!(request["behind_proxy"], false);
    assert!(request["sponsor"].is_null());
    // Narrowing offers what is no wider: `loud` is never handed out.
    assert_eq!(claimed["profiles"], serde_json::json!(["agent", "reader"]));
    assert_eq!(
        claimed["expiries"],
        serde_json::json!(["1h", "1d", "7d", "30d", "90d"])
    );

    // Never wider than asked.
    let wider = web_call(
        &driver,
        &cookie,
        "POST",
        "pair/approve",
        &serde_json::json!({ "code": user_code, "expiry": "365d" }).to_string(),
    );
    assert_eq!(wider.0, 400, "{}", wider.1);
    let (status, approved) = web_call(
        &driver,
        &cookie,
        "POST",
        "pair/approve",
        &serde_json::json!({ "code": user_code, "profile": "reader", "expiry": "30d" }).to_string(),
    );
    assert_eq!(status, 200, "{approved}");

    let (status, token) = poll(&driver, &device_code);
    assert_eq!(status, 200, "{token}");
    assert_eq!(token["token_type"], "Bearer");
    let token = token["access_token"].as_str().unwrap().to_string();
    assert!(token.starts_with("vst_"));
    // The poll whose response was lost gets it once more, then nothing.
    assert_eq!(
        poll(&driver, &device_code).1["access_token"],
        token.as_str()
    );
    assert_eq!(poll(&driver, &device_code).1["error"], "expired_token");

    let named = fixture.listener.named_runtime.as_ref().unwrap();
    let grant = named
        .authorization_store
        .authenticate_service_token(&token, now())
        .unwrap();
    assert_eq!(grant.name.as_deref(), Some("sprite-a"));
    assert_eq!(grant.permission_profile, "reader");
    assert_eq!(grant.subject, "https://identity.example.test/me");
    assert_eq!(
        grant.approved_by.as_deref(),
        Some("https://identity.example.test/me")
    );
    assert!(grant.expires_at - grant.created_at <= 30 * 24 * 60 * 60);

    // Approval and redemption leave request-log lines, never a secret.
    let records = fixture.log.0.lock().unwrap().clone();
    let methods = records
        .iter()
        .map(|record| record.method.as_str())
        .collect::<Vec<_>>();
    assert_eq!(methods, ["pair.approved", "pair.redeemed"]);
    assert_eq!(records[0].arguments["requested_profile"], "agent");
    assert_eq!(records[0].arguments["profile"], "reader");
    assert_eq!(
        records[1].grant.as_deref(),
        Some(grant.id.to_string().as_str())
    );
    let logged = serde_json::to_string(&records).unwrap();
    // `vst_<grant id>_<secret>`, whose base64url secret may hold `_` itself.
    let secret = token.splitn(3, '_').nth(2).unwrap();
    assert!(secret.len() > 20, "the whole secret");
    for hidden in [device_code.as_str(), user_code.as_str(), secret] {
        assert!(!logged.contains(hidden), "{logged}");
    }
}

#[test]
fn rejection_denies_and_unclaimed_requests_leave_nothing() {
    let fixture = fixture();
    let driver = driver(&fixture.listener);
    let cookie = web_session(&driver);
    let (device_code, user_code) = issued(&driver, "sprite-b");
    let (status, _) = web_call(
        &driver,
        &cookie,
        "POST",
        "pair/reject",
        &serde_json::json!({ "code": user_code }).to_string(),
    );
    assert_eq!(status, 200);
    assert_eq!(poll(&driver, &device_code).1["error"], "access_denied");
    let records = fixture.log.0.lock().unwrap().clone();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].method, "pair.rejected");

    // A request no one claims, and refused requests, record nothing.
    let _ = issued(&driver, "sprite-c");
    let _ = ask(
        &driver,
        &serde_json::json!({ "name": "sprite-c", "profile": "agent" }),
    );
    assert_eq!(fixture.log.0.lock().unwrap().len(), 1);
}

#[test]
fn used_retired_role_held_and_pending_names_get_one_refusal() {
    let fixture = fixture();
    let driver = driver(&fixture.listener);
    let named = fixture.listener.named_runtime.as_ref().unwrap();
    let now = now();
    let (grant, _) = named
        .create_service_token(
            &crate::mcp_remote_runtime::NamedServiceTokenCreation {
                remote_instance_id: fixture.listener.instance_id,
                subject: "https://identity.example.test/me",
                audience: "https://mcp.example.test/mcp",
                wiki_id: None,
                name: "revoked-agent",
                permission_profile: Some("reader"),
                expires: "30d",
                now,
                replaces: None,
                id: None,
                pairing_approver: None,
            },
            false,
        )
        .unwrap();
    named
        .authorization_store
        .revoke_grant(grant.id, now, false)
        .unwrap();
    let _ = issued(&driver, "waiting-agent");
    let mut texts = Vec::new();
    for name in [
        "Revoked-Agent",
        "OLD-agent",
        "waiting-AGENT",
        "revoked-agent",
    ] {
        let (status, body) = ask(
            &driver,
            &serde_json::json!({ "name": name, "profile": "agent" }),
        );
        assert_eq!(status, 400, "{body}");
        assert_eq!(body["error"], "invalid_request");
        texts.push(
            body["error_description"]
                .as_str()
                .unwrap()
                .replace(name, "NAME"),
        );
    }
    assert!(texts.iter().all(|text| text == &texts[0]), "{texts:?}");
    assert!(!texts[0].contains("already named"), "{}", texts[0]);
    // A lookalike with a Cyrillic letter is refused, and so is its label.
    let (status, _) = ask(
        &driver,
        &serde_json::json!({ "name": "revoked-\u{430}gent", "profile": "agent" }),
    );
    assert_eq!(status, 400);
    let (status, _) = ask(
        &driver,
        &serde_json::json!({ "name": "fresh", "profile": "agent", "host": "l\u{430}ptop" }),
    );
    assert_eq!(status, 400);
}

#[test]
fn approval_rechecks_the_configuration_of_the_moment() {
    let fixture = fixture();
    let driver = driver(&fixture.listener);
    let cookie = web_session(&driver);
    let approve = |code: &str| {
        web_call(
            &driver,
            &cookie,
            "POST",
            "pair/approve",
            &serde_json::json!({ "code": code }).to_string(),
        )
    };

    // The profile leaves the device's list while the request waits.
    let (_, first) = issued(&driver, "sprite-d");
    fixture.settings.lock().unwrap().as_mut().unwrap().profiles = vec!["reader".into()];
    let (status, body) = approve(&first);
    assert_eq!(status, 400, "{body}");

    // Pairing is switched off while the request waits.
    fixture.settings.lock().unwrap().as_mut().unwrap().profiles = vec!["agent".into()];
    let (_, second) = issued(&driver, "sprite-e");
    fixture.settings.lock().unwrap().as_mut().unwrap().enabled = false;
    let (status, body) = approve(&second);
    assert_eq!(status, 409, "{body}");
    let (status, body) = ask(
        &driver,
        &serde_json::json!({ "name": "sprite-f", "profile": "agent" }),
    );
    assert_eq!(
        (status, body["error"].as_str()),
        (404, Some("pairing_unavailable"))
    );

    // The name is taken by a role while the request waits.
    fixture.settings.lock().unwrap().as_mut().unwrap().enabled = true;
    let (_, third) = issued(&driver, "sprite-g");
    let config = fixture.temporary.path().join("vault/.vulcan/config.toml");
    std::fs::write(&config, VAULT.replace("grant:old-agent", "grant:sprite-g")).unwrap();
    let (status, body) = approve(&third);
    assert_eq!(status, 400, "{body}");
}

#[test]
fn only_signed_in_operators_decide_and_wrong_codes_lock_the_form() {
    let fixture = fixture();
    let driver = driver(&fixture.listener);
    let (_, user_code) = issued(&driver, "sprite-h");
    let body = serde_json::json!({ "code": user_code }).to_string();
    assert_eq!(
        web_call(&driver, "nobody", "POST", "pair/claim", &body).0,
        401
    );
    let cookie = web_session(&driver);
    let wrong = serde_json::json!({ "code": "AAAA-AAAA" }).to_string();
    for _ in 0..crate::hub_pairing::pending::MAX_WRONG_CODES {
        let (status, body) = web_call(&driver, &cookie, "POST", "pair/claim", &wrong);
        assert_eq!(
            (status, body["error"]["message"].as_str()),
            (404, Some("no such request"))
        );
    }
    let (status, _) = web_call(&driver, &cookie, "POST", "pair/claim", &body);
    assert_eq!(status, 429);
    // A foreign page cannot decide for the operator.
    let request = McpHttpRequest {
        peer: None,
        cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
        method: "POST".into(),
        path: "/mcp/hub/api/pair/claim".into(),
        query: String::new(),
        headers: BTreeMap::from([
            ("cookie".into(), format!("vulcan_web_session={cookie}")),
            ("content-type".into(), "application/json".into()),
            ("origin".into(), "https://evil.example.test".into()),
        ]),
        body: body.into_bytes(),
    };
    let response = crate::hub_web::handle_hub_web(&driver, &request, "/api/pair/claim");
    assert_eq!(response.status, 403);
}

#[test]
fn limits_count_the_forwarded_address_only_from_a_trusted_proxy() {
    let mut fixture = fixture();
    let body =
        |index: usize| serde_json::json!({ "name": format!("x-{index}"), "profile": "nope" });
    {
        // Without a trusted proxy, everyone behind it is one address.
        let driver = driver(&fixture.listener);
        for index in 0..crate::hub_pairing::pending::MAX_REQUESTS_PER_ADDRESS {
            let forwarded = format!("203.0.113.{index}");
            let (status, _) = call(
                &driver,
                &pair_request("", &body(index), Some("127.0.0.1"), Some(&forwarded)),
            );
            assert_eq!(status, 400);
        }
        let (status, _) = call(
            &driver,
            &pair_request("", &body(99), Some("127.0.0.1"), Some("203.0.113.200")),
        );
        assert_eq!(status, 429);
    }
    fixture.listener.trusted_proxies = vec!["127.0.0.2".parse().unwrap()];
    let driver = driver(&fixture.listener);
    for index in 0..20 {
        let forwarded = format!("203.0.113.{index}");
        let (status, _) = call(
            &driver,
            &pair_request("", &body(index), Some("127.0.0.2"), Some(&forwarded)),
        );
        assert_eq!(status, 400, "request {index}");
    }
    // At most five wait at once on the remote.
    for index in 0..crate::hub_pairing::pending::MAX_PENDING {
        let request = pair_request(
            "",
            &serde_json::json!({ "name": format!("wait-{index}"), "profile": "agent" }),
            Some("127.0.0.2"),
            Some(&format!("198.51.100.{index}")),
        );
        assert_eq!(call(&driver, &request).0, 200);
    }
    let request = pair_request(
        "",
        &serde_json::json!({ "name": "wait-more", "profile": "agent" }),
        Some("127.0.0.2"),
        Some("198.51.100.99"),
    );
    assert_eq!(call(&driver, &request).0, 429);
    // None of it wrote anything durable.
    assert!(fixture.log.0.lock().unwrap().is_empty());
}

#[test]
fn a_foreign_origin_or_a_form_cannot_start_a_request() {
    let fixture = fixture();
    let driver = driver(&fixture.listener);
    let mut request = pair_request(
        "",
        &serde_json::json!({ "name": "sprite-i", "profile": "agent" }),
        Some("198.51.100.7"),
        None,
    );
    request
        .headers
        .insert("origin".into(), "https://evil.example.test".into());
    assert_eq!(call(&driver, &request).0, 400);
    request.headers.remove("origin");
    request.headers.insert(
        "content-type".into(),
        "application/x-www-form-urlencoded".into(),
    );
    assert_eq!(call(&driver, &request).0, 400);
}

#[test]
fn refusals_to_strangers_say_nothing_about_the_configuration() {
    let fixture = fixture();
    let driver = driver(&fixture.listener);
    let text = |body: &Value| {
        body["error_description"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    // A profile pairing does not hand out, a wrong vault and too long a
    // lifetime read alike and name no profile.
    let (_, wrong_profile) = ask(
        &driver,
        &serde_json::json!({ "name": "s1", "profile": "loud" }),
    );
    let (_, wrong_vault) = ask(
        &driver,
        &serde_json::json!({ "name": "s1", "profile": "agent", "vault": "other" }),
    );
    fixture
        .settings
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .max_expiry = Some("30d".into());
    let (_, too_long) = ask(
        &driver,
        &serde_json::json!({ "name": "s1", "profile": "agent", "expires": "90d" }),
    );
    assert_eq!(text(&wrong_profile), text(&wrong_vault));
    assert_eq!(text(&wrong_profile), text(&too_long));
    assert!(!text(&wrong_profile).contains("reader"), "{wrong_profile}");
    // Off: a right and a wrong vault answer alike.
    fixture.settings.lock().unwrap().as_mut().unwrap().enabled = false;
    let (status, off_right) = ask(
        &driver,
        &serde_json::json!({ "name": "s1", "profile": "agent", "vault": "personal" }),
    );
    let (_, off_wrong) = ask(
        &driver,
        &serde_json::json!({ "name": "s1", "profile": "agent", "vault": "other" }),
    );
    assert_eq!(status, 404);
    assert_eq!(off_right, off_wrong);
    // No one to approve reads as off, not as a missing operator.
    fixture.settings.lock().unwrap().as_mut().unwrap().enabled = true;
    std::fs::write(
        fixture.temporary.path().join("vault/.vulcan/config.toml"),
        VAULT.replace("operator = [\"human:eric\"]", "operator = []"),
    )
    .unwrap();
    let (status, nobody) = ask(
        &driver,
        &serde_json::json!({ "name": "s1", "profile": "agent" }),
    );
    assert_eq!(status, 404);
    assert_eq!(nobody, off_right);
    assert!(!text(&nobody).contains("operator"));
}

#[test]
fn a_request_through_an_untrusted_proxy_shows_no_address() {
    let fixture = fixture();
    let driver = driver(&fixture.listener);
    let cookie = web_session(&driver);
    let (status, body) = call(
        &driver,
        &pair_request(
            "",
            &serde_json::json!({ "name": "proxied", "profile": "agent" }),
            Some("10.0.0.9"),
            Some("203.0.113.5"),
        ),
    );
    assert_eq!(status, 200, "{body}");
    let code = body["user_code"].as_str().unwrap();
    let (_, claimed) = web_call(
        &driver,
        &cookie,
        "POST",
        "pair/claim",
        &serde_json::json!({ "code": code }).to_string(),
    );
    assert!(claimed["request"]["source"].is_null(), "{claimed}");
    assert_eq!(claimed["request"]["behind_proxy"], true);
    // Two waiting requests per address: the proxy's clients share them.
    let second = pair_request(
        "",
        &serde_json::json!({ "name": "proxied-2", "profile": "agent" }),
        Some("10.0.0.9"),
        Some("203.0.113.6"),
    );
    assert_eq!(call(&driver, &second).0, 200);
    let third = pair_request(
        "",
        &serde_json::json!({ "name": "proxied-3", "profile": "agent" }),
        Some("10.0.0.9"),
        Some("203.0.113.7"),
    );
    assert_eq!(call(&driver, &third).0, 429);
}

#[test]
fn redemption_refuses_a_profile_widened_or_an_approver_demoted_since_approval() {
    let fixture = fixture();
    let driver = driver(&fixture.listener);
    let cookie = web_session(&driver);
    let approve = |code: &str| {
        web_call(
            &driver,
            &cookie,
            "POST",
            "pair/approve",
            &serde_json::json!({ "code": code, "profile": "reader" }).to_string(),
        )
    };
    let config = fixture.temporary.path().join("vault/.vulcan/config.toml");

    let (device_code, user_code) = issued(&driver, "widened");
    assert_eq!(approve(&user_code).0, 200);
    // A commit widens `reader` before the agent polls.
    std::fs::write(
        &config,
        VAULT.replace(
            "[permissions.profiles.reader]\nread = \"all\"\n",
            "[permissions.profiles.reader]\nread = \"all\"\nwrite = \"all\"\n",
        ),
    )
    .unwrap();
    let (_, body) = poll(&driver, &device_code);
    assert_eq!(body["error"], "access_denied", "{body}");
    assert!(body["error_description"]
        .as_str()
        .unwrap()
        .contains("allows more"));

    std::fs::write(&config, VAULT).unwrap();
    let (device_code, user_code) = issued(&driver, "demoted");
    assert_eq!(approve(&user_code).0, 200);
    std::fs::write(
        &config,
        VAULT.replace("operator = [\"human:eric\"]", "operator = [\"human:ana\"]"),
    )
    .unwrap();
    let (_, body) = poll(&driver, &device_code);
    assert_eq!(body["error"], "access_denied", "{body}");

    // Both failures after approval are in the request log.
    let methods = fixture
        .log
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|record| record.method.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        methods,
        [
            "pair.approved",
            "pair.failed",
            "pair.approved",
            "pair.failed"
        ]
    );
    // Neither grant exists.
    let named = fixture.listener.named_runtime.as_ref().unwrap();
    assert!(named
        .authorization_store
        .list_grants(None)
        .unwrap()
        .is_empty());
}

#[test]
fn a_large_body_is_refused() {
    let fixture = fixture();
    let driver = driver(&fixture.listener);
    let padding = "x".repeat(5_000);
    let (status, _) = ask(
        &driver,
        &serde_json::json!({ "name": "big", "profile": "agent", "host": padding }),
    );
    assert_eq!(status, 400);
}
