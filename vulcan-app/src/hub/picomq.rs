//! The `PicoMQ` hub store: records on one `PicoMQ` stream (API of 0.1.3).
//!
//! - append: `POST {stream}` with one `CloudEvents` record per request; the
//!   ack's `Pico-Start-Seq` and `Pico-Next-Seq` are the sequences. Failed or
//!   timed-out appends are retried with the same record, whose id the index
//!   deduplicates (no producer sequences, no `Pico-Match-Seq`).
//! - read: `GET {stream}?seq=n&count=m`, resuming from `Pico-Next-Seq`;
//!   `Pico-Up-To-Date` marks the tail. A read below the first retained
//!   sequence answers 400.
//! - bounds: `HEAD {stream}` (`Pico-Start-Seq`, `Pico-Next-Seq`).
//! - the stream is created with `PUT {stream}` when missing and the token
//!   may create; a hub stream is never deleted (`PicoMQ` has no generation
//!   ids, so a recreated stream would silently restart at 0).

use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, AUTHORIZATION, CONTENT_TYPE};
use reqwest::StatusCode;
use serde_json::Value;
use vulcan_core::HubStoreConfig;

use super::record::HubRecord;
use super::store::{AppendAck, HubStreamStore, ReadBatch, StreamBounds};
use super::HubError;

const CONTENT_TYPE_CLOUDEVENTS: &str = "application/cloudevents+json";
const ATTEMPTS: usize = 3;

pub struct PicoMqStore {
    client: Client,
    url: String,
    token: String,
    identity: String,
}

impl PicoMqStore {
    /// The stream's URL (it holds no credential).
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn from_config(config: &HubStoreConfig) -> Result<Self, HubError> {
        let missing = |key: &str| {
            HubError::Config(format!(
                "hub.store.{key} is required for backend \"picomq\""
            ))
        };
        let base = config.url.as_deref().ok_or_else(|| missing("url"))?;
        let stream = config.stream.as_deref().ok_or_else(|| missing("stream"))?;
        let variable = config
            .token_env
            .as_deref()
            .ok_or_else(|| missing("token_env"))?;
        let token = std::env::var(variable).map_err(|_| {
            HubError::Config(format!(
                "hub.store.token_env names `{variable}`, which is not set in the environment"
            ))
        })?;
        Self::new(base, stream, &token)
    }

    pub fn new(base: &str, stream: &str, token: &str) -> Result<Self, HubError> {
        if !stream.starts_with('/') || stream.contains("..") || stream.contains('?') {
            return Err(HubError::Config(format!(
                "hub.store.stream `{stream}` must be an absolute stream path such as /vulcan/<vault>/hub"
            )));
        }
        let base = base.trim_end_matches('/');
        if !(base.starts_with("https://") || base.starts_with("http://")) {
            return Err(HubError::Config(format!(
                "hub.store.url `{base}` must be an http(s) URL"
            )));
        }
        let client = Client::builder()
            .user_agent(concat!("vulcan/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| HubError::Store(error.to_string()))?;
        let url = format!("{base}{stream}");
        Ok(Self {
            client,
            identity: format!("picomq:{url}"),
            url,
            token: token.to_string(),
        })
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.token)
    }

    /// Creates the stream when it does not exist. A token without `create`
    /// on a pre-provisioned stream is fine.
    fn ensure_stream(&self) -> Result<(), HubError> {
        let response = self
            .client
            .put(&self.url)
            .header(AUTHORIZATION, self.auth())
            .header(CONTENT_TYPE, CONTENT_TYPE_CLOUDEVENTS)
            .send()
            .map_err(|error| self.transport(&error))?;
        match response.status() {
            StatusCode::OK | StatusCode::CREATED | StatusCode::FORBIDDEN => Ok(()),
            StatusCode::CONFLICT => Err(HubError::Store(format!(
                "{} exists with a content type other than {CONTENT_TYPE_CLOUDEVENTS}",
                self.url
            ))),
            _ => Err(self.status_error("create", response)),
        }
    }

    fn append_one(&self, record: &HubRecord) -> Result<AppendAck, HubError> {
        let body =
            serde_json::to_vec(record).map_err(|error| HubError::Internal(error.to_string()))?;
        let mut created = false;
        let mut last_error = None;
        for _ in 0..ATTEMPTS {
            let response = match self
                .client
                .post(&self.url)
                .header(AUTHORIZATION, self.auth())
                .header(CONTENT_TYPE, CONTENT_TYPE_CLOUDEVENTS)
                .body(body.clone())
                .send()
            {
                Ok(response) => response,
                Err(error) => {
                    // Unknown outcome: retrying with the same id is safe.
                    last_error = Some(self.transport(&error));
                    continue;
                }
            };
            match response.status() {
                status if status.is_success() => {
                    let headers = response.headers();
                    let start = header_u64(headers, "pico-start-seq");
                    let next = header_u64(headers, "pico-next-seq");
                    return match (start, next) {
                        (Some(start), Some(next)) => Ok(AppendAck { start, next }),
                        _ => Err(HubError::Store(format!(
                            "{} acknowledged an append without Pico-Start-Seq and Pico-Next-Seq",
                            self.url
                        ))),
                    };
                }
                StatusCode::NOT_FOUND if !created => {
                    self.ensure_stream()?;
                    created = true;
                }
                status if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS => {
                    last_error = Some(self.status_error("append", response));
                }
                _ => return Err(self.status_error("append", response)),
            }
        }
        Err(last_error.unwrap_or_else(|| HubError::Store(format!("{}: append failed", self.url))))
    }

    fn transport(&self, error: &reqwest::Error) -> HubError {
        // reqwest errors may carry the URL but never the token.
        HubError::Store(format!("{}: {error}", self.url))
    }

    fn status_error(&self, what: &str, response: Response) -> HubError {
        let status = response.status();
        let detail = response
            .json::<Value>()
            .ok()
            .and_then(|body| {
                body.get("message")
                    .or_else(|| body.get("error"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        HubError::Store(
            format!("{}: {what} failed with {status} {detail}", self.url)
                .trim_end()
                .to_string(),
        )
    }
}

fn header_u64(headers: &HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

impl HubStreamStore for PicoMqStore {
    fn append(&self, records: &[HubRecord]) -> Result<AppendAck, HubError> {
        let mut first = None;
        let mut next = 0;
        for record in records {
            let ack = self.append_one(record)?;
            first.get_or_insert(ack.start);
            next = ack.next;
        }
        if let Some(start) = first {
            return Ok(AppendAck { start, next });
        }
        let bounds = self.bounds()?;
        Ok(AppendAck {
            start: bounds.next,
            next: bounds.next,
        })
    }

    fn read(&self, from: u64, limit: usize) -> Result<ReadBatch, HubError> {
        let response = self
            .client
            .get(&self.url)
            .header(AUTHORIZATION, self.auth())
            .query(&[
                ("seq", from.to_string()),
                ("count", limit.max(1).to_string()),
            ])
            .send()
            .map_err(|error| self.transport(&error))?;
        match response.status() {
            StatusCode::BAD_REQUEST => {
                let bounds = self.bounds()?;
                if from < bounds.start {
                    return Err(HubError::Trimmed);
                }
                return Err(self.status_error("read", response));
            }
            StatusCode::NOT_FOUND | StatusCode::NO_CONTENT => {
                return Ok(ReadBatch {
                    records: Vec::new(),
                    next: from,
                    up_to_date: true,
                })
            }
            status if !status.is_success() => return Err(self.status_error("read", response)),
            _ => {}
        }
        let headers = response.headers().clone();
        let entries: Vec<Value> = response.json().map_err(|error| {
            HubError::Store(format!("{}: unreadable records: {error}", self.url))
        })?;
        let mut records = Vec::with_capacity(entries.len());
        let mut last = None;
        for entry in entries {
            let sequence = entry
                .get("seq")
                .and_then(Value::as_u64)
                .ok_or_else(|| HubError::Store(format!("{}: a record without seq", self.url)))?;
            let body = match entry.get("body") {
                Some(Value::String(text)) => {
                    serde_json::from_str::<Value>(text).map_err(|error| {
                        HubError::Store(format!(
                            "{} record {sequence}: body is not JSON: {error}",
                            self.url
                        ))
                    })?
                }
                Some(value @ Value::Object(_)) => value.clone(),
                _ => {
                    return Err(HubError::Store(format!(
                        "{} record {sequence} has no JSON body",
                        self.url
                    )))
                }
            };
            let record: HubRecord = serde_json::from_value(body).map_err(|error| {
                HubError::Store(format!(
                    "{} record {sequence} is not a hub record: {error}",
                    self.url
                ))
            })?;
            last = Some(sequence);
            records.push((sequence, record));
        }
        let next = header_u64(&headers, "pico-next-seq")
            .or_else(|| last.map(|sequence| sequence + 1))
            .unwrap_or(from);
        let up_to_date = headers
            .get("pico-up-to-date")
            .and_then(|value| value.to_str().ok())
            .map_or(records.is_empty(), |value| {
                value.eq_ignore_ascii_case("true")
            });
        Ok(ReadBatch {
            records,
            next,
            up_to_date,
        })
    }

    fn bounds(&self) -> Result<StreamBounds, HubError> {
        let response = self
            .client
            .head(&self.url)
            .header(AUTHORIZATION, self.auth())
            .send()
            .map_err(|error| self.transport(&error))?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(StreamBounds { start: 0, next: 0 }),
            status if status.is_success() => {
                let headers = response.headers();
                Ok(StreamBounds {
                    start: header_u64(headers, "pico-start-seq").unwrap_or(0),
                    next: header_u64(headers, "pico-next-seq").ok_or_else(|| {
                        HubError::Store(format!("{}: HEAD without Pico-Next-Seq", self.url))
                    })?,
                })
            }
            _ => Err(self.status_error("head", response)),
        }
    }

    fn identity(&self) -> String {
        self.identity.clone()
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A minimal `PicoMQ` 0.1.3 stand-in for one stream, enough for the store
    //! contract: PUT, POST (one record), GET with seq and count, HEAD.

    use std::fmt::Write as _;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::thread;

    #[derive(Default)]
    pub struct FakeState {
        pub exists: bool,
        pub records: Vec<String>,
        pub start: u64,
        /// Fail the next N appends after writing them (lost acks).
        pub lose_acks: usize,
    }

    pub struct FakePicoMq {
        pub url: String,
        pub state: Arc<Mutex<FakeState>>,
    }

    impl FakePicoMq {
        pub fn start(token: &'static str) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let state = Arc::new(Mutex::new(FakeState::default()));
            let shared = Arc::clone(&state);
            thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let shared = Arc::clone(&shared);
                    thread::spawn(move || serve(stream, &shared, token));
                }
            });
            Self { url, state }
        }
    }

    #[allow(clippy::needless_pass_by_value)] // the thread owns its stream
    fn serve(stream: TcpStream, state: &Mutex<FakeState>, token: &str) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or_default().to_string();
            let target = parts.next().unwrap_or_default().to_string();
            let mut length = 0;
            let mut authorized = false;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap_or((header, ""));
                let name = name.to_ascii_lowercase();
                if name == "content-length" {
                    length = value.trim().parse().unwrap_or(0);
                }
                if name == "authorization" && value.trim() == format!("Bearer {token}") {
                    authorized = true;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let (status, headers, payload) = if authorized {
                respond(&method, &target, &body, state)
            } else {
                (
                    401,
                    Vec::new(),
                    "{\"error\":\"unauthenticated\"}".to_string(),
                )
            };
            let mut response = format!(
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\ncontent-type: application/json\r\n",
                if method == "HEAD" { 0 } else { payload.len() }
            );
            for (name, value) in headers {
                let _ = write!(response, "{name}: {value}\r\n");
            }
            response.push_str("\r\n");
            if method != "HEAD" {
                response.push_str(&payload);
            }
            let mut writer = stream.try_clone().unwrap();
            if writer.write_all(response.as_bytes()).is_err() {
                return;
            }
        }
    }

    fn respond(
        method: &str,
        target: &str,
        body: &[u8],
        state: &Mutex<FakeState>,
    ) -> (u16, Vec<(String, String)>, String) {
        let mut state = state.lock().unwrap();
        let next = state.start + state.records.len() as u64;
        match method {
            "PUT" => {
                let created = !state.exists;
                state.exists = true;
                (if created { 201 } else { 200 }, Vec::new(), String::new())
            }
            _ if !state.exists => (404, Vec::new(), "{\"error\":\"not_found\"}".to_string()),
            "HEAD" => (
                200,
                vec![
                    ("pico-start-seq".to_string(), state.start.to_string()),
                    ("pico-next-seq".to_string(), next.to_string()),
                ],
                String::new(),
            ),
            "POST" => {
                state
                    .records
                    .push(String::from_utf8(body.to_vec()).unwrap());
                if state.lose_acks > 0 {
                    state.lose_acks -= 1;
                    return (503, Vec::new(), "{\"error\":\"unavailable\"}".to_string());
                }
                (
                    200,
                    vec![
                        ("pico-start-seq".to_string(), next.to_string()),
                        ("pico-next-seq".to_string(), (next + 1).to_string()),
                    ],
                    String::new(),
                )
            }
            "GET" => {
                let query = target.split_once('?').map_or("", |(_, query)| query);
                let mut seq = 0;
                let mut count = 100;
                for pair in query.split('&') {
                    match pair.split_once('=') {
                        Some(("seq", value)) => seq = value.parse().unwrap_or(0),
                        Some(("count", value)) => count = value.parse().unwrap_or(100),
                        _ => {}
                    }
                }
                if seq < state.start {
                    return (400, Vec::new(), "{\"error\":\"bad_request\"}".to_string());
                }
                let first = usize::try_from(seq - state.start).unwrap();
                let entries: Vec<serde_json::Value> = state
                    .records
                    .iter()
                    .enumerate()
                    .skip(first)
                    .take(count)
                    .map(|(index, body)| {
                        serde_json::json!({
                            "seq": state.start + index as u64,
                            "timestamp": 0,
                            "body": body,
                        })
                    })
                    .collect();
                let resume = seq + entries.len() as u64;
                (
                    200,
                    vec![
                        ("pico-next-seq".to_string(), resume.to_string()),
                        ("pico-up-to-date".to_string(), (resume >= next).to_string()),
                    ],
                    serde_json::to_string(&entries).unwrap(),
                )
            }
            _ => (405, Vec::new(), String::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakePicoMq;
    use super::*;
    use crate::hub::store::tests::{record, store_contract};

    #[test]
    fn picomq_store_meets_the_store_contract() {
        let fake = FakePicoMq::start("secret");
        let store = PicoMqStore::new(&fake.url, "/vulcan/test/hub", "secret").unwrap();
        store_contract(&store);
        assert!(fake.state.lock().unwrap().exists);
        assert_eq!(
            store.identity(),
            format!("picomq:{}/vulcan/test/hub", fake.url)
        );
    }

    #[test]
    fn picomq_store_retries_lost_acks_and_reports_trims() {
        let fake = FakePicoMq::start("secret");
        let store = PicoMqStore::new(&fake.url, "/vulcan/test/hub", "secret").unwrap();
        fake.state.lock().unwrap().lose_acks = 1;
        let ack = store.append(&[record("a")]).unwrap();
        // The lost ack wrote the record once; the retry wrote it again, so
        // the stream holds a duplicate the index will drop by id.
        assert_eq!(ack, AppendAck { start: 1, next: 2 });
        let batch = store.read(0, 10).unwrap();
        assert_eq!(batch.records.len(), 2);
        assert_eq!(batch.records[0].1.id, batch.records[1].1.id);

        fake.state.lock().unwrap().start = 5;
        assert_eq!(store.read(0, 10), Err(HubError::Trimmed));
    }

    #[test]
    fn picomq_store_refuses_bad_tokens_and_paths() {
        let fake = FakePicoMq::start("secret");
        let store = PicoMqStore::new(&fake.url, "/vulcan/test/hub", "wrong").unwrap();
        let error = store.append(&[record("a")]).unwrap_err().to_string();
        assert!(error.contains("401"), "{error}");
        assert!(!error.contains("wrong"));
        assert!(PicoMqStore::new(&fake.url, "relative", "t").is_err());
        assert!(PicoMqStore::new("ftp://x", "/s", "t").is_err());
    }
}
