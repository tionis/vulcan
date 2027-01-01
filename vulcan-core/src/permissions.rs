use crate::config::{
    load_permission_profiles, ConfigPermissionMode, JsRuntimeSandbox, PathPermissionConfig,
    PathPermissionKeyword, PathPermissionRules, PermissionLimit, PermissionLimitKeyword,
    PermissionMode, PermissionProfile,
};
use crate::dataview_js::{evaluate_dataview_js_with_options, DataviewJsEvalOptions};
use crate::paths::VaultPaths;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceSpecifier {
    Folder(String),
    Tag(String),
    Note(String),
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PathPermission {
    #[serde(default)]
    pub allow: Vec<ResourceSpecifier>,
    #[serde(default)]
    pub deny: Vec<ResourceSpecifier>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ResourceLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_limit_ms: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_limit_mb: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack_limit_kb: Option<usize>,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "PermissionGrantRecord")]
pub struct PermissionGrant {
    pub read: PathPermission,
    pub write: PathPermission,
    pub refactor: PathPermission,
    pub git: bool,
    pub network: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network_domains: Vec<String>,
    pub index: bool,
    pub destructive: bool,
    pub config_read: bool,
    pub config_write: bool,
    pub execute: bool,
    pub shell: bool,
    /// Reading cookies from a browser's cookie store, separate from
    /// `network`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browser_cookies: bool,
    pub limits: ResourceLimits,
    /// Calendar and contact sources that may be read.
    #[serde(default, skip_serializing_if = "SourceScope::is_none")]
    pub sources_read: SourceScope,
    /// Calendar and contact sources that may be written (write-through).
    #[serde(default, skip_serializing_if = "SourceScope::is_none")]
    pub sources_write: SourceScope,
    /// What may be done in the agent hub. `None` only on grants recorded
    /// before the hub existed: such a grant does not bound the hub, and its
    /// first use records the current profile's hub permission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<HubGrant>,
}

/// The agent-hub part of a [`PermissionGrant`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // independent capability switches
pub struct HubGrant {
    pub access: crate::config::HubAccess,
    /// Topics that may be read and posted in.
    #[serde(default, skip_serializing_if = "SourceScope::is_none")]
    pub topics: SourceScope,
    /// Humans and roles that may be addressed directly.
    #[serde(default, skip_serializing_if = "SourceScope::is_none")]
    pub address: SourceScope,
    /// May send `urgent` posts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub urgent: bool,
    /// May offer `choices` on questions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub choices: bool,
    /// May ask. Grants recorded before asks lack the field and keep asking.
    #[serde(
        default = "hub_asks_default",
        skip_serializing_if = "hub_asks_is_default"
    )]
    pub asks: bool,
    /// May ask permission asks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask_permission: bool,
}

const fn hub_asks_default() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)] // shaped for `skip_serializing_if`
const fn hub_asks_is_default(value: &bool) -> bool {
    *value
}

impl HubGrant {
    #[must_use]
    pub fn from_config(config: &crate::config::HubPermissionConfig) -> Self {
        let rules = config.rules();
        Self {
            access: rules.access,
            topics: hub_scope(&rules.topics),
            address: hub_scope(&rules.address),
            urgent: rules.urgent && rules.access == crate::config::HubAccess::Post,
            choices: rules.choices && rules.access == crate::config::HubAccess::Post,
            asks: rules.asks && rules.access == crate::config::HubAccess::Post,
            ask_permission: rules.ask_permission
                && rules.asks
                && rules.access == crate::config::HubAccess::Post,
        }
    }

    /// What both grants allow.
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        Self {
            access: self.access.min(other.access),
            topics: self.topics.intersect(&other.topics),
            address: self.address.intersect(&other.address),
            urgent: self.urgent && other.urgent,
            choices: self.choices && other.choices,
            asks: self.asks && other.asks,
            ask_permission: self.ask_permission && other.ask_permission,
        }
    }

    #[must_use]
    pub fn is_subset_of(&self, active: &Self) -> bool {
        self.access <= active.access
            && (self.access == crate::config::HubAccess::None
                || (self.topics.is_subset_of(&active.topics)
                    && self.address.is_subset_of(&active.address)
                    && (!self.urgent || active.urgent)
                    && (!self.choices || active.choices)
                    && (!self.asks || active.asks)
                    && (!self.ask_permission || active.ask_permission)))
    }
}

fn hub_scope(config: &crate::config::HubNameScopeConfig) -> SourceScope {
    use crate::config::{HubNameScopeConfig, HubScopeKeyword};
    match config {
        HubNameScopeConfig::Keyword(HubScopeKeyword::All) => SourceScope {
            all: true,
            names: BTreeSet::new(),
        },
        HubNameScopeConfig::Keyword(HubScopeKeyword::None) => SourceScope::default(),
        HubNameScopeConfig::Names(names) => SourceScope {
            all: false,
            names: names.iter().cloned().collect(),
        },
    }
}

/// Whether `current` stays within `approved`; a grant recorded before the hub
/// (`None`) does not bound it.
fn hub_is_subset(current: Option<&HubGrant>, approved: Option<&HubGrant>) -> bool {
    match (current, approved) {
        (Some(current), Some(approved)) => current.is_subset_of(approved),
        _ => true,
    }
}

/// A set of calendar and contact sources: every source, or the named ones.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SourceScope {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub names: BTreeSet<String>,
}

impl SourceScope {
    #[must_use]
    pub fn from_config(config: &crate::config::SourceScopeConfig) -> Self {
        use crate::config::{PathPermissionKeyword, SourceScopeConfig};
        match config {
            SourceScopeConfig::Keyword(PathPermissionKeyword::All) => Self {
                all: true,
                names: BTreeSet::new(),
            },
            SourceScopeConfig::Keyword(PathPermissionKeyword::None) => Self::default(),
            SourceScopeConfig::Names(names) => Self {
                all: false,
                names: names.iter().cloned().collect(),
            },
        }
    }

    #[must_use]
    pub fn is_none(&self) -> bool {
        !self.all && self.names.is_empty()
    }

    #[must_use]
    pub fn allows(&self, source: &str) -> bool {
        self.all || self.names.contains(source)
    }

    #[must_use]
    pub fn is_subset_of(&self, active: &Self) -> bool {
        active.all || (!self.all && self.names.is_subset(&active.names))
    }

    /// The sources both scopes allow.
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        match (self.all, other.all) {
            (true, _) => other.clone(),
            (_, true) => self.clone(),
            _ => Self {
                all: false,
                names: self.names.intersection(&other.names).cloned().collect(),
            },
        }
    }
}

/// The stored form of a [`PermissionGrant`]. Grants recorded before
/// `destructive` existed let any write overwrite or delete, so a missing
/// value follows whether the grant could write at all.
#[allow(clippy::struct_excessive_bools)]
#[derive(Deserialize)]
struct PermissionGrantRecord {
    read: PathPermission,
    write: PathPermission,
    refactor: PathPermission,
    git: bool,
    network: bool,
    #[serde(default)]
    network_domains: Vec<String>,
    index: bool,
    #[serde(default)]
    destructive: Option<bool>,
    config_read: bool,
    config_write: bool,
    execute: bool,
    shell: bool,
    #[serde(default)]
    browser_cookies: bool,
    limits: ResourceLimits,
    #[serde(default)]
    sources_read: SourceScope,
    #[serde(default)]
    sources_write: SourceScope,
    #[serde(default)]
    hub: Option<HubGrant>,
}

impl From<PermissionGrantRecord> for PermissionGrant {
    fn from(record: PermissionGrantRecord) -> Self {
        let destructive = record.destructive.unwrap_or(!record.write.allow.is_empty());
        Self {
            read: record.read,
            write: record.write,
            refactor: record.refactor,
            git: record.git,
            network: record.network,
            network_domains: record.network_domains,
            index: record.index,
            destructive,
            config_read: record.config_read,
            config_write: record.config_write,
            execute: record.execute,
            shell: record.shell,
            browser_cookies: record.browser_cookies,
            limits: record.limits,
            sources_read: record.sources_read,
            sources_write: record.sources_write,
            hub: record.hub,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPermissionProfile {
    pub name: String,
    pub profile: PermissionProfile,
    pub grant: PermissionGrant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionError {
    UnknownProfile {
        requested: String,
        available: Vec<String>,
        diagnostics: Vec<String>,
    },
    PathDenied {
        profile: String,
        action: &'static str,
        path: String,
    },
    CapabilityDenied {
        profile: String,
        capability: &'static str,
    },
    NetworkDenied {
        profile: String,
        target: String,
        domains: Vec<String>,
    },
    PolicyHookDenied {
        profile: String,
        action: &'static str,
        resource: Option<String>,
        reason: String,
    },
    /// The policy could not produce a valid decision; unlike an explicit deny,
    /// this must not be interpreted as a successfully filtered read result.
    /// A profile a device chose as its own limit, such as a registration's
    /// profile or an MCP remote's ceiling, that cannot serve as one.
    DeviceProfileUnavailable { requested: String, reason: String },
    PolicyHookFailed {
        profile: String,
        action: &'static str,
        resource: Option<String>,
        reason: String,
    },
    /// A calendar or contact source the profile does not name.
    SourceDenied {
        profile: String,
        action: &'static str,
        source: String,
    },
}

impl Display for PermissionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownProfile {
                requested,
                available,
                diagnostics,
            } => {
                write!(
                    formatter,
                    "unknown permission profile `{requested}`; available profiles: {}",
                    available.join(", ")
                )?;
                if !diagnostics.is_empty() {
                    write!(
                        formatter,
                        "; config diagnostics: {}",
                        diagnostics.join("; ")
                    )?;
                }
                Ok(())
            }
            Self::DeviceProfileUnavailable { requested, reason } => write!(
                formatter,
                "permission profile `{requested}` cannot be this device's limit: {reason}"
            ),
            Self::PathDenied {
                profile,
                action,
                path,
            } => write!(
                formatter,
                "permission denied: profile `{profile}` does not allow {action} `{path}`"
            ),
            Self::SourceDenied {
                profile,
                action,
                source,
            } => write!(
                formatter,
                "permission denied: profile `{profile}` does not allow {action} of calendar or contact source `{source}`"
            ),
            Self::CapabilityDenied {
                profile,
                capability,
            } => write!(
                formatter,
                "permission denied: profile `{profile}` does not allow {capability}"
            ),
            Self::NetworkDenied {
                profile,
                target,
                domains,
            } => {
                if domains.is_empty() {
                    write!(
                        formatter,
                        "permission denied: profile `{profile}` does not allow network access to `{target}`"
                    )
                } else {
                    write!(
                        formatter,
                        "permission denied: profile `{profile}` only allows network access to {} (requested `{target}`)",
                        domains.join(", ")
                    )
                }
            }
            Self::PolicyHookDenied {
                profile,
                action,
                resource,
                reason,
            }
            | Self::PolicyHookFailed {
                profile,
                action,
                resource,
                reason,
            } => {
                if let Some(resource) = resource {
                    write!(
                        formatter,
                        "permission denied: profile `{profile}` policy hook rejected {action} `{resource}`: {reason}"
                    )
                } else {
                    write!(
                        formatter,
                        "permission denied: profile `{profile}` policy hook rejected {action}: {reason}"
                    )
                }
            }
        }
    }
}

impl std::error::Error for PermissionError {}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PermissionSql {
    pub cte: String,
    pub clause: String,
    pub params: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PermissionFilter {
    path_permission: PathPermission,
    /// Set on the filter a writing profile loads mdbase controls with:
    /// the root control files and every control folder are readable for
    /// that purpose even outside the profile's read rules.
    implicit_control_reads: bool,
    /// The notes this filter admits, resolved once against the index with
    /// their tags; see [`Self::with_readable_notes`].
    readable_notes: Option<Arc<std::collections::BTreeSet<String>>>,
}

pub trait PermissionGuard {
    fn profile_name(&self) -> &str;
    fn grant(&self) -> &PermissionGrant;

    fn has_policy_hook(&self) -> bool {
        false
    }

    fn check_policy_decision(
        &self,
        _action: &'static str,
        _resource: Option<&str>,
    ) -> Result<(), PermissionError> {
        Ok(())
    }

    /// The tags of the note at `path` as it is now, for rules that select
    /// notes by tag; `None` when they cannot be determined, which a rule
    /// naming a tag treats as denied. Guards without a vault see no tags.
    fn path_tags(&self, _path: &str) -> Option<Vec<String>> {
        Some(Vec::new())
    }

    /// Whether `permission` allows `path`, with the note's tags when a rule
    /// names one: a tag deny then applies to direct reads and writes as it
    /// does to listings, and a tag allow can grant them.
    fn path_is_allowed(&self, permission: &PathPermission, path: &str) -> bool {
        if !permission.mentions_tags() {
            return permission.is_allowed(path);
        }
        self.path_tags(path)
            .is_some_and(|tags| permission.is_allowed_with_tags(path, &tags))
    }

    fn check_read_path(&self, path: &str) -> Result<(), PermissionError> {
        if self.path_is_allowed(&self.grant().read, path) {
            self.check_policy_decision("read", Some(path))
        } else {
            Err(PermissionError::PathDenied {
                profile: self.profile_name().to_string(),
                action: "read",
                path: normalize_permission_path(path),
            })
        }
    }

    /// Reading calendar or contact source `source` (its replica).
    fn check_source_read(&self, source: &str) -> Result<(), PermissionError> {
        if self.grant().sources_read.allows(source) {
            Ok(())
        } else {
            Err(PermissionError::SourceDenied {
                profile: self.profile_name().to_string(),
                action: "read",
                source: source.to_string(),
            })
        }
    }

    /// Writing through to calendar or contact source `source`.
    fn check_source_write(&self, source: &str) -> Result<(), PermissionError> {
        if self.grant().sources_write.allows(source) {
            Ok(())
        } else {
            Err(PermissionError::SourceDenied {
                profile: self.profile_name().to_string(),
                action: "write",
                source: source.to_string(),
            })
        }
    }

    fn check_write_path(&self, path: &str) -> Result<(), PermissionError> {
        if self.path_is_allowed(&self.grant().write, path) {
            self.check_policy_decision("write", Some(path))
        } else {
            Err(PermissionError::PathDenied {
                profile: self.profile_name().to_string(),
                action: "write",
                path: normalize_permission_path(path),
            })
        }
    }

    fn check_refactor_path(&self, path: &str) -> Result<(), PermissionError> {
        if self.path_is_allowed(&self.grant().refactor, path) {
            self.check_policy_decision("refactor", Some(path))
        } else {
            Err(PermissionError::PathDenied {
                profile: self.profile_name().to_string(),
                action: "refactor",
                path: normalize_permission_path(path),
            })
        }
    }

    fn check_network(&self, target: &str) -> Result<(), PermissionError> {
        if !self.grant().network {
            return Err(PermissionError::NetworkDenied {
                profile: self.profile_name().to_string(),
                target: target.to_string(),
                domains: self.grant().network_domains.clone(),
            });
        }
        if self.grant().network_domains.is_empty()
            || self
                .grant()
                .network_domains
                .iter()
                .any(|domain| network_target_matches(domain, target))
        {
            self.check_policy_decision("network", Some(target))
        } else {
            Err(PermissionError::NetworkDenied {
                profile: self.profile_name().to_string(),
                target: target.to_string(),
                domains: self.grant().network_domains.clone(),
            })
        }
    }

    fn check_git(&self) -> Result<(), PermissionError> {
        if self.grant().git {
            self.check_policy_decision("git", None)
        } else {
            Err(PermissionError::CapabilityDenied {
                profile: self.profile_name().to_string(),
                capability: "git access",
            })
        }
    }

    fn check_shell(&self) -> Result<(), PermissionError> {
        if self.grant().shell {
            self.check_policy_decision("shell", None)
        } else {
            Err(PermissionError::CapabilityDenied {
                profile: self.profile_name().to_string(),
                capability: "shell access",
            })
        }
    }

    fn check_index(&self) -> Result<(), PermissionError> {
        if self.grant().index {
            self.check_policy_decision("index", None)
        } else {
            Err(PermissionError::CapabilityDenied {
                profile: self.profile_name().to_string(),
                capability: "index access",
            })
        }
    }

    /// Overwriting or deleting existing content at `path`: needs write access
    /// to the path and the profile's `destructive` permission.
    fn check_destructive_path(&self, path: &str) -> Result<(), PermissionError> {
        self.check_write_path(path)?;
        self.check_destructive()
    }

    /// Destructive operations that are not tied to one path, such as
    /// abandoning a changeset or rewriting configuration.
    fn check_destructive(&self) -> Result<(), PermissionError> {
        if self.grant().destructive {
            self.check_policy_decision("destructive", None)
        } else {
            Err(PermissionError::CapabilityDenied {
                profile: self.profile_name().to_string(),
                capability: "destructive access (overwrite or delete)",
            })
        }
    }

    /// Reading cookies from a browser's cookie store (an asset credential
    /// profile with a `browser` source). Network access is checked apart.
    fn check_browser_cookies(&self) -> Result<(), PermissionError> {
        if self.grant().browser_cookies {
            self.check_policy_decision("browser_cookies", None)
        } else {
            Err(PermissionError::CapabilityDenied {
                profile: self.profile_name().to_string(),
                capability: "browser cookie access",
            })
        }
    }

    fn check_execute(&self) -> Result<(), PermissionError> {
        if self.grant().execute {
            self.check_policy_decision("execute", None)
        } else {
            Err(PermissionError::CapabilityDenied {
                profile: self.profile_name().to_string(),
                capability: "execute access",
            })
        }
    }

    fn check_config_read(&self) -> Result<(), PermissionError> {
        if self.grant().config_read {
            self.check_policy_decision("config_read", None)
        } else {
            Err(PermissionError::CapabilityDenied {
                profile: self.profile_name().to_string(),
                capability: "config read access",
            })
        }
    }

    fn check_config_write(&self) -> Result<(), PermissionError> {
        if self.grant().config_write {
            self.check_policy_decision("config_write", None)
        } else {
            Err(PermissionError::CapabilityDenied {
                profile: self.profile_name().to_string(),
                capability: "config write access",
            })
        }
    }

    fn resource_limits(&self) -> ResourceLimits {
        self.grant().limits.clone()
    }

    fn read_filter(&self) -> PermissionFilter {
        PermissionFilter::new(self.grant().read.clone())
    }

    fn write_filter(&self) -> PermissionFilter {
        PermissionFilter::new(self.grant().write.clone())
    }

    /// The read filter for loading mdbase controls (`mdbase.yaml`, its lock
    /// file, types and contracts). A profile that may write anywhere must
    /// know which schema governs its writes, so it reads the controls even
    /// where its read rules stop; a read-only profile keeps its read rules.
    fn control_filter(&self) -> PermissionFilter {
        let filter = self.read_filter();
        if self.grant().write.allow.is_empty() {
            filter
        } else {
            filter.with_implicit_control_reads()
        }
    }

    fn refactor_filter(&self) -> PermissionFilter {
        PermissionFilter::new(self.grant().refactor.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PolicyHookSnapshot {
    path: PathBuf,
    source: String,
}

impl PolicyHookSnapshot {
    fn capture(path: PathBuf) -> Result<Self, std::io::Error> {
        let source = read_policy_hook(&path)?;
        Ok(Self { path, source })
    }

    fn is_current(&self) -> Result<bool, std::io::Error> {
        Ok(read_policy_hook(&self.path)? == self.source)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfilePermissionGuard {
    paths: VaultPaths,
    selection: ResolvedPermissionProfile,
    enable_policy_hooks: bool,
    policy_snapshot: Option<Arc<PolicyHookSnapshot>>,
}

impl ProfilePermissionGuard {
    #[must_use]
    pub fn new(paths: &VaultPaths, selection: ResolvedPermissionProfile) -> Self {
        Self {
            paths: paths.clone(),
            selection,
            enable_policy_hooks: true,
            policy_snapshot: None,
        }
    }

    #[must_use]
    pub fn without_policy_hooks(paths: &VaultPaths, selection: ResolvedPermissionProfile) -> Self {
        Self {
            paths: paths.clone(),
            selection,
            enable_policy_hooks: false,
            policy_snapshot: None,
        }
    }

    #[must_use]
    pub fn selection(&self) -> &ResolvedPermissionProfile {
        &self.selection
    }

    /// Capture one hook revision for all decisions in a read operation. The
    /// caller must validate its retained grant before capturing and recheck
    /// both that grant and this snapshot before publishing the result.
    pub fn snapshot_read_policy(&self) -> Result<Self, PermissionError> {
        let mut guard = self.clone();
        if self.has_policy_hook() {
            self.check_snapshot_trust()?;
            let hook = self
                .selection
                .profile
                .policy_hook
                .as_ref()
                .expect("active hook");
            let path = resolve_policy_hook_path(self.paths.vault_root(), hook);
            let snapshot = PolicyHookSnapshot::capture(path)
                .map_err(|_| self.snapshot_failure("failed to read policy hook snapshot"))?;
            guard.policy_snapshot = Some(Arc::new(snapshot));
        }
        Ok(guard)
    }

    pub fn recheck_read_policy_snapshot(&self) -> Result<(), PermissionError> {
        if let Some(snapshot) = &self.policy_snapshot {
            self.check_snapshot_trust()?;
            if !snapshot.is_current().unwrap_or(false) {
                return Err(self.snapshot_failure(
                    "policy hook changed during task read; retry with current authority",
                ));
            }
        }
        Ok(())
    }

    fn check_snapshot_trust(&self) -> Result<(), PermissionError> {
        if !crate::paths::is_trusted_vault(self.paths.vault_root()) {
            return Err(self.snapshot_failure("policy hooks require a trusted vault"));
        }
        Ok(())
    }

    fn snapshot_failure(&self, reason: &str) -> PermissionError {
        PermissionError::PolicyHookFailed {
            profile: self.profile_name().to_string(),
            action: "read",
            resource: None,
            reason: reason.to_string(),
        }
    }

    fn apply_policy_hook(
        &self,
        action: &'static str,
        resource: Option<&str>,
    ) -> Result<(), PermissionError> {
        if !self.enable_policy_hooks {
            return Ok(());
        }

        let Some(policy_hook) = self.selection.profile.policy_hook.as_ref() else {
            return Ok(());
        };
        if !crate::paths::is_trusted_vault(self.paths.vault_root()) {
            return Err(PermissionError::PolicyHookFailed {
                profile: self.profile_name().to_string(),
                action,
                resource: resource.map(normalize_permission_path),
                reason: "policy hooks require a trusted vault".to_string(),
            });
        }

        let hook_path = resolve_policy_hook_path(self.paths.vault_root(), policy_hook);
        let fresh_source;
        let hook_source = if let Some(snapshot) = &self.policy_snapshot {
            snapshot.source.as_str()
        } else {
            fresh_source = read_policy_hook(&hook_path).map_err(|error| {
                PermissionError::PolicyHookFailed {
                    profile: self.profile_name().to_string(),
                    action,
                    resource: resource.map(normalize_permission_path),
                    reason: format!(
                        "failed to read policy hook {}: {error}",
                        hook_path.display()
                    ),
                }
            })?;
            fresh_source.as_str()
        };

        let input = serde_json::json!({
            "principal": null,
            "action": action,
            "resource": resource.map(normalize_permission_path),
            "profile_decision": "allow",
            "profile": self.profile_name(),
        });
        let source = format!(
            "const __vulcanPolicyInput = {};\n\
{}\n\
const __vulcanPolicyHandler = globalThis.policy_hook ?? globalThis.main;\n\
if (typeof __vulcanPolicyHandler !== 'function') {{\n\
  throw new Error('policy hook must export `policy_hook(input)` or `main(input)`');\n\
}}\n\
__vulcanPolicyHandler(__vulcanPolicyInput);\n",
            input,
            strip_shebang_line(hook_source)
        );

        let profile = policy_hook_profile();
        let result = evaluate_dataview_js_with_options(
            &self.paths,
            &source,
            None,
            DataviewJsEvalOptions {
                timeout: Some(Duration::from_millis(100)),
                sandbox: Some(JsRuntimeSandbox::Strict),
                permission_profile: None,
                resolved_permissions: Some(ResolvedPermissionProfile {
                    name: format!("{}:policy_hook", self.profile_name()),
                    grant: PermissionGrant::from_profile(&profile),
                    profile,
                }),
                deterministic_static: false,
                read_only: false,
                disable_policy_hooks: true,
                tool_registry: None,
                mutation_committer: None,
                granted_host_commands: Vec::new(),
                universe: None,
            },
        )
        .map_err(|error| PermissionError::PolicyHookFailed {
            profile: self.profile_name().to_string(),
            action,
            resource: resource.map(normalize_permission_path),
            reason: error.to_string(),
        })?;

        interpret_policy_hook_result(self.profile_name(), action, resource, result.value)
    }
}

impl PermissionGuard for ProfilePermissionGuard {
    fn profile_name(&self) -> &str {
        &self.selection.name
    }

    fn grant(&self) -> &PermissionGrant {
        &self.selection.grant
    }

    fn check_policy_decision(
        &self,
        action: &'static str,
        resource: Option<&str>,
    ) -> Result<(), PermissionError> {
        self.apply_policy_hook(action, resource)
    }

    fn has_policy_hook(&self) -> bool {
        self.enable_policy_hooks && self.selection.profile.policy_hook.is_some()
    }

    /// Tags parsed from the file on disk, not the index, so a stale or
    /// missing cache cannot lift a tag deny. A path with no file yet (a note
    /// being created) has no tags; a file that exists but cannot be read is
    /// `None`.
    fn path_tags(&self, path: &str) -> Option<Vec<String>> {
        let normalized = normalize_permission_path(path);
        if !std::path::Path::new(&normalized)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            return Some(Vec::new());
        }
        let source = match crate::paths::secure_read_to_string(
            self.paths.vault_root(),
            Path::new(&normalized),
        ) {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Some(Vec::new());
            }
            Err(_) => return None,
        };
        let config = crate::config::load_vault_config(&self.paths).config;
        Some(
            crate::parser::parse_document(&source, &config)
                .tags
                .into_iter()
                .map(|tag| tag.tag_text)
                .collect(),
        )
    }
}

impl PermissionGrant {
    #[must_use]
    pub fn from_profile(profile: &PermissionProfile) -> Self {
        Self {
            read: PathPermission::from_config(&profile.read),
            write: PathPermission::from_config(&profile.write),
            refactor: PathPermission::from_config(&profile.refactor),
            git: matches!(profile.git, PermissionMode::Allow),
            network: profile.network.is_allowed(),
            network_domains: profile.network.domain_allowlist().to_vec(),
            index: matches!(profile.index, PermissionMode::Allow),
            destructive: matches!(profile.destructive, PermissionMode::Allow),
            config_read: !matches!(profile.config, ConfigPermissionMode::None),
            config_write: matches!(profile.config, ConfigPermissionMode::Write),
            execute: matches!(profile.execute, PermissionMode::Allow),
            shell: matches!(profile.shell, PermissionMode::Allow),
            browser_cookies: matches!(profile.browser_cookies, PermissionMode::Allow),
            limits: ResourceLimits {
                cpu_limit_ms: permission_limit_value(&profile.cpu_limit_ms),
                memory_limit_mb: permission_limit_value(&profile.memory_limit_mb),
                stack_limit_kb: permission_limit_value(&profile.stack_limit_kb),
            },
            sources_read: SourceScope::from_config(&profile.sources.read),
            sources_write: SourceScope::from_config(&profile.sources.write),
            hub: Some(HubGrant::from_config(&profile.hub)),
        }
    }

    #[must_use]
    pub fn is_subset_of(&self, active: &Self) -> bool {
        self.read.is_subset_of(&active.read)
            && self.write.is_subset_of(&active.write)
            && self.refactor.is_subset_of(&active.refactor)
            && capability_is_subset(self.git, active.git)
            && network_is_subset(
                self.network,
                &self.network_domains,
                active.network,
                &active.network_domains,
            )
            && capability_is_subset(self.index, active.index)
            && capability_is_subset(self.destructive, active.destructive)
            && capability_is_subset(self.config_read, active.config_read)
            && capability_is_subset(self.config_write, active.config_write)
            && capability_is_subset(self.execute, active.execute)
            && capability_is_subset(self.shell, active.shell)
            // Running host programs already reaches a browser's cookie store,
            // so `execute` covers `browser_cookies`: approvals recorded before
            // the capability existed stay valid under profiles that add it
            // (`docs/design/browser-cookies-grants.md`).
            && capability_is_subset(
                self.browser_cookies,
                active.browser_cookies || active.execute,
            )
            && limit_is_subset(self.limits.cpu_limit_ms, active.limits.cpu_limit_ms)
            && limit_is_subset(self.limits.memory_limit_mb, active.limits.memory_limit_mb)
            && limit_is_subset(self.limits.stack_limit_kb, active.limits.stack_limit_kb)
            && self.sources_read.is_subset_of(&active.sources_read)
            && self.sources_write.is_subset_of(&active.sources_write)
            && hub_is_subset(self.hub.as_ref(), active.hub.as_ref())
    }
}

impl PathPermission {
    #[must_use]
    pub fn from_config(config: &PathPermissionConfig) -> Self {
        match config {
            PathPermissionConfig::Keyword(PathPermissionKeyword::All) => Self {
                allow: vec![ResourceSpecifier::All],
                deny: Vec::new(),
            },
            PathPermissionConfig::Keyword(PathPermissionKeyword::None) => Self::default(),
            PathPermissionConfig::Rules(PathPermissionRules { allow, deny }) => Self {
                allow: allow
                    .iter()
                    .map(|entry| parse_resource_specifier(entry))
                    .collect(),
                deny: deny
                    .iter()
                    .map(|entry| parse_resource_specifier(entry))
                    .collect(),
            },
        }
    }

    #[must_use]
    pub fn is_unrestricted(&self) -> bool {
        self.allow == [ResourceSpecifier::All] && self.deny.is_empty()
    }

    /// Whether an allow or deny rule selects notes by tag.
    #[must_use]
    pub fn mentions_tags(&self) -> bool {
        self.allow
            .iter()
            .chain(&self.deny)
            .any(|specifier| matches!(specifier, ResourceSpecifier::Tag(_)))
    }

    #[must_use]
    pub fn is_allowed(&self, path: &str) -> bool {
        self.is_allowed_with_tags(path, &[])
    }

    #[must_use]
    pub fn is_allowed_with_tags(&self, path: &str, tags: &[String]) -> bool {
        if self.is_unrestricted() {
            return true;
        }
        let normalized = normalize_permission_path(path);
        let allowed = self
            .allow
            .iter()
            .any(|specifier| specifier_matches_path(specifier, &normalized, tags));
        allowed
            && !self
                .deny
                .iter()
                .any(|specifier| specifier_matches_path(specifier, &normalized, tags))
    }

    /// Return whether this permission proves access to every path represented
    /// by `pattern` without consulting the current filesystem.
    ///
    /// This is deliberately stricter than checking the records that happen to
    /// exist. Callers use it for constraints whose correctness depends on the
    /// absence of hidden or not-yet-created records. Tag selectors cannot prove
    /// path-namespace coverage, and any overlapping deny must make the proof
    /// fail.
    #[must_use]
    pub fn covers_path_namespace(&self, pattern: &str) -> bool {
        let requested = ResourceSpecifier::Folder(normalize_permission_path(pattern));
        self.allow
            .iter()
            .any(|allowed| resource_specifier_covers(allowed, &requested))
            && !self
                .deny
                .iter()
                .any(|denied| namespace_deny_may_overlap(denied, pattern))
    }

    /// Whether a `folder:` or `note:` deny entry matches `path`. Tag denies
    /// are not consulted.
    #[must_use]
    pub fn path_deny_matches(&self, path: &str) -> bool {
        let normalized = normalize_permission_path(path);
        self.deny
            .iter()
            .filter(|denied| !matches!(denied, ResourceSpecifier::Tag(_)))
            .any(|denied| specifier_matches_path(denied, &normalized, &[]))
    }

    /// Whether a `folder:` or `note:` deny entry may reach anything under
    /// `namespace` (a glob such as `_types/**`). Tag denies are not consulted.
    #[must_use]
    pub fn path_deny_may_overlap(&self, namespace: &str) -> bool {
        self.deny
            .iter()
            .filter(|denied| !matches!(denied, ResourceSpecifier::Tag(_)))
            .any(|denied| namespace_deny_may_overlap(denied, namespace))
    }

    #[must_use]
    pub fn is_subset_of(&self, active: &Self) -> bool {
        if self.allow.is_empty() {
            return true;
        }
        if active.is_unrestricted() {
            return true;
        }
        if self.is_unrestricted() {
            return false;
        }

        self.allow.iter().all(|requested| {
            let covered = active
                .allow
                .iter()
                .any(|allowed| resource_specifier_covers(allowed, requested));
            if !covered {
                return false;
            }

            let active_overlap = active
                .deny
                .iter()
                .filter(|deny| resource_specifiers_overlap(requested, deny))
                .collect::<Vec<_>>();
            active_overlap.into_iter().all(|active_deny| {
                self.deny
                    .iter()
                    .any(|requested_deny| resource_specifier_covers(requested_deny, active_deny))
            })
        })
    }
}

impl PermissionFilter {
    #[must_use]
    pub fn new(path_permission: PathPermission) -> Self {
        Self {
            path_permission,
            implicit_control_reads: false,
            readable_notes: None,
        }
    }

    /// Pins the Markdown notes this filter admits to `notes`, such as the
    /// result of [`crate::properties::load_readable_note_paths`]. A plain
    /// path check cannot see tags, so without this a `tag:` allow rejects
    /// every note and a `tag:` deny admits all of them; with it, every
    /// Markdown path is judged by membership, so tag rules hold for links,
    /// embeds, and backlinks as they do for listings. Other files are
    /// judged by their path as before.
    #[must_use]
    pub fn with_readable_notes(mut self, notes: std::collections::BTreeSet<String>) -> Self {
        self.readable_notes = Some(Arc::new(notes));
        self
    }

    /// [`Self::with_readable_notes`] with a set the caller keeps, so a
    /// cached set is shared instead of copied.
    #[must_use]
    pub fn with_readable_note_set(
        mut self,
        notes: Arc<std::collections::BTreeSet<String>>,
    ) -> Self {
        self.readable_notes = Some(notes);
        self
    }

    /// Whether Markdown paths are judged by a resolved note set.
    #[must_use]
    pub fn has_readable_notes(&self) -> bool {
        self.readable_notes.is_some()
    }

    /// Admits the mdbase control files whatever the read rules say; see
    /// [`PermissionGuard::control_filter`].
    #[must_use]
    pub fn with_implicit_control_reads(mut self) -> Self {
        self.implicit_control_reads = true;
        self
    }

    /// Whether mdbase control reads are admitted regardless of path rules.
    #[must_use]
    pub fn implicit_control_reads(&self) -> bool {
        self.implicit_control_reads
    }

    #[must_use]
    pub fn is_allowed(&self, path: &str) -> bool {
        if let Some(notes) = &self.readable_notes {
            let normalized = normalize_permission_path(path);
            if Path::new(&normalized)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            {
                return notes.contains(&normalized);
            }
        }
        self.path_permission.is_allowed(path)
            || (matches!(path, "mdbase.yaml" | crate::mdbase::MDBASE_LOCK_FILE_NAME)
                && self.admits_control_path(path))
    }

    /// Whether the mdbase control file at `path` may be read. Implicit
    /// control reads fill gaps in the allow rules, but an explicit `folder:`
    /// or `note:` deny still wins; tag denies do not apply to controls.
    #[must_use]
    pub fn admits_control_path(&self, path: &str) -> bool {
        self.path_permission.is_allowed(path)
            || (self.implicit_control_reads && !self.path_permission.path_deny_matches(path))
    }

    /// Whether every control file under `folder` may be read; see
    /// [`Self::admits_control_path`].
    #[must_use]
    pub fn admits_control_folder(&self, folder: &str) -> bool {
        let namespace = format!("{folder}/**");
        self.path_permission.covers_path_namespace(&namespace)
            || (self.implicit_control_reads
                && !self.path_permission.path_deny_may_overlap(&namespace))
    }

    #[must_use]
    pub fn path_permission(&self) -> &PathPermission {
        &self.path_permission
    }

    #[must_use]
    pub fn document_scope_sql(&self, cte_name: &str) -> PermissionSql {
        self.scope_sql(cte_name, "documents", "documents.id", "documents.id")
    }

    /// [`Self::document_scope_sql`] over the narrow `note_query` table, whose
    /// clause restricts `id_column` (such as `note_query.document_id`); wide
    /// `documents` rows are never read.
    #[must_use]
    pub fn note_query_scope_sql(&self, cte_name: &str, id_column: &str) -> PermissionSql {
        self.scope_sql(cte_name, "note_query", "note_query.document_id", id_column)
    }

    /// The scope as a condition on the current `note_query` row (no CTE),
    /// so a query reading `note_query` alone can use a covering index.
    #[must_use]
    pub fn note_query_scope_condition(&self) -> PermissionSql {
        if self.path_permission.is_unrestricted() {
            return PermissionSql::default();
        }
        if self.path_permission.allow.is_empty() {
            return PermissionSql {
                cte: String::new(),
                clause: " AND 1 = 0".to_string(),
                params: Vec::new(),
            };
        }
        let mut params = Vec::new();
        let allow_sql = specifier_group_sql(
            &self.path_permission.allow,
            "note_query",
            "note_query.document_id",
            &mut params,
        );
        let deny_sql = specifier_group_sql(
            &self.path_permission.deny,
            "note_query",
            "note_query.document_id",
            &mut params,
        );
        let mut clause = format!(" AND note_query.extension = 'md' AND ({allow_sql})");
        if !deny_sql.is_empty() {
            clause.push_str(" AND NOT (");
            clause.push_str(&deny_sql);
            clause.push(')');
        }
        PermissionSql {
            cte: String::new(),
            clause,
            params,
        }
    }

    /// The scope as a CTE of permitted ids selected from `table` (with
    /// `path`, `extension`, and the document id `table_id`), and a clause
    /// restricting `id_column` to them.
    fn scope_sql(
        &self,
        cte_name: &str,
        table: &str,
        table_id: &str,
        id_column: &str,
    ) -> PermissionSql {
        if self.path_permission.is_unrestricted() {
            return PermissionSql::default();
        }
        if self.path_permission.allow.is_empty() {
            return PermissionSql {
                cte: String::new(),
                clause: " AND 1 = 0".to_string(),
                params: Vec::new(),
            };
        }

        let mut params = Vec::new();
        let allow_sql =
            specifier_group_sql(&self.path_permission.allow, table, table_id, &mut params);
        let deny_sql =
            specifier_group_sql(&self.path_permission.deny, table, table_id, &mut params);

        let mut cte = format!(
            "WITH {cte_name} AS (SELECT {table_id} AS id FROM {table} WHERE {table}.extension = 'md' AND ({allow_sql})"
        );
        if !deny_sql.is_empty() {
            cte.push_str(" AND NOT (");
            cte.push_str(&deny_sql);
            cte.push(')');
        }
        cte.push_str(") ");

        PermissionSql {
            cte,
            clause: format!(" AND {id_column} IN (SELECT id FROM {cte_name})"),
            params,
        }
    }
}

#[must_use]
pub fn combine_cte_fragments<I>(fragments: I) -> String
where
    I: IntoIterator<Item = String>,
{
    let parts = fragments
        .into_iter()
        .filter_map(|fragment| {
            let trimmed = fragment.trim();
            (!trimmed.is_empty())
                .then(|| trimmed.trim_start_matches("WITH ").trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .collect::<Vec<_>>();
    if parts.is_empty() {
        String::new()
    } else {
        format!("WITH {} ", parts.join(", "))
    }
}

pub fn resolve_permission_profile(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
) -> Result<ResolvedPermissionProfile, PermissionError> {
    resolve_from_loaded(&load_permission_profiles(paths), requested_profile)
}

/// Resolves a profile that this device chose as its own limit for the vault:
/// a registration's profile, an MCP remote's ceiling, or a scheduled job's
/// ceiling. The definition comes from the built-ins and the device-local
/// `config.local.toml` only, since anyone who can push to the vault can edit
/// its synced `config.toml`. Workflows that later resolve the same name with
/// the full configuration stay safe because this also refuses a synced
/// definition wider than the device's (or with a different policy hook). An
/// unreadable local file fails closed, because it may be what narrows the
/// profile.
pub fn resolve_device_permission_profile(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
) -> Result<ResolvedPermissionProfile, PermissionError> {
    let requested = requested_profile.unwrap_or("unrestricted");
    let unavailable = |reason: String| PermissionError::DeviceProfileUnavailable {
        requested: requested.to_string(),
        reason,
    };
    let device = crate::config::load_device_permission_profiles(paths);
    if !device.diagnostics.is_empty() {
        return Err(unavailable(
            device
                .diagnostics
                .iter()
                .map(|diagnostic| format!("{}: {}", diagnostic.path.display(), diagnostic.message))
                .collect::<Vec<_>>()
                .join("; "),
        ));
    }
    let shared = load_permission_profiles(paths);
    let resolved = match resolve_from_loaded(&device, Some(requested)) {
        Ok(resolved) => resolved,
        Err(PermissionError::UnknownProfile { .. }) if shared.profiles.contains_key(requested) => {
            return Err(unavailable(format!(
                "it is defined only in the vault's synced configuration; define it in {}, which is not synced, or review the synced definition and accept it with `vulcan config permissions profile pin {requested}`",
                paths.local_config_file().display()
            )));
        }
        Err(error) => return Err(error),
    };
    if let Ok(effective) = resolve_from_loaded(&shared, Some(requested)) {
        if !effective.grant.is_subset_of(&resolved.grant)
            || effective.profile.policy_hook != resolved.profile.policy_hook
        {
            return Err(unavailable(format!(
                "the vault's synced configuration redefines it beyond this device's definition; remove `[permissions.profiles.{requested}]` from {}, or review it and accept it with `vulcan config permissions profile pin {requested}`",
                paths.config_file().display()
            )));
        }
    }
    Ok(resolved)
}

/// Resolves a profile a caller selected on this device, such as
/// `--permissions <name>`, with the full configuration, after refusing one
/// that only the synced configuration defines or that it widens (see
/// [`resolve_device_permission_profile`]). A synced edit can narrow the
/// selected profile, never widen it. Without a selection the default
/// `unrestricted` resolves as usual, since nothing can widen it.
pub fn resolve_selected_permission_profile(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
) -> Result<ResolvedPermissionProfile, PermissionError> {
    if requested_profile.is_some() {
        match resolve_device_permission_profile(paths, requested_profile) {
            Ok(_) | Err(PermissionError::UnknownProfile { .. }) => {}
            Err(error) => return Err(error),
        }
    }
    resolve_permission_profile(paths, requested_profile)
}

/// Resolves a profile from in-memory shared and local configuration instead
/// of the files, such as the shared configuration at a signed commit.
pub fn resolve_permission_profile_with_overrides(
    paths: &VaultPaths,
    shared: Option<&toml::Value>,
    local: Option<&toml::Value>,
    requested_profile: Option<&str>,
) -> Result<ResolvedPermissionProfile, PermissionError> {
    resolve_from_loaded(
        &crate::config::load_permission_profiles_with_overrides(paths, shared, local),
        requested_profile,
    )
}

fn resolve_from_loaded(
    loaded: &crate::config::PermissionProfilesLoadResult,
    requested_profile: Option<&str>,
) -> Result<ResolvedPermissionProfile, PermissionError> {
    let requested_name = requested_profile.unwrap_or("unrestricted");
    let Some(profile) = loaded.profiles.get(requested_name) else {
        return Err(PermissionError::UnknownProfile {
            requested: requested_name.to_string(),
            available: loaded.profiles.keys().cloned().collect(),
            diagnostics: loaded
                .diagnostics
                .iter()
                .map(|diagnostic| format!("{}: {}", diagnostic.path.display(), diagnostic.message))
                .collect(),
        });
    };

    Ok(ResolvedPermissionProfile {
        name: requested_name.to_string(),
        profile: profile.clone(),
        grant: PermissionGrant::from_profile(profile),
    })
}

fn parse_resource_specifier(value: &str) -> ResourceSpecifier {
    let normalized = normalize_permission_path(value);
    if normalized == "*" || normalized == "**" {
        return ResourceSpecifier::All;
    }
    if let Some(folder) = normalized.strip_prefix("folder:") {
        let folder = normalize_permission_path(folder);
        if folder == "*" || folder == "**" {
            return ResourceSpecifier::All;
        }
        return ResourceSpecifier::Folder(folder);
    }
    if let Some(tag) = normalized.strip_prefix("tag:") {
        return ResourceSpecifier::Tag(tag.trim_start_matches('#').to_string());
    }
    if let Some(tag) = normalized.strip_prefix('#') {
        return ResourceSpecifier::Tag(tag.to_string());
    }
    if let Some(note) = normalized.strip_prefix("note:") {
        return ResourceSpecifier::Note(normalize_permission_path(note));
    }
    if normalized.contains('*') || normalized.contains('?') {
        return ResourceSpecifier::Folder(normalized);
    }
    ResourceSpecifier::Note(normalized)
}

fn permission_limit_value(limit: &PermissionLimit) -> Option<usize> {
    match limit {
        PermissionLimit::Value(value) => Some(*value),
        PermissionLimit::Keyword(PermissionLimitKeyword::Unlimited) => None,
    }
}

fn capability_is_subset(requested: bool, active: bool) -> bool {
    !requested || active
}

fn limit_is_subset(requested: Option<usize>, active: Option<usize>) -> bool {
    match (requested, active) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(requested), Some(active)) => requested <= active,
    }
}

fn network_is_subset(
    requested_allow: bool,
    requested_domains: &[String],
    active_allow: bool,
    active_domains: &[String],
) -> bool {
    if !requested_allow {
        return true;
    }
    if !active_allow {
        return false;
    }
    if active_domains.is_empty() {
        return true;
    }
    if requested_domains.is_empty() {
        return false;
    }
    requested_domains.iter().all(|requested| {
        active_domains
            .iter()
            .any(|active| network_target_matches(active, requested))
    })
}

fn specifier_matches_path(specifier: &ResourceSpecifier, path: &str, tags: &[String]) -> bool {
    match specifier {
        ResourceSpecifier::All => true,
        ResourceSpecifier::Folder(pattern) => glob_matches(pattern, path),
        ResourceSpecifier::Tag(tag) => tags.iter().any(|candidate| tag_matches(tag, candidate)),
        ResourceSpecifier::Note(note) => normalize_permission_path(note) == path,
    }
}

fn resource_specifier_covers(active: &ResourceSpecifier, requested: &ResourceSpecifier) -> bool {
    match (active, requested) {
        (ResourceSpecifier::All, _) => true,
        (ResourceSpecifier::Tag(active), ResourceSpecifier::Tag(requested)) => {
            tag_matches(active, requested)
        }
        (ResourceSpecifier::Note(active), ResourceSpecifier::Note(requested)) => {
            normalize_permission_path(active) == normalize_permission_path(requested)
        }
        (ResourceSpecifier::Folder(active), ResourceSpecifier::Note(requested)) => {
            glob_matches(active, requested)
        }
        (ResourceSpecifier::Folder(active), ResourceSpecifier::Folder(requested)) => {
            active == requested || glob_pattern_covers_pattern(active, requested)
        }
        _ => false,
    }
}

fn resource_specifiers_overlap(left: &ResourceSpecifier, right: &ResourceSpecifier) -> bool {
    resource_specifier_covers(left, right)
        || resource_specifier_covers(right, left)
        || match (left, right) {
            (ResourceSpecifier::Folder(left), ResourceSpecifier::Note(right))
            | (ResourceSpecifier::Note(right), ResourceSpecifier::Folder(left)) => {
                glob_matches(left, right)
            }
            (ResourceSpecifier::Tag(left), ResourceSpecifier::Tag(right)) => {
                tag_matches(left, right) || tag_matches(right, left)
            }
            _ => false,
        }
}

fn namespace_deny_may_overlap(denied: &ResourceSpecifier, namespace: &str) -> bool {
    match denied {
        ResourceSpecifier::All | ResourceSpecifier::Tag(_) => true,
        ResourceSpecifier::Note(path) => glob_matches(namespace, path),
        ResourceSpecifier::Folder(pattern) => {
            let denied_prefix = glob_static_prefix(pattern);
            let namespace_prefix = glob_static_prefix(namespace);
            denied_prefix.is_empty()
                || namespace_prefix.is_empty()
                || denied_prefix.starts_with(&namespace_prefix)
                || namespace_prefix.starts_with(&denied_prefix)
        }
    }
}

fn specifier_group_sql(
    specifiers: &[ResourceSpecifier],
    document_alias: &str,
    document_id: &str,
    params: &mut Vec<String>,
) -> String {
    specifiers
        .iter()
        .map(|specifier| specifier_sql(specifier, document_alias, document_id, params))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn specifier_sql(
    specifier: &ResourceSpecifier,
    document_alias: &str,
    document_id: &str,
    params: &mut Vec<String>,
) -> String {
    match specifier {
        ResourceSpecifier::All => "1 = 1".to_string(),
        ResourceSpecifier::Folder(pattern) => {
            params.push(sqlite_glob_pattern(pattern));
            format!("{document_alias}.path GLOB ?")
        }
        ResourceSpecifier::Note(note) => {
            params.push(normalize_permission_path(note));
            format!("{document_alias}.path = ?")
        }
        ResourceSpecifier::Tag(tag) => {
            params.push(tag.trim_start_matches('#').to_string());
            params.push(format!("{}/{}", tag.trim_start_matches('#'), "*"));
            format!(
                "EXISTS (SELECT 1 FROM tags WHERE tags.document_id = {document_id} AND (tags.tag_text = ? OR tags.tag_text GLOB ?))"
            )
        }
    }
}

fn sqlite_glob_pattern(pattern: &str) -> String {
    normalize_permission_path(pattern).replace("**", "*")
}

fn normalize_permission_path(path: &str) -> String {
    path.replace('\\', "/")
}

/// Whether `path` matches `pattern`, where `*` (and `**`, which is the
/// same) matches any run of characters including `/` and `?` matches one.
/// Literal and `prefix*` patterns, the common grant shapes, are decided
/// without backtracking; nothing is allocated unless a backslash needs
/// normalizing.
fn glob_matches(pattern: &str, path: &str) -> bool {
    fn normalize(value: &str) -> std::borrow::Cow<'_, str> {
        if value.contains('\\') {
            std::borrow::Cow::Owned(normalize_permission_path(value))
        } else {
            std::borrow::Cow::Borrowed(value)
        }
    }
    let (pattern, path) = (normalize(pattern), normalize(path));
    let (pattern, path) = (pattern.as_bytes(), path.as_bytes());
    match pattern.iter().position(|byte| matches!(byte, b'*' | b'?')) {
        None => pattern == path,
        Some(wildcard) if pattern[wildcard..].iter().all(|byte| *byte == b'*') => {
            path.starts_with(&pattern[..wildcard])
        }
        Some(_) => glob_matches_bytes(pattern, path),
    }
}

fn glob_pattern_covers_pattern(active: &str, requested: &str) -> bool {
    if active == requested {
        return true;
    }
    if matches!(active, "*" | "**") {
        return true;
    }

    let active_prefix = glob_static_prefix(active);
    let requested_prefix = glob_static_prefix(requested);
    !active_prefix.is_empty()
        && requested_prefix.starts_with(&active_prefix)
        && active.ends_with('*')
}

fn glob_matches_bytes(pattern: &[u8], path: &[u8]) -> bool {
    if pattern.is_empty() {
        return path.is_empty();
    }

    match pattern[0] {
        b'*' => {
            // A run of stars matches like one.
            let rest = pattern
                .iter()
                .position(|byte| *byte != b'*')
                .map_or(&[][..], |at| &pattern[at..]);
            if rest.is_empty() {
                return true;
            }
            for index in 0..=path.len() {
                if glob_matches_bytes(rest, &path[index..]) {
                    return true;
                }
            }
            false
        }
        b'?' => !path.is_empty() && glob_matches_bytes(&pattern[1..], &path[1..]),
        byte => {
            path.first().is_some_and(|candidate| *candidate == byte)
                && glob_matches_bytes(&pattern[1..], &path[1..])
        }
    }
}

fn glob_static_prefix(pattern: &str) -> String {
    pattern
        .split(['*', '?'])
        .next()
        .unwrap_or_default()
        .to_string()
}

fn tag_matches(expected: &str, candidate: &str) -> bool {
    let expected = expected.trim_start_matches('#');
    let candidate = candidate.trim_start_matches('#');
    candidate == expected || candidate.starts_with(&format!("{expected}/"))
}

/// A policy hook's source; under a trusted run, the signed snapshot's bytes
/// (see [`crate::pinned_files`]).
fn read_policy_hook(path: &Path) -> Result<String, std::io::Error> {
    crate::pinned_files::read_script(path, || fs::read_to_string(path))
}

fn resolve_policy_hook_path(vault_root: &Path, hook_path: &Path) -> PathBuf {
    if hook_path.is_absolute() {
        hook_path.to_path_buf()
    } else {
        vault_root.join(hook_path)
    }
}

fn strip_shebang_line(source: &str) -> &str {
    if let Some(stripped) = source.strip_prefix("#!") {
        stripped
            .split_once('\n')
            .map_or("", |(_, remainder)| remainder)
    } else {
        source
    }
}

fn policy_hook_profile() -> PermissionProfile {
    PermissionProfile {
        read: PathPermissionConfig::Keyword(PathPermissionKeyword::All),
        write: PathPermissionConfig::Keyword(PathPermissionKeyword::None),
        refactor: PathPermissionConfig::Keyword(PathPermissionKeyword::None),
        git: PermissionMode::Deny,
        network: crate::config::NetworkPermissionConfig::Mode(PermissionMode::Deny),
        index: PermissionMode::Deny,
        destructive: PermissionMode::Deny,
        config: ConfigPermissionMode::None,
        execute: PermissionMode::Allow,
        shell: PermissionMode::Deny,
        browser_cookies: PermissionMode::Deny,
        cpu_limit_ms: PermissionLimit::Value(100),
        memory_limit_mb: PermissionLimit::Value(32),
        stack_limit_kb: PermissionLimit::Value(128),
        policy_hook: None,
        sources: crate::config::SourcePermissionConfig::default(),
        publication: None,
        hub: crate::config::HubPermissionConfig::default(),
        admin_tools: false,
        agent: false,
    }
}

fn interpret_policy_hook_result(
    profile: &str,
    action: &'static str,
    resource: Option<&str>,
    value: Option<serde_json::Value>,
) -> Result<(), PermissionError> {
    let resource = resource.map(normalize_permission_path);
    match value {
        Some(serde_json::Value::String(decision)) if decision == "pass" => Ok(()),
        Some(serde_json::Value::String(decision)) if decision == "deny" => {
            Err(PermissionError::PolicyHookDenied {
                profile: profile.to_string(),
                action,
                resource,
                reason: "denied by policy hook".to_string(),
            })
        }
        Some(serde_json::Value::Object(object)) => {
            let decision = object
                .get("decision")
                .or_else(|| object.get("status"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let reason = object
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("denied by policy hook")
                .to_string();
            match decision {
                "pass" => Ok(()),
                "deny" => Err(PermissionError::PolicyHookDenied {
                    profile: profile.to_string(),
                    action,
                    resource,
                    reason,
                }),
                _ => Err(PermissionError::PolicyHookFailed {
                    profile: profile.to_string(),
                    action,
                    resource,
                    reason: "policy hook must return `pass` or `deny`".to_string(),
                }),
            }
        }
        _ => Err(PermissionError::PolicyHookFailed {
            profile: profile.to_string(),
            action,
            resource,
            reason: "policy hook must return `pass` or `deny`".to_string(),
        }),
    }
}

fn network_target_matches(domain: &str, target: &str) -> bool {
    let normalized_domain = domain.trim().trim_start_matches('.');
    if normalized_domain.is_empty() {
        return false;
    }
    let host = extract_network_host(target)
        .unwrap_or(target)
        .trim()
        .trim_matches('/');
    host == normalized_domain || host.ends_with(&format!(".{normalized_domain}"))
}

fn extract_network_host(target: &str) -> Option<&str> {
    let without_scheme = target.split_once("://").map_or(target, |(_, rest)| rest);
    let host_port = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme);
    let host = host_port
        .split_once('@')
        .map_or(host_port, |(_, rest)| rest)
        .split(':')
        .next()
        .unwrap_or(host_port)
        .trim();
    (!host.is_empty()).then_some(host)
}

#[cfg(test)]
mod tests {

    /// A profile that may write reads the mdbase controls it must validate
    /// against, even outside its read rules; a read-only profile does not,
    /// and the widening covers nothing but the control files.
    #[test]
    fn writing_profiles_read_mdbase_controls_implicitly() {
        use super::PermissionGuard as _;
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        std::fs::write(
            root.join(".vulcan/config.toml"),
            concat!(
                "[permissions.profiles.writer-scoped]\n",
                "read = { allow = [\"folder:Worlds/**\"] }\n",
                "write = { allow = [\"folder:Worlds/**\"] }\n",
                "[permissions.profiles.reader-scoped]\n",
                "read = { allow = [\"folder:Worlds/**\"] }\n",
                "write = \"none\"\n",
            ),
        )
        .unwrap();
        let paths = crate::VaultPaths::new(root);
        let guard = |name: &str| {
            super::ProfilePermissionGuard::new(
                &paths,
                super::resolve_permission_profile(&paths, Some(name)).unwrap(),
            )
        };

        let writer = guard("writer-scoped").control_filter();
        assert!(writer.implicit_control_reads());
        assert!(writer.is_allowed("mdbase.yaml"));
        assert!(writer.is_allowed(crate::mdbase::MDBASE_LOCK_FILE_NAME));
        assert!(writer.is_allowed("Worlds/a.md"));
        assert!(!writer.is_allowed("Private/a.md"));
        assert!(!writer.is_allowed("Private/mdbase.yaml"));
        assert!(!guard("writer-scoped")
            .read_filter()
            .is_allowed("mdbase.yaml"));

        let reader = guard("reader-scoped").control_filter();
        assert!(!reader.implicit_control_reads());
        assert!(!reader.is_allowed("mdbase.yaml"));
    }

    /// A tag deny applies to direct path reads, writes and refactors, not
    /// only to listings, whatever kind of allow grants the folder. The tags
    /// come from the file itself, so an unscanned or stale index cannot lift
    /// the deny.
    #[test]
    fn tag_denies_apply_to_direct_paths_under_a_folder_allow() {
        use super::PermissionGuard as _;
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        std::fs::create_dir_all(root.join("Worlds/Saga")).unwrap();
        std::fs::write(
            root.join(".vulcan/config.toml"),
            concat!(
                "[permissions.profiles.worlds]\n",
                "read = { allow = [\"folder:Worlds/**\"], deny = [\"tag:rating/explicit\"] }\n",
                "write = { allow = [\"folder:Worlds/**\"], deny = [\"tag:rating/explicit\"] }\n",
                "refactor = { allow = [\"folder:Worlds/**\"], deny = [\"tag:rating/explicit\"] }\n",
                "[permissions.profiles.tagged]\n",
                "read = { allow = [\"tag:public\"] }\n",
            ),
        )
        .unwrap();
        let note = |name: &str, contents: &str| std::fs::write(root.join(name), contents).unwrap();
        note(
            "Worlds/Saga/front.md",
            "---\ntags: [rating/explicit]\n---\nsecret\n",
        );
        note("Worlds/Saga/inline.md", "A scene #rating/explicit\n");
        note(
            "Worlds/Saga/nested.md",
            "---\ntags: [rating/explicit/gore]\n---\n",
        );
        note("Worlds/Saga/fine.md", "---\ntags: [rating/general]\n---\n");
        note("Worlds/Saga/public.md", "#public\n");
        let paths = crate::VaultPaths::new(root);
        let guard = |name: &str| {
            super::ProfilePermissionGuard::new(
                &paths,
                super::resolve_permission_profile(&paths, Some(name)).unwrap(),
            )
        };

        let worlds = guard("worlds");
        for denied in [
            "Worlds/Saga/front.md",
            "Worlds/Saga/inline.md",
            "Worlds/Saga/nested.md",
        ] {
            assert!(worlds.check_read_path(denied).is_err(), "read {denied}");
            assert!(worlds.check_write_path(denied).is_err(), "write {denied}");
            assert!(
                worlds.check_refactor_path(denied).is_err(),
                "refactor {denied}"
            );
        }
        assert!(worlds.check_read_path("Worlds/Saga/fine.md").is_ok());
        assert!(
            worlds.check_write_path("Worlds/Saga/new.md").is_ok(),
            "new notes have no tags"
        );
        assert!(worlds.check_read_path("Elsewhere.md").is_err());

        // A tag allow grants direct reads too.
        let tagged = guard("tagged");
        assert!(tagged.check_read_path("Worlds/Saga/public.md").is_ok());
        assert!(tagged.check_read_path("Worlds/Saga/fine.md").is_err());
    }

    #[test]
    fn glob_fast_paths_match_the_backtracking_matcher() {
        // The previous matcher: rewrite `**` to `*`, then backtrack.
        fn backtrack(pattern: &[u8], path: &[u8]) -> bool {
            match pattern.first() {
                None => path.is_empty(),
                Some(b'*') => (0..=path.len()).any(|at| backtrack(&pattern[1..], &path[at..])),
                Some(b'?') => !path.is_empty() && backtrack(&pattern[1..], &path[1..]),
                Some(byte) => path.first() == Some(byte) && backtrack(&pattern[1..], &path[1..]),
            }
        }
        fn oracle(pattern: &str, path: &str) -> bool {
            let pattern = pattern.replace('\\', "/").replace("**", "*");
            backtrack(pattern.as_bytes(), path.replace('\\', "/").as_bytes())
        }
        let patterns = [
            "",
            "*",
            "**",
            "***",
            "public/**",
            "public/*",
            "public",
            "public/",
            "pub*",
            "*.md",
            "**/*.md",
            "a?c",
            "a*c",
            "a**c",
            "dir\\**",
            "x/*/y",
            "?",
            "??*",
            "tasks/private/**",
            "_types/**",
        ];
        let paths = [
            "",
            "public",
            "public/",
            "public/a.md",
            "publicity.md",
            "abc",
            "ac",
            "a/b/c",
            "dir/x.md",
            "dir\\x.md",
            "x/a/y",
            "x//y",
            "tasks/private/secret.md",
            "tasks/public.md",
            "_types/task.md",
            "a.md",
            "z",
        ];
        for pattern in patterns {
            for path in paths {
                assert_eq!(
                    glob_matches(pattern, path),
                    oracle(pattern, path),
                    "{pattern:?} vs {path:?}"
                );
            }
        }
    }
    use super::{
        combine_cte_fragments, glob_matches, interpret_policy_hook_result, network_target_matches,
        parse_resource_specifier, PathPermission, PermissionError, PermissionFilter,
        PermissionGrant, ResourceLimits, ResourceSpecifier,
    };
    use crate::config::{
        ConfigPermissionMode, NetworkPermissionConfig, NetworkPermissionDetails,
        PathPermissionConfig, PathPermissionRules, PermissionLimit, PermissionMode,
        PermissionProfile,
    };
    use proptest::prelude::*;

    #[test]
    fn a_device_limit_comes_only_from_built_ins_and_local_config() {
        use super::resolve_device_permission_profile;
        use crate::paths::VaultPaths;
        let vault = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(vault.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        let unavailable = |name: &str| match resolve_device_permission_profile(&paths, Some(name)) {
            Err(PermissionError::DeviceProfileUnavailable { reason, .. }) => reason,
            other => panic!("expected an unavailable device profile, got {other:?}"),
        };

        // Built-ins resolve, and so does the default.
        assert_eq!(
            resolve_device_permission_profile(&paths, None)
                .unwrap()
                .name,
            "unrestricted"
        );
        assert!(resolve_device_permission_profile(&paths, Some("readonly")).is_ok());

        // A synced profile cannot be a device limit.
        std::fs::write(
            paths.config_file(),
            "[permissions.profiles.agent]\nread = \"all\"\nindex = \"allow\"\n",
        )
        .unwrap();
        assert!(unavailable("agent").contains("only in the vault's synced configuration"));
        assert!(matches!(
            resolve_device_permission_profile(&paths, Some("missing")),
            Err(PermissionError::UnknownProfile { .. })
        ));

        // Defined locally, it is one; a synced definition may narrow it.
        std::fs::write(
            paths.local_config_file(),
            "[permissions.profiles.agent]\nread = \"all\"\nwrite = \"all\"\nindex = \"allow\"\n",
        )
        .unwrap();
        let agent = resolve_device_permission_profile(&paths, Some("agent")).unwrap();
        assert!(agent.grant.index);

        // A synced definition that widens it, or a built-in, is refused, as
        // is one that changes its policy hook.
        std::fs::write(
            paths.config_file(),
            "[permissions.profiles.agent]\ngit = \"allow\"\n\n[permissions.profiles.readonly]\nindex = \"allow\"\n",
        )
        .unwrap();
        assert!(unavailable("agent").contains("beyond this device's definition"));
        assert!(unavailable("readonly").contains("beyond this device's definition"));
        std::fs::write(
            paths.config_file(),
            "[permissions.profiles.readonly]\npolicy_hook = \"/bin/true\"\n",
        )
        .unwrap();
        assert!(unavailable("readonly").contains("beyond this device's definition"));

        // An unreadable local file fails closed, even for a built-in.
        std::fs::write(paths.config_file(), "").unwrap();
        std::fs::write(paths.local_config_file(), "not = [toml").unwrap();
        assert!(unavailable("readonly").contains("failed to parse"));
    }

    fn path_segment_strategy() -> impl Strategy<Value = String> {
        proptest::string::string_regex("[A-Za-z0-9_-]{1,8}")
            .expect("path segment regex should be valid")
    }

    #[test]
    fn read_policy_snapshot_keeps_one_revision_and_detects_drift() {
        use super::{PermissionGuard, ProfilePermissionGuard};
        use std::fs;
        const CHILD_ROOT: &str = "VULCAN_POLICY_SNAPSHOT_TEST_ROOT";
        let Some(root) = std::env::var_os(CHILD_ROOT) else {
            // Isolate trust configuration without changing this test process's
            // environment while other tests may be reading it.
            let temp = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "permissions::tests::read_policy_snapshot_keeps_one_revision_and_detects_drift",
                    "--nocapture",
                ])
                .env(CHILD_ROOT, temp.path())
                .env("XDG_CONFIG_HOME", temp.path().join("xdg"))
                .env("XDG_STATE_HOME", temp.path().join("state"))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let root = std::path::PathBuf::from(root).join("vault");
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        fs::write(root.join(".vulcan/config.toml"), "[permissions.profiles.guarded]\nread = \"all\"\nwrite = \"none\"\npolicy_hook = \".vulcan/guard.js\"\n").unwrap();
        fs::write(root.join("Note.md"), "Note\n").unwrap();
        let hook = root.join(".vulcan/guard.js");
        let allow = "function policy_hook(input) { return 'pass'; }";
        fs::write(&hook, allow).unwrap();
        let trust = crate::paths::trusted_vaults_file().unwrap();
        fs::create_dir_all(trust.parent().unwrap()).unwrap();
        fs::write(
            &trust,
            serde_json::json!({"vaults": [root.canonicalize().unwrap()]}).to_string(),
        )
        .unwrap();
        let paths = crate::VaultPaths::new(&root);
        crate::scan_vault(&paths, crate::ScanMode::Full).unwrap();
        let selection = super::resolve_permission_profile(&paths, Some("guarded")).unwrap();
        let guard = ProfilePermissionGuard::new(&paths, selection.clone());
        let snapshot = guard.snapshot_read_policy().unwrap();
        assert!(snapshot.check_read_path("Note.md").is_ok());
        fs::write(&hook, "function policy_hook(input) { return 'deny'; }").unwrap();
        assert!(snapshot.check_read_path("Note.md").is_ok());
        assert!(guard.check_read_path("Note.md").is_err());
        assert!(snapshot.recheck_read_policy_snapshot().is_err());
        assert!(guard
            .snapshot_read_policy()
            .unwrap()
            .check_read_path("Note.md")
            .is_err());
        fs::write(&hook, allow).unwrap();
        assert!(snapshot.recheck_read_policy_snapshot().is_ok());
        fs::remove_file(&hook).unwrap();
        assert!(snapshot.check_read_path("Note.md").is_ok());
        assert!(snapshot.recheck_read_policy_snapshot().is_err());
        assert!(guard.snapshot_read_policy().is_err());
        let disabled = ProfilePermissionGuard::without_policy_hooks(&paths, selection);
        assert!(disabled
            .snapshot_read_policy()
            .unwrap()
            .check_read_path("Note.md")
            .is_ok());
        fs::write(&hook, allow).unwrap();
        fs::write(&trust, "{\"vaults\":[]}").unwrap();
        assert!(snapshot.check_read_path("Note.md").is_err());
        assert!(snapshot.recheck_read_policy_snapshot().is_err());
        assert!(guard.snapshot_read_policy().is_err());
    }

    #[test]
    fn policy_decision_distinguishes_explicit_denial_from_invalid_results() {
        for value in [
            serde_json::json!("deny"),
            serde_json::json!({"decision": "deny", "reason": "classified"}),
        ] {
            assert!(matches!(
                interpret_policy_hook_result("test", "read", Some("Note.md"), Some(value)),
                Err(PermissionError::PolicyHookDenied { .. })
            ));
        }
        for value in [
            None,
            Some(serde_json::json!(true)),
            Some(serde_json::json!("allow")),
            Some(serde_json::json!({"decision": "invalid"})),
        ] {
            assert!(matches!(
                interpret_policy_hook_result("test", "read", Some("Note.md"), value),
                Err(PermissionError::PolicyHookFailed { .. })
            ));
        }
        assert!(interpret_policy_hook_result(
            "test",
            "read",
            Some("Note.md"),
            Some(serde_json::json!("pass"))
        )
        .is_ok());
    }

    #[test]
    fn path_permission_deny_rules_override_allow_rules() {
        let permission =
            PathPermission::from_config(&PathPermissionConfig::Rules(PathPermissionRules {
                allow: vec!["Projects/**".to_string()],
                deny: vec!["Projects/Secret.md".to_string()],
            }));

        assert!(permission.is_allowed("Projects/Alpha.md"));
        assert!(permission.is_allowed("Projects/Nested/Beta.md"));
        assert!(!permission.is_allowed("Projects/Secret.md"));
        assert!(!permission.is_allowed("Archive/Alpha.md"));
    }

    #[test]
    fn namespace_coverage_is_policy_based_and_deny_aware() {
        let covered = PathPermission {
            allow: vec![ResourceSpecifier::Folder("tasks/**".to_string())],
            deny: Vec::new(),
        };
        assert!(covered.covers_path_namespace("tasks/published/**/*.md"));
        assert!(!covered.covers_path_namespace("projects/**/*.md"));

        let denied_subtree = PathPermission {
            allow: vec![ResourceSpecifier::Folder("tasks/**".to_string())],
            deny: vec![ResourceSpecifier::Folder("tasks/private/**".to_string())],
        };
        assert!(!denied_subtree.covers_path_namespace("tasks/**/*.md"));

        let tag_only = PathPermission {
            allow: vec![ResourceSpecifier::Tag("task".to_string())],
            deny: Vec::new(),
        };
        assert!(!tag_only.covers_path_namespace("tasks/**/*.md"));
    }

    #[test]
    fn permission_filter_generates_scoped_document_sql() {
        let filter = PermissionFilter::new(PathPermission::from_config(
            &PathPermissionConfig::Rules(PathPermissionRules {
                allow: vec!["Projects/**".to_string()],
                deny: vec!["Projects/Secret.md".to_string()],
            }),
        ));

        let sql = filter.document_scope_sql("_allowed_documents");
        assert!(sql.cte.starts_with("WITH _allowed_documents AS"));
        assert!(sql.clause.contains("_allowed_documents"));
        assert_eq!(
            sql.params,
            vec!["Projects/*".to_string(), "Projects/Secret.md".to_string()]
        );
    }

    #[test]
    fn combine_cte_fragments_merges_multiple_with_clauses() {
        let combined = combine_cte_fragments([
            "WITH a AS (SELECT 1) ".to_string(),
            String::new(),
            "WITH b AS (SELECT 2) ".to_string(),
        ]);
        assert_eq!(combined, "WITH a AS (SELECT 1), b AS (SELECT 2) ");
    }

    #[test]
    fn browser_cookies_is_a_separate_capability_only_unrestricted_has() {
        for (name, profile) in crate::config::builtin_permission_profiles() {
            let grant = PermissionGrant::from_profile(&profile);
            assert_eq!(grant.browser_cookies, name == "unrestricted", "{name}");
        }
        // Network access does not imply it.
        let grant = PermissionGrant::from_profile(&PermissionProfile::maintainer());
        assert!(grant.network && !grant.browser_cookies);
        // Grants recorded before the capability existed lack it.
        let mut value = serde_json::to_value(PermissionGrant::from_profile(
            &PermissionProfile::unrestricted(),
        ))
        .expect("serialize");
        value
            .as_object_mut()
            .expect("object")
            .remove("browser_cookies");
        let old: PermissionGrant = serde_json::from_value(value).expect("deserialize");
        assert!(!old.browser_cookies);
        // An approval that may run host programs covers it, so connections
        // approved under `unrestricted` before it existed stay valid.
        assert!(
            PermissionGrant::from_profile(&PermissionProfile::unrestricted()).is_subset_of(&old)
        );
    }

    #[test]
    fn only_execute_covers_browser_cookies() {
        let mut current = PermissionGrant::from_profile(&PermissionProfile::maintainer());
        current.browser_cookies = true;
        let mut approved = current.clone();
        approved.browser_cookies = false;

        approved.execute = false;
        current.execute = false;
        assert!(!current.is_subset_of(&approved), "nothing covers it");
        approved.shell = false;
        current.shell = false;
        approved.network = true;
        assert!(
            !current.is_subset_of(&approved),
            "network does not cover it"
        );

        approved.execute = true;
        assert!(current.is_subset_of(&approved), "execute covers it");

        // The reverse does not hold: browser_cookies covers nothing else.
        let mut requested = approved.clone();
        requested.execute = true;
        let mut cookies_only = approved.clone();
        cookies_only.execute = false;
        cookies_only.browser_cookies = true;
        assert!(!requested.is_subset_of(&cookies_only));
    }

    #[test]
    fn permission_grant_maps_profile_capabilities_and_limits() {
        let profile = PermissionProfile {
            read: PathPermissionConfig::Rules(PathPermissionRules {
                allow: vec!["Projects/**".to_string()],
                deny: vec![],
            }),
            write: PathPermissionConfig::Keyword(crate::PathPermissionKeyword::All),
            refactor: PathPermissionConfig::default(),
            git: PermissionMode::Allow,
            network: NetworkPermissionConfig::Details(NetworkPermissionDetails {
                allow: true,
                domains: vec!["example.com".to_string()],
            }),
            index: PermissionMode::Deny,
            destructive: PermissionMode::Deny,
            config: ConfigPermissionMode::Read,
            execute: PermissionMode::Allow,
            shell: PermissionMode::Deny,
            browser_cookies: PermissionMode::Allow,
            cpu_limit_ms: PermissionLimit::Value(2500),
            memory_limit_mb: PermissionLimit::Value(64),
            stack_limit_kb: PermissionLimit::Value(512),
            policy_hook: None,
            sources: crate::config::SourcePermissionConfig::default(),
            publication: None,
            hub: crate::config::HubPermissionConfig::default(),
            admin_tools: false,
            agent: false,
        };

        let grant = PermissionGrant::from_profile(&profile);
        assert!(!grant.read.is_unrestricted());
        assert!(grant.write.is_unrestricted());
        assert!(grant.git);
        assert!(grant.network);
        assert_eq!(grant.network_domains, vec!["example.com".to_string()]);
        assert!(!grant.index);
        assert!(grant.config_read);
        assert!(!grant.config_write);
        assert!(grant.execute);
        assert!(!grant.shell);
        assert!(grant.browser_cookies);
        assert_eq!(
            grant.limits,
            ResourceLimits {
                cpu_limit_ms: Some(2500),
                memory_limit_mb: Some(64),
                stack_limit_kb: Some(512),
            }
        );
    }

    #[test]
    fn resource_specifier_parser_supports_tags_and_notes() {
        assert_eq!(
            parse_resource_specifier("Projects/**"),
            ResourceSpecifier::Folder("Projects/**".to_string())
        );
        assert_eq!(
            parse_resource_specifier("folder:Projects/**"),
            ResourceSpecifier::Folder("Projects/**".to_string())
        );
        assert_eq!(
            parse_resource_specifier("tag:project"),
            ResourceSpecifier::Tag("project".to_string())
        );
        assert_eq!(
            parse_resource_specifier("#project"),
            ResourceSpecifier::Tag("project".to_string())
        );
        assert_eq!(
            parse_resource_specifier("Projects/Alpha.md"),
            ResourceSpecifier::Note("Projects/Alpha.md".to_string())
        );
        assert_eq!(
            parse_resource_specifier("note:Projects/Alpha.md"),
            ResourceSpecifier::Note("Projects/Alpha.md".to_string())
        );
    }

    #[test]
    fn glob_matching_uses_sqlite_style_wildcards() {
        assert!(glob_matches("Projects/*", "Projects/Nested/Alpha.md"));
        assert!(glob_matches("Projects/???.md", "Projects/abc.md"));
        assert!(!glob_matches("Projects/???.md", "Projects/abcd.md"));
    }

    #[test]
    fn network_domain_matching_accepts_hosts_and_urls() {
        assert!(network_target_matches(
            "example.com",
            "https://api.example.com/search"
        ));
        assert!(network_target_matches("example.com", "api.example.com"));
        assert!(!network_target_matches("example.com", "example.org"));
    }

    #[test]
    fn path_permissions_accept_narrower_note_scopes() {
        let active =
            PathPermission::from_config(&PathPermissionConfig::Rules(PathPermissionRules {
                allow: vec!["Projects/**".to_string()],
                deny: vec!["Projects/Secret.md".to_string()],
            }));
        let requested =
            PathPermission::from_config(&PathPermissionConfig::Rules(PathPermissionRules {
                allow: vec!["note:Projects/Alpha.md".to_string()],
                deny: vec![],
            }));

        assert!(requested.is_subset_of(&active));
    }

    #[test]
    fn path_permissions_reject_requested_scopes_that_reenable_denied_paths() {
        let active =
            PathPermission::from_config(&PathPermissionConfig::Rules(PathPermissionRules {
                allow: vec!["Projects/**".to_string()],
                deny: vec!["Projects/Secret.md".to_string()],
            }));
        let requested =
            PathPermission::from_config(&PathPermissionConfig::Rules(PathPermissionRules {
                allow: vec!["Projects/**".to_string()],
                deny: vec![],
            }));

        assert!(!requested.is_subset_of(&active));
    }

    #[test]
    fn destructive_permission_follows_builtin_profiles_and_bounds_grants() {
        let profiles = crate::config::builtin_permission_profiles();
        for (name, allowed) in [
            ("readonly", false),
            ("researcher", false),
            ("daily-wiki-agent", false),
            ("writer", true),
            ("maintainer", true),
            ("unrestricted", true),
        ] {
            let grant = PermissionGrant::from_profile(&profiles[name]);
            assert_eq!(grant.destructive, allowed, "{name}");
        }
        assert!(!PermissionGrant::from_profile(&PermissionProfile::default()).destructive);

        let writer = PermissionGrant::from_profile(&profiles["writer"]);
        let daily = PermissionGrant::from_profile(&profiles["daily-wiki-agent"]);
        assert!(!writer.is_subset_of(&PermissionGrant {
            destructive: false,
            ..writer.clone()
        }));
        assert!(PermissionGrant {
            destructive: false,
            ..writer.clone()
        }
        .is_subset_of(&writer));
        assert!(!daily.destructive);
    }

    #[test]
    fn stored_grants_without_destructive_keep_what_their_write_allowed() {
        let writer = PermissionGrant::from_profile(&PermissionProfile::writer());
        let mut stored = serde_json::to_value(&writer).unwrap();
        stored.as_object_mut().unwrap().remove("destructive");
        let restored: PermissionGrant = serde_json::from_value(stored).unwrap();
        assert!(restored.destructive);
        assert_eq!(restored, writer);

        let readonly = PermissionGrant::from_profile(&PermissionProfile::readonly());
        let mut stored = serde_json::to_value(&readonly).unwrap();
        stored.as_object_mut().unwrap().remove("destructive");
        let restored: PermissionGrant = serde_json::from_value(stored).unwrap();
        assert!(!restored.destructive);

        let explicit: PermissionGrant = serde_json::from_value(
            serde_json::to_value(PermissionGrant {
                destructive: false,
                ..writer
            })
            .unwrap(),
        )
        .unwrap();
        assert!(!explicit.destructive);
    }

    #[test]
    fn source_scopes_default_to_denied_and_compare_by_name() {
        use crate::config::{SourcePermissionConfig, SourceScopeConfig};
        let unrestricted = PermissionGrant::from_profile(&PermissionProfile::unrestricted());
        assert!(unrestricted.sources_read.allows("team"));
        for builtin in [
            PermissionProfile::readonly(),
            PermissionProfile::writer(),
            PermissionProfile::maintainer(),
        ] {
            let grant = PermissionGrant::from_profile(&builtin);
            assert!(!grant.sources_read.allows("team"));
            assert!(grant.is_subset_of(&unrestricted));
        }

        let named = PermissionGrant::from_profile(&PermissionProfile {
            sources: SourcePermissionConfig {
                read: SourceScopeConfig::Names(vec!["team".into(), "family".into()]),
                ..SourcePermissionConfig::default()
            },
            ..PermissionProfile::readonly()
        });
        assert!(named.sources_read.allows("team"));
        assert!(!named.sources_read.allows("work"));
        assert!(!named.sources_write.allows("team"));
        let narrower = PermissionGrant::from_profile(&PermissionProfile {
            sources: SourcePermissionConfig {
                read: SourceScopeConfig::Names(vec!["team".into()]),
                ..SourcePermissionConfig::default()
            },
            ..PermissionProfile::readonly()
        });
        assert!(narrower.is_subset_of(&named));
        assert!(!named.is_subset_of(&narrower));
        assert!(named.is_subset_of(&unrestricted));
        assert!(!unrestricted.is_subset_of(&named));

        // Grants stored before scopes existed read back as denying every source.
        let mut stored = serde_json::to_value(&named).unwrap();
        stored.as_object_mut().unwrap().remove("sources_read");
        let restored: PermissionGrant = serde_json::from_value(stored).unwrap();
        assert!(!restored.sources_read.allows("team"));
    }

    #[test]
    fn hub_grants_bound_access_topics_and_addresses() {
        use crate::config::{
            HubAccess, HubNameScopeConfig, HubPermissionConfig, HubPermissionRules,
        };
        use crate::permissions::{HubGrant, SourceScope};
        use std::collections::BTreeSet;
        let profiles = crate::config::builtin_permission_profiles();
        let writer = PermissionGrant::from_profile(&profiles["writer"]);
        let readonly = PermissionGrant::from_profile(&profiles["readonly"]);
        assert_eq!(writer.hub.as_ref().unwrap().access, HubAccess::Post);
        assert!(readonly
            .hub
            .as_ref()
            .unwrap()
            .is_subset_of(writer.hub.as_ref().unwrap()));
        assert!(!writer
            .hub
            .as_ref()
            .unwrap()
            .is_subset_of(readonly.hub.as_ref().unwrap()));

        let narrow = HubGrant::from_config(&HubPermissionConfig::Rules(HubPermissionRules {
            access: HubAccess::Post,
            topics: HubNameScopeConfig::Names(vec!["coordination".to_string()]),
            address: HubNameScopeConfig::Names(vec!["owner".to_string()]),
            urgent: false,
            choices: false,
            asks: true,
            ask_permission: false,
        }));
        assert!(narrow.is_subset_of(writer.hub.as_ref().unwrap()));
        assert!(narrow.topics.allows("coordination"));
        assert!(!narrow.topics.allows("feedback"));
        let wider = HubGrant {
            address: SourceScope {
                all: true,
                names: BTreeSet::new(),
            },
            ..narrow.clone()
        };
        assert!(!wider.is_subset_of(&narrow));
        // Sending urgent posts is a capability of its own.
        let urgent = HubGrant {
            urgent: true,
            ..narrow.clone()
        };
        assert!(!urgent.is_subset_of(&narrow) && narrow.is_subset_of(&urgent));
        let choices = HubGrant {
            choices: true,
            ..narrow.clone()
        };
        assert!(!choices.is_subset_of(&narrow) && narrow.is_subset_of(&choices));
        // No access at all fits under anything, whatever its scopes say.
        let none = HubGrant::from_config(&HubPermissionConfig::default());
        assert!(none.is_subset_of(&narrow));

        // A grant recorded before the hub does not bound it, so existing
        // connections keep working when profiles gain hub access.
        let mut stored = serde_json::to_value(&writer).unwrap();
        stored.as_object_mut().unwrap().remove("hub");
        let legacy: PermissionGrant = serde_json::from_value(stored).unwrap();
        assert_eq!(legacy.hub, None);
        assert!(writer.is_subset_of(&legacy));
    }

    #[test]
    fn permission_grants_compare_capabilities_domains_and_limits() {
        let active = PermissionGrant {
            read: PathPermission::from_config(&PathPermissionConfig::Keyword(
                crate::PathPermissionKeyword::All,
            )),
            write: PathPermission::from_config(&PathPermissionConfig::Rules(PathPermissionRules {
                allow: vec!["Projects/**".to_string()],
                deny: vec![],
            })),
            refactor: PathPermission::default(),
            git: true,
            network: true,
            network_domains: vec!["example.com".to_string()],
            index: false,
            destructive: false,
            config_read: true,
            config_write: false,
            execute: true,
            shell: false,
            browser_cookies: false,
            limits: ResourceLimits {
                cpu_limit_ms: Some(5_000),
                memory_limit_mb: Some(64),
                stack_limit_kb: Some(256),
            },
            sources_read: crate::permissions::SourceScope::default(),
            sources_write: crate::permissions::SourceScope::default(),
            hub: None,
        };
        let requested = PermissionGrant {
            read: PathPermission::from_config(&PathPermissionConfig::Rules(PathPermissionRules {
                allow: vec!["note:Projects/Alpha.md".to_string()],
                deny: vec![],
            })),
            write: PathPermission::default(),
            refactor: PathPermission::default(),
            git: false,
            network: false,
            network_domains: vec![],
            index: false,
            destructive: false,
            config_read: false,
            config_write: false,
            execute: true,
            shell: false,
            browser_cookies: false,
            limits: ResourceLimits {
                cpu_limit_ms: Some(100),
                memory_limit_mb: Some(32),
                stack_limit_kb: Some(128),
            },
            sources_read: crate::permissions::SourceScope::default(),
            sources_write: crate::permissions::SourceScope::default(),
            hub: None,
        };

        assert!(requested.is_subset_of(&active));

        let broader_network = PermissionGrant {
            network: true,
            network_domains: vec![],
            ..requested.clone()
        };
        assert!(!broader_network.is_subset_of(&active));
    }

    proptest! {
        #[test]
        fn generated_allow_rules_still_respect_explicit_denies(
            folder in path_segment_strategy(),
            allowed_name in path_segment_strategy(),
            denied_name in path_segment_strategy(),
        ) {
            prop_assume!(allowed_name != denied_name);

            let allowed_path = format!("{folder}/{allowed_name}.md");
            let denied_path = format!("{folder}/{denied_name}.md");
            let outside_path = format!("Outside/{allowed_name}.md");
            let permission =
                PathPermission::from_config(&PathPermissionConfig::Rules(PathPermissionRules {
                    allow: vec![format!("folder:{folder}/**")],
                    deny: vec![format!("note:{denied_path}")],
                }));

            prop_assert!(permission.is_allowed(&allowed_path));
            prop_assert!(!permission.is_allowed(&denied_path));
            prop_assert!(!permission.is_allowed(&outside_path));

            let allowed_scope =
                PathPermission::from_config(&PathPermissionConfig::Rules(PathPermissionRules {
                    allow: vec![format!("note:{allowed_path}")],
                    deny: vec![],
                }));
            prop_assert!(allowed_scope.is_subset_of(&permission));

            let denied_scope =
                PathPermission::from_config(&PathPermissionConfig::Rules(PathPermissionRules {
                    allow: vec![format!("note:{denied_path}")],
                    deny: vec![],
                }));
            prop_assert!(!denied_scope.is_subset_of(&permission));
        }
    }

    #[test]
    fn hub_grants_intersect_to_what_both_allow() {
        let scope = |names: &[&str]| super::SourceScope {
            all: false,
            names: names.iter().map(ToString::to_string).collect(),
        };
        let all = super::SourceScope {
            all: true,
            names: std::collections::BTreeSet::new(),
        };
        let wide = super::HubGrant {
            access: crate::config::HubAccess::Post,
            topics: all.clone(),
            address: scope(&["owner", "dispatcher"]),
            urgent: true,
            choices: true,
            asks: true,
            ask_permission: true,
        };
        let narrow = super::HubGrant {
            access: crate::config::HubAccess::Read,
            topics: scope(&["coordination"]),
            address: scope(&["owner", "eric"]),
            urgent: false,
            choices: false,
            asks: true,
            ask_permission: false,
        };
        let both = wide.intersect(&narrow);
        assert!(!both.urgent && wide.intersect(&wide).urgent);
        assert_eq!(both.access, crate::config::HubAccess::Read);
        assert_eq!(both.topics, scope(&["coordination"]));
        assert_eq!(both.address, scope(&["owner"]));
        assert_eq!(narrow.intersect(&wide), both);
        assert_eq!(all.intersect(&all), all);
    }
}
