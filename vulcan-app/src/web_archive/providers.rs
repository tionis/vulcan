//! Archive provider adapters: the trait every provider implements and the
//! HTTP adapters for the Wayback Machine and archive.today.
//!
//! The Wayback adapter uses the Internet Archive's documented APIs: the CDX
//! server (`/cdx/search/cdx`) for the newest successful snapshot, and Save
//! Page Now 2 (`POST /save`, then `GET /save/status/<job>`) for captures,
//! authenticated with `Authorization: LOW <access>:<secret>` from
//! environment variables. archive.today has no capture API (its submit page
//! is a browser flow behind a CAPTCHA), so its adapter only looks snapshots
//! up, through the Memento `TimeMap` (`/timemap/<url>`). Web Gyotaku has no
//! adapter: its snapshots are recognized in notes but never requested.
//!
//! Errors never carry credentials: messages name the endpoint without its
//! query, and the `Authorization` header is never formatted.

use serde::Serialize;
use std::fmt::Write as _;
use std::io::Read;
use std::time::{Duration, Instant};
use vulcan_core::web_archive::{
    parse_snapshot_url, ArchiveProviderId, ArchiveSnapshot, ArchiveTodayProviderConfig,
    WaybackProviderConfig, WAYBACK_PUBLIC_BASE,
};

/// What a provider can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProviderCapabilities {
    /// Find an existing snapshot of a URL.
    pub lookup: bool,
    /// Ask the archive to capture a URL now.
    pub capture: bool,
}

/// Why a provider request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorKind {
    /// Missing or rejected credentials.
    Auth,
    /// HTTP 429 or the provider's own capture quota.
    RateLimited,
    /// A connection error or server error.
    Unavailable,
    /// The request or the capture took too long.
    Timeout,
    /// The response was not what the API documents.
    Malformed,
    /// The provider refused this URL (for example a capture error).
    Rejected,
    /// The permission profile does not allow the request.
    Denied,
    /// The provider cannot do this at all.
    Unsupported,
}

impl ProviderErrorKind {
    /// Whether trying again soon may succeed.
    #[must_use]
    pub fn retryable(self) -> bool {
        matches!(self, Self::RateLimited | Self::Unavailable | Self::Timeout)
    }
}

/// A failed provider request, with a message safe to print.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderError {
    pub kind: ProviderErrorKind,
    pub message: String,
}

impl ProviderError {
    pub fn new(kind: ProviderErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// One archive provider.
pub trait ArchiveProvider: Sync {
    fn id(&self) -> ArchiveProviderId;

    fn capabilities(&self) -> ProviderCapabilities;

    /// Further attempts after a retryable failure.
    fn retries(&self) -> u32 {
        0
    }

    /// The newest snapshot of `url`, if the archive has one.
    ///
    /// # Errors
    ///
    /// Returns the failed request.
    fn lookup(&self, url: &str) -> Result<Option<ArchiveSnapshot>, ProviderError>;

    /// Capture `url` now and return the new snapshot.
    ///
    /// # Errors
    ///
    /// Returns the failed request.
    fn capture(&self, url: &str) -> Result<ArchiveSnapshot, ProviderError>;
}

/// Checks a request URL against the caller's network permissions.
pub type NetworkGate<'a> = dyn Fn(&str) -> Result<(), String> + Sync + 'a;

const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;

/// `scheme://host[:port]/path` of `url`, without its query.
fn endpoint_label(url: &str) -> String {
    crate::assets::redacted_url(url)
}

fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

struct Http {
    client: reqwest::blocking::Client,
}

struct HttpResponse {
    status: u16,
    body: String,
}

impl Http {
    fn new(user_agent: &str, timeout: Duration) -> Result<Self, ProviderError> {
        let client = reqwest::blocking::Client::builder()
            .user_agent(user_agent)
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                ProviderError::new(
                    ProviderErrorKind::Unavailable,
                    format!("failed to build the HTTP client: {error}"),
                )
            })?;
        Ok(Self { client })
    }

    fn send(
        request: reqwest::blocking::RequestBuilder,
        url: &str,
        gate: &NetworkGate<'_>,
    ) -> Result<HttpResponse, ProviderError> {
        gate(url).map_err(|error| ProviderError::new(ProviderErrorKind::Denied, error))?;
        let label = endpoint_label(url);
        let response = request.send().map_err(|error| {
            let kind = if error.is_timeout() {
                ProviderErrorKind::Timeout
            } else {
                ProviderErrorKind::Unavailable
            };
            // reqwest's message includes the URL with its query; name the
            // endpoint instead.
            let reason = if error.is_timeout() {
                "timed out"
            } else if error.is_connect() {
                "connection failed"
            } else {
                "request failed"
            };
            ProviderError::new(kind, format!("{label}: {reason}"))
        })?;
        let status = response.status().as_u16();
        let mut body = String::new();
        response
            .take(MAX_RESPONSE_BYTES)
            .read_to_string(&mut body)
            .map_err(|_| {
                ProviderError::new(
                    ProviderErrorKind::Malformed,
                    format!("{label}: the response is not UTF-8 text"),
                )
            })?;
        Ok(HttpResponse { status, body })
    }
}

fn status_error(status: u16, label: &str) -> ProviderError {
    let kind = match status {
        401 | 403 => ProviderErrorKind::Auth,
        429 => ProviderErrorKind::RateLimited,
        500..=599 => ProviderErrorKind::Unavailable,
        _ => ProviderErrorKind::Rejected,
    };
    ProviderError::new(kind, format!("{label}: HTTP {status}"))
}

/// The Wayback Machine over the CDX API and Save Page Now 2.
pub struct WaybackProvider<'a> {
    config: WaybackProviderConfig,
    http: Http,
    credentials: Option<(String, String)>,
    /// `if_not_archived_within`, in days; 0 always captures.
    freshness_days: u32,
    gate: &'a NetworkGate<'a>,
    poll_interval: Duration,
}

impl<'a> WaybackProvider<'a> {
    /// The adapter under `config`, reading its keys from the environment.
    ///
    /// # Errors
    ///
    /// Fails when the HTTP client cannot be built.
    pub fn new(
        config: &WaybackProviderConfig,
        user_agent: &str,
        freshness_days: u32,
        gate: &'a NetworkGate<'a>,
    ) -> Result<Self, ProviderError> {
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
        };
        let credentials = read(&config.access_key_env).zip(read(&config.secret_key_env));
        Ok(Self {
            http: Http::new(user_agent, Duration::from_secs(config.timeout_seconds))?,
            poll_interval: Duration::from_secs(config.poll_interval_seconds),
            config: config.clone(),
            credentials,
            freshness_days,
            gate,
        })
    }

    #[cfg(test)]
    fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.config.endpoint.trim_end_matches('/'))
    }

    fn authorization(&self) -> Result<String, ProviderError> {
        let Some((access, secret)) = &self.credentials else {
            return Err(ProviderError::new(
                ProviderErrorKind::Auth,
                format!(
                    "Save Page Now needs keys: set {} and {}",
                    self.config.access_key_env, self.config.secret_key_env
                ),
            ));
        };
        Ok(format!("LOW {access}:{secret}"))
    }

    fn snapshot(timestamp: &str, original: &str) -> ArchiveSnapshot {
        let url = format!("{WAYBACK_PUBLIC_BASE}/web/{timestamp}/{original}");
        parse_snapshot_url(&url).unwrap_or(ArchiveSnapshot {
            provider: Some(ArchiveProviderId::Wayback),
            url,
            timestamp: Some(timestamp.to_string()),
            target: Some(original.to_string()),
        })
    }
}

fn json(body: &str, label: &str) -> Result<serde_json::Value, ProviderError> {
    serde_json::from_str(body).map_err(|_| {
        ProviderError::new(
            ProviderErrorKind::Malformed,
            format!("{label}: the response is not JSON"),
        )
    })
}

impl ArchiveProvider for WaybackProvider<'_> {
    fn id(&self) -> ArchiveProviderId {
        ArchiveProviderId::Wayback
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            lookup: true,
            capture: true,
        }
    }

    fn retries(&self) -> u32 {
        self.config.retries
    }

    fn lookup(&self, url: &str) -> Result<Option<ArchiveSnapshot>, ProviderError> {
        // The newest capture that answered 200: `limit=-1` returns the last
        // row of the default (oldest-first) order.
        let request_url = self.endpoint(&format!(
            "/cdx/search/cdx?url={}&output=json&fl=timestamp,original&filter=statuscode:200&limit=-1",
            percent_encode(url)
        ));
        let label = endpoint_label(&request_url);
        let response = Http::send(self.http.client.get(&request_url), &request_url, self.gate)?;
        if response.status != 200 {
            return Err(status_error(response.status, &label));
        }
        if response.body.trim().is_empty() {
            return Ok(None);
        }
        let rows = json(&response.body, &label)?;
        let rows = rows.as_array().ok_or_else(|| {
            ProviderError::new(
                ProviderErrorKind::Malformed,
                format!("{label}: expected rows"),
            )
        })?;
        // The first row is the field header.
        let Some(row) = rows.get(1).and_then(serde_json::Value::as_array) else {
            return Ok(None);
        };
        let timestamp = row.first().and_then(serde_json::Value::as_str);
        let original = row.get(1).and_then(serde_json::Value::as_str);
        match (timestamp, original) {
            (Some(timestamp), Some(original))
                if timestamp.len() == 14 && timestamp.chars().all(|c| c.is_ascii_digit()) =>
            {
                Ok(Some(Self::snapshot(timestamp, original)))
            }
            _ => Err(ProviderError::new(
                ProviderErrorKind::Malformed,
                format!("{label}: a row without a timestamp and URL"),
            )),
        }
    }

    fn capture(&self, url: &str) -> Result<ArchiveSnapshot, ProviderError> {
        let authorization = self.authorization()?;
        let save_url = self.endpoint("/save");
        let label = endpoint_label(&save_url);
        let mut form = vec![
            ("url", url.to_string()),
            ("skip_first_archive", "1".to_string()),
        ];
        if self.freshness_days > 0 {
            form.push((
                "if_not_archived_within",
                format!("{}d", self.freshness_days),
            ));
        }
        let response = Http::send(
            self.http
                .client
                .post(&save_url)
                .header("Accept", "application/json")
                .header("Authorization", &authorization)
                .form(&form),
            &save_url,
            self.gate,
        )?;
        if response.status != 200 {
            return Err(status_error(response.status, &label));
        }
        let body = json(&response.body, &label)?;
        let Some(job) = body.get("job_id").and_then(serde_json::Value::as_str) else {
            let message = body
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("no job id");
            let status_ext = body
                .get("status_ext")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let kind = if status_ext.contains("user-session-limit")
                || status_ext.contains("too-many-daily-captures")
                || message.contains("daily limit")
            {
                ProviderErrorKind::RateLimited
            } else if status_ext.is_empty() && !message.contains("same snapshot") {
                ProviderErrorKind::Malformed
            } else {
                ProviderErrorKind::Rejected
            };
            let detail = if status_ext.is_empty() {
                message.to_string()
            } else {
                format!("{status_ext}: {message}")
            };
            return Err(ProviderError::new(kind, format!("{label}: {detail}")));
        };
        if !job
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(ProviderError::new(
                ProviderErrorKind::Malformed,
                format!("{label}: an invalid job id"),
            ));
        }
        self.poll(job, &authorization, url)
    }
}

impl WaybackProvider<'_> {
    /// Wait for capture job `job` to finish.
    fn poll(
        &self,
        job: &str,
        authorization: &str,
        url: &str,
    ) -> Result<ArchiveSnapshot, ProviderError> {
        let status_url = self.endpoint(&format!("/save/status/{job}"));
        let status_label = endpoint_label(&status_url);
        let deadline = Instant::now() + Duration::from_secs(self.config.max_wait_seconds);
        loop {
            std::thread::sleep(self.poll_interval);
            let response = Http::send(
                self.http
                    .client
                    .get(&status_url)
                    .header("Accept", "application/json")
                    .header("Authorization", authorization),
                &status_url,
                self.gate,
            )?;
            if response.status != 200 {
                return Err(status_error(response.status, &status_label));
            }
            let body = json(&response.body, &status_label)?;
            match body.get("status").and_then(serde_json::Value::as_str) {
                Some("success") => {
                    let timestamp = body.get("timestamp").and_then(serde_json::Value::as_str);
                    let original = body
                        .get("original_url")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(url);
                    return match timestamp {
                        Some(timestamp)
                            if timestamp.len() == 14
                                && timestamp.chars().all(|c| c.is_ascii_digit()) =>
                        {
                            Ok(Self::snapshot(timestamp, original))
                        }
                        _ => Err(ProviderError::new(
                            ProviderErrorKind::Malformed,
                            format!("{status_label}: success without a timestamp"),
                        )),
                    };
                }
                Some("error") => {
                    let status_ext = body
                        .get("status_ext")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("error");
                    let message = body
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let kind = if status_ext.contains("too-many") || status_ext.contains("limit") {
                        ProviderErrorKind::RateLimited
                    } else {
                        ProviderErrorKind::Rejected
                    };
                    return Err(ProviderError::new(
                        kind,
                        format!("capture failed: {status_ext} {message}")
                            .trim_end()
                            .to_string(),
                    ));
                }
                Some("pending") => {}
                _ => {
                    return Err(ProviderError::new(
                        ProviderErrorKind::Malformed,
                        format!("{status_label}: an unknown capture status"),
                    ))
                }
            }
            if Instant::now() >= deadline {
                return Err(ProviderError::new(
                    ProviderErrorKind::Timeout,
                    format!(
                        "capture still pending after {} seconds",
                        self.config.max_wait_seconds
                    ),
                ));
            }
        }
    }
}

/// archive.today, lookup only, over its Memento `TimeMap`.
pub struct ArchiveTodayProvider<'a> {
    config: ArchiveTodayProviderConfig,
    http: Http,
    gate: &'a NetworkGate<'a>,
}

impl<'a> ArchiveTodayProvider<'a> {
    /// # Errors
    ///
    /// Fails when the HTTP client cannot be built.
    pub fn new(
        config: &ArchiveTodayProviderConfig,
        user_agent: &str,
        gate: &'a NetworkGate<'a>,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            http: Http::new(user_agent, Duration::from_secs(config.timeout_seconds))?,
            config: config.clone(),
            gate,
        })
    }
}

impl ArchiveProvider for ArchiveTodayProvider<'_> {
    fn id(&self) -> ArchiveProviderId {
        ArchiveProviderId::ArchiveToday
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            lookup: true,
            capture: false,
        }
    }

    fn retries(&self) -> u32 {
        self.config.retries
    }

    fn lookup(&self, url: &str) -> Result<Option<ArchiveSnapshot>, ProviderError> {
        let request_url = format!(
            "{}/timemap/{url}",
            self.config.endpoint.trim_end_matches('/')
        );
        let label = format!(
            "{}/timemap/…",
            endpoint_label(&self.config.endpoint).trim_end_matches('/')
        );
        let response = Http::send(self.http.client.get(&request_url), &request_url, self.gate)?;
        if response.status == 404 {
            return Ok(None);
        }
        if response.status != 200 {
            return Err(status_error(response.status, &label));
        }
        Ok(newest_memento(&response.body))
    }

    fn capture(&self, _url: &str) -> Result<ArchiveSnapshot, ProviderError> {
        Err(ProviderError::new(
            ProviderErrorKind::Unsupported,
            "archive.today has no capture API",
        ))
    }
}

/// The newest memento in an RFC 7089 link-format `TimeMap`: the one marked
/// `last`, else the last one listed.
fn newest_memento(body: &str) -> Option<ArchiveSnapshot> {
    let mut newest = None;
    for entry in body.split(",\n").flat_map(|chunk| chunk.split(", <")) {
        let entry = entry.trim().trim_start_matches('<');
        let Some((url, params)) = entry.split_once('>') else {
            continue;
        };
        let rel = params
            .split(';')
            .filter_map(|param| param.trim().strip_prefix("rel="))
            .map(|value| value.trim_matches('"'))
            .next()
            .unwrap_or("");
        if !rel.split_whitespace().any(|word| word == "memento") {
            continue;
        }
        let Some(snapshot) = parse_snapshot_url(url) else {
            continue;
        };
        let last = rel.split_whitespace().any(|word| word == "last");
        newest = Some(snapshot);
        if last {
            break;
        }
    }
    newest
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// Serves one canned response per request, in order, and records the
    /// request heads.
    fn serve(responses: Vec<(u16, &'static str)>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        std::thread::spawn(move || {
            for (status, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buffer = [0_u8; 8192];
                let read = std::io::Read::read(&mut stream, &mut buffer).unwrap_or(0);
                record
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buffer[..read]).to_string());
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            }
        });
        (base, seen)
    }

    #[allow(clippy::unnecessary_wraps)]
    fn open(_: &str) -> Result<(), String> {
        Ok(())
    }

    fn wayback(base: &str) -> WaybackProvider<'static> {
        let config = WaybackProviderConfig {
            endpoint: base.to_string(),
            access_key_env: "VULCAN_TEST_WAYBACK_ACCESS_UNSET".into(),
            secret_key_env: "VULCAN_TEST_WAYBACK_SECRET_UNSET".into(),
            ..WaybackProviderConfig::default()
        };
        WaybackProvider::new(&config, "test", 0, &open)
            .unwrap()
            .with_poll_interval(Duration::from_millis(1))
    }

    #[test]
    fn wayback_lookup_reads_the_newest_row() {
        let (base, seen) = serve(vec![
            (
                200,
                r#"[["timestamp","original"],["20240102030405","https://a.example/"]]"#,
            ),
            (200, ""),
            (200, "[[\"timestamp\",\"original\"]]"),
            (200, "<html>"),
            (503, ""),
        ]);
        let provider = wayback(&base);
        let snapshot = provider.lookup("https://a.example/?q=1").unwrap().unwrap();
        assert_eq!(
            snapshot.url,
            "https://web.archive.org/web/20240102030405/https://a.example/"
        );
        assert!(seen.lock().unwrap()[0].contains("url=https%3A%2F%2Fa.example%2F%3Fq%3D1"));
        assert_eq!(provider.lookup("https://a.example/").unwrap(), None);
        assert_eq!(provider.lookup("https://a.example/").unwrap(), None);
        assert_eq!(
            provider.lookup("https://a.example/").unwrap_err().kind,
            ProviderErrorKind::Malformed
        );
        assert_eq!(
            provider.lookup("https://a.example/").unwrap_err().kind,
            ProviderErrorKind::Unavailable
        );
    }

    #[test]
    fn wayback_capture_needs_keys_and_never_prints_them() {
        let provider = wayback("http://127.0.0.1:9");
        let error = provider.capture("https://a.example").unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::Auth);
        assert!(error.message.contains("VULCAN_TEST_WAYBACK_ACCESS_UNSET"));
    }

    #[test]
    fn wayback_capture_polls_until_success() {
        let (base, seen) = serve(vec![
            (200, r#"{"url":"https://a.example","job_id":"spn2-abc"}"#),
            (200, r#"{"status":"pending"}"#),
            (
                200,
                r#"{"status":"success","timestamp":"20240102030405","original_url":"https://a.example/"}"#,
            ),
        ]);
        let mut provider = wayback(&base);
        provider.credentials = Some(("access".into(), "secret".into()));
        let snapshot = provider.capture("https://a.example").unwrap();
        assert_eq!(snapshot.timestamp.as_deref(), Some("20240102030405"));
        let seen = seen.lock().unwrap();
        assert!(seen[0].starts_with("POST /save "));
        assert!(seen[0].contains("authorization: LOW access:secret"));
        assert!(seen[0].contains("skip_first_archive=1"));
        assert!(seen[2].starts_with("GET /save/status/spn2-abc "));
    }

    #[test]
    fn wayback_capture_failures_are_classified() {
        let (base, _) = serve(vec![
            (429, ""),
            (401, ""),
            (
                200,
                r#"{"status":"error","status_ext":"error:too-many-daily-captures","message":"daily limit"}"#,
            ),
            (200, r#"{"job_id":"j1"}"#),
            (
                200,
                r#"{"status":"error","status_ext":"error:blocked-url","message":"blocked"}"#,
            ),
        ]);
        let mut provider = wayback(&base);
        provider.credentials = Some(("access".into(), "secret".into()));
        let kinds = (0..4)
            .map(|_| provider.capture("https://a.example").unwrap_err())
            .collect::<Vec<_>>();
        assert_eq!(kinds[0].kind, ProviderErrorKind::RateLimited);
        assert_eq!(kinds[1].kind, ProviderErrorKind::Auth);
        assert_eq!(kinds[2].kind, ProviderErrorKind::RateLimited);
        assert_eq!(kinds[3].kind, ProviderErrorKind::Rejected);
        assert!(kinds.iter().all(|error| !error.message.contains("secret")));
    }

    #[test]
    fn denied_requests_never_leave() {
        let deny = |_: &str| Err("network access denied".to_string());
        let provider =
            WaybackProvider::new(&WaybackProviderConfig::default(), "test", 0, &deny).unwrap();
        assert_eq!(
            provider.lookup("https://a.example").unwrap_err().kind,
            ProviderErrorKind::Denied
        );
    }

    #[test]
    fn archive_today_reads_the_timemap() {
        let timemap = "<https://a.example/>; rel=\"original\",\n\
            <https://archive.md/timegate/https://a.example/>; rel=\"timegate\",\n\
            <https://archive.md/20200101000000/https://a.example/>; rel=\"first memento\"; datetime=\"x\",\n\
            <https://archive.md/20240101000000/https://a.example/>; rel=\"last memento\"; datetime=\"y\"\n";
        let (base, _) = serve(vec![(200, timemap), (404, "")]);
        let config = ArchiveTodayProviderConfig {
            endpoint: base,
            ..ArchiveTodayProviderConfig::default()
        };
        let provider = ArchiveTodayProvider::new(&config, "test", &open).unwrap();
        let snapshot = provider.lookup("https://a.example/").unwrap().unwrap();
        assert_eq!(snapshot.timestamp.as_deref(), Some("20240101000000"));
        assert_eq!(provider.lookup("https://b.example/").unwrap(), None);
        assert_eq!(
            provider.capture("https://a.example").unwrap_err().kind,
            ProviderErrorKind::Unsupported
        );
        assert!(!provider.capabilities().capture);
    }
}
