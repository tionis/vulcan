//! Per-listener MCP host state shared by foreground and resident adapters.
//!
//! OAuth endpoints and authentication use this same state, rather than
//! rebuilding transport-specific authority from CLI options.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use ulid::Ulid;
use vulcan_app::mcp_operations::McpOperationRegistry;
use vulcan_app::routed::render::RetainedRenders;
#[cfg(feature = "oauth")]
use vulcan_core::LocalOAuthIssuer;
use vulcan_core::VaultPaths;

#[cfg(feature = "oauth")]
use crate::mcp_http_auth::McpOAuthMode;
use crate::mcp_http_auth::{authenticate_mcp_http_request, McpHttpAuthError, McpHttpAuthOptions};
use crate::mcp_http_codec::McpHttpRequest;
use crate::mcp_session::{McpSessionAuthority, McpSessionRegistry};
#[cfg(feature = "oauth")]
use crate::{
    mcp_oauth_authorize::{IndieAuthExchange, McpAuthorizeEndpoint},
    mcp_oauth_browser::{IndieAuthConfig, PendingConsentMap, PendingIndieAuthMap},
    mcp_oauth_clients::OAuthClientRegistry,
    mcp_oauth_codes::McpAuthorizationCodeMap,
    mcp_oauth_consent::McpConsentEndpoint,
    mcp_oauth_routes::McpOAuthRoutes,
    mcp_oauth_token::McpLocalTokenEndpoint,
    mcp_remote_runtime::NamedMcpRuntime,
};

#[derive(Debug, Clone)]
pub struct McpHttpHost<C> {
    pub paths: VaultPaths,
    pub requested_profile: Option<String>,
    pub endpoint: String,
    pub auth_token: Option<String>,
    pub bind_addr: SocketAddr,
    /// Reverse proxies whose `X-Forwarded-For` names the client
    /// (`McpRemoteDefinition::trusted_proxies`).
    pub trusted_proxies: Vec<IpAddr>,
    pub instance_id: Ulid,
    pub sessions: Arc<McpSessionRegistry<C>>,
    /// Records of tool calls not kept in the hosted ledger, for `operation_get`.
    pub operations: Arc<McpOperationRegistry>,
    pub request_timeout: Duration,
    /// What the listener keeps for rendering its vault, shared by sessions.
    pub renders: Arc<RetainedRenders>,
    /// Web sessions of the hub's operator UI (`<endpoint>/hub`).
    pub hub_web: Arc<crate::hub_web::HubWebSessions>,
    /// The co-edited documents of every vault the listener serves
    /// (`<endpoint>/app/collab`).
    pub collab: Arc<vulcan_app::collab::service::CollabService>,
    /// Where the operator views read the device's daemon state from.
    pub admin: crate::web_admin::AdminSource,
    #[cfg(feature = "oauth")]
    pub oauth: Option<McpOAuthMode>,
    #[cfg(feature = "oauth")]
    pub oauth_codes: Arc<McpAuthorizationCodeMap>,
    #[cfg(feature = "oauth")]
    pub oauth_clients: Arc<OAuthClientRegistry>,
    #[cfg(feature = "oauth")]
    pub oauth_pending_indieauth: Arc<PendingIndieAuthMap>,
    #[cfg(feature = "oauth")]
    pub oauth_pending_consent: Arc<PendingConsentMap>,
    #[cfg(feature = "oauth")]
    pub oauth_dcr_enabled: bool,
    #[cfg(feature = "oauth")]
    pub oauth_dcr_allowed_redirect_hosts: Vec<String>,
    #[cfg(feature = "oauth")]
    pub oauth_indieauth: Option<IndieAuthConfig>,
    #[cfg(feature = "oauth")]
    pub named_runtime: Option<NamedMcpRuntime>,
}

/// Authority-bound inputs to the transport-neutral application protocol core.
#[derive(Debug, Clone)]
pub struct McpHttpProtocolConfig {
    pub paths: VaultPaths,
    pub permission_profile: Option<String>,
    /// The authenticated OAuth client and subject, for commit attribution.
    pub client_id: Option<String>,
    pub subject: Option<String>,
    /// The connection grant in the hub: a stable key and its display name.
    /// A stored grant is keyed by its id; other connections by how they
    /// authenticate (`token@<device>`, `loopback@<device>`).
    pub grant_key: String,
    pub grant_name: String,
    /// What the request log calls this server: the named remote, or `http`.
    pub server: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpHttpProtocolConfigError {
    pub status: u16,
    pub message: String,
}

impl<C> McpHttpHost<C> {
    /// Select the consent-bound vault and profile before creating session state.
    /// CLI parsing is not part of this boundary; authenticated named grants must
    /// not fall back to the listener's default vault or profile.
    pub fn protocol_config(
        &self,
        authority: &McpSessionAuthority,
    ) -> Result<McpHttpProtocolConfig, McpHttpProtocolConfigError> {
        #[cfg(feature = "oauth")]
        let named = self
            .named_runtime
            .as_ref()
            .map(|runtime| runtime.session_config(authority, self.instance_id))
            .transpose()
            .map_err(|message| McpHttpProtocolConfigError {
                status: 403,
                message: message.to_string(),
            })?;
        #[cfg(feature = "oauth")]
        let (paths, named_profile) = named.as_ref().map_or((&self.paths, None), |named| {
            (&named.paths, Some(named.permission_profile.as_str()))
        });
        #[cfg(not(feature = "oauth"))]
        let (paths, named_profile): (_, Option<&str>) = (&self.paths, None);
        let (grant_key, grant_name) = if let Some(grant) = authority.grant_id {
            let key = grant.to_string();
            #[cfg(feature = "oauth")]
            let name = named.as_ref().map_or_else(
                || vulcan_app::hub::unnamed_grant(&key),
                |named| named.grant_name.clone(),
            );
            #[cfg(not(feature = "oauth"))]
            let name = vulcan_app::hub::unnamed_grant(&key);
            (key, name)
        } else {
            let kind = if self.auth_token.is_some() {
                "token"
            } else {
                "loopback"
            };
            let name = vulcan_app::hub::fixed_grant_name(kind);
            (name.clone(), name)
        };
        let profile = named_profile
            .or(authority.permission_profile.as_deref())
            .or(self.requested_profile.as_deref());
        Ok(McpHttpProtocolConfig {
            paths: paths.clone(),
            permission_profile: profile.map(str::to_string),
            client_id: authority.client_id.clone(),
            subject: authority.subject.clone(),
            grant_key,
            grant_name,
            server: authority
                .remote_id
                .as_ref()
                .map_or_else(|| "http".to_string(), ToString::to_string),
        })
    }

    /// The URL clients reach this listener at, when one is configured.
    #[must_use]
    pub fn public_url(&self) -> Option<&str> {
        #[cfg(feature = "oauth")]
        {
            self.oauth.as_ref().map(|oauth| oauth.public_url())
        }
        #[cfg(not(feature = "oauth"))]
        {
            None
        }
    }

    /// Where `request` came from, reading a forwarded address only from a
    /// trusted proxy; `None` for requests made in process.
    #[must_use]
    pub fn client_address(&self, request: &McpHttpRequest) -> Option<IpAddr> {
        request.client_address(&self.trusted_proxies)
    }

    pub fn authenticate(
        &self,
        headers: &BTreeMap<String, String>,
    ) -> Result<McpSessionAuthority, McpHttpAuthError> {
        authenticate_mcp_http_request(
            McpHttpAuthOptions {
                instance_id: self.instance_id,
                bind_addr: self.bind_addr,
                auth_token: self.auth_token.as_deref(),
                permission_profile: self.requested_profile.as_deref(),
                #[cfg(feature = "oauth")]
                oauth: self.oauth.as_ref(),
                #[cfg(feature = "oauth")]
                named_runtime: self.named_runtime.as_ref(),
            },
            headers,
        )
    }

    #[cfg(feature = "oauth")]
    #[must_use]
    pub fn oauth_routes(&self, exchange: IndieAuthExchange) -> Option<McpOAuthRoutes<'_>> {
        self.oauth.as_deref().map(|issuer| McpOAuthRoutes {
            issuer,
            authorize: self.authorize_endpoint(issuer, exchange),
            consent: self.consent_endpoint(issuer),
            token: self.token_endpoint(issuer),
            dcr_enabled: self.oauth_dcr_enabled,
            allowed_redirect_hosts: &self.oauth_dcr_allowed_redirect_hosts,
            refresh_supported: self.named_runtime.is_some(),
        })
    }

    #[cfg(feature = "oauth")]
    #[must_use]
    pub fn authorize_endpoint<'a>(
        &'a self,
        issuer: &'a LocalOAuthIssuer,
        exchange: IndieAuthExchange,
    ) -> McpAuthorizeEndpoint<'a> {
        McpAuthorizeEndpoint {
            issuer,
            clients: &self.oauth_clients,
            codes: &self.oauth_codes,
            pending_indieauth: &self.oauth_pending_indieauth,
            pending_consent: &self.oauth_pending_consent,
            indieauth: self.oauth_indieauth.as_ref(),
            named_runtime: self.named_runtime.as_ref(),
            requested_profile: self.requested_profile.clone(),
            fallback_vault_root: self.paths.vault_root().display().to_string(),
            allowed_redirect_hosts: &self.oauth_dcr_allowed_redirect_hosts,
            exchange,
        }
    }

    #[cfg(feature = "oauth")]
    #[must_use]
    pub fn token_endpoint<'a>(&'a self, issuer: &'a LocalOAuthIssuer) -> McpLocalTokenEndpoint<'a> {
        McpLocalTokenEndpoint {
            issuer,
            clients: &self.oauth_clients,
            codes: &self.oauth_codes,
            named_runtime: self.named_runtime.as_ref(),
            instance_id: self.instance_id,
            allowed_redirect_hosts: &self.oauth_dcr_allowed_redirect_hosts,
        }
    }

    #[cfg(feature = "oauth")]
    #[must_use]
    pub fn consent_endpoint<'a>(&'a self, issuer: &'a LocalOAuthIssuer) -> McpConsentEndpoint<'a> {
        McpConsentEndpoint {
            issuer,
            pending: &self.oauth_pending_consent,
            codes: &self.oauth_codes,
            named_runtime: self.named_runtime.as_ref(),
            instance_id: self.instance_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(paths: &VaultPaths) -> McpHttpHost<()> {
        McpHttpHost {
            paths: paths.clone(),
            renders: std::sync::Arc::new(vulcan_app::routed::render::RetainedRenders::new(paths)),
            hub_web: std::sync::Arc::default(),
            admin: crate::web_admin::AdminSource::default(),
            collab: std::sync::Arc::new(vulcan_app::collab::service::CollabService::new(
                "app", 128,
            )),
            requested_profile: Some("readonly".into()),
            endpoint: "/mcp".into(),
            auth_token: None,
            bind_addr: "127.0.0.1:4321".parse().unwrap(),
            trusted_proxies: Vec::new(),
            instance_id: Ulid::new(),
            sessions: Arc::new(McpSessionRegistry::new()),
            operations: Arc::default(),
            request_timeout: Duration::from_secs(30),
            #[cfg(feature = "oauth")]
            oauth: None,
            #[cfg(feature = "oauth")]
            oauth_codes: Arc::new(McpAuthorizationCodeMap::default()),
            #[cfg(feature = "oauth")]
            oauth_clients: Arc::new(OAuthClientRegistry::ephemeral()),
            #[cfg(feature = "oauth")]
            oauth_pending_indieauth: Arc::new(PendingIndieAuthMap::default()),
            #[cfg(feature = "oauth")]
            oauth_pending_consent: Arc::new(PendingConsentMap::default()),
            #[cfg(feature = "oauth")]
            oauth_dcr_enabled: true,
            #[cfg(feature = "oauth")]
            oauth_dcr_allowed_redirect_hosts: vec!["client.example.test".into()],
            #[cfg(feature = "oauth")]
            oauth_indieauth: None,
            #[cfg(feature = "oauth")]
            named_runtime: None,
        }
    }

    #[test]
    fn direct_protocol_config_preserves_listener_profile_precedence() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let listener = host(&paths);
        let mut authority = listener.authenticate(&BTreeMap::new()).unwrap();
        authority.permission_profile = None;
        let selected = listener.protocol_config(&authority).unwrap();
        assert_eq!(selected.paths.vault_root(), paths.vault_root());
        assert_eq!(selected.permission_profile.as_deref(), Some("readonly"));
        assert_eq!(selected.client_id, None);
        // Without a token or grant, the hub knows the connection as loopback.
        assert!(selected.grant_key.starts_with("loopback@"));
        assert_eq!(selected.grant_key, selected.grant_name);
        // The authenticated client travels with the session for attribution.
        authority.client_id = Some("https://client.example.test/".into());
        authority.subject = Some("https://owner.example.test/".into());
        let attributed = listener.protocol_config(&authority).unwrap();
        assert_eq!(
            attributed.client_id.as_deref(),
            Some("https://client.example.test/")
        );
        assert_eq!(
            attributed.subject.as_deref(),
            Some("https://owner.example.test/")
        );
        authority.permission_profile = Some("prompt-reader".into());
        assert_eq!(
            listener
                .protocol_config(&authority)
                .unwrap()
                .permission_profile
                .as_deref(),
            Some("prompt-reader")
        );
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn named_protocol_config_never_falls_back_from_the_consent_binding() {
        use crate::mcp_remote::McpRemoteId;
        use crate::mcp_remote_runtime::NamedMcpVaultRuntime;
        use crate::mcp_state::McpAuthorizationStore;
        use crate::registry::WikiId;

        let temporary = tempfile::tempdir().unwrap();
        let mut listener = host(&VaultPaths::new(temporary.path()));
        let consent_paths = VaultPaths::new(temporary.path().join("consented-vault"));
        let remote_id = McpRemoteId::parse("personal").unwrap();
        let wiki_id = WikiId::parse("consented").unwrap();
        listener.named_runtime = Some(NamedMcpRuntime {
            remote_id: remote_id.clone(),
            vaults: BTreeMap::from([(
                wiki_id.clone(),
                NamedMcpVaultRuntime {
                    paths: consent_paths.clone(),
                    ceiling_profile: "readonly".into(),
                    default_profile: "readonly".into(),
                },
            )]),
            authorization_store: McpAuthorizationStore::at(temporary.path()),
            pairing: None,
        });
        let authority = McpSessionAuthority::granted(
            remote_id,
            listener.instance_id,
            Ulid::new(),
            "https://client.example/app.json".into(),
            "https://identity.example/alice".into(),
            wiki_id,
            "https://mcp.example/personal".into(),
            "prompt-reader".into(),
            vec!["mcp:tools".into()],
            "test credential",
        );
        let selected = listener.protocol_config(&authority).unwrap();
        assert_eq!(selected.paths.vault_root(), consent_paths.vault_root());
        assert_eq!(
            selected.permission_profile.as_deref(),
            Some("prompt-reader")
        );

        for changed in ["instance", "vault", "profile", "grant"] {
            let mut invalid = authority.clone();
            match changed {
                "instance" => invalid.remote_instance_id = Ulid::new(),
                "vault" => invalid.wiki_id = None,
                "profile" => invalid.permission_profile = None,
                "grant" => invalid.grant_id = None,
                _ => unreachable!(),
            }
            assert_eq!(listener.protocol_config(&invalid).unwrap_err().status, 403);
        }
        listener.named_runtime.as_mut().unwrap().vaults.clear();
        assert_eq!(
            listener.protocol_config(&authority).unwrap_err().status,
            403
        );
    }

    #[test]
    fn host_clones_share_sessions_but_independent_instances_do_not_share_authority() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let first = host(&paths);
        let clone = first.clone();
        let second = host(&paths);
        assert!(Arc::ptr_eq(&first.sessions, &clone.sessions));
        assert!(!Arc::ptr_eq(&first.sessions, &second.sessions));
        let authority = first.authenticate(&BTreeMap::new()).unwrap();
        assert_eq!(authority.permission_profile.as_deref(), Some("readonly"));
        assert!(authority.matches(&clone.authenticate(&BTreeMap::new()).unwrap()));
        assert!(!authority.matches(&second.authenticate(&BTreeMap::new()).unwrap()));
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn oauth_endpoint_composition_uses_the_same_listener_state() {
        use crate::mcp_http_codec::McpHttpRequest;
        use crate::mcp_http_routes::McpHttpRoute;
        use crate::mcp_oauth_authorize::default_indieauth_exchange;
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let mut listener = host(&paths);
        assert!(listener.oauth_routes(default_indieauth_exchange).is_none());
        let issuer = Arc::new(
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
        listener.oauth = Some(issuer.clone());
        let clone = listener.clone();
        assert!(Arc::ptr_eq(&listener.oauth_codes, &clone.oauth_codes));
        assert!(Arc::ptr_eq(
            &listener.oauth_pending_consent,
            &clone.oauth_pending_consent
        ));
        let routes = listener.oauth_routes(default_indieauth_exchange).unwrap();
        let local = &routes;
        assert_eq!(
            local.authorize.requested_profile.as_deref(),
            Some("readonly")
        );
        assert_eq!(local.token.instance_id, listener.instance_id);
        assert_eq!(local.consent.instance_id, listener.instance_id);
        assert!(std::ptr::eq(
            local.authorize.codes,
            listener.oauth_codes.as_ref()
        ));
        assert!(std::ptr::eq(local.consent.codes, local.token.codes));
        assert!(std::ptr::eq(local.authorize.clients, local.token.clients));
        let response = routes.handle(
            &McpHttpRequest {
                peer: None,
                cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
                method: "GET".into(),
                path: "/.well-known/oauth-authorization-server".into(),
                query: String::new(),
                headers: BTreeMap::new(),
                body: Vec::new(),
            },
            McpHttpRoute::AuthorizationServerMetadata,
        );
        let metadata: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(metadata["issuer"], issuer.public_url());
        assert_eq!(
            metadata["grant_types_supported"],
            serde_json::json!(["authorization_code"])
        );
    }
}
