//! The requester's side of hub pairing (`docs/design/hub-pairing.md` §3):
//! `vulcan hub pair` asks a named remote for a service token, shows the code
//! an operator enters on the web app's Pair page, polls until the request is
//! decided, and writes the token to its file. The token is never printed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::HubError;

/// What `vulcan hub pair` asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairingRequest {
    pub name: String,
    pub profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
    /// An expiry preset such as `90d` or `1y`; the remote's default when
    /// `None`.
    #[serde(rename = "expires", skip_serializing_if = "Option::is_none")]
    pub expiry: Option<String>,
    /// What the requester calls itself, shown on the Pair page as
    /// self-declared.
    #[serde(rename = "host", skip_serializing_if = "Option::is_none")]
    pub host_label: Option<String>,
}

/// The remote's answer to a request.
#[derive(Deserialize)]
pub struct PairingCode {
    /// Held in memory only; never shown.
    device_code: String,
    pub user_code: String,
    pub verification_uri: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
}

impl std::fmt::Debug for PairingCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PairingCode")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

/// How long past a request's expiry an approved request stays redeemable
/// and a redeemed token stays for one re-fetch (the remote's
/// `REDEMPTION_SECONDS`): a poll whose answer was lost is retried that long.
pub const REDEMPTION_WINDOW: Duration = Duration::from_mins(2);
/// The longest wait between polls, whatever the remote says.
pub const MAX_INTERVAL_SECONDS: u64 = 60;

/// How a poll went.
#[derive(Debug, PartialEq, Eq)]
pub enum PollAnswer {
    Pending,
    SlowDown,
    /// No usable answer (the remote unreachable, a 5xx or a 429, or an
    /// answer lost on the way): poll again. The redemption may have
    /// happened, and a poll within the redemption window fetches its token.
    Retry(String),
    /// The token, which the caller writes and never shows.
    Token(PairedToken),
}

/// A token as received; its `Debug` hides it.
#[derive(PartialEq, Eq)]
pub struct PairedToken(String);

impl PairedToken {
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for PairedToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PairedToken(<redacted>)")
    }
}

/// A named remote's pairing endpoints.
pub struct PairingClient {
    #[cfg(feature = "web")]
    client: reqwest::blocking::Client,
    pair: String,
}

impl PairingClient {
    /// `endpoint` is the remote's MCP endpoint URL (`https://host/mcp`, as
    /// in `[hub.remote] url`); HTTPS, or HTTP to a loopback address.
    pub fn new(endpoint: &str) -> Result<Self, HubError> {
        super::remote::check_endpoint(endpoint)?;
        #[cfg(not(feature = "web"))]
        {
            let _ = endpoint;
            Err(HubError::Config(
                "this build has no HTTP client (the `web` feature), so it cannot pair".to_string(),
            ))
        }
        #[cfg(feature = "web")]
        {
            let client = reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(super::remote::DEFAULT_TIMEOUT)
                .build()
                .map_err(|error| HubError::Internal(error.to_string()))?;
            Ok(Self {
                client,
                pair: format!("{}/pair", endpoint.trim_end_matches('/')),
            })
        }
    }

    /// Asks for a token; the answer carries the code to show.
    pub fn request(&self, request: &PairingRequest) -> Result<PairingCode, HubError> {
        let body =
            serde_json::to_value(request).map_err(|error| HubError::Internal(error.to_string()))?;
        let (status, answer) = self.post(&self.pair, &body)?;
        if status == 200 {
            return serde_json::from_value(answer)
                .map_err(|error| HubError::Internal(format!("the remote's answer: {error}")));
        }
        Err(refusal(status, &answer))
    }

    /// Polls once for `code`'s decision.
    /// Polls once for `code`'s decision. Only `access_denied`,
    /// `expired_token` and `invalid_request` end the wait; anything else
    /// that is not a token is [`PollAnswer::Retry`].
    pub fn poll(&self, code: &PairingCode) -> Result<PollAnswer, HubError> {
        let body = serde_json::json!({ "device_code": code.device_code });
        let (status, answer) = match self.post(&format!("{}/token", self.pair), &body) {
            Ok(answered) => answered,
            Err(error) => return Ok(PollAnswer::Retry(error.to_string())),
        };
        if status == 200 {
            return Ok(answer
                .get("access_token")
                .and_then(Value::as_str)
                .map_or_else(
                    || PollAnswer::Retry("the remote sent no token".to_string()),
                    |token| PollAnswer::Token(PairedToken(token.to_string())),
                ));
        }
        let told = description(&answer).map_or_else(String::new, |text| format!(": {text}"));
        match answer.get("error").and_then(Value::as_str) {
            Some("authorization_pending") => Ok(PollAnswer::Pending),
            Some("slow_down") => Ok(PollAnswer::SlowDown),
            Some("access_denied") => Err(HubError::PermissionDenied(format!(
                "the request was rejected{told}"
            ))),
            Some("expired_token") => Err(HubError::Conflict(
                "the request expired before it was approved; ask again".to_string(),
            )),
            Some("invalid_request") => Err(HubError::Invalid(format!(
                "the remote refused the poll{told}"
            ))),
            _ => Ok(PollAnswer::Retry(format!(
                "the remote answered {status}{told}"
            ))),
        }
    }

    /// Polls every `code.interval` seconds (longer after `slow_down`, at
    /// most [`MAX_INTERVAL_SECONDS`]) until the request is decided, calling
    /// `sleep` between polls. Unusable answers are retried until the
    /// request's expiry plus [`REDEMPTION_WINDOW`] has passed, counted here
    /// whatever the remote says.
    pub fn wait(
        &self,
        code: &PairingCode,
        mut sleep: impl FnMut(Duration),
    ) -> Result<PairedToken, HubError> {
        let deadline = Duration::from_secs(code.expires_in.min(60 * 60)) + REDEMPTION_WINDOW;
        let started = std::time::Instant::now();
        let mut slept = Duration::ZERO;
        let mut interval = code.interval.clamp(1, MAX_INTERVAL_SECONDS);
        loop {
            sleep(Duration::from_secs(interval));
            slept += Duration::from_secs(interval);
            let last_retry = match self.poll(code)? {
                PollAnswer::Pending => None,
                PollAnswer::SlowDown => {
                    interval = (interval + 5).min(MAX_INTERVAL_SECONDS);
                    None
                }
                PollAnswer::Retry(reason) => Some(reason),
                PollAnswer::Token(token) => return Ok(token),
            };
            if slept.max(started.elapsed()) >= deadline {
                return Err(HubError::Conflict(match last_retry {
                    Some(reason) => format!(
                        "gave up waiting for the remote ({reason}); if the request was approved, its grant exists without a token here: ask an operator to revoke it"
                    ),
                    None => "the request expired before it was approved; ask again".to_string(),
                }));
            }
        }
    }

    #[cfg(feature = "web")]
    fn post(&self, url: &str, body: &Value) -> Result<(u16, Value), HubError> {
        let response = self
            .client
            .post(url)
            .header("accept", "application/json")
            .json(body)
            .send()
            .map_err(|error| HubError::Internal(format!("cannot reach the remote: {error}")))?;
        let status = response.status().as_u16();
        let answer = response.json::<Value>().unwrap_or(Value::Null);
        Ok((status, answer))
    }

    #[cfg(not(feature = "web"))]
    fn post(&self, _url: &str, _body: &Value) -> Result<(u16, Value), HubError> {
        let _ = &self.pair;
        Err(HubError::Config("no HTTP client".to_string()))
    }
}

/// The remote's explanation, without control characters.
fn description(answer: &Value) -> Option<String> {
    answer
        .get("error_description")
        .and_then(Value::as_str)
        .map(printable)
}

/// `text` from a remote without control characters (terminal escapes,
/// line breaks), for printing.
#[must_use]
pub fn printable(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .collect()
}

fn refusal(status: u16, answer: &Value) -> HubError {
    let code = answer.get("error").and_then(Value::as_str).unwrap_or("");
    let text = description(answer).unwrap_or_else(|| format!("the remote answered {status}"));
    match (status, code) {
        (404, "pairing_unavailable") => HubError::NotFound(text),
        (404, _) => HubError::NotFound(format!(
            "this remote offers no pairing (an older Vulcan, or not a named remote): {text}"
        )),
        (429, _) => HubError::RateLimited {
            message: text,
            retry_after: "later".to_string(),
        },
        _ => HubError::Invalid(text),
    }
}

/// Refuses a token file that exists already: pairing never overwrites one.
pub fn check_token_file(path: &Path) -> Result<(), HubError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Err(HubError::Conflict(format!(
            "the token file {} exists already; pairing never overwrites a token file",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(HubError::Config(format!(
            "cannot write the token file {}: {error}",
            path.display()
        ))),
    }
}

/// Checks before asking that the token can be written at `path`: it does
/// not exist, and its directory exists (created if need be) and takes a
/// temporary file. A path found unwritable only after approval would lose
/// the token and use up the name.
pub fn prepare_token_file(path: &Path) -> Result<(), HubError> {
    check_token_file(path)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let unwritable = |error: std::io::Error| {
        HubError::Config(format!(
            "cannot write the token file {}: {error}",
            path.display()
        ))
    };
    std::fs::create_dir_all(parent).map_err(unwritable)?;
    tempfile::NamedTempFile::new_in(parent)
        .map(drop)
        .map_err(unwritable)
}

/// Writes `token` to `path`: a temporary file renamed into place, owner-only
/// (mode 0600 on Unix), never over an existing file.
pub fn write_token_file(path: &Path, token: &PairedToken) -> Result<(), HubError> {
    let written = vulcan_core::durable::create_new(
        path,
        format!("{}\n", token.expose()).as_bytes(),
        vulcan_core::durable::Durability::Full,
    )
    .map_err(|error| HubError::Internal(format!("{}: {error}", path.display())))?;
    if written {
        Ok(())
    } else {
        check_token_file(path)
    }
}

/// The token in a `[hub.remote] token_file`, as `vulcan hub pair` wrote it.
pub fn token_from_file(path: &Path) -> Result<String, HubError> {
    let bytes = vulcan_core::durable::read_bounded(path, 4_096)
        .map_err(|error| {
            HubError::Config(format!("the hub token file {}: {error}", path.display()))
        })?
        .ok_or_else(|| {
            HubError::Config(format!(
                "the hub token file {} does not exist; pair with `vulcan hub pair` first",
                path.display()
            ))
        })?;
    let token = String::from_utf8_lossy(&bytes).trim().to_string();
    if token.is_empty() {
        return Err(HubError::Config(format!(
            "the hub token file {} is empty",
            path.display()
        )));
    }
    Ok(token)
}

/// A token file path as configured: `~/` is the home directory.
#[must_use]
pub fn expand_token_file(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").map_or_else(
            || PathBuf::from(path),
            |home| PathBuf::from(home).join(rest),
        ),
        None => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_file_is_written_once_owner_only_and_read_back() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("tokens/hub.token");
        check_token_file(&path).unwrap();
        write_token_file(&path, &PairedToken("vst_a_b".into())).unwrap();
        assert_eq!(token_from_file(&path).unwrap(), "vst_a_b");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Never over an existing file.
        assert!(check_token_file(&path).is_err());
        assert!(write_token_file(&path, &PairedToken("vst_c_d".into())).is_err());
        assert_eq!(token_from_file(&path).unwrap(), "vst_a_b");
        // No temporary file is left beside it.
        let names = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(names, 1);
        assert!(format!("{:?}", PairedToken("vst_secret".into())).contains("redacted"));
        assert!(token_from_file(&temporary.path().join("missing")).is_err());
    }

    #[test]
    fn requests_serialize_as_the_endpoint_takes_them() {
        let request = PairingRequest {
            name: "sprite-a".into(),
            profile: "agent".into(),
            vault: None,
            expiry: Some("1y".into()),
            host_label: Some("sprite-7".into()),
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({ "name": "sprite-a", "profile": "agent", "expires": "1y", "host": "sprite-7" })
        );
        assert_eq!(expand_token_file("/a/b"), PathBuf::from("/a/b"));
    }

    /// A stand-in remote answering one request per connection, in order:
    /// `None` reads the request and drops the connection unanswered, as a
    /// lost answer. Returns its address and the paths and bodies it read.
    #[cfg(feature = "web")]
    fn stand_in(
        answers: Vec<Option<(u16, Value)>>,
    ) -> (
        std::net::SocketAddr,
        std::thread::JoinHandle<Vec<(String, String)>>,
    ) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut bodies = Vec::new();
            for answer in answers {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut length = 0;
                let mut path = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if path.is_empty() {
                        path = line
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or_default()
                            .to_string();
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                bodies.push((path, String::from_utf8(body).unwrap()));
                let Some((status, answer)) = answer else {
                    continue;
                };
                let text = answer.to_string();
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                )
                .unwrap();
            }
            bodies
        });
        (address, server)
    }

    #[cfg(feature = "web")]
    #[allow(clippy::unnecessary_wraps)] // an answer of the stand-in's list
    fn issued(expires_in: u64, interval: u64) -> Option<(u16, Value)> {
        Some((
            200,
            serde_json::json!({ "device_code": "dc", "user_code": "WDJB-MJHT", "verification_uri": "https://x/app/pair", "expires_in": expires_in, "interval": interval }),
        ))
    }

    #[cfg(feature = "web")]
    #[allow(clippy::unnecessary_wraps)] // an answer of the stand-in's list
    fn error(status: u16, code: &str) -> Option<(u16, Value)> {
        Some((
            status,
            serde_json::json!({ "error": code, "error_description": format!("\u{1b}[31m{code}\n") }),
        ))
    }

    #[cfg(feature = "web")]
    fn request() -> PairingRequest {
        PairingRequest {
            name: "sprite-a".into(),
            profile: "agent".into(),
            vault: None,
            expiry: None,
            host_label: None,
        }
    }

    #[cfg(feature = "web")]
    #[test]
    fn the_client_asks_polls_slows_down_and_receives_the_token() {
        let token = Some((
            200,
            serde_json::json!({ "access_token": "vst_x_y", "token_type": "Bearer" }),
        ));
        let (address, server) = stand_in(vec![
            issued(600, 5),
            error(400, "authorization_pending"),
            error(400, "slow_down"),
            token,
        ]);
        let client = PairingClient::new(&format!("http://{address}/mcp")).unwrap();
        let code = client.request(&request()).unwrap();
        assert_eq!(code.user_code, "WDJB-MJHT");
        assert!(!format!("{code:?}").contains("dc"));
        let mut sleeps = Vec::new();
        let token = client
            .wait(&code, |duration| sleeps.push(duration.as_secs()))
            .unwrap();
        assert_eq!(token.expose(), "vst_x_y");
        assert_eq!(sleeps, [5, 5, 10]);
        let bodies = server.join().unwrap();
        assert_eq!(bodies[0].0, "/mcp/pair");
        assert_eq!(
            bodies[1],
            (
                "/mcp/pair/token".to_string(),
                "{\"device_code\":\"dc\"}".to_string()
            )
        );
    }

    #[cfg(feature = "web")]
    #[test]
    fn a_lost_redemption_answer_is_fetched_again_through_errors() {
        // The poll that redeemed the grant loses its answer; the remote then
        // fails twice before the re-fetch returns the token it kept.
        let token = Some((
            200,
            serde_json::json!({ "access_token": "vst_kept", "token_type": "Bearer" }),
        ));
        let (address, server) = stand_in(vec![
            issued(600, 5),
            error(400, "authorization_pending"),
            None,
            Some((503, Value::Null)),
            error(429, "too_many_requests"),
            Some((502, serde_json::json!({ "error": "bad_gateway" }))),
            token,
        ]);
        let client = PairingClient::new(&format!("http://{address}/mcp")).unwrap();
        let code = client.request(&request()).unwrap();
        let token = client.wait(&code, |_| {}).unwrap();
        assert_eq!(token.expose(), "vst_kept");
        assert_eq!(server.join().unwrap().len(), 7);
    }

    #[cfg(feature = "web")]
    #[test]
    fn rejection_expiry_and_refusals_end_the_wait_and_the_deadline_holds() {
        for (code, expected) in [
            ("access_denied", "rejected"),
            ("expired_token", "expired"),
            ("invalid_request", "refused"),
        ] {
            let (address, server) = stand_in(vec![issued(600, 5), error(400, code)]);
            let client = PairingClient::new(&format!("http://{address}/mcp")).unwrap();
            let pairing = client.request(&request()).unwrap();
            let failure = client.wait(&pairing, |_| {}).unwrap_err().to_string();
            assert!(failure.contains(expected), "{failure}");
            // Server text is printed without control characters.
            assert!(
                !failure.contains('\u{1b}') && !failure.contains('\n'),
                "{failure:?}"
            );
            server.join().unwrap();
        }
        // A remote that never decides: given up after the expiry and the
        // redemption window, counted locally; a huge interval is capped.
        let polls = (10 + 120) / 60 + 1;
        let mut answers = vec![issued(10, 500)];
        answers.extend((0..polls).map(|_| error(400, "authorization_pending")));
        let (address, server) = stand_in(answers);
        let client = PairingClient::new(&format!("http://{address}/mcp")).unwrap();
        let pairing = client.request(&request()).unwrap();
        let mut sleeps = Vec::new();
        let failure = client
            .wait(&pairing, |duration| sleeps.push(duration.as_secs()))
            .unwrap_err()
            .to_string();
        assert!(failure.contains("expired"), "{failure}");
        assert!(sleeps
            .iter()
            .all(|seconds| *seconds == MAX_INTERVAL_SECONDS));
        assert_eq!(sleeps.len(), polls);
        server.join().unwrap();
    }

    #[test]
    fn an_unwritable_token_path_is_found_before_asking() {
        let temporary = tempfile::tempdir().unwrap();
        let fresh = temporary.path().join("new/dir/hub.token");
        prepare_token_file(&fresh).unwrap();
        assert!(fresh.parent().unwrap().is_dir());
        assert_eq!(
            std::fs::read_dir(fresh.parent().unwrap()).unwrap().count(),
            0
        );
        let blocked = temporary.path().join("file");
        std::fs::write(&blocked, "x").unwrap();
        assert!(prepare_token_file(&blocked.join("hub.token")).is_err());
        assert_eq!(printable("a\u{1b}[2Jb\r\n"), "a[2Jb");
    }
}
