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

/// How a poll went.
#[derive(Debug, PartialEq, Eq)]
pub enum PollAnswer {
    Pending,
    SlowDown,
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
    pub fn poll(&self, code: &PairingCode) -> Result<PollAnswer, HubError> {
        let body = serde_json::json!({ "device_code": code.device_code });
        let (status, answer) = self.post(&format!("{}/token", self.pair), &body)?;
        if status == 200 {
            return answer
                .get("access_token")
                .and_then(Value::as_str)
                .map(|token| PollAnswer::Token(PairedToken(token.to_string())))
                .ok_or_else(|| HubError::Internal("the remote sent no token".to_string()));
        }
        match answer.get("error").and_then(Value::as_str) {
            Some("authorization_pending") => Ok(PollAnswer::Pending),
            Some("slow_down") => Ok(PollAnswer::SlowDown),
            Some("access_denied") => Err(HubError::PermissionDenied(format!(
                "the request was rejected{}",
                description(&answer).map_or_else(String::new, |text| format!(": {text}"))
            ))),
            Some("expired_token") => Err(HubError::Conflict(
                "the request expired before it was approved; ask again".to_string(),
            )),
            _ => Err(refusal(status, &answer)),
        }
    }

    /// Polls every `code.interval` seconds (longer after `slow_down`) until
    /// the request is decided, calling `sleep` between polls.
    pub fn wait(
        &self,
        code: &PairingCode,
        mut sleep: impl FnMut(Duration),
    ) -> Result<PairedToken, HubError> {
        let mut interval = code.interval.max(1);
        loop {
            sleep(Duration::from_secs(interval));
            match self.poll(code)? {
                PollAnswer::Pending => {}
                PollAnswer::SlowDown => interval += 5,
                PollAnswer::Token(token) => return Ok(token),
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

fn description(answer: &Value) -> Option<&str> {
    answer.get("error_description").and_then(Value::as_str)
}

fn refusal(status: u16, answer: &Value) -> HubError {
    let code = answer.get("error").and_then(Value::as_str).unwrap_or("");
    let text =
        description(answer).map_or_else(|| format!("the remote answered {status}"), str::to_string);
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
        Err(error) => Err(HubError::Internal(format!("{}: {error}", path.display()))),
    }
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

    #[cfg(feature = "web")]
    #[test]
    fn the_client_asks_polls_slows_down_and_receives_the_token() {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let answers = vec![
            (
                200,
                serde_json::json!({ "device_code": "dc", "user_code": "WDJB-MJHT", "verification_uri": "https://x/app/pair", "expires_in": 600, "interval": 5 }),
            ),
            (400, serde_json::json!({ "error": "authorization_pending" })),
            (400, serde_json::json!({ "error": "slow_down" })),
            (
                200,
                serde_json::json!({ "access_token": "vst_x_y", "token_type": "Bearer" }),
            ),
        ];
        let server = std::thread::spawn(move || {
            let mut bodies = Vec::new();
            for (status, answer) in answers {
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
        let client = PairingClient::new(&format!("http://{address}/mcp")).unwrap();
        let code = client
            .request(&PairingRequest {
                name: "sprite-a".into(),
                profile: "agent".into(),
                vault: None,
                expiry: None,
                host_label: None,
            })
            .unwrap();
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
}
