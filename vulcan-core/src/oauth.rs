use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fmt;
use std::io::Read;
use std::net::ToSocketAddrs;
use std::time::Duration;

const INDIEAUTH_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);
const INDIEAUTH_TOKEN_TIMEOUT: Duration = Duration::from_secs(10);
const INDIEAUTH_PROFILE_MAX_BYTES: u64 = 256 * 1024;
const INDIEAUTH_RESPONSE_MAX_BYTES: u64 = 64 * 1024;

#[derive(Clone)]
pub struct LocalOAuthIssuerConfig {
    pub public_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub signing_key: String,
    /// The one identity that may sign in: the named remote's `IndieAuth`
    /// identity.
    pub subject: String,
    pub dcr_enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClientIdMetadataDocument {
    pub client_id: String,
    pub redirect_uris: Vec<String>,
    #[serde(default = "default_public_client_auth_method")]
    pub token_endpoint_auth_method: String,
    #[serde(default, deserialize_with = "deserialize_client_auth_methods")]
    pub token_endpoint_auth_methods_supported: Option<Vec<String>>,
    /// The client's self-chosen display name; only a suggestion for naming
    /// its connection, never shown as its identity.
    #[serde(default, deserialize_with = "deserialize_optional_text")]
    pub client_name: Option<String>,
}

impl ClientIdMetadataDocument {
    /// Negotiate only the public method this implementation verifies. A plural
    /// declaration is authoritative; its legacy preference cannot widen it.
    #[must_use]
    pub fn supports_public_client_auth(&self) -> bool {
        match &self.token_endpoint_auth_methods_supported {
            Some(methods) => methods.iter().any(|method| method == "none"),
            None => self.token_endpoint_auth_method == "none",
        }
    }
}

fn deserialize_optional_text<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // A display name that is not text is ignored rather than failing the
    // whole document: it decides nothing.
    Ok(Value::deserialize(deserializer)?
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string))
}

fn deserialize_client_auth_methods<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // Only absence permits legacy fallback. Explicit null and malformed values
    // must not deserialize to None and silently enable public authentication.
    Vec::<String>::deserialize(deserializer).map(Some)
}

fn default_public_client_auth_method() -> String {
    "none".to_string()
}

/// Client ID Metadata Documents are at most this large.
const MAX_CLIENT_METADATA_BYTES: u64 = 64 * 1024;
/// Fetched documents are reused for what their caching headers allow, at most
/// this long.
const MAX_CLIENT_METADATA_CACHE: Duration = Duration::from_hours(1);
/// Documents kept at once; the soonest to expire goes first.
const CLIENT_METADATA_CACHE_ENTRIES: usize = 128;

type ClientMetadataCache =
    std::collections::HashMap<String, (std::time::Instant, ClientIdMetadataDocument)>;

fn client_metadata_cache() -> &'static std::sync::Mutex<ClientMetadataCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<ClientMetadataCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Fetch (or reuse) the Client ID Metadata Document at `client_id`: public
/// HTTPS only, pinned to the public address it resolved to, no redirects,
/// read with a 64 KiB cap, and cached for what its `Cache-Control` allows
/// (at most an hour; not at all without a `max-age`).
pub fn fetch_client_id_metadata(client_id: &str) -> Result<ClientIdMetadataDocument, OAuthError> {
    let now = std::time::Instant::now();
    {
        let mut cache = client_metadata_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.retain(|_, (expires, _)| *expires > now);
        if let Some((_, document)) = cache.get(client_id) {
            return Ok(document.clone());
        }
    }
    let (document, lifetime) = fetch_client_id_metadata_uncached(client_id)?;
    if let Some(lifetime) = lifetime {
        let mut cache = client_metadata_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.len() >= CLIENT_METADATA_CACHE_ENTRIES {
            if let Some(soonest) = cache
                .iter()
                .min_by_key(|(_, (expires, _))| *expires)
                .map(|(key, _)| key.clone())
            {
                cache.remove(&soonest);
            }
        }
        cache.insert(client_id.to_string(), (now + lifetime, document.clone()));
    }
    Ok(document)
}

/// How long a response may be reused, from its `Cache-Control`: `max-age`,
/// capped at an hour; nothing for `no-store`, `no-cache`, `private`... none of
/// which a shared server should keep, or without a `max-age`.
fn client_metadata_cache_lifetime(cache_control: Option<&str>) -> Option<Duration> {
    let directives = cache_control?
        .split(',')
        .map(|directive| directive.trim().to_ascii_lowercase())
        .collect::<Vec<_>>();
    if directives
        .iter()
        .any(|directive| matches!(directive.as_str(), "no-store" | "no-cache"))
    {
        return None;
    }
    let seconds = directives.iter().find_map(|directive| {
        directive
            .strip_prefix("max-age=")
            .and_then(|value| value.trim_matches('"').parse::<u64>().ok())
    })?;
    (seconds > 0).then(|| Duration::from_secs(seconds).min(MAX_CLIENT_METADATA_CACHE))
}

/// Read at most `limit` bytes; more is an error, without reading the rest.
fn read_bounded(reader: impl Read, limit: u64) -> Result<Vec<u8>, OAuthError> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| OAuthError::Network(error.to_string()))?;
    if bytes.len() as u64 > limit {
        return Err(OAuthError::Network(
            "Client ID Metadata Document exceeded 64 KiB".to_string(),
        ));
    }
    Ok(bytes)
}

fn fetch_client_id_metadata_uncached(
    client_id: &str,
) -> Result<(ClientIdMetadataDocument, Option<Duration>), OAuthError> {
    let url = reqwest::Url::parse(client_id)
        .map_err(|error| OAuthError::Config(format!("invalid client ID URL: {error}")))?;
    let lowercase_host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || lowercase_host == "localhost"
        || lowercase_host.ends_with(".localhost")
        || lowercase_host
            .rsplit_once('.')
            .is_some_and(|(_, suffix)| suffix == "local")
        || url
            .host_str()
            .and_then(|host| host.parse::<std::net::IpAddr>().ok())
            .is_some_and(ip_is_non_public)
    {
        return Err(OAuthError::Config(
            "Client ID Metadata Document URL must be public HTTPS without credentials, query, or fragment"
                .to_string(),
        ));
    }
    let host = url.host_str().expect("validated URL has a host");
    let pinned_address = if host.parse::<std::net::IpAddr>().is_ok() {
        None
    } else {
        let addresses = (host, url.port_or_known_default().unwrap_or(443))
            .to_socket_addrs()
            .map_err(|error| OAuthError::Network(error.to_string()))?
            .collect::<Vec<_>>();
        if addresses.is_empty()
            || addresses
                .iter()
                .any(|address| ip_is_non_public(address.ip()))
        {
            return Err(OAuthError::Config(
                "Client ID Metadata Document host did not resolve exclusively to public addresses"
                    .to_string(),
            ));
        }
        addresses.into_iter().next()
    };
    let mut client_builder = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none());
    if let Some(address) = pinned_address {
        client_builder = client_builder.resolve(host, address);
    }
    let response = client_builder
        .build()
        .map_err(|error| OAuthError::Network(error.to_string()))?
        .get(url)
        .send()
        .map_err(|error| OAuthError::Network(error.to_string()))?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|length| length > MAX_CLIENT_METADATA_BYTES)
    {
        return Err(OAuthError::Network(
            "Client ID Metadata Document request failed or was too large".to_string(),
        ));
    }
    let lifetime = client_metadata_cache_lifetime(
        response
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
    );
    // Streamed with a cap: a missing or false Content-Length cannot make the
    // server buffer more than the limit.
    let bytes = read_bounded(response, MAX_CLIENT_METADATA_BYTES)?;
    let document = serde_json::from_slice(&bytes)
        .map_err(|error| OAuthError::Network(format!("invalid client metadata JSON: {error}")))?;
    Ok((document, lifetime))
}

/// Whether an address is not on the public internet. IPv6 forms that carry
/// an IPv4 address (mapped, compatible, NAT64, 6to4) are judged by that
/// address, so `::ffff:10.0.0.1` is as private as `10.0.0.1`.
fn ip_is_non_public(address: std::net::IpAddr) -> bool {
    match address {
        std::net::IpAddr::V4(address) => ipv4_is_non_public(address),
        std::net::IpAddr::V6(address) => {
            let segments = address.segments();
            if let Some(embedded) = embedded_ipv4(address) {
                return ipv4_is_non_public(embedded);
            }
            address.is_loopback()
                || address.is_unspecified()
                || address.is_multicast()
                || address.is_unique_local()
                || address.is_unicast_link_local()
                // Site-local (deprecated), documentation, Teredo, ORCHID and
                // the discard prefix.
                || (segments[0] & 0xffc0) == 0xfec0
                || (segments[0] == 0x2001 && segments[1] == 0x0db8)
                || (segments[0] == 0x2001 && segments[1] == 0)
                || (segments[0] == 0x2001 && (segments[1] & 0xfff0) == 0x0010)
                || (segments[0] == 0x0100 && segments[1..4] == [0, 0, 0])
        }
    }
}

fn ipv4_is_non_public(address: std::net::Ipv4Addr) -> bool {
    let octets = address.octets();
    address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_unspecified()
        || address.is_multicast()
        || address.is_broadcast()
        || address.is_documentation()
        || octets[0] == 0
        // Shared address space (CGNAT), IETF assignments, 6to4 relay,
        // benchmarking, and the reserved 240/4.
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 192 && octets[1] == 88 && octets[2] == 99)
        || (octets[0] == 198 && (18..=19).contains(&octets[1]))
        || octets[0] >= 240
}

/// The IPv4 address an IPv6 address carries: IPv4-mapped (`::ffff:a.b.c.d`),
/// IPv4-compatible (`::a.b.c.d`), NAT64 (`64:ff9b::/96`) or 6to4 (`2002::/16`).
fn embedded_ipv4(address: std::net::Ipv6Addr) -> Option<std::net::Ipv4Addr> {
    let segments = address.segments();
    let tail = |high: u16, low: u16| {
        std::net::Ipv4Addr::new(
            (high >> 8) as u8,
            (high & 0xff) as u8,
            (low >> 8) as u8,
            (low & 0xff) as u8,
        )
    };
    if let Some(mapped) = address.to_ipv4_mapped() {
        return Some(mapped);
    }
    if segments[..6] == [0, 0, 0, 0, 0, 0] && !address.is_loopback() && !address.is_unspecified() {
        return Some(tail(segments[6], segments[7]));
    }
    if segments[0] == 0x0064 && segments[1] == 0xff9b && segments[2..6] == [0, 0, 0, 0] {
        return Some(tail(segments[6], segments[7]));
    }
    if segments[0] == 0x2002 {
        return Some(tail(segments[1], segments[2]));
    }
    None
}

#[derive(Clone)]
pub struct LocalOAuthIssuer {
    public_url: String,
    client_id: String,
    signing_key: String,
    subject: String,
    protected_resource_metadata_url: String,
    authorization_server_metadata: Value,
}

impl fmt::Debug for LocalOAuthIssuerConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalOAuthIssuerConfig")
            .field("client_id", &self.client_id)
            .field("credentials", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for LocalOAuthIssuer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalOAuthIssuer")
            .field("client_id", &self.client_id)
            .field("credentials", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl LocalOAuthIssuer {
    pub fn from_config(config: LocalOAuthIssuerConfig) -> Result<Self, OAuthError> {
        if !config.public_url.starts_with("https://") {
            return Err(OAuthError::Config(
                "public OAuth resource URL must use HTTPS".to_string(),
            ));
        }
        if config.client_id.is_empty()
            || config.client_secret.is_empty()
            || config.signing_key.is_empty()
            || config.subject.is_empty()
        {
            return Err(OAuthError::Config(
                "local OAuth issuer requires non-empty client id, client secret, signing key, and subject"
                    .to_string(),
            ));
        }
        if config.client_secret == config.signing_key {
            return Err(OAuthError::Config(
                "local OAuth token signing key must be distinct from the client secret".to_string(),
            ));
        }
        let protected_resource_metadata_url = protected_resource_metadata_url(&config.public_url)?;
        let origin = public_url_origin(&config.public_url)?;
        let mut authorization_server_metadata = serde_json::json!({
            "issuer": config.public_url,
            "authorization_endpoint": format!("{origin}/oauth/authorize"),
            "token_endpoint": format!("{origin}/oauth/token"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"],
            "code_challenge_methods_supported": ["S256"],
            "scopes_supported": ["mcp"],
            // RFC 9207: the authorization response names its issuer.
            "authorization_response_iss_parameter_supported": true,
        });
        if config.dcr_enabled {
            authorization_server_metadata["registration_endpoint"] =
                Value::String(format!("{origin}/oauth/register"));
            // Public clients may also identify themselves by the HTTPS URL
            // of a Client ID Metadata Document instead of registering.
            authorization_server_metadata["client_id_metadata_document_supported"] =
                Value::Bool(true);
        }
        Ok(Self {
            public_url: config.public_url,
            client_id: config.client_id,
            signing_key: config.signing_key,
            subject: config.subject,
            protected_resource_metadata_url,
            authorization_server_metadata,
        })
    }

    pub fn validate_bearer_token(
        &self,
        token: &str,
    ) -> Result<LocalOAuthTokenIdentity, OAuthError> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_issuer(&[self.public_url.as_str()]);
        validation.set_audience(&[self.public_url.as_str()]);
        validation.leeway = 60;
        let key = DecodingKey::from_secret(self.signing_key.as_bytes())
            .map_err(|error| OAuthError::Token(format!("unusable OAuth signing key: {error}")))?;
        let token = decode::<LocalOAuthClaims>(token, &key, &validation).map_err(|error| {
            OAuthError::Token(format!("invalid local OAuth bearer token: {error}"))
        })?;
        if self.subject_allowed(&token.claims.sub) {
            // Authority comes from the connection grant, never from claims.
            Ok(LocalOAuthTokenIdentity {
                subject: token.claims.sub,
                client_id: token.claims.client_id,
                scopes: token.claims.scope,
                grant_id: token.claims.grant_id,
            })
        } else {
            Err(OAuthError::Token(
                "local OAuth token subject is not allowed".to_string(),
            ))
        }
    }

    pub fn issue_access_token(&self) -> Result<String, OAuthError> {
        self.issue_access_token_for(&self.subject)
    }

    pub fn issue_access_token_for(&self, subject: &str) -> Result<String, OAuthError> {
        self.issue_access_token_for_authorization(
            subject,
            &self.client_id,
            &[
                "openid".to_string(),
                "email".to_string(),
                "profile".to_string(),
            ],
            None,
        )
    }

    pub fn issue_access_token_for_authorization(
        &self,
        subject: &str,
        client_id: &str,
        scopes: &[String],
        grant_id: Option<String>,
    ) -> Result<String, OAuthError> {
        if !self.subject_allowed(subject) {
            return Err(OAuthError::Token(
                "local OAuth token subject is not allowed".to_string(),
            ));
        }
        let now = unix_timestamp();
        let claims = LocalOAuthClaims {
            iss: self.public_url.clone(),
            sub: subject.to_string(),
            aud: vec![self.public_url.clone()],
            exp: now + 900,
            iat: now,
            email: None,
            permission_profile: None,
            client_id: Some(client_id.to_string()),
            scope: scopes.to_vec(),
            grant_id,
        };
        let key = EncodingKey::from_secret(self.signing_key.as_bytes())
            .map_err(|error| OAuthError::Token(format!("unusable OAuth signing key: {error}")))?;
        encode(&Header::new(Algorithm::HS256), &claims, &key)
            .map_err(|error| OAuthError::Token(format!("failed to issue OAuth token: {error}")))
    }

    /// Whether `subject` is the identity allowed to sign in.
    #[must_use]
    pub fn subject_allowed(&self, subject: &str) -> bool {
        subjects_match(&self.subject, subject)
    }

    #[must_use]
    pub fn verify_pkce_s256(&self, verifier: &str, challenge: &str) -> bool {
        let digest = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        digest.len() == challenge.len()
            && digest
                .bytes()
                .zip(challenge.bytes())
                .fold(0_u8, |difference, (left, right)| {
                    difference | (left ^ right)
                })
                == 0
    }

    #[must_use]
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    #[must_use]
    pub fn public_url(&self) -> &str {
        &self.public_url
    }

    #[must_use]
    pub fn authorization_server_metadata(&self) -> &Value {
        &self.authorization_server_metadata
    }

    #[must_use]
    pub fn protected_resource_metadata_url(&self) -> &str {
        &self.protected_resource_metadata_url
    }
}

#[derive(Debug)]
pub enum OAuthError {
    Config(String),
    Network(String),
    Token(String),
}

impl fmt::Display for OAuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) | Self::Network(message) | Self::Token(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl Error for OAuthError {}

#[derive(Debug, Deserialize, Serialize)]
struct LocalOAuthClaims {
    iss: String,
    sub: String,
    aud: Vec<String>,
    exp: u64,
    iat: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permission_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grant_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalOAuthTokenIdentity {
    pub subject: String,
    pub client_id: Option<String>,
    pub scopes: Vec<String>,
    pub grant_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndieAuthEndpoints {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
}

pub fn discover_indieauth_endpoints(me: &str) -> Result<IndieAuthEndpoints, OAuthError> {
    let local = identity_is_loopback(me);
    let profile_url = parse_indieauth_url(me, "IndieAuth profile URL", local)?;
    let response = indieauth_http_client(INDIEAUTH_DISCOVERY_TIMEOUT)?
        .get(profile_url)
        .header("Accept", "text/html, application/xhtml+xml, */*")
        .send()
        .map_err(|error| OAuthError::Network(format!("IndieAuth profile fetch failed: {error}")))?
        .error_for_status()
        .map_err(|error| OAuthError::Network(format!("IndieAuth profile fetch failed: {error}")))?;
    reject_indieauth_redirect(&response, "profile")?;
    let final_url = response.url().clone();
    let headers = response.headers().clone();
    let content_type = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = read_bounded_indieauth_text(response, INDIEAUTH_PROFILE_MAX_BYTES, "profile")?;
    let base_url = final_url.as_str();
    if let Some(metadata_url) = discover_link_header_rel(&headers, "indieauth-metadata")
        .and_then(|url| resolve_url(base_url, &url))
        .or_else(|| {
            content_type
                .contains("html")
                .then(|| discover_html_link_rel(&body, "indieauth-metadata"))
                .flatten()
                .and_then(|url| resolve_url(base_url, &url))
        })
    {
        return fetch_indieauth_metadata(me, &metadata_url);
    }
    let authorization_endpoint = discover_link_header_rel(&headers, "authorization_endpoint")
        .or_else(|| {
            content_type
                .contains("html")
                .then(|| discover_html_link_rel(&body, "authorization_endpoint"))
                .flatten()
        })
        .and_then(|url| resolve_url(base_url, &url));
    let token_endpoint = discover_link_header_rel(&headers, "token_endpoint")
        .or_else(|| {
            content_type
                .contains("html")
                .then(|| discover_html_link_rel(&body, "token_endpoint"))
                .flatten()
        })
        .and_then(|url| resolve_url(base_url, &url));
    match (authorization_endpoint, token_endpoint) {
        (Some(authorization_endpoint), Some(token_endpoint)) => {
            check_indieauth_endpoints(Some(me), &authorization_endpoint, &token_endpoint)?;
            Ok(IndieAuthEndpoints {
                authorization_endpoint,
                token_endpoint,
            })
        }
        _ => Err(OAuthError::Network(
            "IndieAuth discovery did not find authorization and token endpoints".to_string(),
        )),
    }
}

pub fn exchange_indieauth_code(
    token_endpoint: &str,
    code: &str,
    redirect_uri: &str,
    client_id: &str,
    code_verifier: &str,
) -> Result<String, OAuthError> {
    // Plain HTTP to loopback only reaches here for a loopback identity: the
    // endpoint passed `check_indieauth_endpoints` when it was configured.
    let token_endpoint = parse_indieauth_url(token_endpoint, "IndieAuth token endpoint", true)?;
    let response = indieauth_http_client(INDIEAUTH_TOKEN_TIMEOUT)?
        .post(token_endpoint)
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
            ("code_verifier", code_verifier),
        ])
        .send()
        .map_err(|error| OAuthError::Network(format!("IndieAuth token request failed: {error}")))?
        .error_for_status()
        .map_err(|error| OAuthError::Network(format!("IndieAuth token request failed: {error}")))?;
    reject_indieauth_redirect(&response, "token")?;
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = read_bounded_indieauth_text(response, INDIEAUTH_RESPONSE_MAX_BYTES, "token")?;
    if content_type.contains("application/json") {
        let value = serde_json::from_str::<Value>(&body).map_err(|error| {
            OAuthError::Network(format!("invalid IndieAuth token JSON: {error}"))
        })?;
        return value
            .get("me")
            .or_else(|| value.get("sub"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .ok_or_else(|| {
                OAuthError::Token("IndieAuth token response did not include me or sub".to_string())
            });
    }
    parse_form_body(&body)
        .remove("me")
        .or_else(|| parse_form_body(&body).remove("sub"))
        .ok_or_else(|| {
            OAuthError::Token("IndieAuth token response did not include me or sub".to_string())
        })
}

#[must_use]
pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    BASE64_URL_SAFE_NO_PAD.encode(digest)
}

/// Whether a configured identity (an `IndieAuth` URL or exact subject) names
/// `actual`, comparing URLs in normalized form.
#[must_use]
pub fn subjects_match(configured: &str, actual: &str) -> bool {
    configured == actual
        || normalized_url_subject(configured)
            .zip(normalized_url_subject(actual))
            .is_some_and(|(configured, actual)| configured == actual)
}

fn normalized_url_subject(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let mut normalized = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        normalized.push(':');
        normalized.push_str(&port.to_string());
    }
    let path = url.path().trim_end_matches('/');
    if !path.is_empty() {
        normalized.push_str(path);
    }
    if let Some(query) = url.query() {
        normalized.push('?');
        normalized.push_str(query);
    }
    Some(normalized)
}

#[derive(Debug, Deserialize)]
struct IndieAuthMetadata {
    authorization_endpoint: String,
    token_endpoint: String,
}

fn fetch_indieauth_metadata(
    me: &str,
    metadata_url: &str,
) -> Result<IndieAuthEndpoints, OAuthError> {
    let metadata_url = parse_indieauth_url(
        metadata_url,
        "IndieAuth metadata endpoint",
        identity_is_loopback(me),
    )?;
    let response = indieauth_http_client(INDIEAUTH_DISCOVERY_TIMEOUT)?
        .get(metadata_url)
        .send()
        .map_err(|error| OAuthError::Network(format!("IndieAuth metadata fetch failed: {error}")))?
        .error_for_status()
        .map_err(|error| {
            OAuthError::Network(format!("IndieAuth metadata fetch failed: {error}"))
        })?;
    reject_indieauth_redirect(&response, "metadata")?;
    let body = read_bounded_indieauth_text(response, INDIEAUTH_RESPONSE_MAX_BYTES, "metadata")?;
    let metadata = serde_json::from_str::<IndieAuthMetadata>(&body).map_err(|error| {
        OAuthError::Network(format!("invalid IndieAuth metadata JSON: {error}"))
    })?;
    check_indieauth_endpoints(
        Some(me),
        &metadata.authorization_endpoint,
        &metadata.token_endpoint,
    )?;
    Ok(IndieAuthEndpoints {
        authorization_endpoint: metadata.authorization_endpoint,
        token_endpoint: metadata.token_endpoint,
    })
}

fn indieauth_http_client(timeout: Duration) -> Result<reqwest::blocking::Client, OAuthError> {
    reqwest::blocking::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| OAuthError::Network(format!("IndieAuth HTTP client failed: {error}")))
}

fn reject_indieauth_redirect(
    response: &reqwest::blocking::Response,
    stage: &str,
) -> Result<(), OAuthError> {
    if response.status().is_redirection() {
        return Err(OAuthError::Network(format!(
            "IndieAuth {stage} redirected; configure the final canonical HTTPS URL"
        )));
    }
    Ok(())
}

fn read_bounded_indieauth_text(
    response: impl Read,
    maximum_bytes: u64,
    stage: &str,
) -> Result<String, OAuthError> {
    let mut bytes = Vec::new();
    response
        .take(maximum_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            OAuthError::Network(format!("IndieAuth {stage} response read failed: {error}"))
        })?;
    if bytes.len() as u64 > maximum_bytes {
        return Err(OAuthError::Network(format!(
            "IndieAuth {stage} response exceeds {maximum_bytes} bytes"
        )));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// An `IndieAuth` URL: HTTPS, or with `loopback_http` also plain HTTP to this
/// machine.
fn parse_indieauth_url(
    raw: &str,
    label: &str,
    loopback_http: bool,
) -> Result<reqwest::Url, OAuthError> {
    let url = reqwest::Url::parse(raw).map_err(|error| {
        OAuthError::Network(format!("{label} must be an absolute URL: {error}"))
    })?;
    let local_http = loopback_http && url.scheme() == "http" && is_loopback_host(&url);
    if url.scheme() != "https" && !local_http {
        return Err(OAuthError::Network(format!("{label} must use HTTPS")));
    }
    Ok(url)
}

/// Whether an `IndieAuth` identity is on this machine (a local test issuer).
/// Only such an identity may use plain HTTP, for itself and the endpoints it
/// names: an HTTPS identity's profile could otherwise point Vulcan's code
/// exchange at services listening on the server's loopback.
fn identity_is_loopback(me: &str) -> bool {
    reqwest::Url::parse(me)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && is_loopback_host(&url))
}

/// Checks endpoints against the identity they serve: HTTPS, and plain HTTP to
/// loopback only for a loopback identity. Discovery applies it, and a
/// listener applies it to its configured endpoints, so the token endpoint
/// [`exchange_indieauth_code`] posts to has passed it.
pub fn check_indieauth_endpoints(
    me: Option<&str>,
    authorization_endpoint: &str,
    token_endpoint: &str,
) -> Result<(), OAuthError> {
    let local = me.is_some_and(identity_is_loopback);
    parse_indieauth_url(
        authorization_endpoint,
        "IndieAuth authorization endpoint",
        local,
    )?;
    parse_indieauth_url(token_endpoint, "IndieAuth token endpoint", local)?;
    Ok(())
}

/// Whether `url` names this machine. Plain HTTP to it never leaves the
/// host, so an issuer there (a local test issuer) may skip TLS.
fn is_loopback_host(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let address = host.trim_start_matches('[').trim_end_matches(']');
    address.parse::<std::net::IpAddr>().map_or_else(
        |_| host.eq_ignore_ascii_case("localhost"),
        |ip| ip.is_loopback(),
    )
}

fn discover_link_header_rel(
    headers: &reqwest::header::HeaderMap,
    target_rel: &str,
) -> Option<String> {
    headers
        .get_all(reqwest::header::LINK)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| discover_link_header_value_rel(value, target_rel))
}

fn discover_link_header_value_rel(value: &str, target_rel: &str) -> Option<String> {
    value.split(',').find_map(|part| {
        let part = part.trim();
        let (url_part, params) = part.split_once('>')?;
        let url = url_part.trim().strip_prefix('<')?.trim();
        params
            .split(';')
            .filter_map(|param| param.trim().split_once('='))
            .any(|(name, value)| {
                name.eq_ignore_ascii_case("rel")
                    && value
                        .trim_matches('"')
                        .split_whitespace()
                        .any(|rel| rel == target_rel)
            })
            .then(|| url.to_string())
    })
}

fn discover_html_link_rel(html: &str, target_rel: &str) -> Option<String> {
    let link_re = Regex::new(r"(?is)<link\b[^>]*>").expect("link regex should compile");
    let result = link_re.find_iter(html).find_map(|link| {
        let tag = link.as_str();
        let rel = html_attribute(tag, "rel")?;
        rel.split_whitespace()
            .any(|candidate| candidate == target_rel)
            .then(|| html_attribute(tag, "href"))
            .flatten()
    });
    result
}

fn html_attribute(tag: &str, name: &str) -> Option<String> {
    let pattern = format!(r#"(?is)\b{name}\s*=\s*("([^"]*)"|'([^']*)'|([^\s>]+))"#);
    let re = Regex::new(&pattern).expect("attribute regex should compile");
    let captures = re.captures(tag)?;
    captures
        .get(2)
        .or_else(|| captures.get(3))
        .or_else(|| captures.get(4))
        .map(|value| value.as_str().to_string())
}

fn resolve_url(base_url: &str, url: &str) -> Option<String> {
    reqwest::Url::parse(base_url)
        .ok()?
        .join(url)
        .ok()
        .map(Into::into)
}

fn parse_form_body(body: &str) -> std::collections::BTreeMap<String, String> {
    body.split('&')
        .filter(|part| !part.is_empty())
        .filter_map(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            Some((percent_decode_form(key)?, percent_decode_form(value)?))
        })
        .collect()
}

fn percent_decode_form(value: &str) -> Option<String> {
    let mut output = Vec::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let high = hex_value(bytes[index + 1])?;
                let low = hex_value(bytes[index + 2])?;
                output.push(high * 16 + low);
                index += 3;
            }
            b'%' => return None,
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(output).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn protected_resource_metadata_url(public_url: &str) -> Result<String, OAuthError> {
    let Some((scheme, rest)) = public_url.split_once("://") else {
        return Err(OAuthError::Config(
            "public OAuth resource URL must be absolute".to_string(),
        ));
    };
    let Some((host, path)) = rest.split_once('/') else {
        return Ok(format!(
            "{scheme}://{rest}/.well-known/oauth-protected-resource"
        ));
    };
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        Ok(format!(
            "{scheme}://{host}/.well-known/oauth-protected-resource"
        ))
    } else {
        Ok(format!(
            "{scheme}://{host}/.well-known/oauth-protected-resource/{path}"
        ))
    }
}

fn public_url_origin(public_url: &str) -> Result<String, OAuthError> {
    let Some((scheme, rest)) = public_url.split_once("://") else {
        return Err(OAuthError::Config(
            "public OAuth resource URL must be absolute".to_string(),
        ));
    };
    let host = rest.split('/').next().unwrap_or(rest);
    Ok(format!("{scheme}://{host}"))
}

fn unix_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_issuer_configuration_and_runtime_debug_never_expose_credentials() {
        let config = LocalOAuthIssuerConfig {
            public_url: "https://mcp.example.test/mcp".into(),
            client_id: "public-client-id".into(),
            client_secret: "private-client-marker".into(),
            signing_key: "private-signing-marker".into(),
            subject: "https://identity.example.test/me".into(),
            dcr_enabled: true,
        };
        let config_debug = format!("{config:?}");
        let issuer_debug = format!("{:?}", LocalOAuthIssuer::from_config(config).unwrap());
        for rendered in [config_debug, issuer_debug] {
            assert!(rendered.contains("[REDACTED]"));
            assert!(rendered.contains("public-client-id"));
            assert!(!rendered.contains("private-"));
        }
    }

    #[test]
    fn indieauth_response_reader_rejects_oversized_profile_and_metadata() {
        let exact = vec![b'a'; 8];
        assert_eq!(
            read_bounded_indieauth_text(std::io::Cursor::new(&exact), 8, "profile")
                .expect("bounded response"),
            "aaaaaaaa"
        );
        let oversized = vec![b'a'; 9];
        let error = read_bounded_indieauth_text(std::io::Cursor::new(&oversized), 8, "metadata")
            .expect_err("oversized response");
        assert!(error
            .to_string()
            .contains("metadata response exceeds 8 bytes"));
    }

    #[test]
    fn indieauth_http_client_does_not_follow_redirects() {
        use std::io::Write;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("client");
            // Drain the whole request before replying: closing a socket with unread bytes makes
            // Windows send a TCP RST, which can reach the client before the response does.
            let mut request = Vec::new();
            let mut byte = [0; 1];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).expect("request bytes");
                request.push(byte[0]);
            }
            assert!(request.starts_with(b"GET "));
            stream
                .write_all(b"HTTP/1.1 302 Found\r\nLocation: https://example.test/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .expect("redirect");
        });
        let response = indieauth_http_client(Duration::from_secs(1))
            .expect("client")
            .get(format!("http://{address}/profile"))
            .send()
            .expect("response");
        let error = reject_indieauth_redirect(&response, "profile")
            .expect_err("redirect requires explicit canonical identity URL");
        assert!(error.to_string().contains("final canonical HTTPS URL"));
        server.join().expect("server");
    }

    #[test]
    fn indieauth_http_client_times_out_on_a_stalled_response() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        // The server holds the connection open until the client gave up, so
        // a late timer on a loaded runner cannot see it closed instead.
        let (gave_up, client_done) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().expect("client");
            let _ = client_done.recv();
        });
        let error = indieauth_http_client(Duration::from_millis(50))
            .expect("client")
            .get(format!("http://{address}/profile"))
            .send()
            .expect_err("stalled response must time out");
        drop(gave_up);
        assert!(error.is_timeout());
        server.join().expect("server");
    }

    #[test]
    fn client_metadata_addresses_are_judged_by_any_embedded_ipv4() {
        for private in [
            "10.0.0.1",
            "100.64.0.1",
            "192.0.0.8",
            "198.18.0.1",
            "240.0.0.1",
            "::1",
            "::ffff:10.0.0.1",
            "::ffff:127.0.0.1",
            "::10.0.0.1",
            "64:ff9b::a00:1",
            "2002:a00:1::",
            "fec0::1",
            "2001:db8::1",
            "2001::1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(ip_is_non_public(private.parse().unwrap()), "{private}");
        }
        for public in [
            "93.184.216.34",
            "::ffff:93.184.216.34",
            "2606:4700::1111",
            "64:ff9b::5db8:d822",
        ] {
            assert!(!ip_is_non_public(public.parse().unwrap()), "{public}");
        }
    }

    #[test]
    fn client_metadata_is_cached_only_as_its_headers_allow_and_at_most_an_hour() {
        assert_eq!(client_metadata_cache_lifetime(None), None);
        assert_eq!(client_metadata_cache_lifetime(Some("public")), None);
        assert_eq!(
            client_metadata_cache_lifetime(Some("public, max-age=300")),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            client_metadata_cache_lifetime(Some("max-age=86400")),
            Some(MAX_CLIENT_METADATA_CACHE)
        );
        assert_eq!(client_metadata_cache_lifetime(Some("max-age=0")), None);
        assert_eq!(
            client_metadata_cache_lifetime(Some("max-age=600, no-store")),
            None
        );
        assert_eq!(client_metadata_cache_lifetime(Some("No-Cache")), None);
    }

    #[test]
    fn client_metadata_reads_stop_at_the_cap() {
        let small = read_bounded(&b"{}"[..], 4).unwrap();
        assert_eq!(small, b"{}");
        let exact = read_bounded(&b"abcd"[..], 4).unwrap();
        assert_eq!(exact.len(), 4);
        // An endless body is refused after limit + 1 bytes.
        assert!(read_bounded(std::io::repeat(b'x'), 64).is_err());
    }

    #[test]
    fn protected_resource_metadata_url_tracks_endpoint_path() {
        assert_eq!(
            protected_resource_metadata_url("https://wiki.example.test/mcp").unwrap(),
            "https://wiki.example.test/.well-known/oauth-protected-resource/mcp"
        );
        assert_eq!(
            protected_resource_metadata_url("https://wiki.example.test").unwrap(),
            "https://wiki.example.test/.well-known/oauth-protected-resource"
        );
    }

    #[test]
    fn protected_resource_metadata_url_rejects_relative_urls() {
        assert!(protected_resource_metadata_url("/mcp").is_err());
    }

    #[test]
    fn pkce_s256_challenge_matches_rfc_vector() {
        assert_eq!(
            pkce_s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn local_oauth_issuer_issues_and_validates_tokens() {
        let issuer = LocalOAuthIssuer::from_config(LocalOAuthIssuerConfig {
            public_url: "https://wiki.example.test/mcp".to_string(),
            client_id: "vulcan-mcp".to_string(),
            client_secret: "secret".to_string(),
            signing_key: "server-signing-key".to_string(),
            subject: "eric".to_string(),
            dcr_enabled: false,
        })
        .unwrap();
        let token = issuer.issue_access_token().unwrap();
        let identity = issuer.validate_bearer_token(&token).unwrap();
        assert_eq!(identity.subject, "eric");
        assert_eq!(
            issuer.authorization_server_metadata()["issuer"],
            issuer.public_url()
        );
    }

    #[test]
    fn local_oauth_issuer_issues_tokens_for_its_identity_only() {
        let issuer = LocalOAuthIssuer::from_config(LocalOAuthIssuerConfig {
            public_url: "https://wiki.example.test/mcp".to_string(),
            client_id: "vulcan-mcp".to_string(),
            client_secret: "secret".to_string(),
            signing_key: "server-signing-key".to_string(),
            subject: "https://tionis.dev/".to_string(),
            dcr_enabled: true,
        })
        .unwrap();
        assert!(issuer.authorization_server_metadata()["registration_endpoint"].is_string());
        assert_eq!(
            issuer.authorization_server_metadata()["client_id_metadata_document_supported"],
            true
        );
        assert!(
            issuer.authorization_server_metadata()["token_endpoint_auth_methods_supported"]
                .as_array()
                .expect("token auth methods")
                .contains(&Value::String("none".to_string()))
        );
        let token = issuer
            .issue_access_token_for_authorization(
                "https://tionis.dev/",
                "dynamic-client",
                &["mcp".to_string()],
                Some("01GRANT".to_string()),
            )
            .unwrap();
        let identity = issuer.validate_bearer_token(&token).unwrap();
        assert_eq!(identity.subject, "https://tionis.dev/");
        assert_eq!(identity.client_id.as_deref(), Some("dynamic-client"));
        assert_eq!(identity.scopes, ["mcp"]);
        assert_eq!(identity.grant_id.as_deref(), Some("01GRANT"));
        assert!(issuer
            .issue_access_token_for("https://someone-else.example/")
            .is_err());
    }

    #[test]
    fn local_oauth_rejects_tokens_signed_with_the_client_secret() {
        let issuer = LocalOAuthIssuer::from_config(LocalOAuthIssuerConfig {
            public_url: "https://wiki.example.test/mcp".to_string(),
            client_id: "vulcan-mcp".to_string(),
            client_secret: "client-secret".to_string(),
            signing_key: "server-signing-key".to_string(),
            subject: "eric".to_string(),
            dcr_enabled: false,
        })
        .unwrap();
        let now = unix_timestamp();
        let forged = encode(
            &Header::new(Algorithm::HS256),
            &LocalOAuthClaims {
                iss: issuer.public_url.clone(),
                sub: "eric".to_string(),
                aud: vec![issuer.public_url.clone()],
                exp: now + 3600,
                iat: now,
                email: None,
                permission_profile: Some("admin".to_string()),
                client_id: None,
                scope: Vec::new(),
                grant_id: None,
            },
            &EncodingKey::from_secret(b"client-secret").expect("key"),
        )
        .unwrap();

        assert!(issuer.validate_bearer_token(&forged).is_err());
    }

    #[test]
    fn local_oauth_rejects_tokens_for_another_subject() {
        let issuer = LocalOAuthIssuer::from_config(LocalOAuthIssuerConfig {
            public_url: "https://wiki.example.test/mcp".to_string(),
            client_id: "vulcan-mcp".to_string(),
            client_secret: "client-secret".to_string(),
            signing_key: "server-signing-key".to_string(),
            subject: "eric".to_string(),
            dcr_enabled: false,
        })
        .unwrap();
        let now = unix_timestamp();
        let other = encode(
            &Header::new(Algorithm::HS256),
            &LocalOAuthClaims {
                iss: issuer.public_url.clone(),
                sub: "mallory".to_string(),
                aud: vec![issuer.public_url.clone()],
                exp: now + 3600,
                iat: now,
                email: None,
                permission_profile: Some("unrestricted".to_string()),
                client_id: None,
                scope: Vec::new(),
                grant_id: None,
            },
            &EncodingKey::from_secret(b"server-signing-key").expect("key"),
        )
        .unwrap();
        assert!(issuer.validate_bearer_token(&other).is_err());
    }

    #[test]
    fn local_oauth_issuer_matches_indieauth_url_subjects_canonically() {
        let issuer = LocalOAuthIssuer::from_config(LocalOAuthIssuerConfig {
            public_url: "https://wiki.example.test/mcp".to_string(),
            client_id: "vulcan-mcp".to_string(),
            client_secret: "secret".to_string(),
            signing_key: "server-signing-key".to_string(),
            subject: "https://eric.wendland.dev".to_string(),
            dcr_enabled: true,
        })
        .unwrap();

        assert!(issuer.subject_allowed("https://eric.wendland.dev/"));
        let token = issuer
            .issue_access_token_for("https://eric.wendland.dev/")
            .unwrap();
        let identity = issuer.validate_bearer_token(&token).unwrap();
        assert_eq!(identity.subject, "https://eric.wendland.dev/");
    }

    #[test]
    fn indieauth_link_header_discovery_prefers_requested_rel() {
        let value = r#"<https://example.test/metadata>; rel="indieauth-metadata", <https://example.test/auth>; rel="authorization_endpoint""#;
        assert_eq!(
            discover_link_header_value_rel(value, "indieauth-metadata").as_deref(),
            Some("https://example.test/metadata")
        );
        assert_eq!(
            discover_link_header_value_rel(value, "authorization_endpoint").as_deref(),
            Some("https://example.test/auth")
        );
    }

    #[test]
    fn indieauth_html_link_discovery_accepts_attribute_ordering() {
        let html = r#"
            <link href="/metadata" rel="indieauth-metadata">
            <link rel="authorization_endpoint" href="/auth">
            <link rel="token_endpoint" href="/token">
        "#;
        assert_eq!(
            discover_html_link_rel(html, "indieauth-metadata").as_deref(),
            Some("/metadata")
        );
        assert_eq!(
            discover_html_link_rel(html, "authorization_endpoint").as_deref(),
            Some("/auth")
        );
        assert_eq!(
            resolve_url("https://eric.wendland.dev/profile", "/auth").as_deref(),
            Some("https://eric.wendland.dev/auth")
        );
    }

    #[test]
    fn indieauth_network_urls_must_use_https() {
        assert!(parse_indieauth_url("https://example.test/profile", "profile", false).is_ok());
        assert!(
            parse_indieauth_url("http://example.test/profile", "profile", false)
                .unwrap_err()
                .to_string()
                .contains("must use HTTPS")
        );
        // Loopback HTTP is no exception on its own: only a loopback identity grants it.
        assert!(parse_indieauth_url("http://127.0.0.1:8080/profile", "profile", false).is_err());
        assert!(exchange_indieauth_code(
            "http://example.test/token",
            "code",
            "https://wiki.example.test/oauth/callback",
            "https://wiki.example.test",
            "verifier",
        )
        .unwrap_err()
        .to_string()
        .contains("must use HTTPS"));
    }

    #[test]
    fn only_a_loopback_identity_may_name_plain_http_endpoints() {
        let remote = "https://example.test/eric";
        assert!(check_indieauth_endpoints(
            Some(remote),
            "https://example.test/auth",
            "https://example.test/token"
        )
        .is_ok());
        // An HTTPS identity's profile must not aim the code exchange at the
        // server's own loopback services.
        for local in [
            "http://127.0.0.1:8080/token",
            "http://[::1]/token",
            "http://localhost/token",
        ] {
            assert!(
                check_indieauth_endpoints(Some(remote), "https://example.test/auth", local)
                    .unwrap_err()
                    .to_string()
                    .contains("must use HTTPS"),
                "{local}"
            );
            assert!(
                check_indieauth_endpoints(Some(remote), local, "https://example.test/token")
                    .is_err(),
                "{local}"
            );
            assert!(
                check_indieauth_endpoints(None, local, local).is_err(),
                "{local}"
            );
        }
        // A lookalike host is not loopback.
        assert!(check_indieauth_endpoints(
            Some("http://127.0.0.1.example.test/eric"),
            "http://127.0.0.1/auth",
            "http://127.0.0.1/token"
        )
        .is_err());

        for identity in [
            "http://127.0.0.1:8080/eric",
            "https://localhost/eric",
            "http://[::1]/eric",
        ] {
            assert!(
                check_indieauth_endpoints(
                    Some(identity),
                    "http://127.0.0.1:8080/auth",
                    "http://localhost:8080/token"
                )
                .is_ok(),
                "{identity}"
            );
            // Still only loopback: a local identity cannot name plain HTTP elsewhere.
            assert!(
                check_indieauth_endpoints(
                    Some(identity),
                    "http://127.0.0.1:8080/auth",
                    "http://10.0.0.1/token"
                )
                .is_err(),
                "{identity}"
            );
        }
        // Nor can such a subject sign in for an HTTPS identity.
        assert!(!subjects_match(remote, "http://127.0.0.1:8080/eric"));
    }

    /// Answers one HTTP request on a loopback port with `response`.
    fn serve_once(response: String) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        use std::io::Write;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("client");
            let mut request = Vec::new();
            let mut byte = [0; 1];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).expect("request bytes");
                request.push(byte[0]);
            }
            stream.write_all(response.as_bytes()).expect("response");
        });
        (address, server)
    }

    #[test]
    fn a_loopback_identity_discovers_its_plain_http_endpoints() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("port");
        let port = listener.local_addr().expect("address").port();
        drop(listener);
        let body = "<title>Eric</title>";
        let (address, server) = serve_once(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\
             Link: <http://127.0.0.1:{port}/auth>; rel=\"authorization_endpoint\"\r\n\
             Link: </token>; rel=\"token_endpoint\"\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));
        let endpoints =
            discover_indieauth_endpoints(&format!("http://{address}/eric")).expect("endpoints");
        server.join().expect("server");
        assert_eq!(
            endpoints.authorization_endpoint,
            format!("http://127.0.0.1:{port}/auth")
        );
        assert_eq!(endpoints.token_endpoint, format!("http://{address}/token"));
    }

    #[test]
    fn discovery_refuses_redirects_so_none_can_move_it_to_loopback() {
        let (address, server) = serve_once(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/eric\r\n\
             Content-Length: 0\r\nConnection: close\r\n\r\n"
                .to_string(),
        );
        let error = discover_indieauth_endpoints(&format!("http://{address}/eric"))
            .expect_err("a redirect must fail discovery");
        server.join().expect("server");
        assert!(error.to_string().contains("redirected"), "{error}");
    }

    #[test]
    fn client_id_metadata_public_method_intersection_is_order_independent_and_fail_closed() {
        let base = serde_json::json!({
            "client_id": "https://client.example.test/client.json",
            "redirect_uris": ["https://client.example.test/callback"]
        });
        for (plural, legacy, public) in [
            (None, "none", true),
            (None, "private_key_jwt", false),
            (
                Some(serde_json::json!(["none", "private_key_jwt"])),
                "private_key_jwt",
                true,
            ),
            (
                Some(serde_json::json!(["private_key_jwt", "none"])),
                "private_key_jwt",
                true,
            ),
            (Some(serde_json::json!(["private_key_jwt"])), "none", false),
            (Some(serde_json::json!([])), "none", false),
            (
                Some(serde_json::json!(["client_secret_post"])),
                "none",
                false,
            ),
        ] {
            let mut value = base.clone();
            value["token_endpoint_auth_method"] = serde_json::json!(legacy);
            if let Some(plural) = plural {
                value["token_endpoint_auth_methods_supported"] = plural;
            }
            let metadata: ClientIdMetadataDocument = serde_json::from_value(value).unwrap();
            assert_eq!(metadata.supports_public_client_auth(), public);
        }
        for invalid in [
            serde_json::Value::Null,
            serde_json::json!("none"),
            serde_json::json!(["none", 1]),
            serde_json::json!({"none": true}),
        ] {
            let mut value = base.clone();
            value["token_endpoint_auth_methods_supported"] = invalid;
            assert!(serde_json::from_value::<ClientIdMetadataDocument>(value).is_err());
        }
    }

    #[test]
    fn client_id_metadata_rejects_non_public_urls_before_fetching() {
        for client_id in [
            "http://client.example.test/metadata.json",
            "https://localhost/metadata.json",
            "https://127.0.0.1/metadata.json",
            "https://[::1]/metadata.json",
            "https://client.local/metadata.json",
            "https://user@client.example.test/metadata.json",
        ] {
            assert!(fetch_client_id_metadata(client_id).is_err(), "{client_id}");
        }
        let metadata: ClientIdMetadataDocument = serde_json::from_value(serde_json::json!({
            "client_id": "https://client.example.test/metadata.json",
            "redirect_uris": ["https://client.example.test/callback"]
        }))
        .expect("metadata");
        assert_eq!(metadata.token_endpoint_auth_method, "none");
        assert_eq!(metadata.client_name, None);
    }

    #[test]
    fn client_id_metadata_reads_a_textual_client_name_and_ignores_others() {
        let document = |name: serde_json::Value| {
            serde_json::from_value::<ClientIdMetadataDocument>(serde_json::json!({
                "client_id": "https://client.example.test/metadata.json",
                "redirect_uris": ["https://client.example.test/callback"],
                "client_name": name,
            }))
            .expect("metadata")
            .client_name
        };
        assert_eq!(
            document(serde_json::json!(" Antigravity ")).as_deref(),
            Some("Antigravity")
        );
        assert_eq!(document(serde_json::json!("  ")), None);
        assert_eq!(document(serde_json::json!(42)), None);
        assert_eq!(document(serde_json::Value::Null), None);
    }
}
