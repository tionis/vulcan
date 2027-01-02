//! Hub pairing (`docs/design/hub-pairing.md`): an agent that cannot run
//! OAuth asks a named remote for a service token, an operator enters its
//! code on the web app's Pair page and approves, and the agent's poll
//! receives the token once.
//!
//! This module holds what pairing may hand out, which is read afresh from
//! the device's and the vault's configuration at every step, and the
//! `vulcan doctor` findings about it.

use std::path::Path;
use std::sync::Arc;

use vulcan_core::{DoctorDiagnosticIssue, ResolvedPermissionProfile, VaultPaths};

use crate::mcp_remote::{McpRemoteDefinition, McpRemotePairing};
use crate::registry::DaemonConfig;

#[cfg(feature = "oauth")]
pub mod http;
pub mod pending;

/// Where a remote's pairing setting is read from, afresh at each check, so
/// a change to `daemon.toml` applies to requests already waiting.
pub type PairingSettings = Arc<dyn Fn() -> Option<McpRemotePairing> + Send + Sync>;

/// Pairing on one named remote: its setting, its pending requests and
/// where approvals and redemptions are recorded.
pub struct Pairing {
    settings: PairingSettings,
    /// The remote's `IndieAuth` identity, the subject of paired grants (as
    /// of tokens an operator creates).
    pub subject: String,
    pub pending: pending::PendingPairings,
    /// The device's request log, for `pair.approved`, `pair.rejected` and
    /// `pair.redeemed` lines; `None` records nothing.
    pub request_log: Option<Arc<dyn vulcan_app::request_log::RequestLogSink>>,
}

impl Pairing {
    #[must_use]
    pub fn new(
        settings: PairingSettings,
        subject: String,
        request_log: Option<Arc<dyn vulcan_app::request_log::RequestLogSink>>,
    ) -> Self {
        Self {
            settings,
            subject,
            pending: pending::PendingPairings::default(),
            request_log,
        }
    }

    /// The setting now, when pairing is enabled.
    #[must_use]
    pub fn settings(&self) -> Option<McpRemotePairing> {
        (self.settings)().filter(|settings| settings.enabled)
    }
}

impl std::fmt::Debug for Pairing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Pairing")
            .field("subject", &self.subject)
            .finish_non_exhaustive()
    }
}

/// Why a profile is never handed out by pairing, whatever the device
/// lists: authority beyond this takes an operator's `create-token`.
#[must_use]
pub fn profile_exclusion(profile: &ResolvedPermissionProfile) -> Option<&'static str> {
    let hub = profile.grant.hub.as_ref();
    if hub.is_some_and(|hub| hub.urgent) {
        Some("it may send urgent posts")
    } else if profile.profile.admin_tools {
        Some("it lists the admin tools")
    } else if hub.is_some_and(|hub| hub.address.all) {
        Some("it may address everyone (address = \"all\")")
    } else if profile.grant.execute {
        Some("it allows host execution")
    } else {
        None
    }
}

/// A profile pairing lists but cannot hand out for a vault, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcludedProfile {
    pub name: String,
    pub reason: String,
}

/// The profiles pairing may hand out for the vault at `paths` under
/// `ceiling`, in the order the device lists them, and those it leaves out.
#[must_use]
pub fn pairing_profiles(
    pairing: &McpRemotePairing,
    paths: &VaultPaths,
    ceiling: &str,
) -> (Vec<String>, Vec<ExcludedProfile>) {
    let ceiling = vulcan_core::resolve_device_permission_profile(paths, Some(ceiling));
    let mut allowed = Vec::new();
    let mut excluded = Vec::new();
    for name in &pairing.profiles {
        let reason = match (
            vulcan_core::resolve_permission_profile(paths, Some(name)),
            &ceiling,
        ) {
            (Err(error), _) => Some(error.to_string()),
            (_, Err(error)) => Some(format!("the remote's ceiling does not resolve: {error}")),
            (Ok(selected), Ok(ceiling)) if !selected.grant.is_subset_of(&ceiling.grant) => Some(
                format!("it exceeds the remote's ceiling `{}`", ceiling.name),
            ),
            (Ok(selected), Ok(_)) => profile_exclusion(&selected).map(str::to_string),
        };
        match reason {
            Some(reason) => excluded.push(ExcludedProfile {
                name: name.clone(),
                reason,
            }),
            None => allowed.push(name.clone()),
        }
    }
    (allowed, excluded)
}

/// The humans of the vault's `operator` role who can sign in on the web
/// (those with an `IndieAuth` `me`): the only approvers.
#[must_use]
pub fn approvers(hub: &vulcan_core::HubConfig) -> Vec<String> {
    hub.humans
        .iter()
        .filter(|(name, human)| {
            human.me.is_some() && vulcan_app::hub::is_operator(hub, name.as_str())
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Whether `name` holds a role in the vault's hub as `grant:<name>`, in any
/// letter case: a new pairing must not take over (or look like) its roles.
#[must_use]
pub fn holds_role(hub: &vulcan_core::HubConfig, name: &str) -> bool {
    hub.roles.values().any(|role| {
        role.holders.iter().any(|holder| {
            holder
                .strip_prefix("grant:")
                .is_some_and(|held| crate::mcp_state::same_name(held, name))
        })
    })
}

/// A name or host label pairing accepts: a hub name in ASCII only, so a
/// lookalike letter (a Cyrillic `а` for `a`) cannot pass for another
/// name on the Pair page. Other hub names keep `valid_hub_name`'s rules.
#[must_use]
pub fn valid_paired_name(name: &str) -> bool {
    name.is_ascii() && vulcan_core::valid_hub_name(name)
}

/// `vulcan doctor` findings about pairing on the remotes that expose the
/// vault at `paths`: profiles it leaves out, and no one to approve.
#[must_use]
pub fn doctor_issues(config: &DaemonConfig, paths: &VaultPaths) -> Vec<DoctorDiagnosticIssue> {
    let issue = |code: &str, message: String| DoctorDiagnosticIssue {
        document_path: Some(".vulcan/config.toml".to_string()),
        message,
        code: Some(code.to_string()),
        ..Default::default()
    };
    let Some(wiki) = config
        .vaults
        .iter()
        .find(|wiki| same_path(&wiki.path, paths.vault_root()))
    else {
        return Vec::new();
    };
    let mut issues = Vec::new();
    for remote in enabled_remotes(config) {
        let (Some(pairing), Some(vault)) = (
            remote.pairing.as_ref(),
            remote.vaults.iter().find(|vault| vault.wiki_id == wiki.id),
        ) else {
            continue;
        };
        let (allowed, excluded) = pairing_profiles(pairing, paths, &vault.ceiling_profile);
        for profile in excluded {
            issues.push(issue(
                "pairing-profile-excluded",
                format!(
                    "remote `{}` lists profile `{}` for hub pairing, but pairing leaves it out: {}",
                    remote.id, profile.name, profile.reason
                ),
            ));
        }
        if allowed.is_empty() {
            issues.push(issue(
                "pairing-no-profile",
                format!(
                    "hub pairing is enabled on remote `{}`, but no listed profile can be handed out, so every request is refused",
                    remote.id
                ),
            ));
        }
        if behind_untrusted_proxy(remote) {
            issues.push(issue(
                "pairing-no-trusted-proxies",
                format!(
                    "hub pairing is enabled on remote `{}`, whose public URL is not its bind address, but it lists no trusted_proxies: behind a reverse proxy the Pair page cannot show where requests came from, and every requester shares one address's limit",
                    remote.id
                ),
            ));
        }
        let hub = vulcan_core::load_vault_config(paths).config.hub;
        if approvers(&hub).is_empty() {
            issues.push(issue(
                "pairing-no-approver",
                format!(
                    "hub pairing is enabled on remote `{}`, but the `operator` role holds no human with an IndieAuth `me`, so no one can approve a request",
                    remote.id
                ),
            ));
        }
    }
    issues
}

/// Whether the remote is likely reached through a proxy it does not trust:
/// no `trusted_proxies`, and a public URL whose host is not the address it
/// binds.
fn behind_untrusted_proxy(remote: &McpRemoteDefinition) -> bool {
    if !remote.trusted_proxies.is_empty() {
        return false;
    }
    let bind_host = remote
        .bind
        .rsplit_once(':')
        .map_or(remote.bind.as_str(), |(host, _)| host)
        .trim_matches(['[', ']']);
    let public_host = url::Url::parse(&remote.public_url).ok().and_then(|url| {
        url.host_str()
            .map(|host| host.trim_matches(['[', ']']).to_string())
    });
    public_host.is_none_or(|host| host != bind_host)
}

fn enabled_remotes(config: &DaemonConfig) -> impl Iterator<Item = &McpRemoteDefinition> {
    config.mcp_remotes.iter().filter(|remote| {
        remote
            .pairing
            .as_ref()
            .is_some_and(|pairing| pairing.enabled)
    })
}

fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (left.canonicalize(), right.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
}

#[cfg(test)]
mod tests;
