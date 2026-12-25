//! The blocking HTTP client for a SilverBullet 3.0 space's `/.fs` API.

use super::{
    check_server_version, content_revision, encode_space_path, etag_for_revision,
    is_safe_space_path, normalize_space_url, revision_from_etag, SpaceApi, SpaceError, SpaceFile,
    SpaceFileMeta, WriteCondition,
};
use crate::http_retry::{exponential_backoff, retry_after_delay};
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{HeaderMap, CONTENT_LENGTH, CONTENT_TYPE, ETAG};
use reqwest::{Method, StatusCode};
use std::io::Read;
use std::thread;
use std::time::Duration;

/// The header SilverBullet puts the plain content revision in, even when a
/// proxy weakens the `ETag`.
const REVISION_HEADER: &str = "x-silverbullet-revision";

/// Limits for one client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceClientOptions {
    pub timeout: Duration,
    pub max_retries: u32,
    /// The largest `/.fs` listing accepted.
    pub max_listing_bytes: u64,
    /// The largest file body accepted.
    pub max_file_bytes: u64,
}

impl Default for SpaceClientOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            max_retries: 3,
            max_listing_bytes: 32 * 1024 * 1024,
            max_file_bytes: 64 * 1024 * 1024,
        }
    }
}

/// A space at a URL such as `https://host/notes/`, authenticated with an
/// account API token.
#[derive(Clone)]
pub struct HttpSpaceClient {
    client: Client,
    space_url: String,
    token: String,
    options: SpaceClientOptions,
}

impl std::fmt::Debug for HttpSpaceClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HttpSpaceClient")
            .field("space_url", &self.space_url)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl HttpSpaceClient {
    /// A client for `space_url`.
    ///
    /// # Errors
    ///
    /// When the URL is unusable, the token is empty, or the HTTP client
    /// cannot be built.
    pub fn new(
        space_url: &str,
        token: String,
        options: SpaceClientOptions,
    ) -> Result<Self, SpaceError> {
        let space_url = normalize_space_url(space_url)?;
        if token.trim().is_empty() {
            return Err(SpaceError::Unauthorized);
        }
        let client = Client::builder()
            .timeout(options.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| SpaceError::Transport("failed to build the HTTP client".to_string()))?;
        Ok(Self {
            client,
            space_url,
            token,
            options: SpaceClientOptions {
                max_retries: options.max_retries.min(10),
                ..options
            },
        })
    }

    /// The space root above `space_url`: the longest path prefix whose
    /// `/.ping` answers with `X-Server-Version`, as upstream
    /// `sbShare.findSpaceRoot` probes. A `200` without the header fails
    /// closed; `None` when no prefix answers.
    ///
    /// # Errors
    ///
    /// On transport or auth failures, or a prefix that answers like a server
    /// that is not SilverBullet.
    pub fn locate_space_root(&self) -> Result<Option<String>, SpaceError> {
        let Some(path_start) = self.space_url.find("://").and_then(|scheme| {
            self.space_url[scheme + 3..]
                .find('/')
                .map(|slash| scheme + 3 + slash)
        }) else {
            return Ok(None);
        };
        let origin = &self.space_url[..path_start];
        let segments = self.space_url[path_start..]
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect::<Vec<_>>();
        for length in (0..segments.len()).rev() {
            let prefix = segments[..length]
                .iter()
                .fold(format!("{origin}/"), |prefix, segment| {
                    format!("{prefix}{segment}/")
                });
            let url = format!("{prefix}.ping");
            let response = self.send("ping", || self.request(Method::GET, &url))?;
            match response.status() {
                StatusCode::NOT_FOUND => {}
                status if status.is_success() => {
                    return if response.headers().contains_key("x-server-version") {
                        Ok(Some(prefix))
                    } else {
                        Err(SpaceError::Protocol(format!(
                            "`{prefix}` answered /.ping without `X-Server-Version`; it is not a SilverBullet 3 space root"
                        )))
                    };
                }
                _ => return Err(status_error("ping", &response)),
            }
        }
        Ok(None)
    }

    /// The normalized space URL, which identifies the space in route state.
    #[must_use]
    pub fn space_url(&self) -> &str {
        &self.space_url
    }

    fn file_url(&self, path: &str) -> String {
        format!("{}.fs/{}", self.space_url, encode_space_path(path))
    }

    fn request(&self, method: Method, url: &str) -> RequestBuilder {
        self.client
            .request(method, url)
            .header("X-Sync-Mode", "true")
            .bearer_auth(&self.token)
    }

    /// Sends what `build` makes, retrying rate limits, server errors, and
    /// connection failures with jittered backoff. Other statuses return.
    fn send(
        &self,
        operation: &str,
        build: impl Fn() -> RequestBuilder,
    ) -> Result<Response, SpaceError> {
        let mut attempt = 0;
        loop {
            let retry_delay = match build().send() {
                Ok(response)
                    if attempt < self.options.max_retries
                        && (response.status() == StatusCode::TOO_MANY_REQUESTS
                            || response.status().is_server_error()) =>
                {
                    retry_after_delay(response.headers())
                        .unwrap_or_else(|| exponential_backoff(attempt))
                }
                Ok(response) => return Ok(response),
                Err(error)
                    if attempt < self.options.max_retries
                        && (error.is_timeout() || error.is_connect()) =>
                {
                    exponential_backoff(attempt)
                }
                Err(error) => return Err(transport_error(operation, &error)),
            };
            thread::sleep(retry_delay);
            attempt += 1;
        }
    }
}

fn transport_error(operation: &str, error: &reqwest::Error) -> SpaceError {
    let reason = if error.is_timeout() {
        "timed out"
    } else if error.is_connect() {
        "could not connect"
    } else if error.is_redirect() {
        "was redirected, which the connector does not follow"
    } else {
        "failed"
    };
    SpaceError::Transport(format!("SilverBullet {operation} {reason}"))
}

/// Maps a non-success status to an error. Bodies are never echoed.
fn status_error(operation: &str, response: &Response) -> SpaceError {
    match response.status() {
        StatusCode::UNAUTHORIZED => SpaceError::Unauthorized,
        StatusCode::FORBIDDEN => SpaceError::Forbidden,
        StatusCode::NOT_FOUND => SpaceError::NotFound,
        StatusCode::PRECONDITION_FAILED => SpaceError::PreconditionFailed {
            current: response_revision(response.headers()),
        },
        status if status.is_redirection() => SpaceError::Protocol(format!(
            "SilverBullet {operation} answered {status}: check `space_url` and the API token"
        )),
        status => SpaceError::Transport(format!("SilverBullet {operation} returned {status}")),
    }
}

fn response_revision(headers: &HeaderMap) -> Option<String> {
    headers
        .get(REVISION_HEADER)
        .or_else(|| headers.get(ETAG))
        .and_then(|value| value.to_str().ok())
        .and_then(revision_from_etag)
}

fn header_i64(headers: &HeaderMap, name: &str) -> i64 {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or_default()
}

/// Reads at most `limit` bytes of `response`, refusing anything longer.
fn bounded_body(response: Response, limit: u64) -> Result<Vec<u8>, SpaceError> {
    if response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > limit)
    {
        return Err(SpaceError::TooLarge { limit });
    }
    let mut bytes = Vec::new();
    response
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| SpaceError::Transport("SilverBullet response body failed".to_string()))?;
    if bytes.len() as u64 > limit {
        return Err(SpaceError::TooLarge { limit });
    }
    Ok(bytes)
}

impl SpaceApi for HttpSpaceClient {
    fn server_version(&self) -> Result<String, SpaceError> {
        let url = format!("{}.ping", self.space_url);
        let response = self.send("ping", || self.request(Method::GET, &url))?;
        if response.status() == StatusCode::NOT_FOUND {
            // Probably a page or folder URL: name the space root, but never
            // switch to it, since route state is bound to `space_url`.
            return Err(match self.locate_space_root()? {
                Some(root) => SpaceError::Protocol(format!(
                    "`space_url` is not a SilverBullet space root; the space is at `{root}` (set `space_url` to it and choose the folder with `remote_root`)"
                )),
                None => SpaceError::NotFound,
            });
        }
        if !response.status().is_success() {
            return Err(status_error("ping", &response));
        }
        // A 200 without the header is not a SilverBullet 3 space root (it
        // may be a proxy's page or another server): fail closed.
        let version = response
            .headers()
            .get("x-server-version")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                SpaceError::Protocol(
                    "`space_url` answered /.ping without `X-Server-Version`; it is not a SilverBullet 3 space root"
                        .to_string(),
                )
            })?
            .to_string();
        check_server_version(&version)?;
        Ok(version)
    }

    fn list(&self) -> Result<Vec<SpaceFileMeta>, SpaceError> {
        let url = format!("{}.fs", self.space_url);
        let response = self.send("listing", || {
            self.request(Method::GET, &url)
                .header("Accept", "application/json")
        })?;
        if !response.status().is_success() {
            return Err(status_error("listing", &response));
        }
        let bytes = bounded_body(response, self.options.max_listing_bytes)?;
        let files: Vec<SpaceFileMeta> = serde_json::from_slice(&bytes).map_err(|_| {
            SpaceError::Protocol("SilverBullet returned a malformed /.fs listing".to_string())
        })?;
        if let Some(unsafe_path) = files.iter().find(|file| !is_safe_space_path(&file.name)) {
            return Err(SpaceError::Protocol(format!(
                "SilverBullet listed an unsafe path `{}`",
                unsafe_path.name.escape_debug()
            )));
        }
        Ok(files)
    }

    fn read(&self, path: &str) -> Result<SpaceFile, SpaceError> {
        let url = self.file_url(path);
        let response = self.send("read", || {
            self.request(Method::GET, &url)
                .header("Accept", "application/octet-stream")
        })?;
        if !response.status().is_success() {
            return Err(status_error("read", &response));
        }
        let headers = response.headers().clone();
        let bytes = bounded_body(response, self.options.max_file_bytes)?;
        let revision = content_revision(&bytes);
        if response_revision(&headers).is_some_and(|reported| reported != revision) {
            return Err(SpaceError::Protocol(format!(
                "SilverBullet sent `{}` with a body that does not match its revision",
                path.escape_debug()
            )));
        }
        let content_type = headers
            .get("x-content-type")
            .or_else(|| headers.get(CONTENT_TYPE))
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        Ok(SpaceFile {
            bytes,
            revision,
            content_type,
            last_modified: header_i64(&headers, "x-last-modified"),
        })
    }

    fn write(
        &self,
        path: &str,
        bytes: &[u8],
        condition: &WriteCondition,
    ) -> Result<String, SpaceError> {
        let url = self.file_url(path);
        let written = content_revision(bytes);
        let response = self.send("write", || {
            let request = self
                .request(Method::PUT, &url)
                .header(CONTENT_TYPE, "application/octet-stream")
                .body(bytes.to_vec());
            match condition {
                WriteCondition::Create => request.header("If-None-Match", "*"),
                WriteCondition::Matches(revision) => {
                    request.header("If-Match", etag_for_revision(revision))
                }
            }
        })?;
        if response.status().is_success() {
            return match response_revision(response.headers()) {
                Some(reported) if reported != written => Err(SpaceError::Protocol(format!(
                    "SilverBullet stored `{}` at a revision other than the bytes sent",
                    path.escape_debug()
                ))),
                _ => Ok(written),
            };
        }
        match status_error("write", &response) {
            // A retried write whose first attempt landed finds its own bytes
            // there: that is success, not a conflict.
            SpaceError::PreconditionFailed { current } if current.as_deref() == Some(&written) => {
                Ok(written)
            }
            error => Err(error),
        }
    }

    fn delete(&self, path: &str, revision: &str) -> Result<(), SpaceError> {
        let url = self.file_url(path);
        let response = self.send("delete", || {
            self.request(Method::DELETE, &url)
                .header("If-Match", etag_for_revision(revision))
        })?;
        if response.status().is_success() {
            return Ok(());
        }
        Err(status_error("delete", &response))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    /// Answers each connection with the next canned response and records
    /// the requests.
    fn serve(responses: Vec<Vec<u8>>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().expect("accept");
                seen.lock().unwrap().push(read_request(&mut stream));
                stream.write_all(&response).expect("response");
            }
        });
        (format!("http://{address}/notes"), requests)
    }

    fn read_request(stream: &mut TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let read = stream.read(&mut buffer).expect("request");
            bytes.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&bytes);
            if let Some(end) = text.find("\r\n\r\n") {
                let length = text[..end]
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if bytes.len() >= end + 4 + length {
                    return String::from_utf8_lossy(&bytes).into_owned();
                }
            }
            if read == 0 {
                return String::from_utf8_lossy(&bytes).into_owned();
            }
        }
    }

    fn response(status: &str, headers: &[(&str, String)], body: &[u8]) -> Vec<u8> {
        let mut text = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (name, value) in headers {
            text.push_str(name);
            text.push_str(": ");
            text.push_str(value);
            text.push_str("\r\n");
        }
        text.push_str("\r\n");
        let mut bytes = text.into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    fn client(url: &str) -> HttpSpaceClient {
        HttpSpaceClient::new(
            url,
            "sb-token".to_string(),
            SpaceClientOptions {
                timeout: Duration::from_secs(5),
                max_retries: 1,
                max_listing_bytes: 1024,
                max_file_bytes: 64,
            },
        )
        .expect("client")
    }

    #[test]
    fn ping_reads_and_gates_the_server_version() {
        let (url, requests) = serve(vec![
            response("200 OK", &[("X-Server-Version", "3.0.2".into())], b"OK"),
            response("200 OK", &[("X-Server-Version", "3.2.0".into())], b"OK"),
            response("200 OK", &[], b"OK"),
        ]);
        let client = client(&url);
        assert_eq!(client.server_version().unwrap(), "3.0.2");
        assert!(matches!(
            client.server_version(),
            Err(SpaceError::Incompatible { ref version }) if version == "3.2.0"
        ));
        assert!(matches!(
            client.server_version(),
            Err(SpaceError::Protocol(_))
        ));
        let first = requests.lock().unwrap()[0].clone();
        assert!(first.starts_with("GET /notes/.ping "), "{first}");
        assert!(first
            .to_ascii_lowercase()
            .contains("authorization: bearer sb-token"));
        assert!(first.to_ascii_lowercase().contains("x-sync-mode: true"));
    }

    #[test]
    fn a_page_url_names_the_space_root_above_it() {
        let not_found = || response("404 Not Found", &[], b"");
        let (url, requests) = serve(vec![
            not_found(),
            not_found(),
            response("200 OK", &[("X-Server-Version", "3.0.0".into())], b"OK"),
        ]);
        let page = client(&format!("{url}/Garden/Roses"));
        let Err(SpaceError::Protocol(message)) = page.server_version() else {
            panic!("expected a hint");
        };
        assert!(
            message.contains(&format!("the space is at `{url}/`")),
            "{message}"
        );
        let requests = requests.lock().unwrap();
        assert!(requests[0].starts_with("GET /notes/Garden/Roses/.ping "));
        assert!(requests[1].starts_with("GET /notes/Garden/.ping "));
        assert!(requests[2].starts_with("GET /notes/.ping "));
        drop(requests);

        // A prefix answering without the version header fails closed.
        let (url, _) = serve(vec![not_found(), response("200 OK", &[], b"OK")]);
        let folder = client(&format!("{url}/Garden"));
        assert!(matches!(
            folder.locate_space_root(),
            Err(SpaceError::Protocol(_))
        ));
    }

    #[test]
    fn listings_are_bounded_and_refuse_unsafe_paths() {
        let good = br#"[{"name":"Notes/a b.md","created":1,"lastModified":2,"contentType":"text/markdown","size":3,"perm":"rw"}]"#;
        let unsafe_listing = br#"[{"name":"../escape.md","lastModified":2,"size":3}]"#;
        let (url, _) = serve(vec![
            response("200 OK", &[], good),
            response("200 OK", &[], unsafe_listing),
            response("200 OK", &[], &[b' '; 2048]),
        ]);
        let client = client(&url);
        assert_eq!(client.list().unwrap()[0].name, "Notes/a b.md");
        assert!(matches!(client.list(), Err(SpaceError::Protocol(_))));
        assert!(matches!(
            client.list(),
            Err(SpaceError::TooLarge { limit: 1024 })
        ));
    }

    #[test]
    fn reads_verify_the_body_against_its_revision() {
        let body = b"# Page\n";
        let revision = content_revision(body);
        let (url, requests) = serve(vec![
            response(
                "200 OK",
                &[
                    ("ETag", format!("\"sha256-typed:{revision}\"")),
                    ("X-SilverBullet-Revision", etag_for_revision(&revision)),
                    ("X-Content-Type", "text/markdown".into()),
                    ("X-Last-Modified", "1700".into()),
                ],
                body,
            ),
            response(
                "200 OK",
                &[("ETag", etag_for_revision(&content_revision(b"other")))],
                body,
            ),
            response("200 OK", &[], &[b'x'; 65]),
        ]);
        let client = client(&url);
        let file = client.read("Notes/My Page.md").unwrap();
        assert_eq!(file.bytes, body);
        assert_eq!(file.revision, revision);
        assert_eq!(file.content_type, "text/markdown");
        assert_eq!(file.last_modified, 1700);
        let request = requests.lock().unwrap()[0].clone();
        assert!(
            request.starts_with("GET /notes/.fs/Notes/My%20Page%2Emd "),
            "{request}"
        );
        assert!(request
            .to_ascii_lowercase()
            .contains("accept: application/octet-stream"));
        assert!(matches!(client.read("a.md"), Err(SpaceError::Protocol(_))));
        assert!(matches!(
            client.read("a.md"),
            Err(SpaceError::TooLarge { limit: 64 })
        ));
    }

    #[test]
    fn writes_send_preconditions_and_report_conflicts() {
        let body = b"new";
        let written = content_revision(body);
        let theirs = content_revision(b"theirs");
        let (url, requests) = serve(vec![
            response("200 OK", &[("ETag", etag_for_revision(&written))], b""),
            response(
                "412 Precondition Failed",
                &[("X-SilverBullet-Revision", etag_for_revision(&theirs))],
                b"Precondition Failed",
            ),
            // A retried write that already landed finds its own revision.
            response(
                "412 Precondition Failed",
                &[("ETag", etag_for_revision(&written))],
                b"",
            ),
            response("200 OK", &[], b""),
        ]);
        let client = client(&url);
        assert_eq!(
            client.write("a.md", body, &WriteCondition::Create).unwrap(),
            written
        );
        assert_eq!(
            client.write("a.md", body, &WriteCondition::Matches(written.clone())),
            Err(SpaceError::PreconditionFailed {
                current: Some(theirs)
            })
        );
        assert_eq!(
            client.write("a.md", body, &WriteCondition::Matches("0".repeat(64))),
            Ok(written.clone())
        );
        client.delete("a.md", &written).unwrap();
        let requests = requests.lock().unwrap().clone();
        assert!(requests[0].starts_with("PUT /notes/.fs/a%2Emd "));
        assert!(requests[0]
            .to_ascii_lowercase()
            .contains("if-none-match: *"));
        assert!(requests[1]
            .to_ascii_lowercase()
            .contains(&format!("if-match: \"sha256:{written}\"")));
        assert!(requests[0].ends_with("new"));
        assert!(requests[3].starts_with("DELETE /notes/.fs/a%2Emd "));
    }

    #[test]
    fn errors_never_echo_bodies_and_server_errors_are_retried() {
        let (url, requests) = serve(vec![
            response(
                "503 Service Unavailable",
                &[("Retry-After", "0".into())],
                b"busy",
            ),
            response("500 Internal Server Error", &[], b"token sb-token leaked"),
            response("401 Unauthorized", &[], b"no"),
        ]);
        let client = client(&url);
        let error = client.list().unwrap_err();
        assert!(matches!(error, SpaceError::Transport(_)));
        let message = error.to_string();
        assert!(
            !message.contains("sb-token") && !message.contains("leaked"),
            "{message}"
        );
        assert_eq!(requests.lock().unwrap().len(), 2, "one retry");
        assert_eq!(client.list(), Err(SpaceError::Unauthorized));
    }

    #[test]
    fn rate_limits_are_retried_after_the_servers_delay_then_reported() {
        let listing = br#"[{"name":"a.md","created":1,"lastModified":2,"contentType":"text/markdown","size":3,"perm":"rw"}]"#;
        let limited = || {
            response(
                "429 Too Many Requests",
                &[("Retry-After", "0".into())],
                b"slow down",
            )
        };
        let (url, requests) = serve(vec![
            limited(),
            response("200 OK", &[], listing),
            limited(),
            limited(),
        ]);
        let client = client(&url);
        assert_eq!(client.list().unwrap()[0].name, "a.md");
        assert_eq!(requests.lock().unwrap().len(), 2, "one retry");
        // Past `max_retries`, the rate limit is the run's error.
        let error = client.list().unwrap_err();
        assert!(matches!(error, SpaceError::Transport(_)), "{error:?}");
        assert!(error.to_string().contains("429"), "{error}");
        assert_eq!(requests.lock().unwrap().len(), 4);
    }

    #[test]
    fn the_token_stays_out_of_debug_output() {
        let client = client("http://127.0.0.1:9/notes");
        assert!(!format!("{client:?}").contains("sb-token"));
        assert_eq!(client.space_url(), "http://127.0.0.1:9/notes/");
        assert!(
            HttpSpaceClient::new("http://h/", " ".into(), SpaceClientOptions::default()).is_err()
        );
    }
}
