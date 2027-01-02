//! Shared authentication policy for foreground and resident MCP HTTP hosts.

use std::collections::BTreeMap;
use std::net::SocketAddr;
#[cfg(feature = "oauth")]
use std::sync::Arc;
#[cfg(feature = "oauth")]
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use ulid::Ulid;
#[cfg(feature = "oauth")]
use vulcan_core::LocalOAuthIssuer;

use crate::http_policy::{mcp_origin_allowed, mcp_public_origin_allowed};
use crate::mcp_oauth_policy::DEFAULT_MCP_OAUTH_SCOPES;
#[cfg(feature = "oauth")]
use crate::mcp_remote_runtime::{NamedMcpRuntime, NamedServiceTokenRequest, NamedTokenRequest};
use crate::mcp_session::McpSessionAuthority;
#[cfg(feature = "oauth")]
use crate::mcp_state::SERVICE_TOKEN_PREFIX;

/// The listener's OAuth authorization server: Vulcan's own issuer, which
/// named remotes run. (External resource-server mode was removed.)
#[cfg(feature = "oauth")]
pub type McpOAuthMode = Arc<LocalOAuthIssuer>;

#[derive(Clone, Copy)]
pub struct McpHttpAuthOptions<'a> {
    pub instance_id: Ulid,
    pub bind_addr: SocketAddr,
    pub auth_token: Option<&'a str>,
    pub permission_profile: Option<&'a str>,
    #[cfg(feature = "oauth")]
    pub oauth: Option<&'a McpOAuthMode>,
    #[cfg(feature = "oauth")]
    pub named_runtime: Option<&'a NamedMcpRuntime>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum McpHttpAuthError {
    Http {
        status: u16,
        message: String,
    },
    #[cfg(feature = "oauth")]
    OAuth {
        message: String,
        rejected_bearer: bool,
        /// No bearer token was sent: the challenge then names no error.
        missing_token: bool,
    },
}

#[cfg(feature = "oauth")]
fn oauth_error(message: impl Into<String>, rejected_bearer: bool) -> McpHttpAuthError {
    McpHttpAuthError::OAuth {
        message: message.into(),
        rejected_bearer,
        missing_token: false,
    }
}

/// Headers must use the HTTP codec's normalized lowercase names.
#[allow(clippy::too_many_lines)]
pub fn authenticate_mcp_http_request(
    options: McpHttpAuthOptions<'_>,
    headers: &BTreeMap<String, String>,
) -> Result<McpSessionAuthority, McpHttpAuthError> {
    let mut credential = "loopback-unauthenticated".to_string();
    #[allow(unused_mut)]
    let mut client_id = None;
    #[allow(unused_mut)]
    let mut subject = None;
    #[allow(unused_mut)]
    let mut permission_profile = options.permission_profile.map(str::to_owned);
    #[cfg(feature = "oauth")]
    let mut grant_id = None;
    #[allow(unused_mut)]
    let mut scopes = DEFAULT_MCP_OAUTH_SCOPES
        .iter()
        .map(|scope| (*scope).to_string())
        .collect();
    // A named remote also takes service tokens: static bearer tokens that
    // each act as a connection grant.
    #[cfg(feature = "oauth")]
    let service_token = options
        .named_runtime
        .and(options.oauth)
        .and_then(|_| bearer_token(headers))
        .filter(|token| token.starts_with(SERVICE_TOKEN_PREFIX));
    #[cfg(feature = "oauth")]
    if let (Some(oauth), None) = (options.oauth, service_token.as_ref()) {
        let token = bearer_token(headers).ok_or_else(|| McpHttpAuthError::OAuth {
            message: "missing OAuth bearer token".to_string(),
            rejected_bearer: false,
            missing_token: true,
        })?;
        let identity = oauth
            .validate_bearer_token(&token)
            .map_err(|error| oauth_error(error.to_string(), true))?;
        subject = Some(identity.subject);
        client_id = identity.client_id;
        scopes = identity.scopes;
        grant_id = identity.grant_id;
        credential = token;
    }
    if let Some(expected) = options.auth_token {
        // Only `Authorization: Bearer`, compared in constant time.
        let Some(actual) = bearer_token(headers).filter(|actual| {
            actual.len() == expected.len()
                && bool::from(actual.as_bytes().ct_eq(expected.as_bytes()))
        }) else {
            return Err(McpHttpAuthError::Http {
                status: 401,
                message: "missing or invalid bearer token".into(),
            });
        };
        credential = actual;
    }
    #[cfg(feature = "oauth")]
    let public_url = options.oauth.map(|oauth| oauth.public_url());
    #[cfg(not(feature = "oauth"))]
    let public_url = None;
    if headers.get("origin").is_some_and(|origin| {
        !mcp_origin_allowed(origin, options.bind_addr)
            && !mcp_public_origin_allowed(origin, public_url)
    }) {
        return Err(McpHttpAuthError::Http {
            status: 403,
            message: "invalid Origin header".into(),
        });
    }
    #[cfg(feature = "oauth")]
    if let Some(named) = options.named_runtime {
        let oauth = options.oauth.ok_or_else(|| McpHttpAuthError::Http {
            status: 500,
            message: "named MCP runtime requires OAuth".into(),
        })?;
        if let Some(token) = &service_token {
            return named
                .authorize_service_token(&NamedServiceTokenRequest {
                    remote_instance_id: options.instance_id,
                    token,
                    resource: oauth.public_url(),
                    now: unix_now()?,
                })
                .map_err(|error| oauth_error(error, true));
        }
        let grant_id = grant_id
            .as_deref()
            .and_then(|value| value.parse::<Ulid>().ok())
            .ok_or_else(|| oauth_error("access token is not bound to a connection grant", false))?;
        let client_id = client_id
            .ok_or_else(|| oauth_error("access token has no OAuth client binding", false))?;
        let now = unix_now()?;
        return named
            .authorize_token(&NamedTokenRequest {
                remote_instance_id: options.instance_id,
                grant_id,
                client_id: &client_id,
                subject: subject.as_deref(),
                scopes: &scopes,
                resource: oauth.public_url(),
                credential: &credential,
                now,
            })
            .map_err(|error| oauth_error(error, false));
    }
    Ok(McpSessionAuthority::direct(
        options.instance_id,
        &credential,
        client_id,
        subject,
        permission_profile,
        scopes,
    ))
}

#[cfg(feature = "oauth")]
fn unix_now() -> Result<u64, McpHttpAuthError> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| McpHttpAuthError::Http {
            status: 500,
            message: error.to_string(),
        })?
        .as_secs())
}

fn bearer_token(headers: &BTreeMap<String, String>) -> Option<String> {
    headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> McpHttpAuthOptions<'static> {
        McpHttpAuthOptions {
            instance_id: Ulid::nil(),
            bind_addr: "127.0.0.1:4321".parse().unwrap(),
            auth_token: Some("secret"),
            permission_profile: Some("readonly"),
            #[cfg(feature = "oauth")]
            oauth: None,
            #[cfg(feature = "oauth")]
            named_runtime: None,
        }
    }

    #[test]
    fn shared_token_authentication_accepts_only_the_bearer_header() {
        // The former X-Vulcan-Token header is no longer read.
        let mut headers = BTreeMap::from([("x-vulcan-token".into(), "secret".into())]);
        assert!(matches!(
            authenticate_mcp_http_request(options(), &headers),
            Err(McpHttpAuthError::Http { status: 401, .. })
        ));
        headers.insert("authorization".into(), "Bearer secre".into());
        assert!(matches!(
            authenticate_mcp_http_request(options(), &headers),
            Err(McpHttpAuthError::Http { status: 401, .. })
        ));
        headers.insert("authorization".into(), "Bearer wrong".into());
        assert!(matches!(
            authenticate_mcp_http_request(options(), &headers),
            Err(McpHttpAuthError::Http { status: 401, .. })
        ));
        headers.insert("authorization".into(), "Bearer secret".into());
        assert!(authenticate_mcp_http_request(options(), &headers).is_ok());
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn oauth_identity_scopes_and_credentials_bind_the_authority() {
        let subject = "https://identity.example.test/me";
        let issuer = Arc::new(
            LocalOAuthIssuer::from_config(vulcan_core::LocalOAuthIssuerConfig {
                public_url: "https://mcp.example.test/mcp".into(),
                client_id: "static-client".into(),
                client_secret: "static-secret".into(),
                signing_key: "test-signing-key".into(),
                subject: subject.into(),
                dcr_enabled: true,
            })
            .unwrap(),
        );
        let scopes = vec!["mcp:tools".into()];
        let token = issuer
            .issue_access_token_for_authorization(subject, "client", &scopes, None)
            .unwrap();
        let oauth: McpOAuthMode = issuer;
        let authenticate = |headers: &BTreeMap<String, String>| {
            let mut policy = options();
            policy.auth_token = None;
            policy.oauth = Some(&oauth);
            authenticate_mcp_http_request(policy, headers)
        };
        assert!(matches!(
            authenticate(&BTreeMap::new()),
            Err(McpHttpAuthError::OAuth {
                rejected_bearer: false,
                ..
            })
        ));
        let headers = BTreeMap::from([("authorization".into(), format!("Bearer {token}"))]);
        let authority = authenticate(&headers).unwrap();
        assert_eq!(authority.subject.as_deref(), Some(subject));
        assert_eq!(authority.client_id.as_deref(), Some("client"));
        // Legacy per-family scopes are read as the one `mcp` scope.
        assert_eq!(authority.scopes, ["mcp"]);
        assert_eq!(authority.permission_profile.as_deref(), Some("readonly"));
        assert!(!format!("{authority:?}").contains(&token));
        let invalid = BTreeMap::from([("authorization".into(), "Bearer invalid".into())]);
        assert!(matches!(
            authenticate(&invalid),
            Err(McpHttpAuthError::OAuth {
                rejected_bearer: true,
                ..
            })
        ));
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn a_named_remote_takes_its_service_tokens_as_their_grant() {
        use crate::mcp_remote::McpRemoteId;
        use crate::mcp_remote_runtime::{NamedMcpVaultRuntime, NamedServiceTokenCreation};
        use crate::mcp_state::McpAuthorizationStore;
        use crate::registry::WikiId;
        use vulcan_core::VaultPaths;

        let temporary = tempfile::tempdir().unwrap();
        let vault = temporary.path().join("personal");
        std::fs::create_dir_all(&vault).unwrap();
        let paths = VaultPaths::new(&vault);
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        let named = NamedMcpRuntime {
            remote_id: McpRemoteId::parse("personal").unwrap(),
            vaults: BTreeMap::from([(
                WikiId::parse("personal").unwrap(),
                NamedMcpVaultRuntime {
                    paths,
                    ceiling_profile: "readonly".into(),
                    default_profile: "readonly".into(),
                },
            )]),
            authorization_store: McpAuthorizationStore::at(temporary.path().join("state")),
            pairing: None,
        };
        let issuer: McpOAuthMode = Arc::new(
            LocalOAuthIssuer::from_config(vulcan_core::LocalOAuthIssuerConfig {
                public_url: "https://mcp.example.test/mcp".into(),
                client_id: "static-client".into(),
                client_secret: "static-secret".into(),
                signing_key: "test-signing-key".into(),
                subject: "https://identity.example.test/me".into(),
                dcr_enabled: true,
            })
            .unwrap(),
        );
        let instance_id = Ulid::new();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let (report, token) = named
            .create_service_token(
                &NamedServiceTokenCreation {
                    remote_instance_id: instance_id,
                    subject: "https://identity.example.test/me",
                    audience: "https://mcp.example.test/mcp",
                    wiki_id: None,
                    name: "sprites",
                    permission_profile: None,
                    expires: "7d",
                    now,
                    replaces: None,
                    id: None,
                    pairing_approver: None,
                },
                false,
            )
            .unwrap();
        let token = token.unwrap();
        let authenticate = |headers: &BTreeMap<String, String>| {
            let mut policy = options();
            policy.instance_id = instance_id;
            policy.auth_token = None;
            policy.oauth = Some(&issuer);
            policy.named_runtime = Some(&named);
            authenticate_mcp_http_request(policy, headers)
        };
        let mut headers =
            BTreeMap::from([("authorization".into(), format!("Bearer {}", token.expose()))]);
        let authority = authenticate(&headers).unwrap();
        assert_eq!(authority.grant_id, Some(report.id));
        assert!(!format!("{authority:?}").contains(token.expose()));
        // The Origin policy still applies.
        headers.insert("origin".into(), "https://evil.example".into());
        assert!(matches!(
            authenticate(&headers),
            Err(McpHttpAuthError::Http { status: 403, .. })
        ));
        headers.remove("origin");
        named
            .authorization_store
            .revoke_grant(report.id, now, false)
            .unwrap();
        assert!(matches!(
            authenticate(&headers),
            Err(McpHttpAuthError::OAuth {
                rejected_bearer: true,
                ..
            })
        ));
    }

    #[test]
    fn origin_policy_and_authentication_order_are_shared() {
        let mut headers = BTreeMap::from([("origin".into(), "https://evil.example".into())]);
        assert!(matches!(
            authenticate_mcp_http_request(options(), &headers),
            Err(McpHttpAuthError::Http { status: 401, .. })
        ));
        headers.insert("authorization".into(), "Bearer secret".into());
        assert!(matches!(
            authenticate_mcp_http_request(options(), &headers),
            Err(McpHttpAuthError::Http { status: 403, .. })
        ));
        headers.insert("origin".into(), "http://127.0.0.1:4321".into());
        assert!(authenticate_mcp_http_request(options(), &headers).is_ok());
        let mut local = options();
        local.auth_token = None;
        assert!(authenticate_mcp_http_request(local, &BTreeMap::new()).is_ok());
    }
}
