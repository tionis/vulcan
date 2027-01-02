//! Device-local named MCP runtime and consent grant policy.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;
use ulid::Ulid;
use vulcan_app::mcp_protocol::normalize_mcp_scopes;
use vulcan_core::{
    resolve_device_permission_profile, resolve_permission_profile, PermissionGrant, VaultPaths,
};

use crate::mcp_grant_expiry::{
    resolve_grant_expiry, GrantClock, CUSTOM_EXPIRY, EXPIRY_DATE_FIELD, EXPIRY_FIELD,
};
use crate::mcp_remote::McpRemoteId;
use crate::mcp_session::McpSessionAuthority;
use crate::mcp_state::{
    ConnectionGrant, ConnectionGrantReport, CreateConnectionGrant, CreateServiceToken,
    IssuedRefreshToken, McpAuthorizationStore, McpStateError, ServiceTokenOrigin,
    ServiceTokenSecret,
};
use crate::registry::WikiId;

/// Why a connection approved under tool packs stopped working.
const LEGACY_PACKS_REVOKED: &str = "this connection was approved with tool packs, which Vulcan no longer has, and its permission profile now reaches tools that approval left out; reconnect to approve it again";

/// Whether `requested` asks for nothing beyond `granted`, reading the former
/// per-family scopes on either side as the one `mcp` scope.
fn scopes_within(requested: &[String], granted: &[String]) -> bool {
    let granted = normalize_mcp_scopes(granted.to_vec());
    normalize_mcp_scopes(requested.to_vec())
        .iter()
        .all(|scope| granted.contains(scope))
}

/// One permission that differs between what a connection's consent approved
/// and what its permission profile allows now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PermissionChange {
    /// Where in the grant, such as `write.allow` or `hub.address`.
    pub path: String,
    pub approved: Value,
    pub now: Value,
}

/// A connection whose profile may have grown past its approval, and what
/// re-approving it approves.
#[derive(Debug, Clone, Serialize)]
pub struct GrantReapproval {
    pub connection: ConnectionGrantReport,
    /// Whether the profile now allows more than the consent approved, so the
    /// connection is refused until it is re-approved.
    pub voided: bool,
    /// What re-approving adds or changes; empty when not voided.
    pub changes: Vec<PermissionChange>,
    #[serde(skip)]
    permissions: PermissionGrant,
}

/// The permissions that differ between `approved` and `now`, by path.
#[must_use]
pub fn permission_changes(
    approved: &PermissionGrant,
    now: &PermissionGrant,
) -> Vec<PermissionChange> {
    fn walk(path: &str, approved: &Value, now: &Value, changes: &mut Vec<PermissionChange>) {
        if approved == now {
            return;
        }
        if let (Value::Object(left), Value::Object(right)) = (approved, now) {
            let keys: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
            for key in keys {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                walk(
                    &child,
                    left.get(key).unwrap_or(&Value::Null),
                    right.get(key).unwrap_or(&Value::Null),
                    changes,
                );
            }
            return;
        }
        changes.push(PermissionChange {
            path: path.to_string(),
            approved: approved.clone(),
            now: now.clone(),
        });
    }
    let mut changes = Vec::new();
    walk(
        "",
        &serde_json::to_value(approved).unwrap_or(Value::Null),
        &serde_json::to_value(now).unwrap_or(Value::Null),
        &mut changes,
    );
    changes
}

#[derive(Debug, Clone)]
pub struct NamedMcpRuntime {
    pub remote_id: McpRemoteId,
    pub vaults: BTreeMap<WikiId, NamedMcpVaultRuntime>,
    pub authorization_store: McpAuthorizationStore,
    /// Hub pairing, when the device enabled it for this remote.
    pub pairing: Option<std::sync::Arc<crate::hub_pairing::Pairing>>,
}

#[derive(Debug, Clone)]
pub struct NamedMcpVaultRuntime {
    pub paths: VaultPaths,
    pub ceiling_profile: String,
    pub default_profile: String,
}

pub struct NamedConsentRequest<'a> {
    pub remote_instance_id: Ulid,
    pub client_id: &'a str,
    pub subject: &'a str,
    pub scopes: &'a [String],
    pub resource: &'a str,
    pub form: &'a BTreeMap<String, String>,
    pub now: u64,
}

pub struct NamedTokenRequest<'a> {
    pub remote_instance_id: Ulid,
    pub grant_id: Ulid,
    pub client_id: &'a str,
    pub subject: Option<&'a str>,
    pub scopes: &'a [String],
    pub resource: &'a str,
    pub credential: &'a str,
    pub now: u64,
}

/// A service token presented as `Authorization: Bearer`.
pub struct NamedServiceTokenRequest<'a> {
    pub remote_instance_id: Ulid,
    pub token: &'a str,
    pub resource: &'a str,
    pub now: u64,
}

/// What `vulcan mcp connections create-token` asks for.
#[derive(Clone, Copy)]
pub struct NamedServiceTokenCreation<'a> {
    pub remote_instance_id: Ulid,
    /// The remote's owner, who creates the token.
    pub subject: &'a str,
    pub audience: &'a str,
    pub wiki_id: Option<&'a WikiId>,
    pub name: &'a str,
    /// The profile to use; the vault's default profile when `None`.
    pub permission_profile: Option<&'a str>,
    /// A consent-page preset such as `365d`, or a last day `YYYY-MM-DD`.
    pub expires: &'a str,
    pub now: u64,
    /// The connection this token replaces (revoked in the same step).
    pub replaces: Option<Ulid>,
    /// The new connection's id, allocated by the caller; else a new one.
    pub id: Option<Ulid>,
    /// The human who approved a hub pairing request for this token, which
    /// applies pairing's rules (`ServiceTokenOrigin::Pairing`); `None` for
    /// an operator's token.
    pub pairing_approver: Option<&'a str>,
}

/// A service token that replaced another connection.
#[derive(Debug)]
pub struct ServiceTokenReplacement {
    pub report: ConnectionGrantReport,
    /// `None` on a dry run.
    pub token: Option<ServiceTokenSecret>,
    /// The hub principal the new token acts as (would act as, on a dry
    /// run); `None` when the vault has no hub on this device.
    pub principal: Option<String>,
}

/// The consent form field naming the connection for the agent hub.
pub const GRANT_NAME_FIELD: &str = "grant_name";

#[derive(Debug, Clone)]
pub struct NamedMcpSessionConfig {
    pub paths: VaultPaths,
    pub permission_profile: String,
    /// The grant's name in the agent hub.
    pub grant_name: String,
}

pub struct NamedRefreshRequest<'a> {
    pub remote_instance_id: Ulid,
    pub family_id: Ulid,
    pub secret: &'a str,
    pub client_id: &'a str,
    pub resource: &'a str,
    pub requested_resource: Option<&'a str>,
    pub requested_scopes: Option<&'a [String]>,
    pub now: u64,
}

pub struct NamedInitialTokenRequest<'a> {
    pub remote_instance_id: Ulid,
    pub grant_id: Ulid,
    pub client_id: &'a str,
    pub subject: &'a str,
    pub scopes: &'a [String],
    pub resource: &'a str,
    pub now: u64,
}

#[derive(Debug)]
pub struct NamedRefreshGrant {
    pub grant_id: Ulid,
    pub subject: String,
    pub client_id: String,
    pub audience: String,
    pub scopes: Vec<String>,
    pub refresh_token: IssuedRefreshToken,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedRefreshError {
    pub code: &'static str,
    pub message: String,
}

impl NamedRefreshError {
    fn invalid_grant(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_grant",
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedConsentError {
    pub status: u16,
    pub message: String,
}

impl NamedConsentError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: 500,
            message: message.into(),
        }
    }
}

impl NamedMcpRuntime {
    /// Validate the consent still applies when an authorization code is redeemed.
    /// Only then create the initial refresh family for that connection.
    pub fn issue_initial_refresh_token(
        &self,
        request: &NamedInitialTokenRequest<'_>,
    ) -> Result<IssuedRefreshToken, String> {
        let grant = self
            .authorization_store
            .resolve_active_grant(
                request.grant_id,
                request.remote_instance_id,
                request.client_id,
                request.resource,
                request.now,
            )
            .map_err(|error| error.to_string())?;
        let vault = self
            .vaults
            .get(&grant.wiki_id)
            .ok_or("grant vault is no longer exposed")?;
        if grant.remote_id != self.remote_id
            || grant.subject != request.subject
            || !scopes_within(request.scopes, &grant.scopes)
        {
            return Err("authorization code does not match the connection grant".to_string());
        }
        let current_profile =
            resolve_permission_profile(&vault.paths, Some(&grant.permission_profile))
                .map_err(|error| error.to_string())?;
        let ceiling = resolve_device_permission_profile(&vault.paths, Some(&vault.ceiling_profile))
            .map_err(|error| error.to_string())?;
        if !current_profile
            .grant
            .is_subset_of(&grant.approved_permissions)
            || !current_profile.grant.is_subset_of(&ceiling.grant)
        {
            return Err("grant policy is no longer valid".to_string());
        }
        self.authorization_store
            .attenuate_grant_permissions(grant.id, &current_profile.grant, request.now)
            .map_err(|error| error.to_string())?;
        self.authorization_store
            .issue_refresh_token(grant.id, grant.expires_at, request.now)
            .map_err(|error| error.to_string())
    }

    /// Revalidate current named policy and rotate a grant-bound refresh family.
    pub fn refresh_connection(
        &self,
        request: &NamedRefreshRequest<'_>,
    ) -> Result<NamedRefreshGrant, NamedRefreshError> {
        let family = self
            .authorization_store
            .list_token_families(None)
            .and_then(|families| {
                families
                    .into_iter()
                    .find(|family| family.id == request.family_id)
                    .ok_or(McpStateError::UnknownTokenFamily(request.family_id))
            })
            .map_err(|error| NamedRefreshError::invalid_grant(error.to_string()))?;
        if family.client_id != request.client_id || family.audience != request.resource {
            return Err(NamedRefreshError::invalid_grant(
                "refresh token client or resource mismatch",
            ));
        }
        let grant = self
            .authorization_store
            .resolve_active_grant(
                family.grant_id,
                request.remote_instance_id,
                request.client_id,
                request.resource,
                request.now,
            )
            .map_err(|error| NamedRefreshError::invalid_grant(error.to_string()))?;
        if request
            .requested_resource
            .is_some_and(|resource| resource != grant.audience)
        {
            return Err(NamedRefreshError {
                code: "invalid_target",
                message: "resource does not match grant".to_string(),
            });
        }
        let vault = self
            .vaults
            .get(&grant.wiki_id)
            .ok_or_else(|| NamedRefreshError::invalid_grant("grant vault is no longer exposed"))?;
        if grant.remote_id != self.remote_id {
            return Err(NamedRefreshError::invalid_grant(
                "grant exceeds remote policy",
            ));
        }
        let current_profile =
            resolve_permission_profile(&vault.paths, Some(&grant.permission_profile))
                .map_err(|_| NamedRefreshError::invalid_grant("grant policy is no longer valid"))?;
        let ceiling = resolve_device_permission_profile(&vault.paths, Some(&vault.ceiling_profile))
            .map_err(|_| NamedRefreshError::invalid_grant("grant policy is no longer valid"))?;
        if !current_profile
            .grant
            .is_subset_of(&grant.approved_permissions)
            || !current_profile.grant.is_subset_of(&ceiling.grant)
        {
            return Err(NamedRefreshError::invalid_grant(
                "grant policy is no longer valid",
            ));
        }
        if !self
            .authorization_store
            .settle_legacy_tool_packs(grant.id, &current_profile.profile, request.now)
            .map_err(|error| NamedRefreshError::invalid_grant(error.to_string()))?
        {
            return Err(NamedRefreshError::invalid_grant(LEGACY_PACKS_REVOKED));
        }
        let scopes = match request.requested_scopes {
            Some(scopes) if scopes_within(scopes, &grant.scopes) => {
                normalize_mcp_scopes(scopes.to_vec())
            }
            Some(_) => {
                return Err(NamedRefreshError {
                    code: "invalid_scope",
                    message: "refresh request widens the granted scopes".to_string(),
                })
            }
            None => normalize_mcp_scopes(grant.scopes.clone()),
        };
        self.authorization_store
            .attenuate_grant_permissions(grant.id, &current_profile.grant, request.now)
            .map_err(|_| NamedRefreshError::invalid_grant("grant policy is no longer valid"))?;
        let refresh_token = self
            .authorization_store
            .rotate_refresh_token(request.family_id, request.secret, request.now)
            .map_err(|error| NamedRefreshError::invalid_grant(error.to_string()))?;
        Ok(NamedRefreshGrant {
            grant_id: grant.id,
            subject: grant.subject,
            client_id: grant.client_id,
            audience: grant.audience,
            scopes,
            refresh_token,
        })
    }

    /// Select the grant-bound vault and startup capability set for an HTTP session.
    pub fn session_config(
        &self,
        authority: &McpSessionAuthority,
        remote_instance_id: Ulid,
    ) -> Result<NamedMcpSessionConfig, &'static str> {
        let wiki_id = authority
            .wiki_id
            .as_ref()
            .ok_or("grant has no vault binding")?;
        let vault = self
            .vaults
            .get(wiki_id)
            .ok_or("grant vault is unavailable")?;
        if authority.remote_id.as_ref() != Some(&self.remote_id)
            || authority.remote_instance_id != remote_instance_id
            || authority.grant_id.is_none()
            || authority.permission_profile.is_none()
        {
            return Err("grant authority does not match this remote");
        }
        let grant_id = authority.grant_id.expect("checked grant binding");
        let grant_name = self
            .authorization_store
            .show_grant(grant_id)
            .ok()
            .and_then(|grant| grant.name)
            .unwrap_or_else(|| vulcan_app::hub::unnamed_grant(&grant_id.to_string()));
        Ok(NamedMcpSessionConfig {
            grant_name,
            paths: vault.paths.clone(),
            permission_profile: authority
                .permission_profile
                .clone()
                .expect("checked profile binding"),
        })
    }

    /// Revalidate a named access token against durable consent and current vault policy.
    pub fn authorize_token(
        &self,
        request: &NamedTokenRequest<'_>,
    ) -> Result<McpSessionAuthority, String> {
        let grant = self
            .authorization_store
            .resolve_active_grant(
                request.grant_id,
                request.remote_instance_id,
                request.client_id,
                request.resource,
                request.now,
            )
            .map_err(|error| error.to_string())?;
        if request.subject != Some(grant.subject.as_str())
            || !scopes_within(request.scopes, &grant.scopes)
        {
            return Err("connection grant does not match this token authority".to_string());
        }
        self.authorize_grant(
            grant,
            request.remote_instance_id,
            request.scopes.to_vec(),
            request.credential,
            request.now,
        )
    }

    /// Authorize a service token: the grant it proves, revalidated like an
    /// OAuth grant against this listener and current vault policy.
    pub fn authorize_service_token(
        &self,
        request: &NamedServiceTokenRequest<'_>,
    ) -> Result<McpSessionAuthority, String> {
        let grant = self
            .authorization_store
            .authenticate_service_token(request.token, request.now)
            .map_err(|error| error.to_string())?;
        if grant.remote_instance_id != request.remote_instance_id
            || grant.audience != request.resource
        {
            return Err("service token belongs to another listener".to_string());
        }
        let scopes = grant.scopes.clone();
        self.authorize_grant(
            grant,
            request.remote_instance_id,
            scopes,
            request.token,
            request.now,
        )
    }

    /// The checks every authenticated grant passes: its vault is still
    /// exposed, and the current profile is within both its approval and the
    /// remote's ceiling. Records the use.
    fn authorize_grant(
        &self,
        grant: ConnectionGrant,
        remote_instance_id: Ulid,
        scopes: Vec<String>,
        credential: &str,
        now: u64,
    ) -> Result<McpSessionAuthority, String> {
        let vault = self
            .vaults
            .get(&grant.wiki_id)
            .ok_or("connection grant vault is no longer exposed")?;
        if grant.remote_id != self.remote_id {
            return Err("connection grant does not match this token authority".to_string());
        }
        let current_profile =
            resolve_permission_profile(&vault.paths, Some(&grant.permission_profile))
                .map_err(|error| error.to_string())?;
        let ceiling = resolve_device_permission_profile(&vault.paths, Some(&vault.ceiling_profile))
            .map_err(|error| error.to_string())?;
        if !current_profile
            .grant
            .is_subset_of(&grant.approved_permissions)
            || !current_profile.grant.is_subset_of(&ceiling.grant)
        {
            return Err(
                "current permission policy is not a safe attenuation of the approved grant"
                    .to_string(),
            );
        }
        if !self
            .authorization_store
            .settle_legacy_tool_packs(grant.id, &current_profile.profile, now)
            .map_err(|error| error.to_string())?
        {
            return Err(LEGACY_PACKS_REVOKED.to_string());
        }
        self.authorization_store
            .record_grant_use(grant.id, &current_profile.grant, now)
            .map_err(|error| error.to_string())?;
        Ok(McpSessionAuthority::granted(
            self.remote_id.clone(),
            remote_instance_id,
            grant.id,
            grant.client_id,
            grant.subject,
            grant.wiki_id,
            grant.audience,
            current_profile.name,
            scopes,
            credential,
        ))
    }

    /// Whether connection `id` is voided (its profile grew past what its
    /// consent approved) and what re-approving it would approve. Refused
    /// for an inactive connection, one of another remote or of a vault no
    /// longer exposed, and one whose profile is now beyond the remote's
    /// ceiling: a re-approval never passes the ceiling.
    pub fn reapproval(&self, id: Ulid, now: u64) -> Result<GrantReapproval, String> {
        let grant = self
            .authorization_store
            .show_grant(id)
            .map_err(|error| error.to_string())?;
        if grant.revoked_at.is_some() || now >= grant.expires_at {
            return Err(format!(
                "connection `{id}` is revoked or expired: there is nothing to re-approve"
            ));
        }
        if grant.remote_id != self.remote_id {
            return Err(format!(
                "connection `{id}` belongs to remote `{}`",
                grant.remote_id
            ));
        }
        let vault = self.vaults.get(&grant.wiki_id).ok_or_else(|| {
            format!(
                "connection `{id}` is for wiki `{}`, which remote `{}` no longer exposes",
                grant.wiki_id, self.remote_id
            )
        })?;
        let current = resolve_permission_profile(&vault.paths, Some(&grant.permission_profile))
            .map_err(|error| error.to_string())?;
        let ceiling = resolve_device_permission_profile(&vault.paths, Some(&vault.ceiling_profile))
            .map_err(|error| error.to_string())?;
        if !current.grant.is_subset_of(&ceiling.grant) {
            return Err(format!(
                "profile `{}` of connection `{id}` now exceeds remote `{}`'s ceiling `{}`; a re-approval never passes the ceiling",
                grant.permission_profile, self.remote_id, vault.ceiling_profile
            ));
        }
        let voided = !current.grant.is_subset_of(&grant.approved_permissions);
        let changes = if voided {
            permission_changes(&grant.approved_permissions, &current.grant)
        } else {
            Vec::new()
        };
        Ok(GrantReapproval {
            connection: grant,
            voided,
            changes,
            permissions: current.grant,
        })
    }

    /// Re-approves the connection `previewed` names at exactly what that
    /// preview (from [`Self::reapproval`]) showed: the device operator's
    /// explicit consent (`vulcan mcp connections reapprove`), so widening a
    /// profile does not force a new token. Refused when the profile changed
    /// since the preview, since the operator never saw what it allows now.
    /// A connection that is not voided is left as it is.
    pub fn reapprove(
        &self,
        previewed: &GrantReapproval,
        now: u64,
        dry_run: bool,
    ) -> Result<GrantReapproval, String> {
        let mut reapproval = self.reapproval(previewed.connection.id, now)?;
        if reapproval.voided != previewed.voided || reapproval.permissions != previewed.permissions
        {
            return Err(format!(
                "connection {}: the profile changed since the preview; run again",
                previewed.connection.id
            ));
        }
        if reapproval.voided {
            reapproval.connection = self
                .authorization_store
                .reapprove_grant(
                    reapproval.connection.id,
                    &previewed.permissions,
                    now,
                    dry_run,
                )
                .map_err(|error| error.to_string())?;
        }
        Ok(reapproval)
    }

    /// Create a service token for one exposed vault, under a profile within
    /// the remote's ceiling and an expiry the consent page would allow.
    /// The token is `None` on a dry run.
    pub fn create_service_token(
        &self,
        request: &NamedServiceTokenCreation<'_>,
        dry_run: bool,
    ) -> Result<(ConnectionGrantReport, Option<ServiceTokenSecret>), String> {
        let (wiki_id, vault) = match request.wiki_id {
            Some(wiki) => self
                .vaults
                .get_key_value(wiki)
                .ok_or_else(|| format!("vault `{wiki}` is not exposed by this remote"))?,
            None if self.vaults.len() == 1 => self.vaults.iter().next().expect("one vault"),
            None => return Err("this remote exposes several vaults: choose one with --wiki".into()),
        };
        let profile = request
            .permission_profile
            .unwrap_or(vault.default_profile.as_str());
        let selected = resolve_permission_profile(&vault.paths, Some(profile))
            .map_err(|error| error.to_string())?;
        let ceiling = resolve_device_permission_profile(&vault.paths, Some(&vault.ceiling_profile))
            .map_err(|error| error.to_string())?;
        if !selected.grant.is_subset_of(&ceiling.grant) {
            return Err(format!(
                "permission profile `{profile}` exceeds this remote's ceiling `{}`",
                vault.ceiling_profile
            ));
        }
        let expires = request.expires.trim();
        let form = if expires.len() == 10 && expires.as_bytes()[4] == b'-' {
            BTreeMap::from([
                (EXPIRY_FIELD.to_string(), CUSTOM_EXPIRY.to_string()),
                (EXPIRY_DATE_FIELD.to_string(), expires.to_string()),
            ])
        } else {
            BTreeMap::from([(EXPIRY_FIELD.to_string(), expires.to_string())])
        };
        let expires_at = resolve_grant_expiry(&form, &GrantClock::local(request.now))?;
        self.authorization_store
            .create_service_token(
                CreateServiceToken {
                    remote_id: self.remote_id.clone(),
                    remote_instance_id: request.remote_instance_id,
                    subject: request.subject.to_string(),
                    wiki_id: wiki_id.clone(),
                    permission_profile: selected.name,
                    approved_permissions: selected.grant,
                    scopes: crate::mcp_oauth_policy::DEFAULT_MCP_OAUTH_SCOPES
                        .iter()
                        .map(|scope| (*scope).to_string())
                        .collect(),
                    audience: request.audience.to_string(),
                    name: request.name.to_string(),
                    created_at: request.now,
                    expires_at,
                    replaces: request.replaces,
                    id: request.id,
                    origin: request.pairing_approver.map_or(
                        ServiceTokenOrigin::Operator,
                        |approver| ServiceTokenOrigin::Pairing {
                            approver: approver.to_string(),
                        },
                    ),
                },
                dry_run,
            )
            .map_err(|error| error.to_string())
    }

    /// Create a service token that replaces connection `request.replaces`
    /// (hub-attention §3.1): the new token takes over the old one's hub
    /// principal (read state, subscriptions, pending asks) and the old one
    /// is revoked. The hub records the binding as made `by` (`cli@<device>`
    /// for `create-token --replace`, the approving human for a pairing
    /// renewal). The binding comes first, under an id allocated here, since
    /// the hub drops a revoked grant's read positions; a token that is then
    /// not created takes it back.
    pub fn replace_service_token(
        &self,
        request: &NamedServiceTokenCreation<'_>,
        by: &str,
        dry_run: bool,
    ) -> Result<ServiceTokenReplacement, String> {
        let old_id = request
            .replaces
            .ok_or("a replacement names the connection it replaces")?;
        let old = self
            .authorization_store
            .show_grant(old_id)
            .map_err(|error| error.to_string())?;
        let hub = self.local_hub(&old.wiki_id)?;
        // Not `unwrap_or_default`: a default ULID is the nil one.
        let new_id = match request.id {
            Some(id) => id,
            None => Ulid::new(),
        };
        let principal = hub
            .as_ref()
            .map(|hub| bind_replacement(hub, old_id, new_id, request.name, by, dry_run))
            .transpose()?;
        let created = self.create_service_token(
            &NamedServiceTokenCreation {
                id: Some(new_id),
                ..*request
            },
            dry_run,
        );
        let (report, token) = match created {
            Ok(created) => created,
            Err(error) => {
                if let (Some(hub), false) = (&hub, dry_run) {
                    undo_binding(hub, new_id, by);
                }
                return Err(error);
            }
        };
        if let (Some(hub), false) = (&hub, dry_run) {
            if let Err(error) = hub.note_grant_revoked(&old_id.to_string(), jiff::Timestamp::now())
            {
                eprintln!("warning: could not tell the agent hub about the revocation: {error}");
            }
        }
        Ok(ServiceTokenReplacement {
            report,
            token,
            principal,
        })
    }

    /// The hub of exposed vault `wiki_id` on this device; `None` when the
    /// vault has no hub or uses one on another device, where there is
    /// nothing to bind.
    fn local_hub(&self, wiki_id: &WikiId) -> Result<Option<vulcan_app::hub::Hub>, String> {
        let vault = self
            .vaults
            .get(wiki_id)
            .ok_or_else(|| format!("vault `{wiki_id}` is not exposed by this remote"))?;
        let config = vulcan_core::load_vault_config(&vault.paths).config.hub;
        if !config.enabled || config.remote.is_some() {
            return Ok(None);
        }
        vulcan_app::hub::Hub::open(&vault.paths, &config)
            .map(Some)
            .map_err(|error| format!("agent hub: {error}"))
    }

    pub fn create_connection_grant(
        &self,
        request: &NamedConsentRequest<'_>,
    ) -> Result<Ulid, NamedConsentError> {
        let (wiki_id, vault) = match request.form.get("wiki_id") {
            Some(value) => self
                .vaults
                .iter()
                .find(|(wiki_id, _)| wiki_id.as_str() == value)
                .ok_or_else(|| NamedConsentError::bad_request("selected vault is not exposed"))?,
            None if self.vaults.len() == 1 => self.vaults.iter().next().expect("one vault"),
            None => {
                return Err(NamedConsentError::bad_request(
                    "select a vault for this connection",
                ))
            }
        };
        let profile_field = if self.vaults.len() == 1 {
            "permission_profile".to_string()
        } else {
            format!("permission_profile_{wiki_id}")
        };
        let profile_name = request
            .form
            .get(&profile_field)
            .filter(|value| !value.is_empty())
            .map_or(vault.default_profile.as_str(), String::as_str);
        let selected = resolve_permission_profile(&vault.paths, Some(profile_name))
            .map_err(|error| NamedConsentError::bad_request(error.to_string()))?;
        let ceiling = resolve_device_permission_profile(&vault.paths, Some(&vault.ceiling_profile))
            .map_err(|error| NamedConsentError::internal(error.to_string()))?;
        if !selected.grant.is_subset_of(&ceiling.grant) {
            return Err(NamedConsentError::bad_request(
                "selected permission profile exceeds this remote's ceiling",
            ));
        }
        let expires_at = resolve_grant_expiry(request.form, &GrantClock::local(request.now))
            .map_err(NamedConsentError::bad_request)?;
        let name = request
            .form
            .get(GRANT_NAME_FIELD)
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        let report = self
            .authorization_store
            .create_grant(
                CreateConnectionGrant {
                    remote_id: self.remote_id.clone(),
                    remote_instance_id: request.remote_instance_id,
                    client_id: request.client_id.to_string(),
                    subject: request.subject.to_string(),
                    wiki_id: wiki_id.clone(),
                    permission_profile: selected.name,
                    approved_permissions: selected.grant,
                    scopes: request.scopes.to_vec(),
                    audience: request.resource.to_string(),
                    name,
                    created_at: request.now,
                    expires_at,
                },
                false,
            )
            .map_err(|error| match error {
                McpStateError::Invalid(message) => NamedConsentError::bad_request(message),
                error => NamedConsentError::internal(error.to_string()),
            })?;
        Ok(report.id)
    }
}

/// Binds grant `new` to the principal of grant `old` before the store
/// revokes `old`, naming `new` first so the hub knows it as active and
/// keeps `old`'s pending asks. Returns the principal (the one it would bind
/// to, on a dry run).
fn bind_replacement(
    hub: &vulcan_app::hub::Hub,
    old: Ulid,
    new: Ulid,
    name: &str,
    by: &str,
    dry_run: bool,
) -> Result<String, String> {
    let now = jiff::Timestamp::now();
    let old_key = old.to_string();
    let bound = if dry_run {
        hub.principal(&old_key, now)
    } else {
        let new_key = new.to_string();
        hub.note_grant_name(&new_key, name, now)
            .and_then(|()| hub.bind_principal(&new_key, &old_key, by, now))
    };
    bound.map_err(|error| format!("agent hub: {error}; nothing was changed"))
}

/// Takes back a binding whose token was then not created: the grant is
/// unbound and recorded revoked, so it holds nothing of the old one's.
fn undo_binding(hub: &vulcan_app::hub::Hub, new: Ulid, by: &str) {
    let now = jiff::Timestamp::now();
    let key = new.to_string();
    if let Err(error) = hub
        .unbind_principal(&key, by, now)
        .and_then(|()| hub.note_grant_revoked(&key, now))
    {
        eprintln!("warning: agent hub: could not take back the binding of {key}: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use vulcan_core::initialize_vulcan_dir;

    fn runtime() -> (tempfile::TempDir, NamedMcpRuntime) {
        let temporary = tempfile::tempdir().expect("temporary state");
        let vault_root = temporary.path().join("personal");
        fs::create_dir_all(&vault_root).expect("vault root");
        let paths = VaultPaths::new(&vault_root);
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let wiki_id = WikiId::parse("personal").expect("wiki ID");
        let runtime = NamedMcpRuntime {
            remote_id: McpRemoteId::parse("chatgpt").expect("remote ID"),
            vaults: BTreeMap::from([(
                wiki_id,
                NamedMcpVaultRuntime {
                    paths,
                    ceiling_profile: "readonly".to_string(),
                    default_profile: "readonly".to_string(),
                },
            )]),
            authorization_store: McpAuthorizationStore::at(temporary.path().join("state")),
            pairing: None,
        };
        (temporary, runtime)
    }

    fn request<'a>(
        instance_id: Ulid,
        form: &'a BTreeMap<String, String>,
        scopes: &'a [String],
    ) -> NamedConsentRequest<'a> {
        NamedConsentRequest {
            remote_instance_id: instance_id,
            client_id: "https://client.example/app.json",
            subject: "https://identity.example/alice",
            scopes,
            resource: "https://mcp.example/personal",
            form,
            now: 1_700_000_000,
        }
    }

    #[test]
    fn consent_persists_only_selected_profile_and_expiry() {
        let (_temporary, runtime) = runtime();
        let instance_id = Ulid::new();
        let scopes = vec!["mcp:tools".to_string()];
        let form = BTreeMap::from([("expiry".to_string(), "7d".to_string())]);
        let id = runtime
            .create_connection_grant(&request(instance_id, &form, &scopes))
            .expect("approved consent");
        let grant = runtime
            .authorization_store
            .resolve_active_grant(
                id,
                instance_id,
                "https://client.example/app.json",
                "https://mcp.example/personal",
                1_700_000_001,
            )
            .expect("durable grant");
        assert_eq!(grant.permission_profile, "readonly");
        assert_eq!(grant.scopes, scopes);
        assert_eq!(grant.expires_at, 1_700_000_000 + 7 * 24 * 60 * 60);
    }

    #[test]
    fn consent_stores_a_custom_last_day_and_refuses_invalid_expiry_without_a_grant() {
        let (_temporary, runtime) = runtime();
        let instance_id = Ulid::new();
        let scopes = vec!["mcp:tools".to_string()];
        let mut form = BTreeMap::from([
            ("expiry".to_string(), "custom".to_string()),
            ("expiry_date".to_string(), "2023-12-01".to_string()),
        ]);
        let id = runtime
            .create_connection_grant(&request(instance_id, &form, &scopes))
            .expect("custom expiry");
        let grant = runtime
            .authorization_store
            .resolve_active_grant(
                id,
                instance_id,
                "https://client.example/app.json",
                "https://mcp.example/personal",
                1_700_000_001,
            )
            .expect("durable grant");
        let clock = GrantClock::local(1_700_000_000);
        let last_day = jiff::civil::date(2023, 12, 1);
        assert_eq!(Some(grant.expires_at), clock.end_of_day(last_day));

        let (_empty_state, empty) = self::runtime();
        for (field, value) in [
            ("expiry_date", "2025-01-01"),
            ("expiry_date", "2023-11-01"),
            ("expiry", "forever"),
        ] {
            form.insert(field.to_string(), value.to_string());
            let error = empty
                .create_connection_grant(&request(Ulid::new(), &form, &scopes))
                .expect_err(value);
            assert_eq!(error.status, 400, "{value}");
        }
        form.remove("expiry");
        form.insert("expiry_days".to_string(), "7".to_string());
        assert!(empty
            .create_connection_grant(&request(Ulid::new(), &form, &scopes))
            .is_err());
        assert!(empty
            .authorization_store
            .list_grants(None)
            .expect("grant list")
            .is_empty());
    }

    #[test]
    fn token_authority_revalidates_consent_binding_and_revocation() {
        let (_temporary, runtime) = runtime();
        let instance_id = Ulid::new();
        let scopes = vec!["mcp:tools".to_string()];
        let form = BTreeMap::from([("expiry".to_string(), "7d".to_string())]);
        let grant_id = runtime
            .create_connection_grant(&request(instance_id, &form, &scopes))
            .expect("approved consent");
        let mut token = NamedTokenRequest {
            remote_instance_id: instance_id,
            grant_id,
            client_id: "https://client.example/app.json",
            subject: Some("https://identity.example/alice"),
            scopes: &scopes,
            resource: "https://mcp.example/personal",
            credential: "secret access token",
            now: 1_700_000_001,
        };
        let authority = runtime.authorize_token(&token).expect("bound authority");
        assert_eq!(authority.grant_id, Some(grant_id));
        // A grant from before the single scope still reaches the endpoint.
        assert_eq!(authority.scopes, ["mcp"]);
        assert_eq!(authority.permission_profile.as_deref(), Some("readonly"));

        token.subject = Some("https://identity.example/bob");
        assert!(runtime.authorize_token(&token).is_err());
        token.subject = Some("https://identity.example/alice");
        token.client_id = "https://other.example/app.json";
        assert!(runtime.authorize_token(&token).is_err());
        token.client_id = "https://client.example/app.json";
        token.resource = "https://other.example/mcp";
        assert!(runtime.authorize_token(&token).is_err());
        token.resource = "https://mcp.example/personal";
        // Former per-family scopes are all `mcp`; asking beyond it widens.
        let widened = vec!["mcp:tools".to_string(), "openid".to_string()];
        token.scopes = &widened;
        assert!(runtime.authorize_token(&token).is_err());
        token.scopes = &scopes;

        runtime
            .authorization_store
            .revoke_grant(grant_id, token.now, false)
            .expect("revoke grant");
        assert!(runtime.authorize_token(&token).is_err());
    }

    fn creation<'a>(
        instance_id: Ulid,
        name: &'a str,
        expires: &'a str,
    ) -> NamedServiceTokenCreation<'a> {
        NamedServiceTokenCreation {
            remote_instance_id: instance_id,
            subject: "https://identity.example/alice",
            audience: "https://mcp.example/personal",
            wiki_id: None,
            name,
            permission_profile: None,
            expires,
            now: 1_700_000_000,
            replaces: None,
            id: None,
            pairing_approver: None,
        }
    }

    #[test]
    fn a_service_token_acts_as_its_named_grant_until_revoked_or_expired() {
        let (_temporary, runtime) = runtime();
        let instance_id = Ulid::new();
        let (report, token) = runtime
            .create_service_token(&creation(instance_id, "sprites", "30d"), false)
            .expect("created token");
        let token = token.expect("token shown once");
        assert!(token.expose().starts_with("vst_"));
        assert_eq!(report.kind, crate::mcp_state::ConnectionKind::ServiceToken);
        assert_eq!(report.name.as_deref(), Some("sprites"));
        assert_eq!(report.permission_profile, "readonly");
        assert_eq!(report.expires_at, 1_700_000_000 + 30 * 24 * 60 * 60);

        let mut presented = NamedServiceTokenRequest {
            remote_instance_id: instance_id,
            token: token.expose(),
            resource: "https://mcp.example/personal",
            now: 1_700_000_001,
        };
        let authority = runtime
            .authorize_service_token(&presented)
            .expect("token authority");
        assert_eq!(authority.grant_id, Some(report.id));
        assert_eq!(authority.permission_profile.as_deref(), Some("readonly"));
        let session = runtime
            .session_config(&authority, instance_id)
            .expect("session config");
        assert_eq!(session.grant_name, "sprites");
        assert!(runtime
            .authorization_store
            .show_grant(report.id)
            .expect("grant")
            .last_used_at
            .is_some());

        // Another listener, a wrong secret, or an expired token proves nothing.
        presented.resource = "https://other.example/mcp";
        assert!(runtime.authorize_service_token(&presented).is_err());
        presented.resource = "https://mcp.example/personal";
        presented.remote_instance_id = Ulid::new();
        assert!(runtime.authorize_service_token(&presented).is_err());
        presented.remote_instance_id = instance_id;
        let forged = format!("{}x", token.expose());
        presented.token = &forged;
        assert!(runtime.authorize_service_token(&presented).is_err());
        presented.token = token.expose();
        presented.now = report.expires_at;
        assert!(runtime.authorize_service_token(&presented).is_err());
        presented.now = 1_700_000_002;

        // Revoking drops the hash, so the token can never verify again.
        runtime
            .authorization_store
            .revoke_grant(report.id, presented.now, false)
            .expect("revoke");
        assert!(runtime.authorize_service_token(&presented).is_err());
    }

    #[test]
    fn service_tokens_need_a_free_name_a_profile_within_the_ceiling_and_a_bounded_expiry() {
        let (_temporary, runtime) = runtime();
        let instance_id = Ulid::new();
        let (dry, dry_token) = runtime
            .create_service_token(&creation(instance_id, "sprites", "365d"), true)
            .expect("dry run");
        assert!(dry_token.is_none());
        assert!(runtime.authorization_store.show_grant(dry.id).is_err());
        runtime
            .create_service_token(&creation(instance_id, "sprites", "365d"), false)
            .expect("created");
        let taken = runtime
            .create_service_token(&creation(instance_id, "sprites", "7d"), false)
            .expect_err("name taken");
        assert!(taken.contains("already named"), "{taken}");

        let mut wide = creation(instance_id, "wide", "7d");
        wide.permission_profile = Some("unrestricted");
        let error = runtime
            .create_service_token(&wide, false)
            .expect_err("over the ceiling");
        assert!(error.contains("ceiling"), "{error}");

        for expires in ["400d", "forever", "2020-01-01", "2030-01-01"] {
            assert!(
                runtime
                    .create_service_token(&creation(instance_id, "later", expires), false)
                    .is_err(),
                "{expires}"
            );
        }
        let (dated, _) = runtime
            .create_service_token(&creation(instance_id, "dated", "2024-06-30"), false)
            .expect("a last day within a year");
        assert!(dated.expires_at > 1_700_000_000);
    }

    #[test]
    fn refresh_policy_binds_client_resource_scopes_and_rotates_once() {
        let (_temporary, runtime) = runtime();
        let instance_id = Ulid::new();
        let scopes = vec!["mcp:tools".to_string()];
        let form = BTreeMap::from([("expiry".to_string(), "7d".to_string())]);
        let grant_id = runtime
            .create_connection_grant(&request(instance_id, &form, &scopes))
            .expect("approved consent");
        let grant = runtime
            .authorization_store
            .resolve_active_grant(
                grant_id,
                instance_id,
                "https://client.example/app.json",
                "https://mcp.example/personal",
                1_700_000_001,
            )
            .expect("grant");
        let issued = runtime
            .authorization_store
            .issue_refresh_token(grant_id, grant.expires_at, 1_700_000_001)
            .expect("refresh family");
        let mut refresh = NamedRefreshRequest {
            remote_instance_id: instance_id,
            family_id: issued.family_id,
            secret: issued.secret.expose(),
            client_id: "https://client.example/app.json",
            resource: "https://mcp.example/personal",
            requested_resource: None,
            requested_scopes: None,
            now: 1_700_000_002,
        };
        refresh.client_id = "https://other.example/app.json";
        assert_eq!(
            runtime.refresh_connection(&refresh).unwrap_err().code,
            "invalid_grant"
        );
        refresh.client_id = "https://client.example/app.json";
        refresh.requested_resource = Some("https://other.example/mcp");
        assert_eq!(
            runtime.refresh_connection(&refresh).unwrap_err().code,
            "invalid_target"
        );
        refresh.requested_resource = None;
        let widened = vec!["mcp:tools".to_string(), "openid".to_string()];
        refresh.requested_scopes = Some(&widened);
        assert_eq!(
            runtime.refresh_connection(&refresh).unwrap_err().code,
            "invalid_scope"
        );
        refresh.requested_scopes = None;

        let rotated = runtime.refresh_connection(&refresh).expect("valid refresh");
        assert_eq!(rotated.grant_id, grant_id);
        // A grant stored with a former per-family scope refreshes as `mcp`.
        assert_eq!(rotated.scopes, ["mcp"]);
        assert_eq!(rotated.audience, "https://mcp.example/personal");
        assert_ne!(
            rotated.refresh_token.secret.expose(),
            issued.secret.expose()
        );
        assert_eq!(
            runtime.refresh_connection(&refresh).unwrap_err().code,
            "invalid_grant"
        );
    }

    #[test]
    fn code_redemption_revalidates_the_grant_before_issuing_refresh() {
        let (_temporary, mut runtime) = runtime();
        let instance_id = Ulid::new();
        let scopes = vec!["mcp:tools".to_string()];
        let form = BTreeMap::from([("expiry".to_string(), "7d".to_string())]);
        let grant_id = runtime
            .create_connection_grant(&request(instance_id, &form, &scopes))
            .expect("approved consent");
        let mut redemption = NamedInitialTokenRequest {
            remote_instance_id: instance_id,
            grant_id,
            client_id: "https://client.example/app.json",
            subject: "https://identity.example/alice",
            scopes: &scopes,
            resource: "https://mcp.example/personal",
            now: 1_700_000_001,
        };
        redemption.subject = "https://identity.example/bob";
        assert!(runtime.issue_initial_refresh_token(&redemption).is_err());
        redemption.subject = "https://identity.example/alice";
        let widened = vec!["mcp:tools".to_string(), "openid".to_string()];
        redemption.scopes = &widened;
        assert!(runtime.issue_initial_refresh_token(&redemption).is_err());
        redemption.scopes = &scopes;
        let exposed_vaults = runtime.vaults.clone();
        runtime.vaults.clear();
        assert_eq!(
            runtime
                .issue_initial_refresh_token(&redemption)
                .unwrap_err(),
            "grant vault is no longer exposed"
        );
        assert!(runtime
            .authorization_store
            .list_token_families(None)
            .expect("families")
            .is_empty());

        runtime.vaults = exposed_vaults;
        let issued = runtime
            .issue_initial_refresh_token(&redemption)
            .expect("valid code grant");
        assert!(!issued.secret.expose().is_empty());
        assert_eq!(
            runtime
                .authorization_store
                .list_token_families(Some(grant_id))
                .expect("family")
                .len(),
            1
        );
    }

    #[test]
    fn token_authority_rejects_a_removed_vault() {
        let (_temporary, mut runtime) = runtime();
        let instance_id = Ulid::new();
        let scopes = vec!["mcp:tools".to_string()];
        let form = BTreeMap::from([("expiry".to_string(), "7d".to_string())]);
        let grant_id = runtime
            .create_connection_grant(&request(instance_id, &form, &scopes))
            .expect("approved consent");
        let token = NamedTokenRequest {
            remote_instance_id: instance_id,
            grant_id,
            client_id: "https://client.example/app.json",
            subject: Some("https://identity.example/alice"),
            scopes: &scopes,
            resource: "https://mcp.example/personal",
            credential: "secret access token",
            now: 1_700_000_001,
        };
        runtime.vaults.clear();
        assert_eq!(
            runtime.authorize_token(&token).expect_err("removed vault"),
            "connection grant vault is no longer exposed"
        );
    }

    #[test]
    fn session_config_stays_bound_to_the_named_vault_and_profile() {
        let (_temporary, runtime) = runtime();
        let instance_id = Ulid::new();
        let authority = McpSessionAuthority::granted(
            runtime.remote_id.clone(),
            instance_id,
            Ulid::new(),
            "https://client.example/app.json".to_string(),
            "https://identity.example/alice".to_string(),
            WikiId::parse("personal").expect("wiki ID"),
            "https://mcp.example/personal".to_string(),
            "readonly".to_string(),
            vec!["mcp:tools".to_string()],
            "secret access token",
        );
        let selected = runtime
            .session_config(&authority, instance_id)
            .expect("named session configuration");
        assert_eq!(
            selected.paths.vault_root(),
            runtime
                .vaults
                .get(&WikiId::parse("personal").expect("wiki ID"))
                .expect("vault")
                .paths
                .vault_root()
        );
        assert_eq!(selected.permission_profile, "readonly");
        assert!(runtime.session_config(&authority, Ulid::new()).is_err());
        let direct = McpSessionAuthority::direct(
            instance_id,
            "local token",
            None,
            None,
            Some("readonly".to_string()),
            Vec::new(),
        );
        assert!(runtime.session_config(&direct, instance_id).is_err());

        let mut missing_vault = authority.clone();
        missing_vault.wiki_id = None;
        assert_eq!(
            runtime
                .session_config(&missing_vault, instance_id)
                .unwrap_err(),
            "grant has no vault binding"
        );
        let mut removed_vault = runtime.clone();
        removed_vault.vaults.clear();
        assert_eq!(
            removed_vault
                .session_config(&authority, instance_id)
                .unwrap_err(),
            "grant vault is unavailable"
        );
    }

    #[test]
    fn narrowing_a_profile_durably_prevents_later_re_expansion() {
        let (_temporary, mut runtime) = runtime();
        let vault = runtime
            .vaults
            .get_mut(&WikiId::parse("personal").expect("wiki ID"))
            .expect("vault");
        // The ceiling is this device's own; the granted profile is the
        // vault's, which a synced edit narrows or widens.
        vault.ceiling_profile = "agent".to_string();
        vault.default_profile = "worker".to_string();
        fs::create_dir_all(vault.paths.vulcan_dir()).expect("config directory");
        fs::write(
            vault.paths.local_config_file(),
            "[permissions.profiles.agent]\nread = \"all\"\nwrite = \"all\"\n",
        )
        .expect("device ceiling");
        let config_file = vault.paths.config_file().to_path_buf();
        fs::write(
            &config_file,
            "[permissions.profiles.worker]\nread = \"all\"\nwrite = \"all\"\n",
        )
        .expect("wide profile");
        let instance_id = Ulid::new();
        let scopes = vec!["mcp:tools".to_string()];
        let form = BTreeMap::from([("expiry".to_string(), "7d".to_string())]);
        let grant_id = runtime
            .create_connection_grant(&request(instance_id, &form, &scopes))
            .expect("approved consent");
        let token = NamedTokenRequest {
            remote_instance_id: instance_id,
            grant_id,
            client_id: "https://client.example/app.json",
            subject: Some("https://identity.example/alice"),
            scopes: &scopes,
            resource: "https://mcp.example/personal",
            credential: "secret access token",
            now: 1_700_000_001,
        };
        runtime.authorize_token(&token).expect("original approval");

        fs::write(
            &config_file,
            "[permissions.profiles.worker]\nread = \"all\"\nwrite = \"none\"\n",
        )
        .expect("narrow profile");
        runtime.authorize_token(&token).expect("narrowed approval");
        assert!(runtime
            .authorization_store
            .show_grant(grant_id)
            .expect("durable grant")
            .approved_permissions
            .write
            .allow
            .is_empty());

        fs::write(
            &config_file,
            "[permissions.profiles.worker]\nread = \"all\"\nwrite = \"all\"\n",
        )
        .expect("re-expand profile");
        assert!(runtime.authorize_token(&token).is_err());
    }

    #[test]
    fn browser_cookies_added_to_a_profile_void_only_grants_without_execute() {
        let (_temporary, mut runtime) = runtime();
        let vault = runtime
            .vaults
            .get_mut(&WikiId::parse("personal").expect("wiki ID"))
            .expect("vault");
        vault.ceiling_profile = "unrestricted".to_string();
        vault.default_profile = "worker".to_string();
        fs::create_dir_all(vault.paths.vulcan_dir()).expect("config directory");
        let config_file = vault.paths.config_file().to_path_buf();
        let profile = |extra: &str| {
            fs::write(
                &config_file,
                format!("[permissions.profiles.worker]\nread = \"all\"\n{extra}"),
            )
            .expect("profile");
        };
        let instance_id = Ulid::new();
        let scopes = vec!["mcp:tools".to_string()];
        let form = BTreeMap::from([("expiry".to_string(), "7d".to_string())]);
        let approve = |runtime: &NamedMcpRuntime| {
            runtime
                .create_connection_grant(&request(instance_id, &form, &scopes))
                .expect("approved consent")
        };
        let token = |grant_id| NamedTokenRequest {
            remote_instance_id: instance_id,
            grant_id,
            client_id: "https://client.example/app.json",
            subject: Some("https://identity.example/alice"),
            scopes: &scopes,
            resource: "https://mcp.example/personal",
            credential: "secret access token",
            now: 1_700_000_001,
        };

        // Approved before the profile allowed browser cookies, as every
        // grant recorded before the capability existed was: one that may
        // run host programs stays valid once the profile allows them.
        profile("execute = \"allow\"\n");
        let executes = approve(&runtime);
        profile("execute = \"allow\"\nbrowser_cookies = \"allow\"\n");
        runtime
            .authorize_token(&token(executes))
            .expect("execute covers browser_cookies");
        assert!(
            !runtime
                .reapproval(executes, 1_700_000_002)
                .expect("current")
                .voided
        );

        // One that may not is voided until it is re-approved.
        profile("");
        let reads = approve(&runtime);
        profile("browser_cookies = \"allow\"\n");
        assert!(runtime.authorize_token(&token(reads)).is_err());
        let preview = runtime.reapproval(reads, 1_700_000_002).expect("preview");
        assert!(preview.voided);
        assert!(
            preview
                .changes
                .iter()
                .any(|change| change.path.contains("browser_cookies")),
            "{:?}",
            preview.changes
        );
    }

    #[test]
    fn reapproving_restores_a_voided_grant_within_the_ceiling_only() {
        let (_temporary, mut runtime) = runtime();
        let vault = runtime
            .vaults
            .get_mut(&WikiId::parse("personal").expect("wiki ID"))
            .expect("vault");
        vault.ceiling_profile = "agent".to_string();
        vault.default_profile = "worker".to_string();
        fs::create_dir_all(vault.paths.vulcan_dir()).expect("config directory");
        fs::write(
            vault.paths.local_config_file(),
            "[permissions.profiles.agent]\nread = \"all\"\nwrite = \"all\"\n",
        )
        .expect("device ceiling");
        let config_file = vault.paths.config_file().to_path_buf();
        fs::write(
            &config_file,
            "[permissions.profiles.worker]\nread = \"all\"\nwrite = \"none\"\n",
        )
        .expect("narrow profile");
        let instance_id = Ulid::new();
        let scopes = vec!["mcp:tools".to_string()];
        let form = BTreeMap::from([("expiry".to_string(), "7d".to_string())]);
        let grant_id = runtime
            .create_connection_grant(&request(instance_id, &form, &scopes))
            .expect("approved consent");
        let token = NamedTokenRequest {
            remote_instance_id: instance_id,
            grant_id,
            client_id: "https://client.example/app.json",
            subject: Some("https://identity.example/alice"),
            scopes: &scopes,
            resource: "https://mcp.example/personal",
            credential: "secret access token",
            now: 1_700_000_001,
        };
        runtime.authorize_token(&token).expect("original approval");
        let now = 1_700_000_002;
        let current = runtime.reapproval(grant_id, now).expect("current");
        assert!(!current.voided && current.changes.is_empty());
        runtime
            .reapprove(&current, now, false)
            .expect("nothing to re-approve");

        // Widening the profile voids the grant until it is re-approved.
        fs::write(
            &config_file,
            "[permissions.profiles.worker]\nread = \"all\"\nwrite = \"all\"\n",
        )
        .expect("widen profile");
        assert!(runtime.authorize_token(&token).is_err());
        let preview = runtime.reapproval(grant_id, now).expect("preview");
        assert!(preview.voided);
        let dry = runtime.reapprove(&preview, now, true).expect("dry run");
        assert!(dry.voided);
        assert!(
            preview
                .changes
                .iter()
                .any(|change| change.path.starts_with("write")),
            "{:?}",
            preview.changes
        );
        assert!(
            runtime.authorize_token(&token).is_err(),
            "a dry run changes nothing"
        );
        // A profile changed after the preview is refused: the operator
        // never saw what it allows now.
        fs::write(
            &config_file,
            "[permissions.profiles.worker]\nread = \"all\"\nwrite = { allow = [\"folder:Inbox/**\"] }\n",
        )
        .expect("profile changed after the preview");
        let error = runtime
            .reapprove(&preview, now, false)
            .expect_err("changed since the preview");
        assert!(error.contains("changed since the preview"), "{error}");
        assert!(runtime.authorize_token(&token).is_err());
        fs::write(
            &config_file,
            "[permissions.profiles.worker]\nread = \"all\"\nwrite = \"all\"\n",
        )
        .expect("widen profile again");
        let done = runtime.reapprove(&preview, now, false).expect("reapproved");
        assert!(done.voided);
        runtime.authorize_token(&token).expect("re-approved grant");
        assert!(!runtime.reapproval(grant_id, now).expect("current").voided);

        // Never past the ceiling.
        fs::write(
            &config_file,
            "[permissions.profiles.worker]\nread = \"all\"\nwrite = \"all\"\ngit = \"allow\"\n",
        )
        .expect("profile beyond the ceiling");
        let error = runtime.reapproval(grant_id, now).expect_err("ceiling");
        assert!(error.contains("ceiling"), "{error}");
        let error = runtime
            .reapprove(&preview, now, false)
            .expect_err("ceiling");
        assert!(error.contains("ceiling"), "{error}");
        fs::write(
            &config_file,
            "[permissions.profiles.worker]\nread = \"all\"\nwrite = \"all\"\n",
        )
        .expect("profile back within the ceiling");
        // Nor an expired connection.
        let expires_at = runtime
            .authorization_store
            .show_grant(grant_id)
            .expect("grant")
            .expires_at;
        let error = runtime
            .reapproval(grant_id, expires_at)
            .expect_err("expired");
        assert!(error.contains("revoked or expired"), "{error}");
        // Nor a revoked connection.
        runtime
            .authorization_store
            .revoke_grant(grant_id, now, false)
            .expect("revoke");
        let error = runtime.reapproval(grant_id, now).expect_err("revoked");
        assert!(error.contains("revoked or expired"), "{error}");
    }

    #[test]
    fn permission_changes_name_each_differing_leaf() {
        let (_temporary, runtime) = runtime();
        let paths = &runtime.vaults.values().next().expect("vault").paths;
        let approved = resolve_permission_profile(paths, Some("readonly"))
            .expect("readonly")
            .grant;
        let mut now = approved.clone();
        now.git = true;
        let changes = permission_changes(&approved, &now);
        assert_eq!(
            changes,
            vec![PermissionChange {
                path: "git".to_string(),
                approved: Value::Bool(false),
                now: Value::Bool(true),
            }]
        );
        assert!(permission_changes(&approved, &approved).is_empty());
    }

    #[test]
    fn consent_rejects_profile_expansion() {
        let (_temporary, runtime) = runtime();
        let scopes = vec!["mcp:tools".to_string()];
        let form = BTreeMap::from([
            ("permission_profile".to_string(), "unrestricted".to_string()),
            ("expiry".to_string(), "1d".to_string()),
        ]);
        let error = runtime
            .create_connection_grant(&request(Ulid::new(), &form, &scopes))
            .expect_err("profile exceeds ceiling");
        assert_eq!(error.status, 400);
        assert!(error.message.contains("ceiling"));

        assert!(runtime
            .authorization_store
            .list_grants(None)
            .expect("grant list")
            .is_empty());
    }

    #[test]
    fn multi_vault_consent_requires_an_explicit_exposed_vault() {
        let (temporary, mut runtime) = runtime();
        let team_root = temporary.path().join("team");
        fs::create_dir_all(&team_root).expect("team vault");
        let paths = VaultPaths::new(&team_root);
        initialize_vulcan_dir(&paths).expect("initialize team vault");
        runtime.vaults.insert(
            WikiId::parse("team").expect("team ID"),
            NamedMcpVaultRuntime {
                paths,
                ceiling_profile: "readonly".to_string(),
                default_profile: "readonly".to_string(),
            },
        );
        let scopes = vec!["mcp:tools".to_string()];
        let mut form = BTreeMap::from([("expiry".to_string(), "30d".to_string())]);
        let error = runtime
            .create_connection_grant(&request(Ulid::new(), &form, &scopes))
            .expect_err("vault selection required");
        assert_eq!(error.message, "select a vault for this connection");
        form.insert("wiki_id".to_string(), "team".to_string());
        let instance_id = Ulid::new();
        let id = runtime
            .create_connection_grant(&request(instance_id, &form, &scopes))
            .expect("team grant");
        let grant = runtime
            .authorization_store
            .resolve_active_grant(
                id,
                instance_id,
                "https://client.example/app.json",
                "https://mcp.example/personal",
                1_700_000_001,
            )
            .expect("durable team grant");
        assert_eq!(grant.wiki_id.as_str(), "team");
    }

    /// The kinds and `by` of the hub's principal records for `grant_key`.
    fn principal_records(hub: &vulcan_app::hub::Hub, grant_key: &str) -> Vec<(String, String)> {
        hub.store()
            .read(0, 10_000)
            .expect("hub records")
            .records
            .into_iter()
            .filter(|(_, record)| {
                record.kind.contains(".principal.") && record.data["grant_key"] == grant_key
            })
            .map(|(_, record)| {
                let kind = record
                    .kind
                    .rsplit('.')
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                (
                    kind,
                    record.data["by"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    fn revoked(runtime: &NamedMcpRuntime, id: Ulid) -> bool {
        runtime
            .authorization_store
            .show_grant(id)
            .expect("grant")
            .revoked_at
            .is_some()
    }

    #[test]
    fn a_replacement_takes_over_the_principal_as_made_by_the_caller() {
        let (_temporary, runtime) = runtime();
        let wiki = WikiId::parse("personal").expect("wiki ID");
        let paths = runtime.vaults[&wiki].paths.clone();
        let instance_id = Ulid::new();
        let (old, _) = runtime
            .create_service_token(&creation(instance_id, "rotating", "30d"), false)
            .expect("old token");

        // Without a hub there is nothing to bind, and the old token is revoked.
        let replaced = runtime
            .replace_service_token(
                &NamedServiceTokenCreation {
                    replaces: Some(old.id),
                    ..creation(instance_id, "rotating", "30d")
                },
                "human:eric",
                false,
            )
            .expect("replaced without a hub");
        assert!(replaced.principal.is_none());
        assert!(replaced.token.is_some());
        let first = replaced.report.id;
        assert!(revoked(&runtime, old.id));

        fs::write(
            paths.vulcan_dir().join("config.toml"),
            "[hub]\nenabled = true\n\n[hub.humans.eric]\ndelivery = [\"web\"]\n",
        )
        .expect("hub config");
        let config = vulcan_core::load_vault_config(&paths).config.hub;
        let hub = vulcan_app::hub::Hub::open(&paths, &config).expect("hub");
        hub.note_grant_name(&first.to_string(), "rotating", jiff::Timestamp::now())
            .expect("named");
        let replacing = NamedServiceTokenCreation {
            replaces: Some(first),
            ..creation(instance_id, "rotating", "30d")
        };

        // A dry run reports the principal and changes nothing.
        let plan = runtime
            .replace_service_token(&replacing, "human:eric", true)
            .expect("dry run");
        assert_eq!(plan.principal, Some(format!("grant:{first}")));
        assert!(plan.token.is_none());
        assert!(!revoked(&runtime, first));

        // A token that cannot be created takes its binding back.
        let refused = runtime.replace_service_token(
            &NamedServiceTokenCreation {
                permission_profile: Some("no-such-profile"),
                id: Some(Ulid::new()),
                ..replacing
            },
            "human:eric",
            false,
        );
        assert!(refused.is_err());
        assert!(!revoked(&runtime, first));

        // A pairing renewal, recorded with its approver.
        let done = runtime
            .replace_service_token(
                &NamedServiceTokenCreation {
                    pairing_approver: Some("https://eric.example/"),
                    ..replacing
                },
                "human:eric",
                false,
            )
            .expect("replaced");
        assert_eq!(
            done.report.approved_by.as_deref(),
            Some("https://eric.example/")
        );
        let successor = done.report.id.to_string();
        assert_eq!(done.principal, Some(format!("grant:{first}")));
        assert_eq!(
            hub.principal(&successor, jiff::Timestamp::now())
                .expect("principal"),
            format!("grant:{first}")
        );
        assert_eq!(
            principal_records(&hub, &successor),
            vec![("bound".to_string(), "human:eric".to_string())]
        );
        assert!(revoked(&runtime, first));
        assert!(!hub
            .grant_known_active(&first.to_string(), jiff::Timestamp::now())
            .expect("known"));
        // The refused attempt's grant was bound and unbound by the caller.
        let undone = hub
            .store()
            .read(0, 10_000)
            .expect("records")
            .records
            .into_iter()
            .filter(|(_, record)| record.kind.contains(".principal.unbound."))
            .map(|(_, record)| record.data["by"].as_str().unwrap_or_default().to_string())
            .collect::<Vec<_>>();
        assert_eq!(undone, vec!["human:eric".to_string()]);
    }

    #[test]
    fn a_pairing_renewal_of_a_revoked_token_takes_its_binding_back() {
        let (_temporary, runtime) = runtime();
        let wiki = WikiId::parse("personal").expect("wiki ID");
        let paths = runtime.vaults[&wiki].paths.clone();
        fs::write(
            paths.vulcan_dir().join("config.toml"),
            "[hub]\nenabled = true\n\n[hub.humans.eric]\ndelivery = [\"web\"]\n",
        )
        .expect("hub config");
        let config = vulcan_core::load_vault_config(&paths).config.hub;
        let hub = vulcan_app::hub::Hub::open(&paths, &config).expect("hub");
        let instance_id = Ulid::new();
        let (stolen, _) = runtime
            .create_service_token(&creation(instance_id, "stolen", "30d"), false)
            .expect("token");
        hub.note_grant_name(&stolen.id.to_string(), "stolen", jiff::Timestamp::now())
            .expect("named");
        // Revoked while its renewal waited for redemption.
        runtime
            .authorization_store
            .revoke_grant(stolen.id, 1_700_000_000, false)
            .expect("revoke");
        let new = Ulid::new();
        let refused = runtime
            .replace_service_token(
                &NamedServiceTokenCreation {
                    replaces: Some(stolen.id),
                    id: Some(new),
                    pairing_approver: Some("https://eric.example/"),
                    ..creation(instance_id, "stolen", "30d")
                },
                "human:eric",
                false,
            )
            .expect_err("revoked token renewed");
        assert!(refused.contains("revoked or expired"), "{refused}");
        assert!(runtime.authorization_store.show_grant(new).is_err());
        let key = new.to_string();
        assert_eq!(
            hub.principal(&key, jiff::Timestamp::now())
                .expect("principal"),
            format!("grant:{key}")
        );
        assert_eq!(
            principal_records(&hub, &key),
            vec![
                ("bound".to_string(), "human:eric".to_string()),
                ("unbound".to_string(), "human:eric".to_string())
            ]
        );
    }
}
