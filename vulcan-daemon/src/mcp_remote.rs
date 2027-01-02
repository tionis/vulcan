//! Device-global definitions for remotely reachable MCP server instances.
//!
//! These definitions describe deployment ceilings and routing. They deliberately
//! contain no OAuth secrets, issued grants, refresh tokens, or session state.

use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::net::{IpAddr, SocketAddr};
use ulid::Ulid;

use crate::registry::WikiId;

pub const MCP_REMOTE_DEFINITION_VERSION: u32 = 1;
const MAX_REMOTE_ID_BYTES: usize = 64;
const MAX_PROFILE_BYTES: usize = 128;
const MAX_URL_BYTES: usize = 2_048;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct McpRemoteId(String);

impl McpRemoteId {
    pub fn parse(value: impl Into<String>) -> Result<Self, McpRemoteValidationError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= MAX_REMOTE_ID_BYTES
            && value.bytes().enumerate().all(|(index, byte)| match byte {
                b'a'..=b'z' | b'0'..=b'9' => true,
                b'-' | b'_' => index > 0,
                _ => false,
            });
        if !valid {
            return Err(McpRemoteValidationError::new(format!(
                "invalid remote MCP ID `{value}`; use 1-64 lowercase ASCII letters, digits, `-`, or `_`, starting with a letter or digit"
            )));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for McpRemoteId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpRemoteAuthentication {
    IndieAuth { identity: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRemoteVault {
    pub wiki_id: WikiId,
    pub ceiling_profile: String,
    #[serde(default = "default_permission_profile")]
    pub default_profile: String,
}

fn default_permission_profile() -> String {
    "readonly".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRemoteDefinition {
    pub version: u32,
    pub id: McpRemoteId,
    /// Generated identity, kept in `daemon.identities.toml` rather than in
    /// `daemon.toml`. Older files carry it inline and are migrated on load.
    #[serde(default)]
    pub instance_id: Ulid,
    pub bind: String,
    pub public_url: String,
    pub authentication: McpRemoteAuthentication,
    pub vaults: Vec<McpRemoteVault>,
    /// Restricts OAuth clients to HTTPS redirects on these hosts (or their
    /// subdomains). Empty, the default, allows any valid redirect, and the
    /// consent page shows where the authorization goes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redirect_hosts: Vec<String>,
    /// Reverse proxies on this device's network whose `X-Forwarded-For`
    /// names the client (exact addresses). Empty, the default, takes the
    /// TCP peer as the client. Device-local: set in `daemon.toml` only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_proxies: Vec<IpAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddMcpRemoteRequest {
    pub id: McpRemoteId,
    pub bind: String,
    pub public_url: String,
    pub authentication: McpRemoteAuthentication,
    pub vaults: Vec<McpRemoteVault>,
    pub redirect_hosts: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateMcpRemoteRequest {
    pub bind: Option<String>,
    pub public_url: Option<String>,
    pub authentication: Option<McpRemoteAuthentication>,
    pub vaults: Option<Vec<McpRemoteVault>>,
    pub redirect_hosts: Option<Vec<String>>,
}

impl AddMcpRemoteRequest {
    pub(crate) fn into_definition(self) -> Result<McpRemoteDefinition, McpRemoteValidationError> {
        let mut definition = McpRemoteDefinition {
            version: MCP_REMOTE_DEFINITION_VERSION,
            id: self.id,
            instance_id: Ulid::new(),
            bind: self.bind,
            public_url: self.public_url,
            authentication: self.authentication,
            vaults: self.vaults,
            redirect_hosts: self.redirect_hosts,
            trusted_proxies: Vec::new(),
        };
        normalize_definition(&mut definition)?;
        Ok(definition)
    }
}

impl UpdateMcpRemoteRequest {
    pub(crate) fn apply(
        self,
        mut definition: McpRemoteDefinition,
    ) -> Result<McpRemoteDefinition, McpRemoteValidationError> {
        if let Some(bind) = self.bind {
            definition.bind = bind;
        }
        if let Some(public_url) = self.public_url {
            definition.public_url = public_url;
        }
        if let Some(authentication) = self.authentication {
            definition.authentication = authentication;
        }
        if let Some(vaults) = self.vaults {
            definition.vaults = vaults;
        }
        if let Some(redirect_hosts) = self.redirect_hosts {
            definition.redirect_hosts = redirect_hosts;
        }
        normalize_definition(&mut definition)?;
        Ok(definition)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpRemoteValidationError {
    detail: String,
}

impl McpRemoteValidationError {
    fn new(detail: String) -> Self {
        Self { detail }
    }
}

impl Display for McpRemoteValidationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl Error for McpRemoteValidationError {}

pub(crate) fn validate_definition(
    definition: &McpRemoteDefinition,
) -> Result<(), McpRemoteValidationError> {
    if definition.version != MCP_REMOTE_DEFINITION_VERSION {
        return Err(McpRemoteValidationError::new(format!(
            "remote MCP `{}` uses unsupported definition version {}",
            definition.id, definition.version
        )));
    }
    McpRemoteId::parse(definition.id.as_str())?;
    validate_bind(&definition.bind)?;
    validate_https_url(&definition.public_url, "public URL")?;
    match &definition.authentication {
        McpRemoteAuthentication::IndieAuth { identity } => {
            validate_identity_url(identity)?;
        }
    }
    if definition.vaults.is_empty() {
        return Err(McpRemoteValidationError::new(format!(
            "remote MCP `{}` must expose at least one registered wiki",
            definition.id
        )));
    }
    let mut wiki_ids = std::collections::BTreeSet::new();
    for vault in &definition.vaults {
        if !wiki_ids.insert(&vault.wiki_id) {
            return Err(McpRemoteValidationError::new(format!(
                "remote MCP `{}` contains duplicate wiki `{}`",
                definition.id, vault.wiki_id
            )));
        }
        validate_profile_name(&vault.ceiling_profile, "ceiling")?;
        validate_profile_name(&vault.default_profile, "default")?;
    }
    for host in &definition.redirect_hosts {
        validate_redirect_host(host)?;
    }
    Ok(())
}

/// A redirect host is a bare domain name or IP address: no scheme, port,
/// path or wildcard (subdomains always match).
fn validate_redirect_host(host: &str) -> Result<(), McpRemoteValidationError> {
    let valid = !host.is_empty()
        && host.len() <= 253
        && host.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '.' | '-')
        })
        && url::Url::parse(&format!("https://{host}/"))
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .is_some_and(|parsed| parsed == host);
    if valid {
        Ok(())
    } else {
        Err(McpRemoteValidationError::new(format!(
            "redirect host `{host}` must be a bare lowercase host name such as `claude.ai`"
        )))
    }
}

fn normalize_definition(
    definition: &mut McpRemoteDefinition,
) -> Result<(), McpRemoteValidationError> {
    definition.public_url = normalized_https_url(&definition.public_url, "public URL")?;
    match &mut definition.authentication {
        McpRemoteAuthentication::IndieAuth { identity } => {
            *identity = normalized_url(identity, "IndieAuth identity", true)?;
        }
    }
    for host in &mut definition.redirect_hosts {
        *host = host.trim().to_ascii_lowercase();
    }
    definition.redirect_hosts.sort();
    definition.redirect_hosts.dedup();
    definition.trusted_proxies.sort();
    definition.trusted_proxies.dedup();
    definition
        .vaults
        .sort_by(|left, right| left.wiki_id.cmp(&right.wiki_id));
    validate_definition(definition)
}

/// Named remotes always authenticate with OAuth and Vulcan consent, so any
/// socket address is acceptable, including a private-network address that a
/// reverse proxy on another host reaches, or a wildcard.
fn validate_bind(bind: &str) -> Result<(), McpRemoteValidationError> {
    bind.parse::<SocketAddr>().map(|_| ()).map_err(|error| {
        McpRemoteValidationError::new(format!(
            "remote MCP bind address `{bind}` is invalid: {error}"
        ))
    })
}

fn validate_https_url(value: &str, label: &str) -> Result<(), McpRemoteValidationError> {
    normalized_https_url(value, label).map(|_| ())
}

/// An `IndieAuth` identity is HTTPS, or plain HTTP on this machine (a local
/// test issuer), like the endpoints Vulcan discovers from it. The public URL
/// stays HTTPS.
fn validate_identity_url(value: &str) -> Result<(), McpRemoteValidationError> {
    normalized_url(value, "IndieAuth identity", true).map(|_| ())
}

fn normalized_https_url(value: &str, label: &str) -> Result<String, McpRemoteValidationError> {
    normalized_url(value, label, false)
}

fn normalized_url(
    value: &str,
    label: &str,
    loopback_http: bool,
) -> Result<String, McpRemoteValidationError> {
    let url = reqwest::Url::parse(value).map_err(|error| {
        McpRemoteValidationError::new(format!("remote MCP {label} is invalid: {error}"))
    })?;
    let scheme_allowed =
        url.scheme() == "https" || (loopback_http && url.scheme() == "http" && is_loopback(&url));
    if value.len() > MAX_URL_BYTES
        || !scheme_allowed
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(McpRemoteValidationError::new(format!(
            "remote MCP {label} must be a bounded HTTPS URL without credentials, query, or fragment"
        )));
    }
    Ok(url.to_string())
}

/// Whether `url` names this machine, where plain HTTP never leaves the host.
pub(crate) fn is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .map_or_else(
            |_| host.eq_ignore_ascii_case("localhost"),
            |ip| ip.is_loopback(),
        )
}

fn validate_profile_name(value: &str, label: &str) -> Result<(), McpRemoteValidationError> {
    if value.is_empty()
        || value.len() > MAX_PROFILE_BYTES
        || value.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(McpRemoteValidationError::new(format!(
            "remote MCP {label} permission profile must contain 1-{MAX_PROFILE_BYTES} non-control bytes"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition() -> McpRemoteDefinition {
        AddMcpRemoteRequest {
            id: McpRemoteId::parse("personal-chatgpt").expect("remote ID"),
            bind: "127.0.0.1:8765".to_string(),
            public_url: "https://mcp.example.test/personal".to_string(),
            authentication: McpRemoteAuthentication::IndieAuth {
                identity: "https://example.test/eric".to_string(),
            },
            vaults: vec![McpRemoteVault {
                wiki_id: WikiId::parse("personal").expect("wiki ID"),
                ceiling_profile: "agent".to_string(),
                default_profile: "readonly".to_string(),
            }],
            redirect_hosts: Vec::new(),
        }
        .into_definition()
        .expect("definition")
    }

    #[test]
    fn trusted_proxies_are_read_from_daemon_toml_and_kept_by_updates() {
        let mut definition = definition();
        definition.instance_id = Ulid::nil();
        let text = toml::to_string(&definition).expect("serialize");
        assert!(!text.contains("trusted_proxies"), "{text}");
        // Top-level keys come before the tables `toml` writes.
        let text = format!("trusted_proxies = [\"::1\", \"127.0.0.1\", \"::1\"]\n{text}");
        let mut parsed: McpRemoteDefinition = toml::from_str(&text).expect("parse");
        normalize_definition(&mut parsed).expect("normalize");
        assert_eq!(
            parsed.trusted_proxies,
            vec![
                "127.0.0.1".parse::<IpAddr>().unwrap(),
                "::1".parse::<IpAddr>().unwrap()
            ]
        );
        let updated = UpdateMcpRemoteRequest {
            public_url: Some("https://mcp.example.test/other".to_string()),
            ..UpdateMcpRemoteRequest::default()
        }
        .apply(parsed.clone())
        .expect("update");
        assert_eq!(updated.trusted_proxies, parsed.trusted_proxies);
        let text = text.replace("\"::1\", \"127.0.0.1\"", "\"proxy.example\"");
        assert!(toml::from_str::<McpRemoteDefinition>(&text).is_err());
    }

    #[test]
    fn remote_definition_normalizes_urls() {
        let mut request = definition();
        request.public_url = "https://mcp.example.test/personal/../notes".to_string();
        normalize_definition(&mut request).expect("normalized definition");
        assert_eq!(request.public_url, "https://mcp.example.test/notes");
    }

    #[test]
    fn only_a_loopback_identity_may_use_plain_http() {
        let mut local = definition();
        local.authentication = McpRemoteAuthentication::IndieAuth {
            identity: "http://127.0.0.1:8080/eric".to_string(),
        };
        validate_definition(&local).expect("a loopback identity may be HTTP");

        let mut remote = definition();
        remote.authentication = McpRemoteAuthentication::IndieAuth {
            identity: "http://example.test/eric".to_string(),
        };
        assert!(validate_definition(&remote).is_err());

        let mut public = definition();
        public.public_url = "http://127.0.0.1:8080/mcp".to_string();
        assert!(validate_definition(&public).is_err());
    }

    #[test]
    fn stored_definitions_with_tool_packs_still_load() {
        let original = definition();
        let mut stored = toml::Value::try_from(&original).unwrap();
        stored["vaults"][0].as_table_mut().unwrap().insert(
            "tool_packs".into(),
            toml::Value::Array(vec!["search".into()]),
        );
        let loaded: McpRemoteDefinition = stored.try_into().unwrap();
        assert_eq!(loaded, original);
        assert!(!toml::to_string(&loaded).unwrap().contains("tool_packs"));
    }

    #[test]
    fn redirect_hosts_default_to_open_normalize_and_reject_urls() {
        let open = definition();
        assert!(open.redirect_hosts.is_empty());
        let rendered = toml::to_string(&open).unwrap();
        assert!(!rendered.contains("redirect_hosts"), "{rendered}");

        let mut listed = definition();
        listed.redirect_hosts = vec![
            " Claude.AI ".into(),
            "chatgpt.com".into(),
            "claude.ai".into(),
        ];
        normalize_definition(&mut listed).expect("normalized hosts");
        assert_eq!(listed.redirect_hosts, ["chatgpt.com", "claude.ai"]);

        for host in [
            "https://claude.ai",
            "claude.ai/callback",
            "claude.ai:443",
            "*.claude.ai",
            "",
        ] {
            let mut candidate = definition();
            candidate.redirect_hosts = vec![host.to_string()];
            assert!(validate_definition(&candidate).is_err(), "{host}");
        }
    }

    #[test]
    fn remote_definition_rejects_unsafe_network_and_authority_values() {
        let mut candidate = definition();
        candidate.bind = "localhost:8765".to_string();
        assert!(validate_definition(&candidate).is_err());

        let mut candidate = definition();
        candidate.public_url = "http://mcp.example.test/personal".to_string();
        assert!(validate_definition(&candidate).is_err());
    }

    #[test]
    fn remote_definition_accepts_non_loopback_binds() {
        for bind in ["0.0.0.0:8765", "[::]:8765", "100.102.174.182:8765"] {
            let mut candidate = definition();
            candidate.bind = bind.to_string();
            assert!(validate_definition(&candidate).is_ok(), "{bind}");
        }
    }

    #[test]
    fn remote_ids_are_url_safe_and_bounded() {
        assert!(McpRemoteId::parse("personal-chatgpt").is_ok());
        for invalid in ["", "ChatGPT", "-remote", "remote/path"] {
            assert!(McpRemoteId::parse(invalid).is_err());
        }
    }
}
