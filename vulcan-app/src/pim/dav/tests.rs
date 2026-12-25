use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use vulcan_core::config::{IntegrationRouteAuthorityConfig, IntegrationRouteDirectionConfig};

use super::*;

/// A request the mock server received.
#[derive(Debug, Clone)]
struct Req {
    method: String,
    path: String,
    headers: String,
    body: String,
}

type Handler = Box<dyn FnMut(&Req) -> (u16, String, String) + Send>;

/// Serves requests with `handler` (status, extra headers, body) until the
/// test ends, recording each request.
fn server(mut handler: Handler) -> (String, Arc<Mutex<Vec<Req>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&log);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut data = Vec::new();
            let mut chunk = [0_u8; 8192];
            let header_end = loop {
                if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
                    break end + 4;
                }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break data.len(),
                    Ok(read) => data.extend_from_slice(&chunk[..read]),
                }
            };
            let head = String::from_utf8_lossy(&data[..header_end]).to_string();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            while data.len() < header_end + length {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => data.extend_from_slice(&chunk[..read]),
                }
            }
            let mut words = head.split_whitespace();
            let request = Req {
                method: words.next().unwrap_or_default().to_string(),
                path: words.next().unwrap_or_default().to_string(),
                headers: head.clone(),
                body: String::from_utf8_lossy(&data[header_end..]).to_string(),
            };
            captured.lock().unwrap().push(request.clone());
            let (status, headers, body) = handler(&request);
            let response = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/xml\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (format!("http://{address}"), log)
}

fn multistatus(responses: &str, token: Option<&str>) -> String {
    let token = token.map_or_else(String::new, |token| {
        format!("<d:sync-token>{token}</d:sync-token>")
    });
    format!(
        r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:card="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">{responses}{token}</d:multistatus>"#
    )
}

fn ok_props(href: &str, props: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    )
}

fn gone(href: &str) -> String {
    format!("<d:response><d:href>{href}</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>")
}

fn event(uid: &str, day: u32) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:202612{day:02}T090000Z\r\nSUMMARY:{uid}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// The calendar items a mock serves: href -> (etag, body).
type Items = Arc<Mutex<BTreeMap<String, (String, String)>>>;

fn multiget_reply(items: &Items, request: &Req, data: &str) -> String {
    let items = items.lock().unwrap();
    let mut out = String::new();
    for href in request.body.split("<d:href>").skip(1) {
        let href = href.split("</d:href>").next().unwrap();
        match items.get(href) {
            Some((etag, body)) => out.push_str(&ok_props(
                href,
                &format!(
                    "<d:getetag>{etag}</d:getetag><{data}>{}</{data}>",
                    escape(body)
                ),
            )),
            None => out.push_str(&gone(href)),
        }
    }
    multistatus(&out, None)
}

fn listing_reply(items: &Items, collection: &str, ctag: &str) -> String {
    let items = items.lock().unwrap();
    let mut out = ok_props(
        collection,
        &format!("<d:resourcetype><d:collection/><c:calendar/></d:resourcetype><cs:getctag>{ctag}</cs:getctag>"),
    );
    for (href, (etag, _)) in items.iter() {
        out.push_str(&ok_props(
            href,
            &format!("<d:getetag>{etag}</d:getetag><d:resourcetype/>"),
        ));
    }
    multistatus(&out, None)
}

fn route(connector: IntegrationConnectorConfig) -> IntegrationRouteConfig {
    IntegrationRouteConfig {
        connector,
        profile: "dav".into(),
        direction: IntegrationRouteDirectionConfig::Pull,
        authority: IntegrationRouteAuthorityConfig::Remote,
        ..IntegrationRouteConfig::default()
    }
}

fn profile(url: String) -> IntegrationProfileConfig {
    IntegrationProfileConfig {
        url: Some(url),
        username: Some("me".into()),
        password_env: Some("DAV_PASSWORD".into()),
        max_retries: Some(0),
        ..IntegrationProfileConfig::default()
    }
}

fn env(name: &str) -> Option<String> {
    (name == "DAV_PASSWORD").then(|| "secret".to_string())
}

fn open_replica(dir: &tempfile::TempDir) -> Replica {
    Replica::open(&dir.path().join("dav.sqlite")).unwrap()
}

#[test]
#[allow(clippy::too_many_lines)] // One scripted server for the whole protocol walk.
fn discovers_through_well_known_and_syncs_incrementally() {
    let items: Items = Arc::new(Mutex::new(BTreeMap::from([
        (
            "/cal/me/work/a.ics".to_string(),
            ("\"a1\"".to_string(), event("a", 1)),
        ),
        (
            "/cal/me/work/b.ics".to_string(),
            ("\"b1\"".to_string(), event("b", 2)),
        ),
    ])));
    let state = Arc::clone(&items);
    let round = Arc::new(Mutex::new(0));
    let rounds = Arc::clone(&round);
    let (base, log) = server(Box::new(move |request: &Req| {
        match (request.method.as_str(), request.path.as_str()) {
            ("PROPFIND", "/") => (404, String::new(), String::new()),
            ("PROPFIND", "/.well-known/caldav") => {
                (301, "Location: /principals/me/\r\n".into(), String::new())
            }
            ("PROPFIND", "/principals/me/") => (
                207,
                String::new(),
                multistatus(
                    &ok_props(
                        "/principals/me/",
                        "<d:resourcetype><d:principal/></d:resourcetype><c:calendar-home-set><d:href>/cal/me/</d:href></c:calendar-home-set>",
                    ),
                    None,
                ),
            ),
            ("PROPFIND", "/cal/me/") => (
                207,
                String::new(),
                multistatus(
                    &(ok_props("/cal/me/", "<d:resourcetype><d:collection/></d:resourcetype>")
                        + &ok_props(
                            "/cal/me/work/",
                            "<d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Work</d:displayname>",
                        )),
                    None,
                ),
            ),
            ("PROPFIND", "/cal/me/work/") => (207, String::new(), listing_reply(&state, "/cal/me/work/", "c1")),
            ("REPORT", "/cal/me/work/") if request.body.contains("sync-collection") => {
                let mut round = rounds.lock().unwrap();
                *round += 1;
                if request.body.contains("<d:sync-token>t1</d:sync-token>") {
                    let mut items = state.lock().unwrap();
                    items.remove("/cal/me/work/b.ics");
                    items.insert("/cal/me/work/a.ics".into(), ("\"a2\"".into(), event("a", 3)));
                    (
                        207,
                        String::new(),
                        multistatus(
                            &(ok_props("/cal/me/work/a.ics", "<d:getetag>\"a2\"</d:getetag>")
                                + &gone("/cal/me/work/b.ics")),
                            Some("t2"),
                        ),
                    )
                } else {
                    let items = state.lock().unwrap();
                    let body: String = items
                        .iter()
                        .map(|(href, (etag, _))| ok_props(href, &format!("<d:getetag>{etag}</d:getetag>")))
                        .collect();
                    (207, String::new(), multistatus(&body, Some("t1")))
                }
            }
            ("REPORT", "/cal/me/work/") => (207, String::new(), multiget_reply(&state, request, "c:calendar-data")),
            _ => (500, String::new(), String::new()),
        }
    }));
    let dir = tempfile::tempdir().unwrap();
    let mut replica = open_replica(&dir);
    let route = route(IntegrationConnectorConfig::Caldav);
    let profile = profile(format!("{base}/"));

    // First refresh: reconcile is due, so the listing runs, then sync tokens.
    let first = refresh(&mut replica, &route, &profile, &env, 1_000).unwrap();
    assert_eq!(first.outcome, RefreshOutcome::Updated);
    assert_eq!(first.events, 2);
    assert_eq!(
        replica.meta(meta::COLLECTION).unwrap().as_deref(),
        Some(format!("{base}/cal/me/work/").as_str())
    );

    // Second refresh: sync-collection from scratch (no token from the listing).
    let second = refresh(&mut replica, &route, &profile, &env, 2_000).unwrap();
    assert_eq!(second.events, 2);
    assert_eq!(
        replica.meta(meta::SYNC_TOKEN).unwrap().as_deref(),
        Some("t1")
    );
    // Third: incremental changes and a deletion.
    let third = refresh(&mut replica, &route, &profile, &env, 3_000).unwrap();
    assert_eq!(third.outcome, RefreshOutcome::Updated);
    assert_eq!(third.events, 1);
    let stored = replica.resources().unwrap();
    assert_eq!(stored.len(), 1);
    assert!(String::from_utf8_lossy(&stored[0].body).contains("20261203T090000Z"));
    assert_eq!(*round.lock().unwrap(), 2);

    let log = log.lock().unwrap();
    assert!(log.iter().all(|request| request
        .headers
        .to_ascii_lowercase()
        .contains("authorization: basic")));
    // The redirect was followed with PROPFIND, not turned into GET.
    assert!(log
        .iter()
        .any(|request| request.method == "PROPFIND" && request.path == "/principals/me/"));
}

#[test]
fn invalid_tokens_resync_and_truncated_results_are_paged() {
    let items: Items = Arc::new(Mutex::new(BTreeMap::from([
        ("/c/a.ics".to_string(), ("\"a\"".to_string(), event("a", 1))),
        ("/c/b.ics".to_string(), ("\"b\"".to_string(), event("b", 2))),
    ])));
    let state = Arc::clone(&items);
    let (base, log) = server(Box::new(move |request: &Req| {
        if request.method == "PROPFIND" {
            return (207, String::new(), listing_reply(&state, "/c/", "x"));
        }
        if !request.body.contains("sync-collection") {
            return (
                207,
                String::new(),
                multiget_reply(&state, request, "c:calendar-data"),
            );
        }
        if request.body.contains(">stale<") {
            return (
                403,
                String::new(),
                r#"<d:error xmlns:d="DAV:"><d:valid-sync-token/></d:error>"#.to_string(),
            );
        }
        if request.body.contains(">page1<") {
            return (
                207,
                String::new(),
                multistatus(
                    &ok_props("/c/b.ics", "<d:getetag>\"b\"</d:getetag>"),
                    Some("done"),
                ),
            );
        }
        // From scratch: one item, then a 507 for the collection itself.
        (
            207,
            String::new(),
            multistatus(
                &(ok_props("/c/a.ics", "<d:getetag>\"a\"</d:getetag>")
                    + "<d:response><d:href>/c/</d:href><d:status>HTTP/1.1 507 Insufficient Storage</d:status></d:response>"),
                Some("page1"),
            ),
        )
    }));
    let dir = tempfile::tempdir().unwrap();
    let mut replica = open_replica(&dir);
    let route = route(IntegrationConnectorConfig::Caldav);
    let profile = profile(format!("{base}/c/"));
    refresh(&mut replica, &route, &profile, &env, 1_000).unwrap();
    assert!(replica.is_baseline(), "a first load rebuilds the replica");
    replica
        .apply_changes(
            &[],
            &["/c/a.ics".to_string(), "/c/b.ics".to_string()],
            &[(meta::SYNC_TOKEN, Some("stale"))],
        )
        .unwrap();
    drop(replica);
    let mut replica = open_replica(&dir);
    assert!(!replica.is_baseline());

    let report = refresh(&mut replica, &route, &profile, &env, 2_000).unwrap();
    assert_eq!(report.events, 2);
    assert!(replica.is_baseline(), "a full resync is a baseline");
    assert_eq!(
        replica.meta(meta::SYNC_TOKEN).unwrap().as_deref(),
        Some("done")
    );
    let syncs = log
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.body.contains("sync-collection"))
        .count();
    assert_eq!(syncs, 3, "stale token, from scratch, second page");
}

#[test]
fn servers_without_sync_collection_use_ctag_and_listing_and_reconcile_deletions() {
    let items: Items = Arc::new(Mutex::new(BTreeMap::from([(
        "/c/a.ics".to_string(),
        ("\"a\"".to_string(), event("a", 1)),
    )])));
    let state = Arc::clone(&items);
    let (base, _) = server(Box::new(move |request: &Req| {
        if request.method == "PROPFIND" {
            return (207, String::new(), listing_reply(&state, "/c/", "ctag-1"));
        }
        if request.body.contains("sync-collection") {
            return (501, String::new(), String::new());
        }
        (
            207,
            String::new(),
            multiget_reply(&state, request, "c:calendar-data"),
        )
    }));
    let dir = tempfile::tempdir().unwrap();
    let mut replica = open_replica(&dir);
    let route = route(IntegrationConnectorConfig::Caldav);
    let profile = profile(format!("{base}/c/"));
    assert_eq!(
        refresh(&mut replica, &route, &profile, &env, 1_000)
            .unwrap()
            .outcome,
        RefreshOutcome::Updated
    );
    // Same CTag: nothing to do.
    assert_eq!(
        refresh(&mut replica, &route, &profile, &env, 2_000)
            .unwrap()
            .outcome,
        RefreshOutcome::NotModified
    );
    // The item vanishes without the CTag changing (a server bug): only the
    // periodic reconcile notices.
    items.lock().unwrap().clear();
    let report = refresh(&mut replica, &route, &profile, &env, 3_000).unwrap();
    assert_eq!(report.events, 1);
    let report = refresh(
        &mut replica,
        &route,
        &profile,
        &env,
        1_000 + RECONCILE_SECONDS,
    )
    .unwrap();
    assert_eq!(report.events, 0);
    assert_eq!(report.outcome, RefreshOutcome::Updated);
}

#[test]
fn address_books_pin_their_vcard_version() {
    let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:kim\r\nFN:Kim\r\nEND:VCARD\r\n";
    let items: Items = Arc::new(Mutex::new(BTreeMap::from([(
        "/ab/kim.vcf".to_string(),
        ("\"k1\"".to_string(), card.to_string()),
    )])));
    let state = Arc::clone(&items);
    let (base, log) = server(Box::new(move |request: &Req| {
        if request.method == "PROPFIND" {
            let reply =
                listing_reply(&state, "/ab/", "c").replace("<c:calendar/>", "<card:addressbook/>");
            return (207, String::new(), reply);
        }
        if request.body.contains("sync-collection") {
            return (501, String::new(), String::new());
        }
        (
            207,
            String::new(),
            multiget_reply(&state, request, "card:address-data"),
        )
    }));
    let dir = tempfile::tempdir().unwrap();
    let mut replica = open_replica(&dir);
    let route = route(IntegrationConnectorConfig::Carddav);
    let profile = profile(format!("{base}/ab/"));
    let report = refresh(&mut replica, &route, &profile, &env, 1_000).unwrap();
    assert_eq!(report.contacts, 1);
    assert_eq!(
        replica.meta(meta::VCARD_VERSION).unwrap().as_deref(),
        Some("4.0")
    );

    items.lock().unwrap().insert(
        "/ab/kim.vcf".into(),
        ("\"k2\"".into(), card.replace("Kim", "Kim B")),
    );
    refresh(
        &mut replica,
        &route,
        &profile,
        &env,
        1_000 + RECONCILE_SECONDS,
    )
    .unwrap();
    let multigets: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.body.contains("addressbook-multiget"))
        .map(|request| request.body.clone())
        .collect();
    assert!(
        multigets[0].contains("<c:address-data/>"),
        "{}",
        multigets[0]
    );
    assert!(
        multigets[1].contains(r#"version="4.0""#),
        "{}",
        multigets[1]
    );
}

#[test]
fn ambiguous_accounts_and_foreign_redirects_are_refused() {
    let (base, _) = server(Box::new(|request: &Req| {
        match request.path.as_str() {
        "/" => (
            207,
            String::new(),
            multistatus(
                &ok_props(
                    "/",
                    "<d:resourcetype><d:collection/></d:resourcetype><c:calendar-home-set><d:href>/cal/</d:href></c:calendar-home-set>",
                ),
                None,
            ),
        ),
        "/cal/" => (
            207,
            String::new(),
            multistatus(
                &(ok_props("/cal/work/", "<d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Work</d:displayname>")
                    + &ok_props("/cal/home/", "<d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Home</d:displayname>")),
                None,
            ),
        ),
        _ => (500, String::new(), String::new()),
    }
    }));
    let dir = tempfile::tempdir().unwrap();
    let route = route(IntegrationConnectorConfig::Caldav);
    let error = refresh(
        &mut open_replica(&dir),
        &route,
        &profile(format!("{base}/")),
        &env,
        1,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("2 calendar collections"), "{error}");
    assert!(
        error.contains("Work (/cal/work/)") && error.contains("Home (/cal/home/)"),
        "{error}"
    );

    let (elsewhere, _) = server(Box::new(|_: &Req| {
        (
            301,
            "Location: https://evil.example.invalid/steal\r\n".into(),
            String::new(),
        )
    }));
    let error = refresh(
        &mut open_replica(&dir),
        &route,
        &profile(format!("{elsewhere}/c/")),
        &env,
        1,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("another host"), "{error}");
}

#[test]
fn multistatus_parsing_handles_prefixes_and_failed_propstats() {
    let parsed = Multistatus::parse(
        r#"<multistatus xmlns="DAV:"><response><href>/c/a.ics</href><propstat><prop><getetag>"1"</getetag></prop><status>HTTP/1.1 200 OK</status></propstat><propstat><prop><displayname/></prop><status>HTTP/1.1 404 Not Found</status></propstat></response><sync-token>tok</sync-token></multistatus>"#,
    )
    .unwrap();
    assert_eq!(parsed.sync_token.as_deref(), Some("tok"));
    assert_eq!(parsed.responses[0].props["getetag"].text, "\"1\"");
    assert!(!parsed.responses[0].props.contains_key("displayname"));
    assert!(Multistatus::parse("<html/>").is_err());
    assert_eq!(normalize_href("https://h/c/a.ics"), "/c/a.ics");
    assert_eq!(escape("a&b<c>"), "a&amp;b&lt;c&gt;");
}

#[test]
#[allow(clippy::too_many_lines)] // One scripted server for the whole inbox walk.
fn the_task_inbox_completes_server_tasks_with_if_match_after_writing_notes() {
    use crate::pim::inbox::{run_task_inbox, InboxOptions, NoteAction, ServerAction};
    use vulcan_core::pim::replica::replica_path;
    use vulcan_core::VaultPaths;

    let todo = |uid: &str, summary: &str| {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:{uid}\r\nSUMMARY:{summary}\r\nEND:VTODO\r\nEND:VCALENDAR\r\n")
    };
    let items: Items = Arc::new(Mutex::new(BTreeMap::from([(
        "/c/milk.ics".to_string(),
        ("\"m1\"".to_string(), todo("milk", "Milk")),
    )])));
    // The first PUT fails as if the connection dropped after the note was written.
    let fail_next_put = Arc::new(Mutex::new(true));
    let state = Arc::clone(&items);
    let failing = Arc::clone(&fail_next_put);
    let (base, log) = server(Box::new(move |request: &Req| {
        match request.method.as_str() {
            "PROPFIND" => {
                let ctag: String = state
                    .lock()
                    .unwrap()
                    .values()
                    .map(|(etag, _)| etag.clone())
                    .collect();
                (207, String::new(), listing_reply(&state, "/c/", &ctag))
            }
            "REPORT" if request.body.contains("sync-collection") => {
                (501, String::new(), String::new())
            }
            "REPORT" => (
                207,
                String::new(),
                multiget_reply(&state, request, "c:calendar-data"),
            ),
            "PUT" => {
                if std::mem::take(&mut *failing.lock().unwrap()) {
                    return (503, String::new(), String::new());
                }
                let mut items = state.lock().unwrap();
                let Some((etag, _)) = items.get(&request.path).cloned() else {
                    return (404, String::new(), String::new());
                };
                if !request
                    .headers
                    .to_ascii_lowercase()
                    .contains(&format!("if-match: {etag}"))
                {
                    return (412, String::new(), String::new());
                }
                items.insert(
                    request.path.clone(),
                    (format!("{etag}-done"), request.body.clone()),
                );
                (204, String::new(), String::new())
            }
            _ => (405, String::new(), String::new()),
        }
    }));

    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("vault");
    std::fs::create_dir_all(root.join(".vulcan")).unwrap();
    std::fs::write(
        root.join(".vulcan/config.toml"),
        format!(
            r#"
[integrations.profiles.dav]
connector = "caldav"
url = "{base}/c/"
username = "me"
password_env = "DAV_PASSWORD"
max_retries = 0

[integrations.routes.shopping]
connector = "caldav"
profile = "dav"
direction = "pull"
authority = "remote"
owner_device = "vdev1_hub"
task_inbox = {{ folder = "Inbox" }}
"#
        ),
    )
    .unwrap();
    let paths = VaultPaths::new(&root);
    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
    let shared = vulcan_core::load_vault_config(&paths).config;
    let mut config = shared.clone();
    let guard = vulcan_core::ProfilePermissionGuard::new(
        &paths,
        vulcan_core::resolve_permission_profile(&paths, None).unwrap(),
    );
    // The owner check is the route's business; this test is about the server.
    config
        .integrations
        .routes
        .get_mut("shopping")
        .unwrap()
        .owner_device = None;
    let refresh =
        || crate::pim::sources::refresh_source(&paths, &shared, "shopping", &env).unwrap();
    let inbox = || {
        let server =
            crate::pim::inbox::caldav_task_server(&paths, &config, "shopping", &env).unwrap();
        run_task_inbox(
            &paths,
            &config,
            "shopping",
            &guard,
            None,
            server.as_ref(),
            InboxOptions::default(),
        )
        .unwrap()
    };
    let notes = || std::fs::read_dir(root.join("Inbox")).unwrap().count();

    refresh();
    let first = inbox();
    assert_eq!(first.items[0].note_action, NoteAction::Created);
    assert_eq!(first.items[0].server, ServerAction::Failed);
    assert_eq!(notes(), 1);

    // Someone edits the task on a phone before the retry: the stale ETag is refused.
    items.lock().unwrap().insert(
        "/c/milk.ics".to_string(),
        ("\"m2\"".to_string(), todo("milk", "Oat milk")),
    );
    let second = inbox();
    assert_eq!(second.items[0].note_action, NoteAction::Existing);
    assert_eq!(second.items[0].server, ServerAction::Changed);

    // After a refresh the retry completes it, still with one note.
    refresh();
    let third = inbox();
    assert_eq!(third.items[0].server, ServerAction::Completed);
    assert_eq!(notes(), 1);
    let put = log
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|request| request.method == "PUT")
        .cloned()
        .unwrap();
    assert!(put
        .headers
        .to_ascii_lowercase()
        .contains("if-match: \"m2\""));
    assert!(put
        .headers
        .to_ascii_lowercase()
        .contains("content-type: text/calendar"));
    assert!(put.body.contains("SUMMARY:Oat milk"));
    assert!(put.body.contains("STATUS:COMPLETED"));
    assert!(put.body.contains("PERCENT-COMPLETE:100"));
    assert!(items.lock().unwrap()["/c/milk.ics"]
        .1
        .contains("STATUS:COMPLETED"));
    // Deleting the replica never brings the task back in.
    std::fs::remove_file(replica_path(&paths, "shopping")).unwrap();
    refresh();
    assert!(inbox().items.is_empty());
    assert_eq!(notes(), 1);
}
