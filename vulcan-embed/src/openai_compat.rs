use crate::provider::{
    EmbeddingError, EmbeddingInput, EmbeddingProvider, EmbeddingResult, ModelMetadata,
};
use base64::Engine as _;
use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const DEFAULT_MAX_BATCH_SIZE: usize = 32;
const DEFAULT_MAX_CONCURRENCY: usize = 4;
const DEFAULT_MAX_INPUT_TOKENS: usize = 8_192;
const DEFAULT_MAX_RETRIES: usize = 3;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
const DEFAULT_RETRY_BASE_DELAY_MS: u64 = 100;

#[derive(Debug, Clone)]
pub struct OpenAICompatibleConfig {
    pub provider_name: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub model_name: String,
    pub normalized: bool,
    pub max_batch_size: usize,
    pub max_input_tokens: usize,
    pub max_concurrency: usize,
    pub max_retries: usize,
    pub request_timeout: Duration,
    pub retry_base_delay: Duration,
}

impl Default for OpenAICompatibleConfig {
    fn default() -> Self {
        Self {
            provider_name: "openai-compatible".to_string(),
            base_url: "http://localhost:11434/v1".to_string(),
            api_key: None,
            model_name: "text-embedding-3-small".to_string(),
            normalized: true,
            max_batch_size: DEFAULT_MAX_BATCH_SIZE,
            max_input_tokens: DEFAULT_MAX_INPUT_TOKENS,
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
            max_retries: DEFAULT_MAX_RETRIES,
            request_timeout: Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS),
            retry_base_delay: Duration::from_millis(DEFAULT_RETRY_BASE_DELAY_MS),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenAICompatibleProvider {
    client: Client,
    endpoint_url: reqwest::Url,
    api_key: Option<String>,
    metadata: Arc<Mutex<ModelMetadata>>,
    max_concurrency: usize,
    max_retries: usize,
    retry_base_delay: Duration,
    /// Set once the endpoint refused `encoding_format`; vectors are then
    /// asked for as JSON numbers.
    floats_only: Arc<AtomicBool>,
}

impl OpenAICompatibleProvider {
    pub fn new(config: OpenAICompatibleConfig) -> Result<Self, String> {
        let mut endpoint_url = reqwest::Url::parse(&config.base_url)
            .map_err(|error| format!("invalid embeddings base URL: {error}"))?;
        if !matches!(endpoint_url.scheme(), "http" | "https")
            || endpoint_url.host_str().is_none()
            || !endpoint_url.username().is_empty()
            || endpoint_url.password().is_some()
            || endpoint_url.query().is_some()
            || endpoint_url.fragment().is_some()
        {
            return Err(
                "embeddings base URL must be an absolute HTTP(S) URL without credentials, query, or fragment"
                    .to_string(),
            );
        }
        if config.api_key.is_some() && !credential_transport_is_secure(&endpoint_url) {
            return Err(
                "embedding API keys require HTTPS unless the endpoint uses loopback HTTP"
                    .to_string(),
            );
        }
        let path = endpoint_url.path().trim_end_matches('/');
        endpoint_url.set_path(&format!("{path}/embeddings"));

        let client = Client::builder()
            .timeout(config.request_timeout)
            .redirect(if config.api_key.is_some() {
                reqwest::redirect::Policy::none()
            } else {
                reqwest::redirect::Policy::limited(10)
            })
            .build()
            .map_err(|error| format!("failed to build embeddings HTTP client: {error}"))?;

        Ok(Self {
            client,
            endpoint_url,
            api_key: config.api_key,
            metadata: Arc::new(Mutex::new(ModelMetadata {
                provider_name: config.provider_name,
                model_name: config.model_name,
                dimensions: 0,
                normalized: config.normalized,
                max_batch_size: config.max_batch_size.max(1),
                max_concurrency: config.max_concurrency.max(1),
                max_input_tokens: config.max_input_tokens.max(1),
            })),
            max_concurrency: config.max_concurrency.max(1),
            max_retries: config.max_retries.max(1),
            retry_base_delay: config.retry_base_delay,
            floats_only: Arc::new(AtomicBool::new(false)),
        })
    }
}

fn credential_transport_is_secure(endpoint: &reqwest::Url) -> bool {
    endpoint.scheme() == "https"
        || (endpoint.scheme() == "http"
            && endpoint.host_str().is_some_and(|host| {
                host.eq_ignore_ascii_case("localhost")
                    || host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .parse::<IpAddr>()
                        .is_ok_and(|address| address.is_loopback())
            }))
}

impl EmbeddingProvider for OpenAICompatibleProvider {
    fn metadata(&self) -> ModelMetadata {
        self.metadata
            .lock()
            .expect("provider metadata mutex should not be poisoned")
            .clone()
    }

    fn embed_batch(&self, inputs: &[EmbeddingInput]) -> Vec<EmbeddingResult> {
        if inputs.is_empty() {
            return Vec::new();
        }

        let batch_size = self.metadata().max_batch_size;
        let batches = inputs.chunks(batch_size).collect::<Vec<_>>();
        let mut completed_batches = Vec::with_capacity(batches.len());

        for batch_group in batches.chunks(self.max_concurrency) {
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(batch_group.len());

                for (group_index, batch) in batch_group.iter().enumerate() {
                    let client = self.client.clone();
                    let endpoint_url = self.endpoint_url.clone();
                    let api_key = self.api_key.clone();
                    let model_name = self.metadata().model_name;
                    let max_retries = self.max_retries;
                    let retry_base_delay = self.retry_base_delay;
                    let floats_only = Arc::clone(&self.floats_only);

                    handles.push(scope.spawn(move || {
                        let texts = batch
                            .iter()
                            .map(|input| input.text.clone())
                            .collect::<Vec<_>>();
                        let request = EmbeddingRequestContext {
                            client: &client,
                            endpoint_url: &endpoint_url,
                            api_key: api_key.as_deref(),
                            model_name: &model_name,
                            max_retries,
                            retry_base_delay,
                            floats_only: &floats_only,
                        };
                        let results = request.embed(&texts);
                        (group_index, results)
                    }));
                }

                let mut group_results = handles
                    .into_iter()
                    .map(|handle| {
                        handle
                            .join()
                            .expect("embedding worker thread should complete")
                    })
                    .collect::<Vec<_>>();
                group_results.sort_by_key(|(group_index, _)| *group_index);
                completed_batches.extend(group_results.into_iter().map(|(_, results)| results));
            });
        }

        let dimensions = completed_batches
            .iter()
            .flat_map(|results| results.iter())
            .find_map(|result| result.as_ref().ok().map(Vec::len));
        if let Some(dimensions) = dimensions {
            let mut metadata = self
                .metadata
                .lock()
                .expect("provider metadata mutex should not be poisoned");
            metadata.dimensions = dimensions;
        }

        completed_batches.into_iter().flatten().collect()
    }
}

/// An endpoint refused the request as it is (HTTP 400); retrying it
/// unchanged cannot help.
fn rejected(error: &EmbeddingError) -> bool {
    error.status_code == Some(400)
}

struct EmbeddingRequestContext<'a> {
    client: &'a Client,
    endpoint_url: &'a reqwest::Url,
    api_key: Option<&'a str>,
    model_name: &'a str,
    max_retries: usize,
    retry_base_delay: Duration,
    floats_only: &'a AtomicBool,
}

impl EmbeddingRequestContext<'_> {
    /// Embeds `inputs` in one request, retrying transient failures. A batch
    /// the endpoint rejects outright (HTTP 400) is split in half until the
    /// input it rejects is alone, so one bad input fails only itself: the
    /// OpenAI-style API answers all or nothing per request and does not
    /// say which input it refused.
    fn embed(&self, inputs: &[String]) -> Vec<EmbeddingResult> {
        let attempt = self.embed_with_retry(inputs);
        self.settle(inputs, attempt)
    }

    fn settle(
        &self,
        inputs: &[String],
        attempt: Result<Vec<EmbeddingResult>, EmbeddingError>,
    ) -> Vec<EmbeddingResult> {
        match attempt {
            Ok(results) => results,
            Err(error) if rejected(&error) && inputs.len() > 1 => {
                let (left, right) = inputs.split_at(inputs.len() / 2);
                let left_attempt = self.embed_with_retry(left);
                let right_attempt = self.embed_with_retry(right);
                // Both halves refused for the same reason as the whole: the
                // request itself is wrong (a model the endpoint does not
                // serve, say), not one of its inputs.
                let same = |attempt: &Result<_, EmbeddingError>| {
                    attempt
                        .as_ref()
                        .is_err_and(|other| rejected(other) && other.message == error.message)
                };
                if same(&left_attempt) && same(&right_attempt) {
                    return vec![Err(error); inputs.len()];
                }
                let mut results = self.settle(left, left_attempt);
                results.extend(self.settle(right, right_attempt));
                results
            }
            Err(error) => vec![Err(error); inputs.len()],
        }
    }

    fn embed_with_retry(&self, inputs: &[String]) -> Result<Vec<EmbeddingResult>, EmbeddingError> {
        let mut attempt = 0_usize;
        loop {
            match self.execute(inputs) {
                Ok(results) => return Ok(results),
                Err(error) if error.retryable && attempt + 1 < self.max_retries => {
                    thread::sleep(backoff_delay(self.retry_base_delay, attempt));
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn execute(&self, inputs: &[String]) -> Result<Vec<EmbeddingResult>, EmbeddingError> {
        let base64 = !self.floats_only.load(Ordering::Relaxed);
        match execute_embedding_request(
            self.client,
            self.endpoint_url,
            self.api_key,
            self.model_name,
            inputs,
            base64,
        ) {
            // An endpoint that knows no `encoding_format` is asked for
            // numbers from now on.
            Err(error)
                if base64
                    && error.status_code == Some(400)
                    && error.message.contains("encoding_format") =>
            {
                self.floats_only.store(true, Ordering::Relaxed);
                execute_embedding_request(
                    self.client,
                    self.endpoint_url,
                    self.api_key,
                    self.model_name,
                    inputs,
                    false,
                )
            }
            result => result,
        }
    }
}

fn execute_embedding_request(
    client: &Client,
    endpoint_url: &reqwest::Url,
    api_key: Option<&str>,
    model_name: &str,
    inputs: &[String],
    base64: bool,
) -> Result<Vec<EmbeddingResult>, EmbeddingError> {
    let mut request = client
        .post(endpoint_url.clone())
        .header(CONTENT_TYPE, "application/json");
    if let Some(api_key) = api_key {
        request = request.header(AUTHORIZATION, format!("Bearer {api_key}"));
    }

    let response = request
        .json(&EmbeddingsRequest {
            model: model_name,
            input: inputs,
            encoding_format: base64.then_some("base64"),
        })
        .send()
        .map_err(|error| classify_transport_error(&error))?;

    let status = response.status();
    if !status.is_success() {
        let retryable = status.as_u16() == 429 || status.is_server_error();
        let body = response
            .bytes()
            .map_or_default(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        let error_message = if body.trim().is_empty() {
            format!("embeddings request failed with HTTP {}", status.as_u16())
        } else {
            format!(
                "embeddings request failed with HTTP {} ({} bytes): {}",
                status.as_u16(),
                body.len(),
                body
            )
        };
        return Err(if retryable {
            EmbeddingError::retryable(error_message, Some(status.as_u16()))
        } else {
            EmbeddingError {
                message: error_message,
                retryable: false,
                status_code: Some(status.as_u16()),
            }
        });
    }

    let parsed = response.json::<EmbeddingsResponse>().map_err(|error| {
        EmbeddingError::new(format!(
            "failed to decode embeddings response JSON: {error}"
        ))
    })?;

    if parsed.data.len() != inputs.len() {
        return Err(EmbeddingError::new(format!(
            "embeddings response returned {} vectors for {} inputs",
            parsed.data.len(),
            inputs.len()
        )));
    }

    let mut ordered = parsed.data;
    ordered.sort_by_key(|row| row.index);
    let vectors = ordered
        .into_iter()
        .map(|row| row.embedding.into_vector())
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(first) = vectors.first() {
        if vectors.iter().any(|vector| vector.len() != first.len()) {
            return Err(EmbeddingError::new(
                "embeddings response mixed vectors of different dimensions",
            ));
        }
    }
    Ok(vectors.into_iter().map(Ok).collect())
}

fn classify_transport_error(error: &reqwest::Error) -> EmbeddingError {
    let retryable = error.is_timeout() || error.is_connect();
    if retryable {
        EmbeddingError::retryable(format!("embeddings request failed: {error}"), None)
    } else {
        EmbeddingError::new(format!("embeddings request failed: {error}"))
    }
}

fn backoff_delay(base_delay: Duration, attempt: usize) -> Duration {
    let shift = u32::try_from(attempt).unwrap_or(u32::MAX).min(10);
    let factor = 2_u32.saturating_pow(shift);
    base_delay.saturating_mul(factor)
}

#[derive(Debug, Serialize)]
struct EmbeddingsRequest<'a> {
    model: &'a str,
    input: &'a [String],
    /// `base64`: each vector as its little-endian `f32` bytes, a quarter of
    /// the JSON numbers' size and nothing to parse.
    #[serde(skip_serializing_if = "Option::is_none")]
    encoding_format: Option<&'static str>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingsResponse {
    data: Vec<EmbeddingResponseRow>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingResponseRow {
    index: usize,
    embedding: EmbeddingValue,
}

/// A vector as base64 of little-endian `f32` bytes, or as JSON numbers from
/// an endpoint that ignored `encoding_format`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum EmbeddingValue {
    Base64(String),
    Floats(Vec<f32>),
}

impl EmbeddingValue {
    fn into_vector(self) -> Result<Vec<f32>, EmbeddingError> {
        match self {
            Self::Floats(vector) => Ok(vector),
            Self::Base64(encoded) => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(encoded.as_bytes())
                    .map_err(|error| {
                        EmbeddingError::new(format!("embedding is not valid base64: {error}"))
                    })?;
                if bytes.len() % 4 != 0 {
                    return Err(EmbeddingError::new(format!(
                        "base64 embedding has {} bytes, not a whole number of float32 values",
                        bytes.len()
                    )));
                }
                Ok(bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|chunk| f32::from_le_bytes(*chunk))
                    .collect())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use ulid::Ulid;

    #[test]
    fn credentials_require_https_or_a_loopback_http_endpoint() {
        for allowed in [
            "https://api.example.com/v1",
            "http://localhost:11434/v1",
            "http://127.0.0.2:11434/v1",
            "http://[::1]:11434/v1",
        ] {
            OpenAICompatibleProvider::new(OpenAICompatibleConfig {
                base_url: allowed.to_string(),
                api_key: Some("secret".to_string()),
                ..OpenAICompatibleConfig::default()
            })
            .expect("secure or loopback endpoint");
        }

        let error = OpenAICompatibleProvider::new(OpenAICompatibleConfig {
            base_url: "http://api.example.com/v1".to_string(),
            api_key: Some("secret".to_string()),
            ..OpenAICompatibleConfig::default()
        })
        .expect_err("remote cleartext endpoint must fail");
        assert!(error.contains("API keys require HTTPS"));

        OpenAICompatibleProvider::new(OpenAICompatibleConfig {
            base_url: "http://api.example.com/v1".to_string(),
            api_key: None,
            ..OpenAICompatibleConfig::default()
        })
        .expect("credential-free HTTP remains available");
    }

    #[test]
    fn provider_batches_requests_and_learns_dimensions() {
        let server = MockServer::spawn(
            vec![
                MockResponse::json(
                    200,
                    r#"{"data":[{"index":1,"embedding":[0.0,1.0,0.0]},{"index":0,"embedding":[1.0,0.0,0.0]}]}"#,
                ),
                MockResponse::json(200, r#"{"data":[{"index":0,"embedding":[0.0,0.0,1.0]}]}"#),
            ],
            2,
        );
        let provider = OpenAICompatibleProvider::new(OpenAICompatibleConfig {
            base_url: server.base_url(),
            max_batch_size: 2,
            max_concurrency: 1,
            retry_base_delay: Duration::from_millis(1),
            ..OpenAICompatibleConfig::default()
        })
        .expect("provider should build");

        let results = provider.embed_batch(&[
            EmbeddingInput {
                id: Ulid::new(),
                text: "alpha".to_string(),
            },
            EmbeddingInput {
                id: Ulid::new(),
                text: "beta".to_string(),
            },
            EmbeddingInput {
                id: Ulid::new(),
                text: "gamma".to_string(),
            },
        ]);

        assert_eq!(results.len(), 3);
        assert_eq!(
            results[0].as_ref().expect("first embedding should succeed"),
            &vec![1.0, 0.0, 0.0]
        );
        assert_eq!(
            results[1]
                .as_ref()
                .expect("second embedding should succeed"),
            &vec![0.0, 1.0, 0.0]
        );
        assert_eq!(
            results[2].as_ref().expect("third embedding should succeed"),
            &vec![0.0, 0.0, 1.0]
        );
        assert_eq!(provider.metadata().dimensions, 3);

        let requests = server.finish();
        assert_eq!(requests.len(), 2);
        assert_eq!(request_inputs(&requests[0]), vec!["alpha", "beta"]);
        assert_eq!(request_inputs(&requests[1]), vec!["gamma"]);
    }

    #[test]
    fn provider_retries_transient_errors_and_sends_auth_header() {
        let server = MockServer::spawn(
            vec![
                MockResponse::text(500, "temporary failure"),
                MockResponse::json(200, r#"{"data":[{"index":0,"embedding":[0.5,0.5]}]}"#),
            ],
            2,
        );
        let provider = OpenAICompatibleProvider::new(OpenAICompatibleConfig {
            base_url: server.base_url(),
            api_key: Some("secret".to_string()),
            max_batch_size: 1,
            max_concurrency: 1,
            max_retries: 2,
            retry_base_delay: Duration::from_millis(1),
            ..OpenAICompatibleConfig::default()
        })
        .expect("provider should build");

        let results = provider.embed_batch(&[EmbeddingInput {
            id: Ulid::new(),
            text: "retry me".to_string(),
        }]);

        assert_eq!(results.len(), 1);
        assert_eq!(
            results[0]
                .as_ref()
                .expect("embedding should succeed after retry"),
            &vec![0.5, 0.5]
        );

        let requests = server.finish();
        assert_eq!(requests.len(), 2);
        for request in requests {
            assert!(request
                .headers
                .iter()
                .any(|header| header == "authorization: bearer secret"));
        }
    }

    #[test]
    fn error_response_body_is_preserved_in_full() {
        let error_body = r#"{"error":"Upstream error: Spread syntax requires an iterable, not null or undefined. Check the ...args spread in handler(). Additional debug context: the request payload was well-formed but the upstream worker crashed before producing embeddings."}"#;
        let server = MockServer::spawn(vec![MockResponse::json(502, error_body)], 1);
        let provider = OpenAICompatibleProvider::new(OpenAICompatibleConfig {
            base_url: server.base_url(),
            max_batch_size: 1,
            max_concurrency: 1,
            max_retries: 1,
            retry_base_delay: Duration::from_millis(1),
            ..OpenAICompatibleConfig::default()
        })
        .expect("provider should build");

        let results = provider.embed_batch(&[EmbeddingInput {
            id: Ulid::new(),
            text: "test".to_string(),
        }]);

        assert_eq!(results.len(), 1);
        let error = results[0].as_ref().unwrap_err();
        assert!(
            error.message.contains(error_body),
            "full error body should be preserved, got: {}",
            error.message
        );
        assert_eq!(error.status_code, Some(502));
    }

    fn base64_vector(values: &[f32]) -> String {
        let bytes = values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn inputs(texts: &[&str]) -> Vec<EmbeddingInput> {
        texts
            .iter()
            .map(|text| EmbeddingInput {
                id: Ulid::new(),
                text: (*text).to_string(),
            })
            .collect()
    }

    #[test]
    fn vectors_are_asked_for_and_read_as_base64() {
        let body = format!(
            r#"{{"data":[{{"index":0,"embedding":"{}"}},{{"index":1,"embedding":"{}"}}]}}"#,
            base64_vector(&[0.25, -1.5, 3.0]),
            base64_vector(&[1.0, 0.0, f32::MIN_POSITIVE]),
        );
        let server = MockServer::spawn(vec![MockResponse::json(200, &body)], 1);
        let provider = OpenAICompatibleProvider::new(OpenAICompatibleConfig {
            base_url: server.base_url(),
            max_concurrency: 1,
            ..OpenAICompatibleConfig::default()
        })
        .unwrap();
        let results = provider.embed_batch(&inputs(&["a", "b"]));
        assert_eq!(results[0].as_ref().unwrap(), &vec![0.25, -1.5, 3.0]);
        assert_eq!(
            results[1].as_ref().unwrap(),
            &vec![1.0, 0.0, f32::MIN_POSITIVE]
        );
        let requests = server.finish();
        assert_eq!(requests[0].body["encoding_format"], "base64");
    }

    #[test]
    fn malformed_base64_vectors_are_errors() {
        assert!(EmbeddingValue::Base64("AAAAAAA=".to_string())
            .into_vector()
            .unwrap_err()
            .message
            .contains("whole number"));
        assert!(EmbeddingValue::Base64("not base64!".to_string())
            .into_vector()
            .is_err());
    }

    #[test]
    fn one_rejected_input_fails_only_itself() {
        let ok = |values: &[&[f32]]| {
            let rows = values
                .iter()
                .enumerate()
                .map(|(index, vector)| {
                    format!(
                        r#"{{"index":{index},"embedding":"{}"}}"#,
                        base64_vector(vector)
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            MockResponse::json(200, &format!(r#"{{"data":[{rows}]}}"#))
        };
        let rejected = || {
            MockResponse::json(
                400,
                r#"{"error":{"code":"upstream_rejected_request","type":"invalid_request_error","message":"input too long"}}"#,
            )
        };
        let server = MockServer::spawn(
            vec![
                rejected(),            // a b c d
                ok(&[&[1.0], &[2.0]]), // a b
                rejected(),            // c d
                ok(&[&[3.0]]),         // c
                rejected(),            // d
            ],
            5,
        );
        let provider = OpenAICompatibleProvider::new(OpenAICompatibleConfig {
            base_url: server.base_url(),
            max_batch_size: 4,
            max_concurrency: 1,
            retry_base_delay: Duration::from_millis(1),
            ..OpenAICompatibleConfig::default()
        })
        .unwrap();
        let results = provider.embed_batch(&inputs(&["a", "b", "c", "d"]));
        assert_eq!(results[0].as_ref().unwrap(), &vec![1.0]);
        assert_eq!(results[1].as_ref().unwrap(), &vec![2.0]);
        assert_eq!(results[2].as_ref().unwrap(), &vec![3.0]);
        let error = results[3].as_ref().unwrap_err();
        assert_eq!(error.status_code, Some(400));
        assert!(error.message.contains("upstream_rejected_request"));
        let sent = server
            .finish()
            .iter()
            .map(request_inputs)
            .collect::<Vec<_>>();
        assert_eq!(
            sent,
            [
                vec!["a", "b", "c", "d"],
                vec!["a", "b"],
                vec!["c", "d"],
                vec!["c"],
                vec!["d"]
            ]
        );
    }

    #[test]
    fn a_request_the_endpoint_refuses_as_a_whole_is_not_split_further() {
        let refused = || {
            MockResponse::json(
                400,
                r#"{"error":{"code":null,"message":"model is required"}}"#,
            )
        };
        let server = MockServer::spawn(vec![refused(), refused(), refused()], 3);
        let provider = OpenAICompatibleProvider::new(OpenAICompatibleConfig {
            base_url: server.base_url(),
            max_batch_size: 8,
            max_concurrency: 1,
            ..OpenAICompatibleConfig::default()
        })
        .unwrap();
        let results = provider.embed_batch(&inputs(&["a", "b", "c", "d", "e", "f", "g", "h"]));
        assert!(results.iter().all(Result::is_err));
        assert_eq!(server.finish().len(), 3, "the batch and its two halves");
    }

    #[test]
    fn an_endpoint_without_encoding_format_is_asked_for_numbers() {
        let server = MockServer::spawn(
            vec![
                MockResponse::json(400, r#"{"error":"unknown field encoding_format"}"#),
                MockResponse::json(200, r#"{"data":[{"index":0,"embedding":[0.5]}]}"#),
                MockResponse::json(200, r#"{"data":[{"index":0,"embedding":[0.25]}]}"#),
            ],
            3,
        );
        let provider = OpenAICompatibleProvider::new(OpenAICompatibleConfig {
            base_url: server.base_url(),
            max_concurrency: 1,
            ..OpenAICompatibleConfig::default()
        })
        .unwrap();
        assert_eq!(
            provider.embed_batch(&inputs(&["a"]))[0].as_ref().unwrap(),
            &vec![0.5]
        );
        assert_eq!(
            provider.embed_batch(&inputs(&["b"]))[0].as_ref().unwrap(),
            &vec![0.25]
        );
        let requests = server.finish();
        assert_eq!(requests[0].body["encoding_format"], "base64");
        assert!(requests[1].body.get("encoding_format").is_none());
        assert!(
            requests[2].body.get("encoding_format").is_none(),
            "remembered"
        );
    }

    fn request_inputs(request: &CapturedRequest) -> Vec<String> {
        request
            .body
            .get("input")
            .and_then(Value::as_array)
            .expect("request should include an input array")
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .expect("input values should be strings")
                    .to_string()
            })
            .collect()
    }

    #[derive(Debug)]
    struct MockServer {
        base_url: String,
        requests: Arc<Mutex<Vec<CapturedRequest>>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl MockServer {
        fn spawn(responses: Vec<MockResponse>, expected_requests: usize) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
            let address = listener
                .local_addr()
                .expect("listener should expose local address");
            let requests = Arc::new(Mutex::new(Vec::new()));
            let requests_for_thread = Arc::clone(&requests);
            let response_queue = Arc::new(Mutex::new(VecDeque::from(responses)));
            let response_queue_for_thread = Arc::clone(&response_queue);

            let handle = thread::spawn(move || {
                for _ in 0..expected_requests {
                    let (mut stream, _) = listener.accept().expect("connection should accept");
                    let request = read_request(&mut stream);
                    requests_for_thread
                        .lock()
                        .expect("request log mutex should not be poisoned")
                        .push(request);
                    let response = response_queue_for_thread
                        .lock()
                        .expect("response queue mutex should not be poisoned")
                        .pop_front()
                        .expect("mock response should exist");
                    stream
                        .write_all(response.as_bytes().as_slice())
                        .expect("response should write");
                }
            });

            Self {
                base_url: format!("http://{address}/v1"),
                requests,
                handle: Some(handle),
            }
        }

        fn base_url(&self) -> String {
            self.base_url.clone()
        }

        fn finish(mut self) -> Vec<CapturedRequest> {
            if let Some(handle) = self.handle.take() {
                handle.join().expect("mock server should join cleanly");
            }

            self.requests
                .lock()
                .expect("request log mutex should not be poisoned")
                .clone()
        }
    }

    #[derive(Debug, Clone)]
    struct MockResponse {
        status_code: u16,
        content_type: &'static str,
        body: String,
    }

    impl MockResponse {
        fn json(status_code: u16, body: &str) -> Self {
            Self {
                status_code,
                content_type: "application/json",
                body: body.to_string(),
            }
        }

        fn text(status_code: u16, body: &str) -> Self {
            Self {
                status_code,
                content_type: "text/plain",
                body: body.to_string(),
            }
        }

        fn as_bytes(&self) -> Vec<u8> {
            format!(
                "HTTP/1.1 {} OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                self.status_code,
                self.content_type,
                self.body.len(),
                self.body
            )
            .into_bytes()
        }
    }

    #[derive(Debug, Clone)]
    struct CapturedRequest {
        headers: Vec<String>,
        body: Value,
    }

    fn read_request(stream: &mut std::net::TcpStream) -> CapturedRequest {
        let mut buffer = Vec::new();
        let mut header_end = None;

        loop {
            let mut chunk = [0_u8; 1024];
            let bytes_read = stream.read(&mut chunk).expect("request should be readable");
            if bytes_read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..bytes_read]);
            if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
                header_end = Some(position + 4);
                break;
            }
        }

        let header_end = header_end.expect("request should contain HTTP headers");
        let header_bytes = &buffer[..header_end];
        let header_text = String::from_utf8(header_bytes.to_vec()).expect("headers should be utf8");
        let headers = header_text
            .lines()
            .skip(1)
            .filter(|line| !line.trim().is_empty())
            .map(|line| line.trim().to_ascii_lowercase())
            .collect::<Vec<_>>();
        let content_length = headers
            .iter()
            .find_map(|line| {
                line.strip_prefix("content-length:")
                    .and_then(|value| value.trim().parse::<usize>().ok())
            })
            .expect("request should include Content-Length");

        let mut body_bytes = buffer[header_end..].to_vec();
        while body_bytes.len() < content_length {
            let mut chunk = vec![0_u8; content_length - body_bytes.len()];
            let bytes_read = stream
                .read(chunk.as_mut_slice())
                .expect("body should be readable");
            if bytes_read == 0 {
                break;
            }
            body_bytes.extend_from_slice(&chunk[..bytes_read]);
        }

        CapturedRequest {
            headers,
            body: serde_json::from_slice(&body_bytes).expect("request body should be JSON"),
        }
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }
}
