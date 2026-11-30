//! Conformance against a real DAV server, run by `scripts/dav-conformance.sh`
//! (and CI) with `VULCAN_TEST_DAV_URL`, `VULCAN_TEST_DAV_USER`, and
//! `VULCAN_TEST_DAV_PASSWORD` set; ignored otherwise. The account starts
//! empty: the test creates its own calendar and address book.

use reqwest::blocking::Client;

use super::*;
use vulcan_core::config::{IntegrationRouteAuthorityConfig, IntegrationRouteDirectionConfig};

struct Server {
    base: Url,
    user: String,
    password: String,
    client: Client,
}

impl Server {
    fn from_env() -> Option<Self> {
        Some(Self {
            base: Url::parse(&std::env::var("VULCAN_TEST_DAV_URL").ok()?).ok()?,
            user: std::env::var("VULCAN_TEST_DAV_USER").ok()?,
            password: std::env::var("VULCAN_TEST_DAV_PASSWORD").ok()?,
            client: Client::new(),
        })
    }

    fn send(&self, method: &str, path: &str, body: Option<&str>, content_type: &str) -> u16 {
        let mut request = self
            .client
            .request(
                Method::from_bytes(method.as_bytes()).unwrap(),
                self.base.join(path).unwrap(),
            )
            .basic_auth(&self.user, Some(&self.password));
        if let Some(body) = body {
            request = request
                .header(CONTENT_TYPE, content_type)
                .body(body.to_string());
        }
        request.send().unwrap().status().as_u16()
    }

    fn put(&self, path: &str, body: &str, content_type: &str) {
        let status = self.send("PUT", path, Some(body), content_type);
        assert!((200..300).contains(&status), "PUT {path}: {status}");
    }

    fn delete(&self, path: &str) {
        let status = self.send("DELETE", path, None, "text/plain");
        assert!((200..300).contains(&status), "DELETE {path}: {status}");
    }

    fn profile(&self) -> IntegrationProfileConfig {
        IntegrationProfileConfig {
            url: Some(self.base.to_string()),
            username: Some(self.user.clone()),
            password_env: Some("VULCAN_TEST_DAV_PASSWORD".into()),
            max_retries: Some(0),
            ..IntegrationProfileConfig::default()
        }
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn route(connector: IntegrationConnectorConfig) -> IntegrationRouteConfig {
    IntegrationRouteConfig {
        connector,
        profile: "live".into(),
        direction: IntegrationRouteDirectionConfig::Pull,
        authority: IntegrationRouteAuthorityConfig::Remote,
        ..IntegrationRouteConfig::default()
    }
}

fn event(uid: &str, summary: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Vulcan//Conformance//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261130T120000Z\r\nDTSTART:20261201T090000Z\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[test]
#[ignore = "needs a DAV server; run scripts/dav-conformance.sh"]
fn caldav_and_carddav_against_a_live_server() {
    let Some(server) = Server::from_env() else {
        panic!("set VULCAN_TEST_DAV_URL, VULCAN_TEST_DAV_USER and VULCAN_TEST_DAV_PASSWORD");
    };
    let home = format!("/{}/", server.user);
    let calendar = format!("{home}vulcan-calendar/");
    let book = format!("{home}vulcan-contacts/");
    // A fresh account: create the user's home, one calendar, one address book.
    server.send("PROPFIND", &home, None, "text/plain");
    let status = server.send(
        "MKCALENDAR",
        &calendar,
        Some(r#"<?xml version="1.0"?><c:mkcalendar xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:set><d:prop><d:displayname>Vulcan</d:displayname></d:prop></d:set></c:mkcalendar>"#),
        "application/xml",
    );
    assert!(matches!(status, 201 | 405), "MKCALENDAR: {status}");
    let status = server.send(
        "MKCOL",
        &book,
        Some(r#"<?xml version="1.0"?><d:mkcol xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav"><d:set><d:prop><d:resourcetype><d:collection/><card:addressbook/></d:resourcetype><d:displayname>Vulcan</d:displayname></d:prop></d:set></d:mkcol>"#),
        "application/xml",
    );
    assert!(matches!(status, 201 | 405), "MKCOL: {status}");
    server.put(
        &format!("{calendar}a.ics"),
        &event("a", "Alpha"),
        "text/calendar",
    );
    server.put(
        &format!("{calendar}b.ics"),
        &event("b", "Beta"),
        "text/calendar",
    );
    server.put(
        &format!("{book}kim.vcf"),
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:kim\r\nFN:Kim\r\nN:;Kim;;;\r\nEND:VCARD\r\n",
        "text/vcard",
    );

    let dir = tempfile::tempdir().unwrap();
    let profile = server.profile();

    // Discovery from the server root finds the only calendar.
    let mut replica = Replica::open(&dir.path().join("calendar.sqlite")).unwrap();
    let calendar_route = route(IntegrationConnectorConfig::Caldav);
    let first = refresh(&mut replica, &calendar_route, &profile, &env, 1_000).unwrap();
    assert_eq!(first.events, 2, "{first:?}");
    assert!(replica
        .meta(meta::COLLECTION)
        .unwrap()
        .unwrap()
        .ends_with("/vulcan-calendar/"));

    // Sync tokens carry an edit and a deletion.
    let second = refresh(&mut replica, &calendar_route, &profile, &env, 2_000).unwrap();
    assert_eq!(second.outcome, RefreshOutcome::NotModified);
    assert!(replica.meta(meta::SYNC_TOKEN).unwrap().is_some());
    server.put(
        &format!("{calendar}a.ics"),
        &event("a", "Alpha moved"),
        "text/calendar",
    );
    server.delete(&format!("{calendar}b.ics"));
    let third = refresh(&mut replica, &calendar_route, &profile, &env, 3_000).unwrap();
    assert_eq!(third.outcome, RefreshOutcome::Updated);
    assert_eq!(third.events, 1);
    let body = String::from_utf8(replica.resources().unwrap().remove(0).body).unwrap();
    assert!(body.contains("Alpha moved"), "{body}");

    // A rejected token resyncs from scratch.
    replica
        .set_meta(meta::SYNC_TOKEN, Some("http://radicale.org/ns/sync/bogus"))
        .unwrap();
    let resync = refresh(&mut replica, &calendar_route, &profile, &env, 4_000).unwrap();
    assert_eq!(resync.events, 1);

    // The address book, pinned to its vCard version.
    let mut contacts = Replica::open(&dir.path().join("contacts.sqlite")).unwrap();
    let contacts_route = route(IntegrationConnectorConfig::Carddav);
    let report = refresh(&mut contacts, &contacts_route, &profile, &env, 1_000).unwrap();
    assert_eq!(report.contacts, 1);
    assert_eq!(
        contacts.meta(meta::VCARD_VERSION).unwrap().as_deref(),
        Some("3.0")
    );
}
