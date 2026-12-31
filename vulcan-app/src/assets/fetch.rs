//! Guarded downloads for asset localization: every hop of a redirect chain
//! is checked against the URL policy and the caller's network gate, pinned
//! to the public addresses its host resolved to, and read with a size cap.

pub use super::redacted_url;
use std::io::Read;
use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;
use url::Url;
use vulcan_core::assets::{host_matches_domain, AssetLocalizeConfig};
use vulcan_core::net_address::ip_is_non_public;

/// The limits and address rules a download runs under.
#[derive(Debug, Clone)]
pub struct FetchPolicy {
    pub https_only: bool,
    pub allowed_domains: Vec<String>,
    pub max_bytes: u64,
    pub max_redirects: u32,
    pub timeout: Duration,
    pub retries: u32,
    pub allow_private_addresses: bool,
    pub user_agent: String,
    /// The first retry waits this long, doubling after each attempt.
    pub retry_delay: Duration,
}

impl FetchPolicy {
    #[must_use]
    pub fn from_config(config: &AssetLocalizeConfig, user_agent: &str) -> Self {
        Self {
            https_only: config.https_only,
            allowed_domains: config.allowed_domains.clone(),
            max_bytes: config.max_bytes,
            max_redirects: config.max_redirects,
            timeout: Duration::from_secs(config.timeout_seconds),
            retries: config.retries,
            allow_private_addresses: config.allow_private_addresses,
            user_agent: user_agent.to_string(),
            retry_delay: Duration::from_millis(250),
        }
    }
}

/// The `Cookie` header for a request URL, from a browser's cookie store;
/// `None` when no cookie matches.
pub type CookieSource = std::sync::Arc<dyn Fn(&Url) -> Option<String> + Send + Sync>;

/// Resolved credentials of a named profile: sent only to its domains.
pub struct FetchCredentials {
    pub profile: String,
    pub domains: Vec<String>,
    /// Header name and value; values never leave this struct.
    pub headers: Vec<(String, String)>,
    /// Browser cookies, matched per request against host, path, `Secure`,
    /// and expiry.
    pub cookies: Option<CookieSource>,
}

impl std::fmt::Debug for FetchCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FetchCredentials")
            .field("profile", &self.profile)
            .field("domains", &self.domains)
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>(),
            )
            .field("browser_cookies", &self.cookies.is_some())
            .finish()
    }
}

impl FetchCredentials {
    /// HTTPS hops on the profile's domains; plain HTTP only to a loopback
    /// host, where nothing crosses the network.
    fn applies_to(&self, url: &Url) -> bool {
        let loopback_http = url.scheme() == "http"
            && url.host_str().is_some_and(|host| {
                host == "localhost"
                    || host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|address| address.is_loopback())
            });
        (url.scheme() == "https" || loopback_http)
            && url.host_str().is_some_and(|host| {
                self.domains
                    .iter()
                    .any(|domain| host_matches_domain(host, domain))
            })
    }
}

/// A successful download.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub bytes: Vec<u8>,
    /// The `Content-Type` the server sent, without parameters.
    pub content_type: Option<String>,
    /// The URL the bytes came from after redirects, without query or
    /// fragment.
    pub final_url: String,
    pub redirects: u32,
    pub attempts: u32,
    /// Whether credentials were sent on the final request.
    pub authenticated: bool,
}

/// Why a download failed. Messages name URLs without query strings, user
/// information, or fragments, and never carry header values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchError {
    pub code: &'static str,
    pub message: String,
}

impl FetchError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn retryable(&self) -> bool {
        matches!(
            self.code,
            "network" | "timeout" | "server_error" | "rate_limited"
        )
    }
}

/// Download `url` under `policy`. `gate` authorizes each hop (the
/// permission profile's network check) before anything is sent to it.
/// Credentials are attached only to HTTPS (or loopback) hops on their
/// profile's domains,
/// and a hop outside them is requested without them, never the other way
/// round.
///
/// # Errors
///
/// A [`FetchError`] for a refused URL, an address outside the public
/// internet, a failed or oversized response, or too many redirects.
#[allow(clippy::too_many_lines)]
pub fn fetch_asset(
    url: &str,
    policy: &FetchPolicy,
    credentials: Option<&FetchCredentials>,
    gate: &(dyn Fn(&str) -> Result<(), String> + Sync),
) -> Result<Fetched, FetchError> {
    let mut current = Url::parse(url).map_err(|_| {
        FetchError::new("invalid_url", format!("invalid URL {}", redacted_url(url)))
    })?;
    current.set_fragment(None);
    let mut redirects = 0;
    let mut attempts = 0;
    loop {
        let pinned = authorize(&current, policy, gate)?;
        let authenticated = credentials.is_some_and(|credentials| credentials.applies_to(&current));
        let mut attempt = 0;
        let response = loop {
            attempt += 1;
            attempts += 1;
            match send(
                &current,
                &pinned,
                policy,
                credentials.filter(|_| authenticated),
            ) {
                Ok(response) => {
                    let status = response.status().as_u16();
                    let error = match status {
                        429 => Some(FetchError::new("rate_limited", "HTTP 429")),
                        500..=599 => {
                            Some(FetchError::new("server_error", format!("HTTP {status}")))
                        }
                        _ => None,
                    };
                    match error {
                        Some(_) if attempt <= policy.retries => backoff(policy, attempt),
                        Some(error) => {
                            return Err(FetchError::new(
                                error.code,
                                format!(
                                    "{} answered {}",
                                    redacted_url(current.as_str()),
                                    error.message
                                ),
                            ))
                        }
                        None => break response,
                    }
                }
                Err(error) if error.retryable() && attempt <= policy.retries => {
                    backoff(policy, attempt);
                }
                Err(error) => return Err(error),
            }
        };
        let status = response.status();
        if status.is_redirection() {
            let Some(location) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
            else {
                return Err(FetchError::new(
                    "bad_redirect",
                    format!(
                        "{} redirected without a location",
                        redacted_url(current.as_str())
                    ),
                ));
            };
            redirects += 1;
            if redirects > policy.max_redirects {
                return Err(FetchError::new(
                    "too_many_redirects",
                    format!(
                        "{} redirected more than {} times",
                        redacted_url(url),
                        policy.max_redirects
                    ),
                ));
            }
            let mut next = current.join(location).map_err(|_| {
                FetchError::new(
                    "bad_redirect",
                    format!(
                        "{} redirected to an invalid URL",
                        redacted_url(current.as_str())
                    ),
                )
            })?;
            next.set_fragment(None);
            current = next;
            continue;
        }
        if !status.is_success() {
            return Err(FetchError::new(
                if status.as_u16() == 401 || status.as_u16() == 403 {
                    "unauthorized"
                } else {
                    "http_error"
                },
                format!(
                    "{} answered HTTP {}",
                    redacted_url(current.as_str()),
                    status.as_u16()
                ),
            ));
        }
        if response
            .content_length()
            .is_some_and(|length| length > policy.max_bytes)
        {
            return Err(too_large(&current, policy));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase()
            })
            .filter(|value| !value.is_empty());
        let mut bytes = Vec::new();
        response
            .take(policy.max_bytes + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| {
                FetchError::new(
                    "network",
                    format!("reading {} failed", redacted_url(current.as_str())),
                )
            })?;
        if bytes.len() as u64 > policy.max_bytes {
            return Err(too_large(&current, policy));
        }
        return Ok(Fetched {
            bytes,
            content_type,
            final_url: redacted_url(current.as_str()),
            redirects,
            attempts,
            authenticated,
        });
    }
}

fn too_large(url: &Url, policy: &FetchPolicy) -> FetchError {
    FetchError::new(
        "too_large",
        format!(
            "{} is larger than {} bytes",
            redacted_url(url.as_str()),
            policy.max_bytes
        ),
    )
}

fn backoff(policy: &FetchPolicy, attempt: u32) {
    let factor = 1u32 << attempt.saturating_sub(1).min(5);
    std::thread::sleep(policy.retry_delay.saturating_mul(factor));
}

/// Checks one hop and resolves its host: the addresses the request is
/// pinned to, none for an IP-literal host.
fn authorize(
    url: &Url,
    policy: &FetchPolicy,
    gate: &(dyn Fn(&str) -> Result<(), String> + Sync),
) -> Result<Vec<SocketAddr>, FetchError> {
    let shown = redacted_url(url.as_str());
    match url.scheme() {
        "https" => {}
        "http" if !policy.https_only => {}
        "http" => {
            return Err(FetchError::new(
                "insecure_url",
                format!(
                    "{shown} is plain HTTP; set assets.localize.https_only = false to allow it"
                ),
            ))
        }
        _ => {
            return Err(FetchError::new(
                "unsupported_url",
                format!("{shown} is not an HTTP(S) URL"),
            ))
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FetchError::new(
            "unsupported_url",
            format!("{shown} embeds credentials"),
        ));
    }
    let Some(host) = url.host_str() else {
        return Err(FetchError::new(
            "invalid_url",
            format!("{shown} has no host"),
        ));
    };
    if !policy.allowed_domains.is_empty()
        && !policy
            .allowed_domains
            .iter()
            .any(|domain| host_matches_domain(host, domain))
    {
        return Err(FetchError::new(
            "domain_not_allowed",
            format!("{shown} is outside assets.localize.allowed_domains"),
        ));
    }
    gate(url.as_str()).map_err(|message| FetchError::new("permission_denied", message))?;
    let host_for_ip = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(address) = host_for_ip.parse::<std::net::IpAddr>() {
        if !policy.allow_private_addresses && ip_is_non_public(address) {
            return Err(private_address(&shown));
        }
        return Ok(Vec::new());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|_| FetchError::new("network", format!("{shown}: the host did not resolve")))?
        .collect::<Vec<_>>();
    if addresses.is_empty() {
        return Err(FetchError::new(
            "network",
            format!("{shown}: the host did not resolve"),
        ));
    }
    if !policy.allow_private_addresses
        && addresses
            .iter()
            .any(|address| ip_is_non_public(address.ip()))
    {
        return Err(private_address(&shown));
    }
    Ok(addresses)
}

fn private_address(shown: &str) -> FetchError {
    FetchError::new(
        "private_address",
        format!("{shown} resolves to a loopback, private, or link-local address"),
    )
}

fn send(
    url: &Url,
    pinned: &[SocketAddr],
    policy: &FetchPolicy,
    credentials: Option<&FetchCredentials>,
) -> Result<reqwest::blocking::Response, FetchError> {
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(policy.timeout)
        .connect_timeout(policy.timeout)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(policy.user_agent.clone());
    if let (false, Some(host)) = (pinned.is_empty(), url.host_str()) {
        builder = builder.resolve_to_addrs(host, pinned);
    }
    let client = builder
        .build()
        .map_err(|_| FetchError::new("network", "could not build the HTTP client"))?;
    let mut request = client.get(url.as_str());
    if let Some(credentials) = credentials {
        for (name, value) in &credentials.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        if let Some(cookie) = credentials
            .cookies
            .as_ref()
            .and_then(|cookies| cookies(url))
        {
            request = request.header(reqwest::header::COOKIE, cookie);
        }
    }
    request.send().map_err(|error| {
        let shown = redacted_url(url.as_str());
        if error.is_timeout() {
            FetchError::new("timeout", format!("{shown} timed out"))
        } else {
            FetchError::new("network", format!("{shown}: the connection failed"))
        }
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// A test server answering each connection with the next scripted
    /// response; records each request's head.
    pub(crate) struct MockServer {
        pub(crate) base: String,
        pub(crate) requests: Arc<Mutex<Vec<String>>>,
    }

    pub(crate) fn serve(responses: Vec<Vec<u8>>) -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        std::thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                seen.lock().expect("lock").push(head);
                let _ = stream.write_all(&response);
            }
        });
        MockServer { base, requests }
    }

    pub(crate) fn ok(content_type: &str, body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    }

    pub(crate) fn status(code: u16, extra: &str) -> Vec<u8> {
        format!("HTTP/1.1 {code} X\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n")
            .into_bytes()
    }

    pub(crate) fn local_policy() -> FetchPolicy {
        FetchPolicy {
            https_only: false,
            allowed_domains: Vec::new(),
            max_bytes: 1024,
            max_redirects: 3,
            timeout: Duration::from_secs(5),
            retries: 1,
            allow_private_addresses: true,
            user_agent: "vulcan-test".into(),
            retry_delay: Duration::from_millis(1),
        }
    }

    #[allow(clippy::unnecessary_wraps)]
    fn open(_: &str) -> Result<(), String> {
        Ok(())
    }

    #[test]
    fn downloads_and_reports_the_type() {
        let server = serve(vec![ok("image/png; charset=x", b"\x89PNG\r\n\x1a\nxx")]);
        let fetched = fetch_asset(
            &format!("{}/a.png?token=secret#frag", server.base),
            &local_policy(),
            None,
            &open,
        )
        .expect("fetch");
        assert_eq!(fetched.content_type.as_deref(), Some("image/png"));
        assert!(fetched.final_url.ends_with("/a.png?…"));
        let requests = server.requests.lock().expect("lock");
        assert!(requests[0].starts_with("GET /a.png?token=secret HTTP/1.1"));
    }

    #[test]
    fn private_addresses_and_plain_http_are_refused_by_default() {
        let policy = FetchPolicy {
            allow_private_addresses: false,
            ..local_policy()
        };
        let error = fetch_asset("http://127.0.0.1:9/a.png", &policy, None, &open)
            .expect_err("loopback refused");
        assert_eq!(error.code, "private_address");
        let policy = FetchPolicy {
            https_only: true,
            ..local_policy()
        };
        let error = fetch_asset("http://127.0.0.1:9/a.png", &policy, None, &open)
            .expect_err("http refused");
        assert_eq!(error.code, "insecure_url");
        let error = fetch_asset(
            "http://user:pw@127.0.0.1:9/a.png",
            &local_policy(),
            None,
            &open,
        )
        .expect_err("userinfo refused");
        assert_eq!(error.code, "unsupported_url");
        assert!(!error.message.contains("pw"));
    }

    #[test]
    fn every_redirect_hop_is_authorized() {
        let target = serve(vec![ok("image/png", b"\x89PNG\r\n\x1a\n")]);
        let first = serve(vec![status(
            302,
            &format!("Location: {}/final.png\r\n", target.base),
        )]);
        let allowed_port = first.base.rsplit(':').next().unwrap().to_string();
        let gate = move |url: &str| {
            if url.contains(&format!(":{allowed_port}/")) {
                Ok(())
            } else {
                Err(format!("denied {}", redacted_url(url)))
            }
        };
        let error = fetch_asset(
            &format!("{}/a.png", first.base),
            &local_policy(),
            None,
            &gate,
        )
        .expect_err("second hop denied");
        assert_eq!(error.code, "permission_denied");
        assert!(target.requests.lock().expect("lock").is_empty());
    }

    #[test]
    fn redirects_are_followed_up_to_the_limit() {
        let target = serve(vec![ok("image/png", b"\x89PNG\r\n\x1a\n")]);
        let first = serve(vec![status(
            301,
            &format!("Location: {}/b.png\r\n", target.base),
        )]);
        let fetched = fetch_asset(
            &format!("{}/a.png", first.base),
            &local_policy(),
            None,
            &open,
        )
        .expect("followed");
        assert_eq!(fetched.redirects, 1);
        let policy = FetchPolicy {
            max_redirects: 0,
            ..local_policy()
        };
        let again = serve(vec![status(301, "Location: /loop.png\r\n")]);
        let error =
            fetch_asset(&format!("{}/a.png", again.base), &policy, None, &open).expect_err("limit");
        assert_eq!(error.code, "too_many_redirects");
    }

    #[test]
    fn server_errors_are_retried_and_oversized_bodies_refused() {
        let server = serve(vec![status(503, ""), ok("image/gif", b"GIF89a")]);
        let fetched = fetch_asset(
            &format!("{}/a.gif", server.base),
            &local_policy(),
            None,
            &open,
        )
        .expect("retried");
        assert_eq!(fetched.attempts, 2);

        let server = serve(vec![status(500, ""), status(500, "")]);
        let error = fetch_asset(
            &format!("{}/a.gif", server.base),
            &local_policy(),
            None,
            &open,
        )
        .expect_err("gave up");
        assert_eq!(error.code, "server_error");

        let big = vec![b'x'; 2048];
        let server = serve(vec![ok("image/png", &big)]);
        let error = fetch_asset(
            &format!("{}/a.png", server.base),
            &local_policy(),
            None,
            &open,
        )
        .expect_err("too large");
        assert_eq!(error.code, "too_large");

        // A body larger than its declared length is cut at the cap too.
        let mut lying =
            b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nConnection: close\r\n\r\n".to_vec();
        lying.extend_from_slice(&big);
        let server = serve(vec![lying]);
        let error = fetch_asset(
            &format!("{}/a.png", server.base),
            &local_policy(),
            None,
            &open,
        )
        .expect_err("too large without length");
        assert_eq!(error.code, "too_large");
    }

    #[test]
    fn allowed_domains_filter_hosts() {
        let policy = FetchPolicy {
            allowed_domains: vec!["images.example".into()],
            ..local_policy()
        };
        let error =
            fetch_asset("http://127.0.0.1:9/a.png", &policy, None, &open).expect_err("domain");
        assert_eq!(error.code, "domain_not_allowed");
    }

    #[test]
    fn credentials_go_only_to_their_domains_and_not_across_redirects() {
        let png = b"\x89PNG\r\n\x1a\n";
        let target = serve(vec![ok("image/png", png)]);
        let port = target.base.rsplit(':').next().unwrap().to_string();
        let first = serve(vec![
            ok("image/png", png),
            status(302, &format!("Location: http://localhost:{port}/b.png\r\n")),
        ]);
        let credentials = FetchCredentials {
            profile: "wiki".into(),
            domains: vec!["127.0.0.1".into()],
            headers: vec![("Authorization".into(), "Bearer s3cret".into())],
            cookies: None,
        };
        let fetched = fetch_asset(
            &format!("{}/a.png", first.base),
            &local_policy(),
            Some(&credentials),
            &open,
        )
        .expect("fetch");
        assert!(fetched.authenticated);
        assert!(first.requests.lock().expect("lock")[0].contains("Bearer s3cret"));

        // The redirect leaves the profile's domains: the next hop goes
        // without credentials.
        let fetched = fetch_asset(
            &format!("{}/a.png", first.base),
            &local_policy(),
            Some(&credentials),
            &open,
        )
        .expect("redirected");
        assert!(!fetched.authenticated);
        assert!(!target.requests.lock().expect("lock")[0].contains("s3cret"));
        assert!(!format!("{credentials:?}").contains("s3cret"));
    }
}
