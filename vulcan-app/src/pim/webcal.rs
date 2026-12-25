//! `webcal` sources: an iCalendar feed fetched with a conditional HTTP GET.
//!
//! Errors never contain the feed URL or credentials: feed URLs often embed a
//! secret token.

use std::io::Read;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::header::{
    HeaderMap, ACCEPT, CONTENT_LENGTH, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED,
};
use reqwest::redirect::Policy;
use reqwest::StatusCode;
use vulcan_core::config::{
    IntegrationConnectorConfig, IntegrationProfileConfig, IntegrationRouteConfig,
};

use super::delta::SourceDelta;
use super::delta::FEED_HREF;
use super::replica::{meta, Replica};
use super::sources::{
    endpoint_digest, normalize_feed_url, resolve_auth, resolve_endpoint, resource,
    validate_calendar_body, Auth, RefreshOutcome, RefreshReport, DEFAULT_MAX_BODY_BYTES,
    DEFAULT_MAX_REDIRECTS, DEFAULT_MAX_RETRIES, DEFAULT_TIMEOUT_SECONDS,
};
use crate::integrations::check_endpoint_url;
use crate::AppError;

#[cfg(not(test))]
const RETRY_BASE: Duration = Duration::from_millis(500);
#[cfg(test)]
const RETRY_BASE: Duration = Duration::from_millis(1);

enum Fetched {
    NotModified,
    Body {
        bytes: Vec<u8>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

pub(super) fn refresh(
    replica: &mut Replica,
    route: &IntegrationRouteConfig,
    profile: &IntegrationProfileConfig,
    env: &dyn Fn(&str) -> Option<String>,
    now: u64,
) -> Result<RefreshReport, AppError> {
    let url = normalize_feed_url(&resolve_endpoint(profile, env)?);
    check_endpoint_url(IntegrationConnectorConfig::Webcal, &url).map_err(AppError::operation)?;
    let auth = resolve_auth(profile, env)?;
    let digest = endpoint_digest(&url, &auth);
    let same_endpoint = replica.meta(meta::ENDPOINT)?.as_deref() == Some(digest.as_str())
        && replica.meta(meta::CONNECTOR)?.as_deref() == Some("webcal");
    if !same_endpoint {
        replica.mark_baseline();
    }
    let (etag, last_modified) = if same_endpoint {
        (
            replica.meta(meta::ETAG)?,
            replica.meta(meta::LAST_MODIFIED)?,
        )
    } else {
        (None, None)
    };
    let max_bytes = route.max_content_bytes.unwrap_or(DEFAULT_MAX_BODY_BYTES);
    let client = client(profile)?;
    let fetched = fetch(
        &client,
        &url,
        &auth,
        etag.as_deref(),
        last_modified.as_deref(),
        max_bytes,
        profile.max_retries.unwrap_or(DEFAULT_MAX_RETRIES),
    )?;
    let now_text = now.to_string();
    match fetched {
        Fetched::NotModified => {
            if etag.is_none() && last_modified.is_none() {
                return Err(AppError::operation(
                    "the server answered 304 Not Modified to an unconditional request",
                ));
            }
            replica.set_meta(meta::REFRESHED, Some(&now_text))?;
            let resources = replica.resources()?;
            let events = resources
                .iter()
                .map(|resource| validate_calendar_body(&resource.body).unwrap_or(0))
                .sum();
            Ok(RefreshReport {
                source: String::new(),
                connector: IntegrationConnectorConfig::Webcal,
                outcome: RefreshOutcome::NotModified,
                resources: resources.len(),
                events,
                contacts: 0,
                bytes: 0,
                refreshed_unix_seconds: now,
                generation: 0,
                delta: SourceDelta::default(),
                fan_out: None,
                task_inbox: None,
            })
        }
        Fetched::Body {
            bytes,
            etag,
            last_modified,
        } => {
            let events = validate_calendar_body(&bytes)?;
            if let Some(limit) = route.max_documents {
                if events > limit {
                    return Err(AppError::operation(format!(
                        "the feed has {events} events, more than `max_documents` ({limit})"
                    )));
                }
            }
            let size = bytes.len();
            replica.replace_all(
                &[resource(FEED_HREF, etag.clone(), bytes)],
                &[
                    (meta::CONNECTOR, Some("webcal")),
                    (meta::ENDPOINT, Some(&digest)),
                    (meta::ETAG, etag.as_deref()),
                    (meta::LAST_MODIFIED, last_modified.as_deref()),
                    (meta::SYNC_TOKEN, None),
                    (meta::CTAG, None),
                    (meta::REFRESHED, Some(&now_text)),
                ],
            )?;
            Ok(RefreshReport {
                source: String::new(),
                connector: IntegrationConnectorConfig::Webcal,
                outcome: RefreshOutcome::Updated,
                resources: 1,
                events,
                contacts: 0,
                bytes: size,
                refreshed_unix_seconds: now,
                generation: 0,
                delta: SourceDelta::default(),
                fan_out: None,
                task_inbox: None,
            })
        }
    }
}

fn client(profile: &IntegrationProfileConfig) -> Result<Client, AppError> {
    let timeout = Duration::from_secs(profile.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS));
    let max_redirects =
        usize::try_from(profile.max_redirects.unwrap_or(DEFAULT_MAX_REDIRECTS)).unwrap_or(0);
    Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(10)))
        .user_agent(concat!("vulcan/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::custom(move |attempt| {
            let downgrade = attempt
                .previous()
                .last()
                .is_some_and(|previous| previous.scheme() == "https")
                && attempt.url().scheme() != "https";
            if downgrade {
                attempt.error("refused a redirect from HTTPS to plain HTTP")
            } else if attempt.previous().len() > max_redirects {
                attempt.error("too many redirects")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|error| AppError::operation(describe(&error)))
}

fn fetch(
    client: &Client,
    url: &str,
    auth: &Auth,
    etag: Option<&str>,
    last_modified: Option<&str>,
    max_bytes: usize,
    max_retries: u32,
) -> Result<Fetched, AppError> {
    let mut attempt = 0;
    loop {
        let mut request = client
            .get(url)
            .header(ACCEPT, "text/calendar, text/plain;q=0.5, */*;q=0.1");
        if let Some(etag) = etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        if let Some(last_modified) = last_modified {
            request = request.header(IF_MODIFIED_SINCE, last_modified);
        }
        request = match auth {
            Auth::None => request,
            Auth::Basic { username, password } => request.basic_auth(username, Some(password)),
            Auth::Bearer(token) => request.bearer_auth(token),
        };
        let retryable = attempt < max_retries;
        match request.send() {
            Err(error) if retryable && (error.is_timeout() || error.is_connect()) => {}
            Err(error) => return Err(transport_error(&error)),
            Ok(response) => {
                let status = response.status();
                if status == StatusCode::NOT_MODIFIED {
                    return Ok(Fetched::NotModified);
                }
                if status.is_success() {
                    return read_body(response, max_bytes);
                }
                let transient = status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
                if !(retryable && transient) {
                    return Err(status_error(status));
                }
            }
        }
        attempt += 1;
        std::thread::sleep(RETRY_BASE * 2_u32.saturating_pow(attempt.min(6)));
    }
}

fn read_body(response: Response, max_bytes: usize) -> Result<Fetched, AppError> {
    let too_large = || {
        crate::remote_error::RemoteErrorKind::TooLarge.error(format!(
            "the feed is larger than `max_content_bytes` ({max_bytes} bytes)"
        ))
    };
    let headers = response.headers().clone();
    let declared = header(&headers, CONTENT_LENGTH).and_then(|value| value.parse::<u64>().ok());
    if declared.is_some_and(|length| length > max_bytes as u64) {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    response
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| AppError::operation("reading the feed failed"))?;
    if bytes.len() > max_bytes {
        return Err(too_large());
    }
    Ok(Fetched::Body {
        bytes,
        etag: header(&headers, ETAG),
        last_modified: header(&headers, LAST_MODIFIED),
    })
}

fn header(headers: &HeaderMap, name: reqwest::header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

/// A refused or failed HTTP status as a categorized error.
pub(super) fn status_error(status: StatusCode) -> AppError {
    crate::remote_error::RemoteErrorKind::from_status(status.as_u16()).error(status_message(status))
}

/// A transport failure as a categorized error, without its URL.
pub(super) fn transport_error(error: &reqwest::Error) -> AppError {
    crate::remote_error::RemoteErrorKind::Transport.error(describe(error))
}

pub(super) fn status_message(status: StatusCode) -> String {
    match status.as_u16() {
        401 | 403 => format!("the server refused access (HTTP {})", status.as_u16()),
        404 | 410 => format!("the resource was not found (HTTP {})", status.as_u16()),
        code => format!("the server answered HTTP {code}"),
    }
}

/// Describes a transport error without its URL.
pub(super) fn describe(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "the request timed out".to_string()
    } else if error.is_redirect() {
        let detail = std::error::Error::source(error)
            .map_or_else(String::new, |source| format!(": {source}"));
        format!("following redirects failed{detail}")
    } else if error.is_connect() {
        "could not connect to the server".to_string()
    } else if error.is_builder() {
        "the request could not be built".to_string()
    } else {
        "the request failed".to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use vulcan_core::config::{
        IntegrationRouteAuthorityConfig, IntegrationRouteDirectionConfig, VaultConfig,
    };
    use vulcan_core::VaultPaths;

    use super::*;
    use crate::pim::replica::replica_path;
    use crate::pim::sources::{list_sources, refresh_source};

    const FEED: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261201T090000Z\r\nSUMMARY:One\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:b\r\nDTSTART:20261202T090000Z\r\nSUMMARY:Two\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    /// Serves one canned response per connection and records each request.
    fn server(responses: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&requests);
        std::thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut request = Vec::new();
                let mut chunk = [0_u8; 4096];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = std::io::Read::read(&mut stream, &mut chunk).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                }
                captured
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&request).to_string());
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (format!("http://{address}"), requests)
    }

    fn ok(body: &str, extra: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/calendar\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn status(code: u16, extra: &str) -> String {
        format!("HTTP/1.1 {code} Status\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n")
    }

    fn setup() -> (tempfile::TempDir, VaultPaths, VaultConfig) {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        let mut config = VaultConfig::default();
        config.integrations.profiles.insert(
            "team".into(),
            IntegrationProfileConfig {
                connector: Some(IntegrationConnectorConfig::Webcal),
                url_env: Some("TEAM_FEED_URL".into()),
                max_retries: Some(1),
                ..IntegrationProfileConfig::default()
            },
        );
        config.integrations.routes.insert(
            "team".into(),
            IntegrationRouteConfig {
                connector: IntegrationConnectorConfig::Webcal,
                profile: "team".into(),
                direction: IntegrationRouteDirectionConfig::Pull,
                authority: IntegrationRouteAuthorityConfig::Remote,
                ..IntegrationRouteConfig::default()
            },
        );
        (dir, paths, config)
    }

    fn env_for(url: String) -> impl Fn(&str) -> Option<String> {
        move |name| (name == "TEAM_FEED_URL").then(|| url.clone())
    }

    #[test]
    fn conditional_refresh_stores_the_feed_and_honours_not_modified() {
        let (base, requests) = server(vec![
            ok(
                FEED,
                "ETag: \"v1\"\r\nLast-Modified: Mon, 30 Nov 2026 10:00:00 GMT\r\n",
            ),
            status(304, ""),
        ]);
        let (_dir, paths, config) = setup();
        let env = env_for(format!("{base}/private-token/team.ics"));

        let first = refresh_source(&paths, &config, "team", &env).unwrap();
        assert_eq!(first.outcome, RefreshOutcome::Updated);
        assert_eq!(first.events, 2);
        assert_eq!(first.bytes, FEED.len());
        let second = refresh_source(&paths, &config, "team", &env).unwrap();
        assert_eq!(second.outcome, RefreshOutcome::NotModified);
        assert_eq!(second.events, 2);

        let requests = requests.lock().unwrap();
        assert!(!requests[0].to_ascii_lowercase().contains("if-none-match"));
        assert!(requests[1].contains("\"v1\""), "{}", requests[1]);
        assert!(requests[1]
            .to_ascii_lowercase()
            .contains("if-modified-since: mon, 30 nov 2026 10:00:00 gmt"));

        let guard = vulcan_core::ProfilePermissionGuard::new(
            &paths,
            vulcan_core::resolve_permission_profile(&paths, None).unwrap(),
        );
        let listed = list_sources(&paths, &config, &guard).unwrap();
        assert_eq!(listed[0].events, 2);
        assert!(listed[0].replicated);
        assert!(listed[0].refreshed_unix_seconds.is_some());
        assert_eq!(listed[0].last_error, None);
        assert!(replica_path(&paths, "team").is_file());
    }

    #[test]
    fn refreshes_report_deltas_and_a_generation() {
        let changed = FEED.replace("Two", "Two moved").replace("UID:a", "UID:c");
        let (base, _requests) = server(vec![
            ok(FEED, "ETag: \"v1\"\r\n"),
            status(304, ""),
            ok(&changed, "ETag: \"v2\"\r\n"),
        ]);
        let (_dir, paths, config) = setup();
        let env = env_for(format!("{base}/team.ics"));
        let key = |uid: &str| crate::pim::ItemKey {
            uid: uid.into(),
            recurrence_id: None,
        };

        // The first load is a baseline: every item is added, none is news.
        let first = refresh_source(&paths, &config, "team", &env).unwrap();
        assert!(first.delta.baseline);
        assert_eq!(first.delta.added, [key("a"), key("b")]);
        assert_eq!(first.generation, 1);

        // Nothing changed: the generation stays.
        let second = refresh_source(&paths, &config, "team", &env).unwrap();
        assert!(second.delta.is_empty());
        assert!(!second.delta.baseline);
        assert_eq!(second.generation, 1);

        let third = refresh_source(&paths, &config, "team", &env).unwrap();
        assert!(!third.delta.baseline);
        assert_eq!(third.delta.added, [key("c")]);
        assert_eq!(third.delta.changed, [key("b")]);
        assert_eq!(third.delta.removed, [key("a")]);
        assert_eq!(third.generation, 2);

        // Only the baseline recorded when it happened, for reminders.
        let replica =
            crate::pim::replica::Replica::open_read_only(&replica_path(&paths, "team")).unwrap();
        let baseline = replica
            .meta(crate::pim::replica::meta::BASELINE)
            .unwrap()
            .expect("the first load is recorded");
        assert!(baseline.parse::<u64>().unwrap() > 1_700_000_000);

        let guard = vulcan_core::ProfilePermissionGuard::new(
            &paths,
            vulcan_core::resolve_permission_profile(&paths, None).unwrap(),
        );
        assert_eq!(
            list_sources(&paths, &config, &guard).unwrap()[0].generation,
            2
        );
    }

    fn open_guard(paths: &VaultPaths) -> vulcan_core::ProfilePermissionGuard {
        vulcan_core::ProfilePermissionGuard::new(
            paths,
            vulcan_core::resolve_permission_profile(paths, None).unwrap(),
        )
    }

    #[test]
    fn reads_refresh_only_sources_older_than_their_max_age() {
        use crate::pim::sources::{refresh_for_read, ReadScope};
        let (base, requests) = server(vec![ok(FEED, ""), ok(FEED, "")]);
        let (_dir, paths, mut config) = setup();
        let env = env_for(format!("{base}/team.ics"));
        let guard = open_guard(&paths);

        // Offline never contacts the server, even for a source never refreshed.
        let offline = refresh_for_read(&paths, &config, &guard, ReadScope::All, &[], true, &env);
        assert!(offline.refreshed.is_empty() && offline.stale.is_empty());
        assert!(requests.lock().unwrap().is_empty());

        // Never refreshed: the read refreshes it first.
        let first = refresh_for_read(&paths, &config, &guard, ReadScope::All, &[], false, &env);
        assert_eq!(first.refreshed.len(), 1);
        assert!(first.refreshed[0].delta.baseline);

        // Within the webcal default of an hour: answered from the replica.
        let fresh = refresh_for_read(&paths, &config, &guard, ReadScope::All, &[], false, &env);
        assert!(fresh.refreshed.is_empty() && fresh.stale.is_empty());
        assert_eq!(requests.lock().unwrap().len(), 1);

        // `max_age_seconds = 0` refreshes on every read.
        config
            .integrations
            .routes
            .get_mut("team")
            .unwrap()
            .max_age_seconds = Some(0);
        let always = refresh_for_read(&paths, &config, &guard, ReadScope::All, &[], false, &env);
        assert_eq!(always.refreshed.len(), 1);
        assert_eq!(requests.lock().unwrap().len(), 2);

        // A read about contacts leaves calendar sources alone.
        let contacts = refresh_for_read(
            &paths,
            &config,
            &guard,
            ReadScope::Contacts,
            &[],
            false,
            &env,
        );
        assert!(contacts.refreshed.is_empty());
        assert_eq!(requests.lock().unwrap().len(), 2);
    }

    #[test]
    fn an_unreachable_source_is_reported_stale_and_not_retried_at_once() {
        use crate::pim::sources::{refresh_for_read, ReadScope};
        let (base, requests) = server(vec![ok(FEED, ""), status(500, ""), status(500, "")]);
        let (_dir, paths, mut config) = setup();
        config
            .integrations
            .routes
            .get_mut("team")
            .unwrap()
            .max_age_seconds = Some(0);
        let env = env_for(format!("{base}/team.ics"));
        let guard = open_guard(&paths);
        refresh_for_read(&paths, &config, &guard, ReadScope::All, &[], false, &env);

        let failed = refresh_for_read(&paths, &config, &guard, ReadScope::All, &[], false, &env);
        assert_eq!(failed.stale.len(), 1);
        assert_eq!(failed.stale[0].source, "team");
        assert!(failed.stale[0].refreshed_unix_seconds.is_some());
        assert!(!failed.stale[0].error.contains("127.0.0.1"));
        let contacted = requests.lock().unwrap().len();

        // The next read inside the backoff answers from the replica without
        // waiting on the server again, and still says why the data is old.
        let again = refresh_for_read(&paths, &config, &guard, ReadScope::All, &[], false, &env);
        assert_eq!(again.stale, failed.stale);
        assert_eq!(requests.lock().unwrap().len(), contacted);
    }

    #[test]
    fn a_changed_endpoint_makes_the_next_delta_a_baseline() {
        let (first_base, _) = server(vec![ok(FEED, "")]);
        let (second_base, _) = server(vec![ok(FEED, "")]);
        let (_dir, paths, config) = setup();
        refresh_source(
            &paths,
            &config,
            "team",
            &env_for(format!("{first_base}/team.ics")),
        )
        .unwrap();
        let moved = refresh_source(
            &paths,
            &config,
            "team",
            &env_for(format!("{second_base}/team.ics")),
        )
        .unwrap();
        assert!(moved.delta.baseline);
        assert!(moved.generation >= 1);
    }

    #[test]
    fn a_bad_response_keeps_the_previous_replica_and_records_a_sanitized_error() {
        let (base, _) = server(vec![
            ok(FEED, ""),
            ok("<html>Please log in</html>", ""),
            status(401, ""),
        ]);
        let (_dir, paths, config) = setup();
        let env = env_for(format!("{base}/private-token/team.ics"));
        refresh_source(&paths, &config, "team", &env).unwrap();

        let error = refresh_source(&paths, &config, "team", &env)
            .unwrap_err()
            .to_string();
        assert!(error.contains("not an iCalendar object"), "{error}");
        let error = refresh_source(&paths, &config, "team", &env)
            .unwrap_err()
            .to_string();
        assert!(error.contains("HTTP 401"), "{error}");
        assert!(!error.contains("private-token"));

        let guard = vulcan_core::ProfilePermissionGuard::new(
            &paths,
            vulcan_core::resolve_permission_profile(&paths, None).unwrap(),
        );
        let listed = list_sources(&paths, &config, &guard).unwrap();
        assert_eq!(listed[0].events, 2);
        let recorded = listed[0].last_error.as_deref().unwrap();
        assert!(recorded.contains("HTTP 401") && !recorded.contains("private-token"));
    }

    #[test]
    fn oversized_feeds_are_refused() {
        let (base, _) = server(vec![ok(FEED, "")]);
        let (_dir, paths, mut config) = setup();
        config
            .integrations
            .routes
            .get_mut("team")
            .unwrap()
            .max_content_bytes = Some(16);
        let error =
            refresh_source(&paths, &config, "team", &env_for(format!("{base}/a.ics"))).unwrap_err();
        assert_eq!(error.code(), Some("remote_too_large"));
        let error = error.to_string();
        assert!(error.contains("max_content_bytes"), "{error}");
    }

    #[test]
    fn transient_failures_are_retried_and_redirect_loops_stop() {
        let (base, requests) = server(vec![status(503, ""), ok(FEED, "")]);
        let (_dir, paths, config) = setup();
        let report =
            refresh_source(&paths, &config, "team", &env_for(format!("{base}/a.ics"))).unwrap();
        assert_eq!(report.events, 2);
        assert_eq!(requests.lock().unwrap().len(), 2);

        let (looping, _) = server(
            (0..4)
                .map(|_| status(302, "Location: /loop.ics\r\n"))
                .collect(),
        );
        let (_dir, paths, mut config) = setup();
        config
            .integrations
            .profiles
            .get_mut("team")
            .unwrap()
            .max_redirects = Some(2);
        let error = refresh_source(
            &paths,
            &config,
            "team",
            &env_for(format!("{looping}/a.ics")),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("redirect"), "{error}");
    }

    #[test]
    fn a_changed_endpoint_drops_the_conditional_headers() {
        let (base, requests) = server(vec![ok(FEED, "ETag: \"v1\"\r\n"), ok(FEED, "")]);
        let (_dir, paths, config) = setup();
        refresh_source(&paths, &config, "team", &env_for(format!("{base}/a.ics"))).unwrap();
        refresh_source(&paths, &config, "team", &env_for(format!("{base}/b.ics"))).unwrap();
        let requests = requests.lock().unwrap();
        assert!(!requests[1].to_ascii_lowercase().contains("if-none-match"));
    }
}
