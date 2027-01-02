use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ulid::Ulid;

use crate::mcp_remote::{
    validate_definition as validate_mcp_remote_definition, AddMcpRemoteRequest,
    McpRemoteAuthentication, McpRemoteDefinition, McpRemoteId, UpdateMcpRemoteRequest,
};
use vulcan_app::daemon_config_file::{
    self as config_file, DaemonConfigLock, Identities, McpRemoteIdentity, VaultIdentity,
};

const DAEMON_CONFIG_FILE: &str = "daemon.toml";
const DEFAULT_BIND: &str = "127.0.0.1:3210";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WikiId(String);

impl WikiId {
    pub fn parse(value: impl Into<String>) -> Result<Self, RegistryError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 64
            && value.bytes().enumerate().all(|(index, byte)| match byte {
                b'a'..=b'z' | b'0'..=b'9' => true,
                b'-' | b'_' => index > 0,
                _ => false,
            });
        if !valid {
            return Err(RegistryError::InvalidWikiId(value));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for WikiId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A TOML value the daemon stores and writes back unchanged; `vulcan-core`
/// parses and validates it. Equality is TOML value equality (a NaN float is
/// never equal to itself, which only makes such an entry look changed).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OpaqueToml(pub toml::Value);

impl Eq for OpaqueToml {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiRegistration {
    pub id: WikiId,
    /// Generated identity, kept in `daemon.identities.toml` rather than in
    /// `daemon.toml`. Older files carry it inline and are migrated on load.
    #[serde(default)]
    pub registration_id: Ulid,
    /// The vault root: the unit Vulcan indexes and serves.
    pub path: PathBuf,
    /// Enclosing Git work tree when the vault is nested below it (for example
    /// an MkDocs `docs/` vault). Missing values mean the vault is the work tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_tree: Option<PathBuf>,
    /// Local knowledge-service profile. Missing values retain historical behavior.
    #[serde(default, skip_serializing_if = "ManagedDirectoryProfile::is_knowledge")]
    pub profile: ManagedDirectoryProfile,
    /// Version of the local capability contract selected by `profile`.
    /// Legacy knowledge registrations omit both fields; files-only is always
    /// written with an explicit version so unsupported policy is never guessed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_version: Option<u32>,
    /// Device-local selection policy, independent of knowledge capabilities.
    #[serde(default, skip_serializing_if = "MaterializationProfile::is_full")]
    pub materialization: MaterializationProfile,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_profile: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub sync_paused: bool,
    /// Device-local execution trust for scheduled jobs. Absent means
    /// repository trust; `vulcan schedule trust enable` sets trusted-commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_trust: Option<vulcan_app::schedule_trust::ExecutionTrustConfig>,
    /// Device-local settings for this vault, with the schema of its
    /// `.vulcan/config.local.toml`. `vulcan-core` applies them when loading
    /// the vault's configuration, with or without the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<OpaqueToml>,
    /// Git URL `vulcan daemon apply` clones the vault from when its path is
    /// missing. An existing path must be a repository with this remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Serve the named MCP remote the vault describes in its shared
    /// `[mcp_remote]`, listening on this address (`crate::vault_remotes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_remote: Option<crate::vault_remotes::VaultRemoteOptIn>,
    /// The site the web app opens on this device (`[sites.<name>]` in the
    /// vault's shared config, or `all`), overriding its `[sites] default`.
    /// `vulcan-core` reads it as `sites.default` of this entry's settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
}

/// Versioned local capability preset for a managed directory.
pub const MANAGED_DIRECTORY_PROFILE_VERSION: u32 = 1;
pub const MANAGED_MATERIALIZATION_VERSION: u32 = 1;

/// Only full-tree materialization is supported by the current sync contract.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaterializationProfile {
    #[default]
    Full,
}

impl MaterializationProfile {
    #[allow(clippy::trivially_copy_pass_by_ref)]
    const fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedDirectoryProfile {
    #[default]
    Knowledge,
    FilesOnly,
}

impl ManagedDirectoryProfile {
    #[allow(clippy::trivially_copy_pass_by_ref)]
    const fn is_knowledge(&self) -> bool {
        matches!(self, Self::Knowledge)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[allow(clippy::struct_excessive_bools)] // Public capability report exposes each independently gated service.
pub struct ManagedDirectoryCapabilities {
    pub profile_version: u32,
    pub materialization_version: u32,
    pub markdown_index: bool,
    pub knowledge_services: bool,
    pub scripts: bool,
    pub agent_resolution: bool,
    pub materialization: MaterializationProfile,
}

impl ManagedDirectoryCapabilities {
    #[must_use]
    pub const fn for_profile(
        profile: ManagedDirectoryProfile,
        profile_version: u32,
        materialization: MaterializationProfile,
    ) -> Self {
        let knowledge = matches!(profile, ManagedDirectoryProfile::Knowledge);
        Self {
            profile_version,
            materialization_version: MANAGED_MATERIALIZATION_VERSION,
            markdown_index: knowledge,
            knowledge_services: knowledge,
            scripts: knowledge,
            agent_resolution: knowledge,
            materialization,
        }
    }
}

impl WikiRegistration {
    /// The Git work tree that synchronization and Git recovery operate on.
    #[must_use]
    pub fn work_tree(&self) -> &Path {
        self.work_tree.as_deref().unwrap_or(&self.path)
    }

    #[must_use]
    pub fn capabilities(&self) -> ManagedDirectoryCapabilities {
        ManagedDirectoryCapabilities::for_profile(
            self.profile,
            self.profile_version
                .unwrap_or(MANAGED_DIRECTORY_PROFILE_VERSION),
            self.materialization,
        )
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonConfig {
    // Configs written before key-derived device identities carry an unused
    // `device_id` ULID; unknown fields are ignored and dropped on save. The
    // device is named by its key (`vulcan device show`).
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_agent: Option<DaemonAgentConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_agent: Option<DaemonAgentConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_worker: Option<DaemonConflictWorkerConfig>,
    /// Wikis whose batched auto-commits may send their changes to the
    /// semantic agent. Device-local consent: a vault's own `[git]` setting
    /// can ask for agent messages but cannot grant itself the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_commit_agent: Option<DaemonAutoCommitAgentConfig>,
    #[serde(default, skip_serializing_if = "DaemonNotificationConfig::is_default")]
    pub notifications: DaemonNotificationConfig,
    /// Where the device's MCP request log goes besides its local files:
    /// `backend = "picomq"` with `url`, `stream` and `token_env`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_log: Option<vulcan_core::HubStoreConfig>,
    #[serde(default, rename = "vault")]
    pub vaults: Vec<WikiRegistration>,
    #[serde(default, rename = "mcp_remote")]
    pub mcp_remotes: Vec<McpRemoteDefinition>,
    /// How the remotes of opted-in vaults resolved on this load. Their
    /// definitions are in `mcp_remotes`; neither is written to the file.
    #[serde(skip)]
    pub vault_remotes: Vec<crate::vault_remotes::VaultRemoteStatus>,
    /// Directories `vulcan vault discover` scans for unregistered vaults.
    /// Discovery only suggests registrations; it never adds one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scan_dirs: Vec<PathBuf>,
    /// Network and power conditions the daemon's own sync cycles (poll,
    /// watch, remote notification, resume) wait for. Manual, recovery, and
    /// shutdown syncs always run. Unconstrained by default.
    #[serde(
        default,
        skip_serializing_if = "vulcan_app::background_policy::BackgroundPolicy::is_unconstrained"
    )]
    pub automatic_sync: vulcan_app::background_policy::BackgroundPolicy,
    /// Chat bots this device hosts (`docs/specs/chat-bot.md`).
    #[serde(default, skip_serializing_if = "DaemonBotConfig::is_default")]
    pub bot: DaemonBotConfig,
    /// Device-global permission profiles, valid as device ceilings for every
    /// vault. `vulcan-core` reads them from this file directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<OpaqueToml>,
    /// The device-wide `[embedding]` default for every vault, below each
    /// vault's own `config` and above its shared config. `vulcan-core` reads
    /// it from this file directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<OpaqueToml>,
    /// The configuration management tool that renders this file, such as
    /// `chezmoi` or `gandalf`. CLI edits are then refused with the snippet
    /// to add to that tool's source, unless `--force-local-edit` is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_by: Option<String>,
}

/// Chat bots this device hosts. A bot token permits one poller, so only
/// one device should configure a given bot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonBotConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram: Option<DaemonTelegramBotConfig>,
    /// Speech-to-text for voice messages; off when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcription: Option<DaemonTranscriptionConfig>,
}

impl DaemonBotConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.telegram.is_none() && self.transcription.is_none()
    }
}

/// An OpenAI-compatible `/audio/transcriptions` endpoint. Voice messages
/// are sent to it, so it is configured per device by its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonTranscriptionConfig {
    /// API base including the version, e.g. `https://api.openai.com/v1`.
    pub base_url: String,
    pub model: String,
    /// Environment variable holding the API key (also read from
    /// `daemon.env`); none for a local server without authentication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// ISO-639-1 language hint, e.g. `de`; detected when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// The Telegram bot: its token's environment variable and who may use it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonTelegramBotConfig {
    /// Environment variable holding the bot token (also read from
    /// `daemon.env`). The token itself is never stored here.
    pub token_env: String,
    /// Bot API base URL; `https://api.telegram.org` when unset. HTTPS, or
    /// loopback HTTP for local test servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_base: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<DaemonBotUser>,
}

/// One person allowed to use the bot. Messages from anyone else are
/// ignored without a reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonBotUser {
    /// Numeric platform user id (usernames can change hands).
    pub telegram_id: i64,
    /// Registered vaults this user may reach.
    pub vaults: Vec<WikiId>,
    /// The vault commands go to until the chat switches with `/vault`; the
    /// first of `vaults` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_vault: Option<WikiId>,
    /// Permission profile the user acts with: a built-in or device-local
    /// profile, capped by each vault registration's profile.
    #[serde(default = "default_bot_user_profile")]
    pub profile: String,
    /// Deliver due reminders of these vaults to this user.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reminders: bool,
    /// Send this user the daemon's attention alerts (failed, conflicted, or
    /// paused synchronization) for these vaults.
    #[serde(default, skip_serializing_if = "is_false")]
    pub alerts: bool,
    /// Send a daily digest of open tasks and reminders at this `HH:MM`, in
    /// each vault's reminder timezone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// The hub person (`[hub.humans.<name>]`) this user is: their hub posts
    /// are delivered here in vaults whose person lists `telegram` among
    /// its deliveries, and replies post as them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_human: Option<String>,
    /// `HH:MM-HH:MM` in the device's time zone: hub posts arrive without a
    /// notification then, except urgent ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<String>,
}

fn default_bot_user_profile() -> String {
    "readonly".to_string()
}

impl DaemonBotUser {
    /// The vault a chat without a `/vault` choice uses.
    #[must_use]
    pub fn initial_vault(&self) -> Option<&WikiId> {
        self.default_vault.as_ref().or_else(|| self.vaults.first())
    }

    /// Whether `time` falls in the user's quiet hours. A span that ends
    /// before it starts runs over midnight.
    #[must_use]
    pub fn in_quiet_hours(&self, time: jiff::civil::Time) -> bool {
        self.quiet_hours
            .as_deref()
            .and_then(parse_quiet_hours)
            .is_some_and(|(start, end)| {
                if start <= end {
                    start <= time && time < end
                } else {
                    time >= start || time < end
                }
            })
    }
}

/// `HH:MM-HH:MM` as its two ends.
#[must_use]
pub fn parse_quiet_hours(span: &str) -> Option<(jiff::civil::Time, jiff::civil::Time)> {
    let (start, end) = span.split_once('-')?;
    let start = jiff::civil::Time::strptime("%H:%M", start.trim()).ok()?;
    let end = jiff::civil::Time::strptime("%H:%M", end.trim()).ok()?;
    (start != end).then_some((start, end))
}

fn default_bind() -> String {
    DEFAULT_BIND.to_string()
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            permissions: None,
            embedding: None,
            managed_by: None,
            bind: default_bind(),
            resolution_agent: None,
            semantic_agent: None,
            conflict_worker: None,
            auto_commit_agent: None,
            request_log: None,
            notifications: DaemonNotificationConfig::default(),
            vaults: Vec::new(),
            mcp_remotes: Vec::new(),
            vault_remotes: Vec::new(),
            scan_dirs: Vec::new(),
            automatic_sync: vulcan_app::background_policy::BackgroundPolicy::default(),
            bot: DaemonBotConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonNotificationConfig {
    /// Show native desktop notifications for sync failures and states that
    /// require human attention. Operational warning/error logs are always on.
    #[serde(default, skip_serializing_if = "is_false")]
    pub desktop: bool,
    /// When network failures notify any sink. Defaults to `duration` (15
    /// minutes) so a forge restart or a brief outage stays quiet; an explicit
    /// `immediate` is written out and kept.
    #[serde(
        default = "default_network_mode",
        skip_serializing_if = "is_default_network_mode"
    )]
    pub network_mode: NetworkNotificationMode,
    #[serde(
        default = "default_network_failure_count",
        skip_serializing_if = "is_default_network_failure_count"
    )]
    pub network_failure_count: u32,
    #[serde(
        default = "default_network_failure_minutes",
        skip_serializing_if = "is_default_network_failure_minutes"
    )]
    pub network_failure_minutes: u32,
    /// How long a self-healing sync problem (a busy tree, a lost push race,
    /// a flaky remote) must last, over at least two failing cycles, before
    /// it notifies. Problems that need someone notify at once.
    #[serde(
        default = "default_transient_minutes",
        skip_serializing_if = "is_default_transient_minutes"
    )]
    pub transient_minutes: u32,
    /// Remind once a day of a notified sync problem still open.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub reminders: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub webhooks: Vec<DaemonWebhookNotificationConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<DaemonCommandNotificationConfig>,
    /// The email channel of the notification pipeline
    /// (`docs/design/notifications.md` §6): the SMTP account this device
    /// sends with. Its password comes from the environment only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<vulcan_app::notify::email::EmailChannelConfig>,
    /// The Home Assistant channel (design §7): the HA this device pushes
    /// through and hears button presses from. Its admin token comes from
    /// the environment only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_assistant: Option<vulcan_app::notify::home_assistant::HomeAssistantChannelConfig>,
    /// Forwarding to a collector (`docs/design/central-sync-notifications.md`
    /// §4): this device's sync notices go, through the reserved `forward`
    /// sink, to another device's notification ingress, with heartbeats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<DaemonForwardConfig>,
}

/// `[notifications.forward]`: where this device forwards its sync notices
/// and heartbeats, and with which device token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonForwardConfig {
    /// The collector's public MCP (ingress) endpoint, such as
    /// `https://vulcan.example.org`; requests go to
    /// `<endpoint>/notify/<vault>`.
    pub endpoint: String,
    /// The collector vault the token belongs to.
    pub vault: String,
    /// The environment variable holding the `forward` token (from
    /// `daemon.env`).
    pub token_env: String,
    /// Minutes between heartbeats; 0 turns them off.
    #[serde(default = "default_heartbeat_minutes")]
    pub heartbeat_minutes: u32,
}

const fn default_heartbeat_minutes() -> u32 {
    15
}

impl DaemonForwardConfig {
    /// The ingress URL: `<endpoint>/notify/<vault>`.
    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "{}/notify/{}",
            self.endpoint.trim_end_matches('/'),
            self.vault
        )
    }

    /// The `Webhook` sink forwarding expands to: JSON sync events with the
    /// device token, under the reserved id `forward`.
    #[must_use]
    pub fn webhook(&self) -> DaemonWebhookNotificationConfig {
        DaemonWebhookNotificationConfig {
            name: "forward".to_string(),
            url: self.url(),
            format: DaemonWebhookFormat::Json,
            token_env: Some(self.token_env.clone()),
            secret_env: None,
            events: vec![NotificationEvent::Sync],
            hub_human: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkNotificationMode {
    #[default]
    Immediate,
    Ignore,
    Count,
    Duration,
}

/// The daemon's default network policy. The enum's own `Default`
/// (`immediate`) remains what a Termux sync job uses when its manifest omits
/// the mode.
const fn default_network_mode() -> NetworkNotificationMode {
    NetworkNotificationMode::Duration
}
#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires &Self.
const fn is_default_network_mode(value: &NetworkNotificationMode) -> bool {
    matches!(value, NetworkNotificationMode::Duration)
}
const fn default_network_failure_count() -> u32 {
    3
}
const fn default_network_failure_minutes() -> u32 {
    15
}
const fn default_transient_minutes() -> u32 {
    15
}
#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires &u32.
const fn is_default_transient_minutes(value: &u32) -> bool {
    *value == 15
}
const fn default_true() -> bool {
    true
}
#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires &bool.
const fn is_true(value: &bool) -> bool {
    *value
}
#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires &u32.
const fn is_default_network_failure_count(value: &u32) -> bool {
    *value == 3
}
#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires &u32.
const fn is_default_network_failure_minutes(value: &u32) -> bool {
    *value == 15
}

impl Default for DaemonNotificationConfig {
    fn default() -> Self {
        Self {
            desktop: false,
            network_mode: default_network_mode(),
            network_failure_count: default_network_failure_count(),
            network_failure_minutes: default_network_failure_minutes(),
            transient_minutes: default_transient_minutes(),
            reminders: true,
            webhooks: Vec::new(),
            commands: Vec::new(),
            email: None,
            home_assistant: None,
            forward: None,
        }
    }
}

/// A change to the notification policy; `None` keeps a setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NotificationPolicyChange {
    pub desktop: Option<bool>,
    pub network_mode: Option<NetworkNotificationMode>,
    pub network_failure_count: Option<u32>,
    pub network_failure_minutes: Option<u32>,
    pub transient_minutes: Option<u32>,
    pub reminders: Option<bool>,
}

impl DaemonNotificationConfig {
    /// Whether this device has a channel of the notification pipeline
    /// (email or Home Assistant), and so runs the pipeline.
    #[must_use]
    pub const fn has_channel(&self) -> bool {
        self.email.is_some() || self.home_assistant.is_some()
    }

    const fn is_default(&self) -> bool {
        !self.desktop
            && is_default_network_mode(&self.network_mode)
            && is_default_network_failure_count(&self.network_failure_count)
            && is_default_network_failure_minutes(&self.network_failure_minutes)
            && is_default_transient_minutes(&self.transient_minutes)
            && self.reminders
            && self.webhooks.is_empty()
            && self.commands.is_empty()
            && self.email.is_none()
            && self.home_assistant.is_none()
            && self.forward.is_none()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonWebhookFormat {
    #[default]
    Json,
    Ntfy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonWebhookNotificationConfig {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "is_default_webhook_format")]
    pub format: DaemonWebhookFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    /// The environment variable holding a secret that signs each delivery
    /// with a `Vulcan-Signature: t=<ms>,s=<hex HMAC-SHA256 of "<t>.<body>">`
    /// header, the format route webhooks verify.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_env: Option<String>,
    /// The events this sink receives; sync alerts only by default.
    #[serde(
        default = "default_notification_events",
        skip_serializing_if = "is_default_notification_events"
    )]
    pub events: Vec<NotificationEvent>,
    /// With the `hub` event: the agent-hub person (`[hub.humans.<name>]`)
    /// whose push feed this sink receives, in vaults whose person lists
    /// `webhook:<sink name>` among its deliveries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_human: Option<String>,
}

/// An event kind a webhook or command sink can receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationEvent {
    /// Sync failures, conflicts, pauses, and states that need attention.
    Sync,
    /// A live integration route run that completed.
    IntegrationRouteCompleted,
    /// A live integration route run that failed or was interrupted.
    IntegrationRouteFailed,
    /// Agent-hub posts and subscribed changes for the sink's `hub_human`.
    Hub,
}

impl NotificationEvent {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::IntegrationRouteCompleted => "integration_route_completed",
            Self::IntegrationRouteFailed => "integration_route_failed",
            Self::Hub => "hub",
        }
    }
}

fn default_notification_events() -> Vec<NotificationEvent> {
    vec![NotificationEvent::Sync]
}

#[allow(clippy::ptr_arg)] // serde skip_serializing_if requires &Vec.
fn is_default_notification_events(events: &Vec<NotificationEvent>) -> bool {
    events.as_slice() == [NotificationEvent::Sync]
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_webhook_format(format: &DaemonWebhookFormat) -> bool {
    matches!(format, DaemonWebhookFormat::Json)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonCommandNotificationConfig {
    pub name: String,
    pub program: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// The events this sink receives; sync alerts only by default.
    #[serde(
        default = "default_notification_events",
        skip_serializing_if = "is_default_notification_events"
    )]
    pub events: Vec<NotificationEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonAgentConfig {
    pub base_url: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonAutoCommitAgentConfig {
    pub wikis: Vec<WikiId>,
}

impl DaemonAutoCommitAgentConfig {
    #[must_use]
    pub fn allows(&self, wiki: &WikiId) -> bool {
        self.wikis.contains(wiki)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonConflictWorkerConfig {
    pub wikis: Vec<WikiId>,
    #[serde(default = "default_conflict_worker_poll_seconds")]
    pub poll_seconds: u64,
}

const fn default_conflict_worker_poll_seconds() -> u64 {
    30
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonAgentKind {
    Resolution,
    Semantic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddWikiRequest {
    pub id: WikiId,
    pub path: PathBuf,
    pub profile: Option<ManagedDirectoryProfile>,
    pub groups: Vec<String>,
    pub git_dir: Option<PathBuf>,
    pub permissions_profile: Option<String>,
    pub sync_backend: Option<String>,
    pub platform_profile: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateWikiRequest {
    pub groups_to_add: Vec<String>,
    pub groups_to_remove: Vec<String>,
    pub permissions_profile: Option<Option<String>>,
    pub sync_paused: Option<bool>,
    pub profile: Option<ManagedDirectoryProfile>,
    /// `Some(None)` returns the vault to repository trust.
    pub execution_trust: Option<Option<vulcan_app::schedule_trust::ExecutionTrustConfig>>,
    /// `Some(None)` stops serving the vault's own remote on this device.
    pub mcp_remote: Option<Option<crate::vault_remotes::VaultRemoteOptIn>>,
    /// The file-tree sync backend: `git`, or `none` when another tool (or
    /// nothing) replicates the directory.
    pub sync_backend: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WikiRegistrationStatus {
    #[serde(flatten)]
    pub registration: WikiRegistration,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ManagedDirectoryCapabilities>,
    pub available: bool,
    pub indexed: bool,
    pub git_repository: bool,
    #[serde(skip_serializing_if = "MaterializationProfile::is_full")]
    pub materialization: MaterializationProfile,
}

impl WikiRegistrationStatus {
    #[must_use]
    pub fn from_registration(registration: &WikiRegistration) -> Self {
        let available = registration.path.is_dir();
        let indexed = registration.path.join(".vulcan/cache.db").is_file();
        let git_repository = registration
            .git_dir
            .as_ref()
            .is_some_and(|path| path.is_dir())
            || registration.work_tree().join(".git").exists();
        Self {
            capabilities: (registration.profile == ManagedDirectoryProfile::FilesOnly)
                .then(|| registration.capabilities()),
            registration: registration.clone(),
            available,
            indexed,
            git_repository,
            materialization: registration.materialization,
        }
    }
}

#[derive(Debug)]
pub enum RegistryError {
    ConfigDirectoryUnavailable,
    InvalidWikiId(String),
    InvalidGroup(String),
    InvalidDaemonSetting(String),
    InvalidVaultPointer(String),
    MissingDirectory(PathBuf),
    DuplicateId(WikiId),
    DuplicatePath {
        id: WikiId,
        path: PathBuf,
    },
    DuplicateGitDir {
        id: WikiId,
        path: PathBuf,
    },
    DuplicateMcpRemoteId(McpRemoteId),
    DuplicateMcpRemoteBind {
        id: McpRemoteId,
        bind: String,
    },
    DuplicateMcpRemoteUrl {
        id: McpRemoteId,
        public_url: String,
    },
    UnknownMcpRemote(McpRemoteId),
    McpRemoteInUse {
        remote: McpRemoteId,
        wiki: WikiId,
    },
    InvalidMcpRemote(String),
    UnregisteredPath(PathBuf),
    UnknownWiki(WikiId),
    InvalidConfig {
        path: PathBuf,
        detail: String,
    },
    /// `daemon.toml` names an owner in `managed_by`.
    Managed(String),
    Io(std::io::Error),
}

impl Display for RegistryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfigDirectoryUnavailable => formatter.write_str(
                "cannot determine the Vulcan user config directory; set XDG_CONFIG_HOME or HOME",
            ),
            Self::InvalidWikiId(id) => write!(
                formatter,
                "invalid wiki ID `{id}`; use 1-64 lowercase ASCII letters, digits, `-`, or `_`, starting with a letter or digit"
            ),
            Self::InvalidGroup(group) => write!(
                formatter,
                "invalid wiki group `{group}`; group names use the same syntax as wiki IDs"
            ),
            Self::InvalidDaemonSetting(detail) => {
                write!(formatter, "invalid daemon setting: {detail}")
            }
            Self::InvalidVaultPointer(detail) | Self::Managed(detail) => formatter.write_str(detail),
            Self::MissingDirectory(path) => {
                write!(formatter, "wiki directory does not exist: {}", path.display())
            }
            Self::DuplicateId(id) => write!(formatter, "wiki `{id}` is already registered"),
            Self::DuplicatePath { id, path } => write!(
                formatter,
                "{} is already registered as wiki `{id}`",
                path.display()
            ),
            Self::DuplicateGitDir { id, path } => write!(
                formatter,
                "Git directory {} is already registered for wiki `{id}`",
                path.display()
            ),
            Self::DuplicateMcpRemoteId(id) => {
                write!(formatter, "remote MCP `{id}` is already configured")
            }
            Self::DuplicateMcpRemoteBind { id, bind } => write!(
                formatter,
                "remote MCP bind `{bind}` is already used by `{id}`"
            ),
            Self::DuplicateMcpRemoteUrl { id, public_url } => write!(
                formatter,
                "remote MCP public URL `{public_url}` is already used by `{id}`"
            ),
            Self::UnknownMcpRemote(id) => write!(formatter, "unknown remote MCP `{id}`"),
            Self::McpRemoteInUse { remote, wiki } => write!(
                formatter,
                "wiki `{wiki}` is still exposed by remote MCP `{remote}`"
            ),
            Self::InvalidMcpRemote(detail) => {
                write!(formatter, "invalid remote MCP configuration: {detail}")
            }
            Self::UnregisteredPath(path) => write!(
                formatter,
                "vault path {} is not registered on this device",
                path.display()
            ),
            Self::UnknownWiki(id) => write!(formatter, "no vault `{id}` is registered on this device"),
            Self::InvalidConfig { path, detail } => {
                write!(formatter, "invalid registry {}: {detail}", path.display())
            }
            Self::Io(error) => Display::fmt(error, formatter),
        }
    }
}

impl Error for RegistryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for RegistryError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// A `daemon.toml` evaluated against this device's identities.
#[derive(Debug, Clone)]
pub struct DeclaredConfig {
    /// The declarations, with identities filled in; new ones are allocated
    /// in memory and not yet stored.
    pub config: DaemonConfig,
    /// The identities stored on this device.
    pub stored_identities: Identities,
    pub new_vault_identities: Vec<String>,
    pub new_remote_identities: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct WikiRegistry {
    path: PathBuf,
    snapshot: Arc<Mutex<RegistrySnapshot>>,
}

#[derive(Debug, Default)]
struct RegistrySnapshot {
    source: Option<String>,
    identities_source: Option<String>,
    config: Option<DaemonConfig>,
    checked: Option<Instant>,
    /// Both files' metadata when `source` and `identities_source` were
    /// read: while they prove the files unchanged, polls skip reading them.
    stamps: Option<vulcan_core::file_stamp::FileStamps>,
    #[cfg(test)]
    reads: usize,
    #[cfg(test)]
    parses: usize,
}

impl WikiRegistry {
    pub fn user_default() -> Result<Self, RegistryError> {
        let directory = vulcan_core::vulcan_user_config_dir()
            .ok_or(RegistryError::ConfigDirectoryUnavailable)?;
        Ok(Self::at(directory.join(DAEMON_CONFIG_FILE)))
    }

    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            snapshot: Arc::default(),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The `daemon.toml` text that saving `config` over `existing` writes.
    ///
    /// # Errors
    ///
    /// Returns an error when `existing` is not valid TOML.
    pub fn render_file(
        &self,
        existing: Option<&str>,
        config: &DaemonConfig,
    ) -> Result<String, RegistryError> {
        config_file::render_config(existing, &crate::vault_remotes::declared_only(config)).map_err(
            |detail| RegistryError::InvalidConfig {
                path: self.path.clone(),
                detail,
            },
        )
    }

    pub fn load(&self) -> Result<DaemonConfig, RegistryError> {
        self.load_snapshot(false)
    }

    /// Shared by the runtime clones wired in process.rs. Past a 500ms reuse
    /// window the files are stamped, and read again only when their stamps
    /// no longer prove them unchanged (see [`vulcan_core::file_stamp`]): a
    /// rewrite that keeps the size and modification time still changes the
    /// status change time. Direct/API reads never use either shortcut.
    /// Invalid input fails closed; runtime supervisors retain their existing
    /// stop/restart behavior and a repaired file is read on the next attempt.
    pub(crate) fn poll(&self) -> Result<DaemonConfig, RegistryError> {
        self.load_snapshot(true)
    }

    fn load_snapshot(&self, allow_cached: bool) -> Result<DaemonConfig, RegistryError> {
        self.load_snapshot_with(allow_cached, false)
    }

    /// `lock_held` is true when the caller already holds the registry lock,
    /// which a load needs to persist newly allocated or migrated identities.
    fn load_snapshot_with(
        &self,
        allow_cached: bool,
        lock_held: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        let mut snapshot = self.snapshot.lock().expect("registry snapshot lock");
        if allow_cached
            && snapshot
                .checked
                .is_some_and(|at| at.elapsed() < Duration::from_millis(500))
        {
            if let Some(config) = &snapshot.config {
                return Ok(config.clone());
            }
        }
        if allow_cached {
            if let (Some(stamps), Some(config)) = (&snapshot.stamps, &snapshot.config) {
                if stamps.unchanged() {
                    let config = config.clone();
                    snapshot.checked = Some(Instant::now());
                    return Ok(config);
                }
            }
        }
        // Taken before reading: a change in between leaves a stamp that no
        // longer matches, so the next poll reads again.
        let stamps = vulcan_core::file_stamp::FileStamps::of([
            self.path.clone(),
            config_file::identities_path(&self.path),
        ]);
        snapshot.stamps = None;
        #[cfg(test)]
        {
            snapshot.reads += 1;
        }
        let sources = read_optional(&self.path).and_then(|source| {
            read_optional(&config_file::identities_path(&self.path))
                .map(|identities| (source, identities))
        });
        let (source, identities_source) = match sources {
            Ok(sources) => sources,
            Err(error) => {
                snapshot.checked = None;
                return Err(error);
            }
        };
        if source == snapshot.source && identities_source == snapshot.identities_source {
            if let Some(config) = snapshot.config.clone() {
                snapshot.checked = Some(Instant::now());
                snapshot.stamps = Some(stamps);
                return Ok(config);
            }
        }
        // Invalidate before parsing: never serve old authorization after an error.
        snapshot.config = None;
        snapshot.checked = None;
        #[cfg(test)]
        {
            snapshot.parses += 1;
        }
        let (config, source, identities_source) =
            self.resolve_identities(source, identities_source, lock_held)?;
        validate_daemon_config(&config)?;
        snapshot.source = source;
        snapshot.identities_source = identities_source;
        snapshot.config = Some(config.clone());
        snapshot.checked = Some(Instant::now());
        snapshot.stamps = Some(stamps);
        Ok(config)
    }

    /// Parses both files and fills generated identities. A declaration
    /// without one gets a new ULID, and a file that still carries identities
    /// inline is migrated; both are persisted under the registry lock before
    /// the result is used, so every reader sees the same identities.
    #[allow(clippy::type_complexity)]
    fn resolve_identities(
        &self,
        source: Option<String>,
        identities_source: Option<String>,
        lock_held: bool,
    ) -> Result<(DaemonConfig, Option<String>, Option<String>), RegistryError> {
        let identities_path = config_file::identities_path(&self.path);
        let (mut config, mut identities) =
            parse_both(&self.path, source.as_deref(), identities_source.as_deref())?;
        crate::vault_remotes::expand(&mut config, &identities);
        let allocated = apply_identities(&mut config, &mut identities, &identities_path)?;
        let inline = source
            .as_deref()
            .is_some_and(config_file::has_generated_keys);
        if !allocated && !inline {
            return Ok((config, source, identities_source));
        }
        let _lock = if lock_held {
            None
        } else {
            Some(RegistryLock::acquire(&self.path)?)
        };
        // Re-read under the lock: another process may have allocated first.
        let source = read_optional(&self.path)?;
        let identities_source = read_optional(&identities_path)?;
        let (mut config, mut identities) =
            parse_both(&self.path, source.as_deref(), identities_source.as_deref())?;
        crate::vault_remotes::expand(&mut config, &identities);
        let allocated = apply_identities(&mut config, &mut identities, &identities_path)?;
        let identities_source = if allocated {
            Some(write_identities(&identities_path, &identities)?)
        } else {
            identities_source
        };
        let source = match source {
            Some(existing) if config_file::has_generated_keys(&existing) => {
                let stripped = config_file::strip_generated(&existing).map_err(|detail| {
                    RegistryError::InvalidConfig {
                        path: self.path.clone(),
                        detail,
                    }
                })?;
                vulcan_core::durable::replace(
                    &self.path,
                    stripped.as_bytes(),
                    vulcan_core::durable::Durability::Full,
                )?;
                Some(stripped)
            }
            source => source,
        };
        Ok((config, source, identities_source))
    }

    /// Evaluates a `daemon.toml` source (the live file when `None`) against
    /// this device's identities without writing anything: identities for
    /// new declarations are allocated in memory only.
    pub fn declared(&self, source: Option<&str>) -> Result<DeclaredConfig, RegistryError> {
        let source = match source {
            Some(source) => Some(source.to_string()),
            None => read_optional(&self.path)?,
        };
        let identities_path = config_file::identities_path(&self.path);
        let identities_source = read_optional(&identities_path)?;
        let (mut config, stored) =
            parse_both(&self.path, source.as_deref(), identities_source.as_deref())?;
        crate::vault_remotes::expand(&mut config, &stored);
        let mut identities = stored.clone();
        apply_identities(&mut config, &mut identities, &identities_path)?;
        validate_daemon_config(&config)?;
        let new_vault_identities = config
            .vaults
            .iter()
            .filter(|wiki| !stored.vaults.contains_key(wiki.id.as_str()))
            .map(|wiki| wiki.id.to_string())
            .collect();
        let new_remote_identities = config
            .mcp_remotes
            .iter()
            .filter(|remote| !stored.mcp_remotes.contains_key(remote.id.as_str()))
            .map(|remote| remote.id.to_string())
            .collect();
        Ok(DeclaredConfig {
            config,
            stored_identities: stored,
            new_vault_identities,
            new_remote_identities,
        })
    }

    /// Accepts the `IndieAuth` identity a vault's `[mcp_remote]` now asks for
    /// (`vulcan daemon apply --accept-remote`). Returns the previously
    /// accepted identity and the new one, or `None` when nothing waited.
    pub fn accept_remote_identity(
        &self,
        id: &str,
    ) -> Result<Option<(String, String)>, RegistryError> {
        let _lock = RegistryLock::acquire(&self.path)?;
        let config = self.load_snapshot_with(false, true)?;
        let status = config
            .vault_remotes
            .iter()
            .find(|status| status.id == id)
            .ok_or_else(|| {
                RegistryError::InvalidMcpRemote(format!(
                    "no vault opts in to serve a remote `{id}` on this device"
                ))
            })?;
        let Some(asked) = status.pending_identity.clone() else {
            return Ok(None);
        };
        let identities_path = config_file::identities_path(&self.path);
        let (_, mut identities) = parse_both(
            &self.path,
            None,
            read_optional(&identities_path)?.as_deref(),
        )?;
        let stored = identities.mcp_remotes.get_mut(id).ok_or_else(|| {
            RegistryError::InvalidMcpRemote(format!("remote `{id}` has no stored identity"))
        })?;
        let previous = stored.accepted_identity.replace(asked.clone());
        write_identities(&identities_path, &identities)?;
        self.snapshot
            .lock()
            .expect("registry snapshot lock")
            .checked = None;
        Ok(Some((previous.unwrap_or_default(), asked)))
    }

    /// Removes stored identities of vaults and remotes that the live file no
    /// longer declares (`daemon apply --prune`). Declared ones are kept.
    pub fn forget_undeclared_identities(
        &self,
        vaults: &[String],
        remotes: &[String],
    ) -> Result<(), RegistryError> {
        let _lock = RegistryLock::acquire(&self.path)?;
        let config = self.load_snapshot_with(false, true)?;
        let identities_path = config_file::identities_path(&self.path);
        let (_, mut identities) = parse_both(
            &self.path,
            None,
            read_optional(&identities_path)?.as_deref(),
        )?;
        let before = identities.clone();
        for id in vaults {
            if !config.vaults.iter().any(|wiki| wiki.id.as_str() == id) {
                identities.vaults.remove(id);
            }
        }
        for id in remotes {
            if !config
                .mcp_remotes
                .iter()
                .any(|remote| remote.id.as_str() == id)
            {
                identities.mcp_remotes.remove(id);
            }
        }
        if identities != before {
            write_identities(&identities_path, &identities)?;
            self.snapshot
                .lock()
                .expect("registry snapshot lock")
                .checked = None;
        }
        Ok(())
    }

    pub fn list(&self, group: Option<&str>) -> Result<Vec<WikiRegistrationStatus>, RegistryError> {
        if let Some(group) = group {
            validate_groups(&[group.to_string()])?;
        }
        Ok(self
            .load()?
            .vaults
            .iter()
            .filter(|wiki| group.is_none_or(|group| wiki.groups.iter().any(|item| item == group)))
            .map(WikiRegistrationStatus::from_registration)
            .collect())
    }

    pub fn show(&self, id: &WikiId) -> Result<WikiRegistrationStatus, RegistryError> {
        self.load()?
            .vaults
            .iter()
            .find(|wiki| &wiki.id == id)
            .map(WikiRegistrationStatus::from_registration)
            .ok_or_else(|| RegistryError::UnknownWiki(id.clone()))
    }

    pub fn find_by_path(&self, path: &Path) -> Result<WikiRegistration, RegistryError> {
        let path = canonical_directory(path)?;
        self.load()?
            .vaults
            .into_iter()
            .find(|wiki| wiki.path == path)
            .ok_or(RegistryError::UnregisteredPath(path))
    }

    pub fn add(
        &self,
        request: &AddWikiRequest,
        dry_run: bool,
    ) -> Result<WikiRegistration, RegistryError> {
        self.mutate_with_identities(dry_run, |config, stored| {
            validate_groups(&request.groups)?;
            // A removed vault's identity stays on this device until it is
            // forgotten, so registering the same ID again restores its
            // remote keys, grants, and tokens.
            let registration_id = stored
                .vaults
                .get(request.id.as_str())
                .map_or_else(Ulid::new, |identity| identity.registration_id);
            if request.sync_backend.as_deref() == Some("none")
                && (request.git_dir.is_some() || request.platform_profile.is_some())
            {
                return Err(RegistryError::InvalidDaemonSetting(
                    "a detached Git directory or platform policy requires an enabled Git sync backend; use --no-sync only without Git options"
                        .to_string(),
                ));
            }
            let (path, work_tree) = resolve_registered_vault(&request.path)?;
            let git_dir = request
                .git_dir
                .as_deref()
                .map(canonical_directory)
                .transpose()?;
            if config.vaults.iter().any(|wiki| wiki.id == request.id) {
                return Err(RegistryError::DuplicateId(request.id.clone()));
            }
            if let Some(existing) = config.vaults.iter().find(|wiki| wiki.path == path) {
                return Err(RegistryError::DuplicatePath {
                    id: existing.id.clone(),
                    path,
                });
            }
            if let Some((existing, git_dir)) = git_dir.as_ref().and_then(|git_dir| {
                config
                    .vaults
                    .iter()
                    .find(|wiki| wiki.git_dir.as_ref() == Some(git_dir))
                    .map(|wiki| (wiki, git_dir))
            }) {
                return Err(RegistryError::DuplicateGitDir {
                    id: existing.id.clone(),
                    path: git_dir.clone(),
                });
            }
            let mut groups = request.groups.clone();
            groups.sort();
            groups.dedup();
            let registration = WikiRegistration {
                config: None,
                source: request.source.clone(),
                id: request.id.clone(),
                registration_id,
                path,
                work_tree,
                profile: request.profile.unwrap_or_default(),
                profile_version: (request.profile.unwrap_or_default()
                    == ManagedDirectoryProfile::FilesOnly)
                    .then_some(MANAGED_DIRECTORY_PROFILE_VERSION),
                materialization: MaterializationProfile::Full,
                groups,
                git_dir,
                permissions_profile: request.permissions_profile.clone(),
                sync_backend: request.sync_backend.clone(),
                platform_profile: request.platform_profile.clone(),
                sync_paused: false,
                execution_trust: None,
                mcp_remote: None,
                site: None,
            };
            config.vaults.push(registration.clone());
            config.vaults.sort_by(|left, right| left.id.cmp(&right.id));
            Ok(registration)
        })
    }

    pub fn update(
        &self,
        id: &WikiId,
        request: &UpdateWikiRequest,
        dry_run: bool,
    ) -> Result<WikiRegistration, RegistryError> {
        self.mutate(dry_run, |config| {
            validate_groups(&request.groups_to_add)?;
            validate_groups(&request.groups_to_remove)?;
            let wiki = config
                .vaults
                .iter_mut()
                .find(|wiki| &wiki.id == id)
                .ok_or_else(|| RegistryError::UnknownWiki(id.clone()))?;
            let mut groups = wiki.groups.iter().cloned().collect::<BTreeSet<_>>();
            groups.extend(request.groups_to_add.iter().cloned());
            for group in &request.groups_to_remove {
                groups.remove(group);
            }
            wiki.groups = groups.into_iter().collect();
            if let Some(profile) = &request.permissions_profile {
                wiki.permissions_profile.clone_from(profile);
            }
            if let Some(paused) = request.sync_paused {
                wiki.sync_paused = paused;
            }
            if let Some(trust) = &request.execution_trust {
                wiki.execution_trust.clone_from(trust);
            }
            if let Some(opt_in) = &request.mcp_remote {
                // A new address keeps the device's trusted proxies and
                // pairing unless the request names its own.
                let (kept, pairing) = wiki.mcp_remote.as_ref().map_or_else(
                    || (Vec::new(), None),
                    |old| (old.trusted_proxies.clone(), old.pairing.clone()),
                );
                wiki.mcp_remote.clone_from(opt_in);
                if let Some(new) = wiki.mcp_remote.as_mut() {
                    if new.trusted_proxies.is_empty() {
                        new.trusted_proxies = kept;
                    }
                    if new.pairing.is_none() {
                        new.pairing = pairing;
                    }
                }
            }
            if let Some(backend) = &request.sync_backend {
                if backend == "none"
                    && (wiki.git_dir.is_some() || wiki.platform_profile.is_some())
                {
                    return Err(RegistryError::InvalidDaemonSetting(
                        "a detached Git directory or platform policy requires an enabled Git sync backend"
                            .to_string(),
                    ));
                }
                wiki.sync_backend = Some(backend.clone());
            }
            if let Some(profile) = request.profile {
                wiki.profile = profile;
                wiki.profile_version = (profile == ManagedDirectoryProfile::FilesOnly)
                    .then_some(MANAGED_DIRECTORY_PROFILE_VERSION);
            }
            Ok(wiki.clone())
        })
    }

    /// Points a registration at the directory its vault moved to, keeping
    /// its ID and identities. Returns the registration before and after.
    pub fn relocate(
        &self,
        id: &WikiId,
        path: &Path,
        dry_run: bool,
    ) -> Result<(WikiRegistration, WikiRegistration), RegistryError> {
        self.mutate(dry_run, |config| {
            let (path, work_tree) = resolve_registered_vault(path)?;
            if let Some(existing) = config
                .vaults
                .iter()
                .find(|wiki| wiki.path == path && &wiki.id != id)
            {
                return Err(RegistryError::DuplicatePath {
                    id: existing.id.clone(),
                    path,
                });
            }
            let wiki = config
                .vaults
                .iter_mut()
                .find(|wiki| &wiki.id == id)
                .ok_or_else(|| RegistryError::UnknownWiki(id.clone()))?;
            let before = wiki.clone();
            wiki.path = path;
            wiki.work_tree = work_tree;
            Ok((before, wiki.clone()))
        })
    }

    /// Renames a registration and every reference to it in this file (named
    /// remotes, workers, bot users). Its identities move with it, so tokens,
    /// remote keys, and grants keep working; a remote the vault describes
    /// is then served under the new ID.
    pub fn rename(
        &self,
        id: &WikiId,
        new_id: &WikiId,
        dry_run: bool,
    ) -> Result<WikiRegistration, RegistryError> {
        self.mutate_with_identities(dry_run, |config, identities| {
            if let Some(vault) = identities.vaults.remove(id.as_str()) {
                identities.vaults.insert(new_id.to_string(), vault);
            }
            if let Some(remote) = identities.mcp_remotes.remove(id.as_str()) {
                identities.mcp_remotes.insert(new_id.to_string(), remote);
            }
            if config.vaults.iter().any(|wiki| &wiki.id == new_id) {
                return Err(RegistryError::DuplicateId(new_id.clone()));
            }
            // The vault's own remote is derived from it on every load.
            if crate::vault_remotes::is_vault_remote(config, id.as_str()) {
                config
                    .mcp_remotes
                    .retain(|remote| remote.id.as_str() != id.as_str());
            }
            config
                .vault_remotes
                .retain(|status| status.id != id.as_str());
            let rename = |wiki: &mut WikiId| {
                if wiki == id {
                    *wiki = new_id.clone();
                }
            };
            let wiki = config
                .vaults
                .iter_mut()
                .find(|wiki| &wiki.id == id)
                .ok_or_else(|| RegistryError::UnknownWiki(id.clone()))?;
            wiki.id = new_id.clone();
            let renamed = wiki.clone();
            for remote in &mut config.mcp_remotes {
                for vault in &mut remote.vaults {
                    rename(&mut vault.wiki_id);
                }
            }
            for wikis in [
                config
                    .auto_commit_agent
                    .as_mut()
                    .map(|agent| &mut agent.wikis),
                config
                    .conflict_worker
                    .as_mut()
                    .map(|worker| &mut worker.wikis),
            ]
            .into_iter()
            .flatten()
            {
                wikis.iter_mut().for_each(rename);
            }
            if let Some(telegram) = config.bot.telegram.as_mut() {
                for user in &mut telegram.users {
                    user.vaults.iter_mut().for_each(rename);
                    if let Some(default) = user.default_vault.as_mut() {
                        rename(default);
                    }
                }
            }
            Ok(renamed)
        })
    }

    /// Unregisters a vault. Its generated identities (registration and own
    /// remote) stay on this device as drift, so adding the same ID again
    /// restores its API tokens, remote keys, and grants; `forget` discards
    /// them as `daemon apply --prune` would.
    pub fn remove(
        &self,
        id: &WikiId,
        dry_run: bool,
        forget: bool,
    ) -> Result<WikiRegistration, RegistryError> {
        let removed = self.remove_registration(id, dry_run)?;
        if forget && !dry_run {
            self.forget_undeclared_identities(&[id.to_string()], &[id.to_string()])?;
        }
        Ok(removed)
    }

    fn remove_registration(
        &self,
        id: &WikiId,
        dry_run: bool,
    ) -> Result<WikiRegistration, RegistryError> {
        self.mutate(dry_run, |config| {
            // A vault's own remote goes with its [[vault]] entry.
            if let Some(remote) = config.mcp_remotes.iter().find(|remote| {
                remote.vaults.iter().any(|vault| &vault.wiki_id == id)
                    && !crate::vault_remotes::is_vault_remote(config, remote.id.as_str())
            }) {
                return Err(RegistryError::McpRemoteInUse {
                    remote: remote.id.clone(),
                    wiki: id.clone(),
                });
            }
            let index = config
                .vaults
                .iter()
                .position(|wiki| &wiki.id == id)
                .ok_or_else(|| RegistryError::UnknownWiki(id.clone()))?;
            let removed = config.vaults.remove(index);
            if crate::vault_remotes::is_vault_remote(config, id.as_str()) {
                config
                    .mcp_remotes
                    .retain(|remote| remote.id.as_str() != id.as_str());
            }
            config
                .vault_remotes
                .retain(|status| status.id != id.as_str());
            Ok(removed)
        })
    }

    pub fn list_mcp_remotes(&self) -> Result<Vec<McpRemoteDefinition>, RegistryError> {
        Ok(self.load()?.mcp_remotes)
    }

    pub fn show_mcp_remote(&self, id: &McpRemoteId) -> Result<McpRemoteDefinition, RegistryError> {
        self.load()?
            .mcp_remotes
            .into_iter()
            .find(|remote| &remote.id == id)
            .ok_or_else(|| RegistryError::UnknownMcpRemote(id.clone()))
    }

    pub fn add_mcp_remote(
        &self,
        request: AddMcpRemoteRequest,
        dry_run: bool,
    ) -> Result<McpRemoteDefinition, RegistryError> {
        self.mutate(dry_run, |config| {
            let definition = request
                .into_definition()
                .map_err(|error| RegistryError::InvalidMcpRemote(error.to_string()))?;
            if config
                .mcp_remotes
                .iter()
                .any(|remote| remote.id == definition.id)
            {
                return Err(RegistryError::DuplicateMcpRemoteId(definition.id.clone()));
            }
            if let Some(existing) = config
                .mcp_remotes
                .iter()
                .find(|remote| remote.bind == definition.bind)
            {
                return Err(RegistryError::DuplicateMcpRemoteBind {
                    id: existing.id.clone(),
                    bind: definition.bind,
                });
            }
            if let Some(existing) = config
                .mcp_remotes
                .iter()
                .find(|remote| remote.public_url == definition.public_url)
            {
                return Err(RegistryError::DuplicateMcpRemoteUrl {
                    id: existing.id.clone(),
                    public_url: definition.public_url,
                });
            }
            ensure_remote_wikis_registered(config, &definition)?;
            config.mcp_remotes.push(definition.clone());
            config
                .mcp_remotes
                .sort_by(|left, right| left.id.cmp(&right.id));
            Ok(definition)
        })
    }

    pub fn remove_mcp_remote(
        &self,
        id: &McpRemoteId,
        dry_run: bool,
    ) -> Result<McpRemoteDefinition, RegistryError> {
        self.mutate(dry_run, |config| {
            if crate::vault_remotes::is_vault_remote(config, id.as_str()) {
                return Err(RegistryError::InvalidMcpRemote(format!(
                    "remote `{id}` comes from the vault's [mcp_remote]; edit that, or `mcp_remote` on its [[vault]] entry in daemon.toml"
                )));
            }
            let index = config
                .mcp_remotes
                .iter()
                .position(|remote| &remote.id == id)
                .ok_or_else(|| RegistryError::UnknownMcpRemote(id.clone()))?;
            Ok(config.mcp_remotes.remove(index))
        })
    }

    pub fn update_mcp_remote(
        &self,
        id: &McpRemoteId,
        request: UpdateMcpRemoteRequest,
        dry_run: bool,
    ) -> Result<McpRemoteDefinition, RegistryError> {
        self.mutate(dry_run, |config| {
            if crate::vault_remotes::is_vault_remote(config, id.as_str()) {
                return Err(RegistryError::InvalidMcpRemote(format!(
                    "remote `{id}` comes from the vault's [mcp_remote]; edit that, or `mcp_remote` on its [[vault]] entry in daemon.toml"
                )));
            }
            let index = config
                .mcp_remotes
                .iter()
                .position(|remote| &remote.id == id)
                .ok_or_else(|| RegistryError::UnknownMcpRemote(id.clone()))?;
            let existing = config.mcp_remotes.remove(index);
            let updated = request
                .apply(existing)
                .map_err(|error| RegistryError::InvalidMcpRemote(error.to_string()))?;
            if let Some(remote) = config
                .mcp_remotes
                .iter()
                .find(|remote| remote.bind == updated.bind)
            {
                return Err(RegistryError::DuplicateMcpRemoteBind {
                    id: remote.id.clone(),
                    bind: updated.bind,
                });
            }
            if let Some(remote) = config
                .mcp_remotes
                .iter()
                .find(|remote| remote.public_url == updated.public_url)
            {
                return Err(RegistryError::DuplicateMcpRemoteUrl {
                    id: remote.id.clone(),
                    public_url: updated.public_url,
                });
            }
            ensure_remote_wikis_registered(config, &updated)?;
            config.mcp_remotes.push(updated.clone());
            config
                .mcp_remotes
                .sort_by(|left, right| left.id.cmp(&right.id));
            Ok(updated)
        })
    }

    pub fn set_bind(&self, bind: &str, dry_run: bool) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            validate_bind(bind)?;
            config.bind = bind.to_string();
            Ok(config.clone())
        })
    }

    pub fn set_agent(
        &self,
        kind: DaemonAgentKind,
        agent: DaemonAgentConfig,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            validate_agent_config(&agent)?;
            match kind {
                DaemonAgentKind::Resolution => config.resolution_agent = Some(agent),
                DaemonAgentKind::Semantic => config.semantic_agent = Some(agent),
            }
            Ok(config.clone())
        })
    }

    pub fn clear_agent(
        &self,
        kind: DaemonAgentKind,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            match kind {
                DaemonAgentKind::Resolution => config.resolution_agent = None,
                DaemonAgentKind::Semantic => config.semantic_agent = None,
            }
            Ok(config.clone())
        })
    }

    pub fn set_auto_commit_agent(
        &self,
        agent: DaemonAutoCommitAgentConfig,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            validate_auto_commit_agent_config(&agent)?;
            config.auto_commit_agent = Some(agent);
            Ok(config.clone())
        })
    }

    pub fn clear_auto_commit_agent(&self, dry_run: bool) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            config.auto_commit_agent = None;
            Ok(config.clone())
        })
    }

    /// Configure the Telegram bot's token variable and API base, keeping
    /// its users.
    pub fn set_telegram_bot(
        &self,
        token_env: String,
        api_base: Option<String>,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            let users = config.bot.telegram.take().map_or_default(|bot| bot.users);
            let bot = DaemonTelegramBotConfig {
                token_env,
                api_base,
                users,
            };
            validate_telegram_bot_config(&bot)?;
            config.bot.telegram = Some(bot);
            Ok(config.clone())
        })
    }

    /// Transcribe voice messages with `transcription`.
    pub fn set_transcription(
        &self,
        transcription: DaemonTranscriptionConfig,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            validate_transcription_config(&transcription)?;
            config.bot.transcription = Some(transcription);
            Ok(config.clone())
        })
    }

    pub fn clear_transcription(&self, dry_run: bool) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            config.bot.transcription = None;
            Ok(config.clone())
        })
    }

    pub fn clear_telegram_bot(&self, dry_run: bool) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            config.bot.telegram = None;
            Ok(config.clone())
        })
    }

    /// Add a bot user, or replace the one with the same id.
    pub fn set_bot_user(
        &self,
        user: DaemonBotUser,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            let bot = config.bot.telegram.as_mut().ok_or_else(|| {
                RegistryError::InvalidDaemonSetting(
                    "configure the Telegram bot first (`vulcan daemon config set-telegram-bot`)"
                        .to_string(),
                )
            })?;
            for vault in &user.vaults {
                if !config.vaults.iter().any(|wiki| &wiki.id == vault) {
                    return Err(RegistryError::InvalidDaemonSetting(format!(
                        "bot user vault `{vault}` is not registered"
                    )));
                }
            }
            bot.users
                .retain(|existing| existing.telegram_id != user.telegram_id);
            bot.users.push(user);
            bot.users.sort_by_key(|user| user.telegram_id);
            validate_telegram_bot_config(bot)?;
            Ok(config.clone())
        })
    }

    pub fn remove_bot_user(
        &self,
        telegram_id: i64,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            let bot = config.bot.telegram.as_mut().ok_or_else(|| {
                RegistryError::InvalidDaemonSetting("no Telegram bot is configured".to_string())
            })?;
            let before = bot.users.len();
            bot.users.retain(|user| user.telegram_id != telegram_id);
            if bot.users.len() == before {
                return Err(RegistryError::InvalidDaemonSetting(format!(
                    "no bot user with Telegram id {telegram_id}"
                )));
            }
            Ok(config.clone())
        })
    }

    pub fn set_conflict_worker(
        &self,
        worker: DaemonConflictWorkerConfig,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            validate_conflict_worker_config(&worker)?;
            config.conflict_worker = Some(worker);
            Ok(config.clone())
        })
    }

    pub fn clear_conflict_worker(&self, dry_run: bool) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            config.conflict_worker = None;
            Ok(config.clone())
        })
    }

    pub fn set_desktop_notifications(
        &self,
        enabled: bool,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.set_desktop_notification_policy(Some(enabled), None, None, None, dry_run)
    }

    pub fn set_desktop_notification_policy(
        &self,
        enabled: Option<bool>,
        mode: Option<NetworkNotificationMode>,
        count: Option<u32>,
        minutes: Option<u32>,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.set_notification_policy(
            NotificationPolicyChange {
                desktop: enabled,
                network_mode: mode,
                network_failure_count: count,
                network_failure_minutes: minutes,
                ..NotificationPolicyChange::default()
            },
            dry_run,
        )
    }

    pub fn set_notification_policy(
        &self,
        change: NotificationPolicyChange,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            let notifications = &mut config.notifications;
            if let Some(enabled) = change.desktop {
                notifications.desktop = enabled;
            }
            if let Some(mode) = change.network_mode {
                notifications.network_mode = mode;
            }
            if let Some(count) = change.network_failure_count {
                notifications.network_failure_count = count;
            }
            if let Some(minutes) = change.network_failure_minutes {
                notifications.network_failure_minutes = minutes;
            }
            if let Some(minutes) = change.transient_minutes {
                notifications.transient_minutes = minutes;
            }
            if let Some(reminders) = change.reminders {
                notifications.reminders = reminders;
            }
            validate_notification_config(notifications)?;
            Ok(config.clone())
        })
    }

    pub fn set_notification_webhook(
        &self,
        webhook: DaemonWebhookNotificationConfig,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            validate_webhook(&webhook)?;
            remove_notification_sink(&mut config.notifications, &webhook.name);
            config.notifications.webhooks.push(webhook);
            config
                .notifications
                .webhooks
                .sort_by(|left, right| left.name.cmp(&right.name));
            validate_notification_config(&config.notifications)?;
            Ok(config.clone())
        })
    }

    pub fn set_notification_command(
        &self,
        command: DaemonCommandNotificationConfig,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            validate_notification_command(&command)?;
            remove_notification_sink(&mut config.notifications, &command.name);
            config.notifications.commands.push(command);
            config
                .notifications
                .commands
                .sort_by(|left, right| left.name.cmp(&right.name));
            validate_notification_config(&config.notifications)?;
            Ok(config.clone())
        })
    }

    pub fn remove_notification_sink(
        &self,
        name: &str,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            validate_notification_name(name)?;
            if !remove_notification_sink(&mut config.notifications, name) {
                return Err(RegistryError::InvalidDaemonSetting(format!(
                    "notification sink `{name}` does not exist"
                )));
            }
            Ok(config.clone())
        })
    }

    pub fn set_automatic_sync_policy(
        &self,
        policy: vulcan_app::background_policy::BackgroundPolicy,
        dry_run: bool,
    ) -> Result<DaemonConfig, RegistryError> {
        self.mutate(dry_run, |config| {
            config.automatic_sync = policy;
            Ok(config.clone())
        })
    }

    /// Remembers `path` (canonicalized) as a directory to scan for vaults.
    /// Adding one that is already remembered changes nothing.
    pub fn add_scan_dir(&self, path: &Path, dry_run: bool) -> Result<PathBuf, RegistryError> {
        let path = canonical_directory(path)?;
        self.mutate(dry_run, |config| {
            if !config.scan_dirs.contains(&path) {
                config.scan_dirs.push(path.clone());
                config.scan_dirs.sort();
            }
            Ok(path)
        })
    }

    /// Forgets a remembered scan directory, named as stored or by any path
    /// that resolves to it (so one that no longer exists can still go).
    pub fn remove_scan_dir(&self, path: &Path, dry_run: bool) -> Result<PathBuf, RegistryError> {
        let canonical = fs::canonicalize(path).ok();
        self.mutate(dry_run, |config| {
            let position = config
                .scan_dirs
                .iter()
                .position(|dir| dir == path || canonical.as_ref() == Some(dir))
                .ok_or_else(|| {
                    RegistryError::InvalidDaemonSetting(format!(
                        "{} is not a remembered scan directory",
                        path.display()
                    ))
                })?;
            Ok(config.scan_dirs.remove(position))
        })
    }

    fn mutate<T>(
        &self,
        dry_run: bool,
        operation: impl FnOnce(&mut DaemonConfig) -> Result<T, RegistryError>,
    ) -> Result<T, RegistryError> {
        self.mutate_with_identities(dry_run, |config, _| operation(config))
    }

    /// [`Self::mutate`] for operations that also change stored identities,
    /// written under the same lock as the configuration.
    fn mutate_with_identities<T>(
        &self,
        dry_run: bool,
        operation: impl FnOnce(&mut DaemonConfig, &mut Identities) -> Result<T, RegistryError>,
    ) -> Result<T, RegistryError> {
        let _lock = RegistryLock::acquire(&self.path)?;
        let before = self.load_snapshot_with(false, true)?;
        let mut config = before.clone();
        let identities_path = config_file::identities_path(&self.path);
        let (_, mut identities) = parse_both(
            &self.path,
            None,
            read_optional(&identities_path)?.as_deref(),
        )?;
        let stored = identities.clone();
        let result = operation(&mut config, &mut identities)?;
        validate_daemon_config(&config)?;
        if !dry_run {
            let existing = read_optional(&self.path)?;
            check_managed(
                &self.path,
                existing.as_deref(),
                &crate::vault_remotes::declared_only(&before),
                &crate::vault_remotes::declared_only(&config),
            )?;
            if record_identities(&mut identities, &config) || identities != stored {
                write_identities(&identities_path, &identities)?;
            }
            save_config(
                &self.path,
                existing.as_deref(),
                &crate::vault_remotes::declared_only(&config),
            )?;
            self.snapshot
                .lock()
                .expect("registry snapshot lock")
                .checked = None;
        }
        Ok(result)
    }
}

fn validate_daemon_config(config: &DaemonConfig) -> Result<(), RegistryError> {
    for wiki in &config.vaults {
        match (wiki.profile, wiki.profile_version) {
            (ManagedDirectoryProfile::Knowledge, None | Some(1))
            | (ManagedDirectoryProfile::FilesOnly, Some(1)) => {}
            (ManagedDirectoryProfile::FilesOnly, None) => {
                return Err(RegistryError::InvalidDaemonSetting(format!(
                    "files-only wiki `{}` has no capability profile version; re-register or set its profile explicitly",
                    wiki.id
                )));
            }
            (_, Some(version)) => {
                return Err(RegistryError::InvalidDaemonSetting(format!(
                    "wiki `{}` uses unsupported managed-directory profile version {version}; supported version is {MANAGED_DIRECTORY_PROFILE_VERSION}",
                    wiki.id
                )));
            }
        }
    }
    validate_bind(&config.bind)?;
    if let Some(dir) = config.scan_dirs.iter().find(|dir| !dir.is_absolute()) {
        return Err(RegistryError::InvalidDaemonSetting(format!(
            "scan directory `{}` must be an absolute path",
            dir.display()
        )));
    }
    if let Some(agent) = &config.resolution_agent {
        validate_agent_config(agent)?;
    }
    if let Some(agent) = &config.semantic_agent {
        validate_agent_config(agent)?;
    }
    if let Some(worker) = &config.conflict_worker {
        validate_conflict_worker_config(worker)?;
    }
    if let Some(agent) = &config.auto_commit_agent {
        validate_auto_commit_agent_config(agent)?;
    }
    validate_worker_profiles(config)?;
    validate_notification_config(&config.notifications)?;
    validate_mcp_remotes(config)?;
    if let Some(bot) = &config.bot.telegram {
        validate_telegram_bot_config(bot)?;
    }
    if let Some(transcription) = &config.bot.transcription {
        validate_transcription_config(transcription)?;
    }
    Ok(())
}

fn validate_transcription_config(
    transcription: &DaemonTranscriptionConfig,
) -> Result<(), RegistryError> {
    validate_service_base_url(&transcription.base_url, "transcription base URL")?;
    let model = transcription.model.trim();
    if model.is_empty() || model.len() > 128 || model.chars().any(char::is_control) {
        return Err(RegistryError::InvalidDaemonSetting(
            "transcription model must be a non-empty name of at most 128 characters".to_string(),
        ));
    }
    if let Some(name) = &transcription.api_key_env {
        validate_environment_name(name, "transcription API key")?;
    }
    if let Some(language) = &transcription.language {
        if !(2..=3).contains(&language.len()) || !language.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(RegistryError::InvalidDaemonSetting(format!(
                "transcription language `{language}` must be an ISO-639-1 code such as `de`"
            )));
        }
    }
    Ok(())
}

/// Bot users may name vaults that were since unregistered: the bot skips
/// them at runtime, so unregistering a vault is never blocked by the bot.
fn validate_telegram_bot_config(bot: &DaemonTelegramBotConfig) -> Result<(), RegistryError> {
    validate_environment_name(&bot.token_env, "Telegram bot token")?;
    if let Some(api_base) = &bot.api_base {
        validate_service_base_url(api_base, "Telegram bot API base")?;
    }
    let mut ids = BTreeSet::new();
    for user in &bot.users {
        if user.telegram_id <= 0 {
            return Err(RegistryError::InvalidDaemonSetting(format!(
                "bot user id {} must be a positive Telegram user id",
                user.telegram_id
            )));
        }
        if !ids.insert(user.telegram_id) {
            return Err(RegistryError::InvalidDaemonSetting(format!(
                "bot user {} is listed twice",
                user.telegram_id
            )));
        }
        if user.vaults.is_empty() {
            return Err(RegistryError::InvalidDaemonSetting(format!(
                "bot user {} needs at least one vault",
                user.telegram_id
            )));
        }
        if user.vaults.iter().collect::<BTreeSet<_>>().len() != user.vaults.len() {
            return Err(RegistryError::InvalidDaemonSetting(format!(
                "bot user {} lists a vault twice",
                user.telegram_id
            )));
        }
        if let Some(default_vault) = &user.default_vault {
            if !user.vaults.contains(default_vault) {
                return Err(RegistryError::InvalidDaemonSetting(format!(
                    "bot user {}'s default vault `{default_vault}` is not among their vaults",
                    user.telegram_id
                )));
            }
        }
        if let Some(digest) = &user.digest {
            if jiff::civil::Time::strptime("%H:%M", digest).is_err() {
                return Err(RegistryError::InvalidDaemonSetting(format!(
                    "bot user {}'s digest time `{digest}` must be HH:MM",
                    user.telegram_id
                )));
            }
        }
        if let Some(span) = &user.quiet_hours {
            if parse_quiet_hours(span).is_none() {
                return Err(RegistryError::InvalidDaemonSetting(format!(
                    "bot user {}'s quiet hours `{span}` must be HH:MM-HH:MM with different ends",
                    user.telegram_id
                )));
            }
        }
        let valid_profile = !user.profile.is_empty()
            && user.profile.len() <= 64
            && user
                .profile
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        if !valid_profile {
            return Err(RegistryError::InvalidDaemonSetting(format!(
                "bot user {} has an invalid permission profile name `{}`",
                user.telegram_id, user.profile
            )));
        }
    }
    Ok(())
}

/// A service base URL: HTTPS, or HTTP to a loopback host, with a host and no
/// credentials, query, or fragment.
fn validate_service_base_url(value: &str, label: &str) -> Result<(), RegistryError> {
    let url = reqwest::Url::parse(value).map_err(|error| {
        RegistryError::InvalidDaemonSetting(format!("{label} `{value}` is invalid: {error}"))
    })?;
    if url.as_str().len() > 2048
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(RegistryError::InvalidDaemonSetting(format!(
            "{label} must be a bounded host URL without credentials, query, or fragment"
        )));
    }
    let loopback_http = url.scheme() == "http"
        && (url.host_str() == Some("localhost")
            || url
                .host_str()
                .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
                .and_then(|host| host.parse::<std::net::IpAddr>().ok())
                .is_some_and(|address| address.is_loopback()));
    if url.scheme() != "https" && !loopback_http {
        return Err(RegistryError::InvalidDaemonSetting(format!(
            "{label} must use HTTPS or loopback HTTP"
        )));
    }
    Ok(())
}

fn validate_worker_profiles(config: &DaemonConfig) -> Result<(), RegistryError> {
    for (worker, wikis) in config
        .conflict_worker
        .iter()
        .map(|worker| ("conflict", worker.wikis.as_slice()))
    {
        for id in wikis {
            if config
                .vaults
                .iter()
                .any(|wiki| &wiki.id == id && wiki.profile == ManagedDirectoryProfile::FilesOnly)
            {
                return Err(RegistryError::InvalidDaemonSetting(format!(
                    "{worker} worker cannot include files-only wiki `{id}`; switch it to the knowledge profile or remove it from the worker"
                )));
            }
        }
    }
    Ok(())
}

fn validate_mcp_remotes(config: &DaemonConfig) -> Result<(), RegistryError> {
    if config.mcp_remotes.len() > 32 {
        return Err(RegistryError::InvalidMcpRemote(
            "at most 32 named remotes may be configured".to_string(),
        ));
    }
    let mut ids = BTreeSet::new();
    let mut instance_ids = BTreeSet::new();
    let mut binds = BTreeSet::new();
    let mut public_urls = BTreeSet::new();
    for remote in &config.mcp_remotes {
        validate_mcp_remote_definition(remote)
            .map_err(|error| RegistryError::InvalidMcpRemote(error.to_string()))?;
        ensure_remote_wikis_registered(config, remote)?;
        if !ids.insert(&remote.id) {
            return Err(RegistryError::DuplicateMcpRemoteId(remote.id.clone()));
        }
        if !instance_ids.insert(remote.instance_id) {
            return Err(RegistryError::InvalidMcpRemote(format!(
                "duplicate instance ID {}",
                remote.instance_id
            )));
        }
        if !binds.insert(&remote.bind) {
            return Err(RegistryError::InvalidMcpRemote(format!(
                "duplicate bind address `{}`",
                remote.bind
            )));
        }
        if !public_urls.insert(&remote.public_url) {
            return Err(RegistryError::InvalidMcpRemote(format!(
                "duplicate public URL `{}`",
                remote.public_url
            )));
        }
    }
    Ok(())
}

fn ensure_remote_wikis_registered(
    config: &DaemonConfig,
    remote: &McpRemoteDefinition,
) -> Result<(), RegistryError> {
    for vault in &remote.vaults {
        if !config.vaults.iter().any(|wiki| wiki.id == vault.wiki_id) {
            return Err(RegistryError::InvalidMcpRemote(format!(
                "remote `{}` references unregistered wiki `{}`",
                remote.id, vault.wiki_id
            )));
        }
    }
    Ok(())
}

fn validate_notification_config(config: &DaemonNotificationConfig) -> Result<(), RegistryError> {
    if !(2..=100).contains(&config.network_failure_count) {
        return Err(RegistryError::InvalidDaemonSetting(
            "network notification failure count must be between 2 and 100".to_string(),
        ));
    }
    if !(1..=1440).contains(&config.network_failure_minutes) {
        return Err(RegistryError::InvalidDaemonSetting(
            "network notification duration must be between 1 and 1440 minutes".to_string(),
        ));
    }
    if !(1..=1440).contains(&config.transient_minutes) {
        return Err(RegistryError::InvalidDaemonSetting(
            "transient sync problems must last between 1 and 1440 minutes before they notify"
                .to_string(),
        ));
    }
    if config.webhooks.len() + config.commands.len() > 16 {
        return Err(RegistryError::InvalidDaemonSetting(
            "at most 16 notification sinks may be configured".to_string(),
        ));
    }
    let mut names = BTreeSet::new();
    for webhook in &config.webhooks {
        validate_webhook(webhook)?;
        if !names.insert(&webhook.name) {
            return Err(RegistryError::InvalidDaemonSetting(format!(
                "duplicate notification sink `{}`",
                webhook.name
            )));
        }
    }
    for command in &config.commands {
        validate_notification_command(command)?;
        if !names.insert(&command.name) {
            return Err(RegistryError::InvalidDaemonSetting(format!(
                "duplicate notification sink `{}`",
                command.name
            )));
        }
    }
    if let Some(email) = &config.email {
        email.validate().map_err(|error| {
            RegistryError::InvalidDaemonSetting(format!("[notifications.email]: {error}"))
        })?;
    }
    if let Some(home_assistant) = &config.home_assistant {
        home_assistant.validate().map_err(|error| {
            RegistryError::InvalidDaemonSetting(format!("[notifications.home_assistant]: {error}"))
        })?;
    }
    if let Some(forward) = &config.forward {
        validate_forward(forward)?;
    }
    Ok(())
}

fn validate_forward(forward: &DaemonForwardConfig) -> Result<(), RegistryError> {
    let invalid = |message: &str| {
        Err(RegistryError::InvalidDaemonSetting(format!(
            "[notifications.forward]: {message}"
        )))
    };
    if WikiId::parse(forward.vault.clone()).is_err() {
        return invalid("`vault` must be the collector vault's ID");
    }
    if forward.heartbeat_minutes > vulcan_app::notify::devices::MAX_HEARTBEAT_MINUTES {
        return invalid("`heartbeat_minutes` is at most 1440 (0 turns heartbeats off)");
    }
    validate_environment_name(&forward.token_env, "forward token")?;
    // The endpoint must pass the rules of a webhook URL.
    validate_webhook(&forward.webhook()).map_err(|error| {
        RegistryError::InvalidDaemonSetting(format!(
            "[notifications.forward]: `endpoint` is not usable: {error}"
        ))
    })
}

fn validate_notification_name(name: &str) -> Result<(), RegistryError> {
    WikiId::parse(name.to_string()).map(|_| ()).map_err(|_| {
        RegistryError::InvalidDaemonSetting(format!(
            "notification sink name `{name}` must use wiki-ID syntax"
        ))
    })
}

fn validate_webhook(webhook: &DaemonWebhookNotificationConfig) -> Result<(), RegistryError> {
    validate_notification_name(&webhook.name)?;
    let url = reqwest::Url::parse(&webhook.url).map_err(|error| {
        RegistryError::InvalidDaemonSetting(format!(
            "notification webhook `{}` has an invalid URL: {error}",
            webhook.name
        ))
    })?;
    if url.as_str().len() > 2048
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(RegistryError::InvalidDaemonSetting(format!(
            "notification webhook `{}` must have a bounded host URL without credentials, query, or fragment",
            webhook.name
        )));
    }
    let loopback_http = url.scheme() == "http"
        && (url.host_str() == Some("localhost")
            || url
                .host_str()
                .and_then(|host| host.parse::<std::net::IpAddr>().ok())
                .is_some_and(|address| address.is_loopback()));
    if url.scheme() != "https" && !loopback_http {
        return Err(RegistryError::InvalidDaemonSetting(format!(
            "notification webhook `{}` must use HTTPS or loopback HTTP",
            webhook.name
        )));
    }
    if let Some(name) = &webhook.token_env {
        validate_environment_name(name, "notification token")?;
    }
    if let Some(name) = &webhook.secret_env {
        validate_environment_name(name, "notification signing secret")?;
    }
    let hub = webhook.events.contains(&NotificationEvent::Hub);
    match (&webhook.hub_human, hub) {
        (Some(human), true) if vulcan_core::valid_hub_name(human) => {}
        (None, false) => {}
        (Some(human), true) => {
            return Err(RegistryError::InvalidDaemonSetting(format!(
                "notification webhook `{}` names hub person `{human}`, which is not a valid name",
                webhook.name
            )))
        }
        _ => {
            return Err(RegistryError::InvalidDaemonSetting(format!(
                "notification webhook `{}` needs both the `hub` event and `hub_human`, or neither",
                webhook.name
            )))
        }
    }
    validate_notification_events(&webhook.name, &webhook.events)
}

fn validate_notification_events(
    sink: &str,
    events: &[NotificationEvent],
) -> Result<(), RegistryError> {
    let unique = events.iter().collect::<BTreeSet<_>>();
    if events.is_empty() || unique.len() != events.len() {
        return Err(RegistryError::InvalidDaemonSetting(format!(
            "notification sink `{sink}` must list each event it receives once, and at least one"
        )));
    }
    Ok(())
}

fn validate_notification_command(
    command: &DaemonCommandNotificationConfig,
) -> Result<(), RegistryError> {
    if command.events.contains(&NotificationEvent::Hub) {
        return Err(RegistryError::InvalidDaemonSetting(format!(
            "notification command `{}` cannot receive hub events; use a webhook",
            command.name
        )));
    }
    validate_notification_name(&command.name)?;
    if !command.program.is_absolute() {
        return Err(RegistryError::InvalidDaemonSetting(format!(
            "notification command `{}` must use an absolute program path",
            command.name
        )));
    }
    if command.args.len() > 32
        || command
            .args
            .iter()
            .any(|argument| argument.len() > 1024 || argument.bytes().any(|byte| byte == 0))
    {
        return Err(RegistryError::InvalidDaemonSetting(format!(
            "notification command `{}` may have at most 32 bounded arguments without NUL bytes",
            command.name
        )));
    }
    validate_notification_events(&command.name, &command.events)
}

fn remove_notification_sink(config: &mut DaemonNotificationConfig, name: &str) -> bool {
    let before = config.webhooks.len() + config.commands.len();
    config.webhooks.retain(|sink| sink.name != name);
    config.commands.retain(|sink| sink.name != name);
    before != config.webhooks.len() + config.commands.len()
}

fn validate_auto_commit_agent_config(
    agent: &DaemonAutoCommitAgentConfig,
) -> Result<(), RegistryError> {
    if agent.wikis.is_empty() {
        return Err(RegistryError::InvalidDaemonSetting(
            "auto-commit agent consent requires at least one explicit wiki".to_string(),
        ));
    }
    if agent.wikis.iter().collect::<BTreeSet<_>>().len() != agent.wikis.len() {
        return Err(RegistryError::InvalidDaemonSetting(
            "auto-commit agent wiki IDs must be unique".to_string(),
        ));
    }
    Ok(())
}

fn validate_conflict_worker_config(
    worker: &DaemonConflictWorkerConfig,
) -> Result<(), RegistryError> {
    if worker.wikis.is_empty() {
        return Err(RegistryError::InvalidDaemonSetting(
            "conflict worker requires at least one explicit wiki".to_string(),
        ));
    }
    let unique = worker.wikis.iter().collect::<BTreeSet<_>>();
    if unique.len() != worker.wikis.len() {
        return Err(RegistryError::InvalidDaemonSetting(
            "conflict worker wiki IDs must be unique".to_string(),
        ));
    }
    if !(1..=3_600).contains(&worker.poll_seconds) {
        return Err(RegistryError::InvalidDaemonSetting(
            "conflict worker poll interval must be between 1 and 3600 seconds".to_string(),
        ));
    }
    Ok(())
}

fn validate_bind(bind: &str) -> Result<(), RegistryError> {
    let address = bind.parse::<SocketAddr>().map_err(|error| {
        RegistryError::InvalidDaemonSetting(format!("bind address `{bind}` is invalid: {error}"))
    })?;
    if !address.ip().is_loopback() {
        return Err(RegistryError::InvalidDaemonSetting(format!(
            "bind address must be loopback, got `{address}`"
        )));
    }
    Ok(())
}

fn validate_agent_config(agent: &DaemonAgentConfig) -> Result<(), RegistryError> {
    let base_url = agent.base_url.as_str();
    let scheme_length = if base_url.starts_with("https://") {
        8
    } else if base_url.starts_with("http://") {
        7
    } else {
        return Err(RegistryError::InvalidDaemonSetting(
            "agent base URL must use http:// or https://".to_string(),
        ));
    };
    if base_url.len() > 2048
        || base_url[scheme_length..]
            .split('/')
            .next()
            .is_none_or(|authority| authority.is_empty() || authority.contains('@'))
        || base_url
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
    {
        return Err(RegistryError::InvalidDaemonSetting(
            "agent base URL must be bounded, have a host, and contain no credentials or whitespace"
                .to_string(),
        ));
    }
    if agent.model.is_empty()
        || agent.model.len() > 256
        || agent.model.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(RegistryError::InvalidDaemonSetting(
            "agent model must contain 1-256 non-control bytes".to_string(),
        ));
    }
    if let Some(name) = &agent.api_key_env {
        validate_environment_name(name, "agent API-key")?;
    }
    Ok(())
}

fn validate_environment_name(name: &str, label: &str) -> Result<(), RegistryError> {
    let valid = !name.is_empty()
        && name.len() <= 128
        && name.bytes().enumerate().all(|(index, byte)| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => true,
            b'0'..=b'9' => index > 0,
            _ => false,
        });
    if valid {
        Ok(())
    } else {
        Err(RegistryError::InvalidDaemonSetting(format!(
            "{label} environment variable `{name}` is invalid"
        )))
    }
}

/// Resolves the directory named at registration to the vault it holds and
/// the enclosing Git work tree when that differs. A `.vulcan.toml` pointer in
/// the named directory (a repository root) selects the vault it names; a
/// named vault nested in a repository records the repository's work tree.
pub(crate) fn resolve_registered_vault(
    named: &Path,
) -> Result<(PathBuf, Option<PathBuf>), RegistryError> {
    let named = canonical_directory(named)?;
    let resolved = vulcan_core::vault_discovery::resolve_named_vault(&named)
        .map_err(|error| RegistryError::InvalidVaultPointer(error.to_string()))?;
    let path = canonical_directory(&resolved.root)?;
    let work_tree = if path == named {
        vulcan_core::vault_discovery::enclosing_git_work_tree(&path).filter(|root| root != &path)
    } else {
        Some(named)
    };
    Ok((path, work_tree))
}

fn canonical_directory(path: &Path) -> Result<PathBuf, RegistryError> {
    let canonical = fs::canonicalize(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            RegistryError::MissingDirectory(path.to_path_buf())
        } else {
            RegistryError::Io(error)
        }
    })?;
    if !canonical.is_dir() {
        return Err(RegistryError::MissingDirectory(path.to_path_buf()));
    }
    Ok(canonical)
}

fn validate_groups(groups: &[String]) -> Result<(), RegistryError> {
    for group in groups {
        WikiId::parse(group.clone()).map_err(|_| RegistryError::InvalidGroup(group.clone()))?;
    }
    Ok(())
}

fn parse_config(path: &Path, source: Option<&str>) -> Result<DaemonConfig, RegistryError> {
    match source {
        Some(source) => {
            let mut config: DaemonConfig =
                toml::from_str(source).map_err(|error| RegistryError::InvalidConfig {
                    path: path.to_path_buf(),
                    detail: error.to_string(),
                })?;
            // Migrate the first files-only representation (profile without a
            // version) by assigning the only supported contract. Knowledge
            // registrations intentionally remain byte-compatible with older
            // daemon configs and continue to omit both fields.
            for wiki in &mut config.vaults {
                expand_home_path(&mut wiki.path);
                if let Some(work_tree) = wiki.work_tree.as_mut() {
                    expand_home_path(work_tree);
                }
                if let Some(git_dir) = wiki.git_dir.as_mut() {
                    expand_home_path(git_dir);
                }
                if wiki.profile == ManagedDirectoryProfile::FilesOnly
                    && wiki.profile_version.is_none()
                {
                    wiki.profile_version = Some(MANAGED_DIRECTORY_PROFILE_VERSION);
                }
            }
            Ok(config)
        }
        None => Ok(DaemonConfig::default()),
    }
}

/// Expands a leading `~` so one `daemon.toml` fits devices with different
/// home directories. Saving keeps the `~/...` form (see `config_file`).
fn expand_home_path(path: &mut PathBuf) {
    if let Some(text) = path.to_str().filter(|text| text.starts_with('~')) {
        *path = vulcan_core::config::expand_home(text);
    }
}

/// Writes `daemon.toml` by merging into the existing document, so comments
/// and formatting survive. Returns the written text.
/// Refuses to edit a file that configuration management renders, unless
/// `--force-local-edit` allowed it.
fn check_managed(
    path: &Path,
    existing: Option<&str>,
    before: &DaemonConfig,
    after: &DaemonConfig,
) -> Result<(), RegistryError> {
    let declared = |config: &DaemonConfig| {
        let mut value =
            toml::Value::try_from(config).map_err(|error| RegistryError::InvalidConfig {
                path: path.to_path_buf(),
                detail: error.to_string(),
            })?;
        strip_generated_values(&mut value);
        Ok::<_, RegistryError>(value)
    };
    let warning =
        config_file::check_managed_edit(path, existing, &declared(before)?, &declared(after)?)
            .map_err(RegistryError::Managed)?;
    if let Some(warning) = warning {
        config_file::push_warning(warning);
    }
    Ok(())
}

/// Drops generated identities from a serialized config, so a snippet shows
/// only owner intent.
fn strip_generated_values(value: &mut toml::Value) {
    for (array, key) in [("vault", "registration_id"), ("mcp_remote", "instance_id")] {
        if let Some(entries) = value.get_mut(array).and_then(toml::Value::as_array_mut) {
            for entry in entries.iter_mut().filter_map(toml::Value::as_table_mut) {
                entry.remove(key);
            }
        }
    }
}

fn save_config(
    path: &Path,
    existing: Option<&str>,
    config: &DaemonConfig,
) -> Result<String, RegistryError> {
    let rendered = config_file::render_config(existing, config).map_err(|detail| {
        RegistryError::InvalidConfig {
            path: path.to_path_buf(),
            detail,
        }
    })?;
    vulcan_core::durable::replace(
        path,
        rendered.as_bytes(),
        vulcan_core::durable::Durability::Full,
    )
    .map_err(RegistryError::Io)?;
    Ok(rendered)
}

fn write_identities(path: &Path, identities: &Identities) -> Result<String, RegistryError> {
    let rendered = config_file::render_identities(identities).map_err(|detail| {
        RegistryError::InvalidConfig {
            path: path.to_path_buf(),
            detail,
        }
    })?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    vulcan_core::durable::replace(
        path,
        rendered.as_bytes(),
        vulcan_core::durable::Durability::Full,
    )
    .map_err(RegistryError::Io)?;
    Ok(rendered)
}

fn read_optional(path: &Path) -> Result<Option<String>, RegistryError> {
    match fs::read_to_string(path) {
        Ok(source) => Ok(Some(source)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(RegistryError::Io(error)),
    }
}

fn parse_both(
    path: &Path,
    source: Option<&str>,
    identities_source: Option<&str>,
) -> Result<(DaemonConfig, Identities), RegistryError> {
    let config = parse_config(path, source)?;
    let identities = config_file::parse_identities(identities_source).map_err(|detail| {
        RegistryError::InvalidConfig {
            path: config_file::identities_path(path),
            detail,
        }
    })?;
    Ok((config, identities))
}

/// Fills each declaration's identity from `identities`, taking an inline
/// identity from an older `daemon.toml` and allocating one for a new
/// declaration. Returns whether `identities` changed and must be written.
fn apply_identities(
    config: &mut DaemonConfig,
    identities: &mut Identities,
    identities_path: &Path,
) -> Result<bool, RegistryError> {
    let conflict = |kind: &str, id: &str, inline: Ulid, stored: Ulid| {
        RegistryError::InvalidConfig {
        path: identities_path.to_path_buf(),
        detail: format!(
            "{kind} `{id}` has identity {inline} in daemon.toml but {stored} in {}; remove the one in daemon.toml if {stored} is right",
            config_file::IDENTITIES_FILE
        ),
    }
    };
    let mut changed = false;
    let mut seen = BTreeSet::new();
    for wiki in &mut config.vaults {
        if !seen.insert(wiki.id.clone()) {
            return Err(RegistryError::DuplicateId(wiki.id.clone()));
        }
        let inline = wiki.registration_id;
        match identities.vaults.get(wiki.id.as_str()) {
            Some(stored) if inline.is_nil() || inline == stored.registration_id => {
                wiki.registration_id = stored.registration_id;
            }
            Some(stored) => {
                return Err(conflict(
                    "vault",
                    wiki.id.as_str(),
                    inline,
                    stored.registration_id,
                ));
            }
            None => {
                if inline.is_nil() {
                    wiki.registration_id = Ulid::new();
                }
                identities.vaults.insert(
                    wiki.id.to_string(),
                    VaultIdentity {
                        registration_id: wiki.registration_id,
                    },
                );
                changed = true;
            }
        }
    }
    for remote in &mut config.mcp_remotes {
        let inline = remote.instance_id;
        // A vault's remote records the identity this device accepts with it.
        let accepted = config
            .vault_remotes
            .iter()
            .any(|status| status.served() && status.id == remote.id.as_str())
            .then(|| match &remote.authentication {
                McpRemoteAuthentication::IndieAuth { identity } => identity.clone(),
            });
        match identities.mcp_remotes.get_mut(remote.id.as_str()) {
            Some(stored) if inline.is_nil() || inline == stored.instance_id => {
                remote.instance_id = stored.instance_id;
                if accepted.is_some() && stored.accepted_identity.is_none() {
                    stored.accepted_identity = accepted;
                    changed = true;
                }
            }
            Some(stored) => {
                return Err(conflict(
                    "named remote",
                    remote.id.as_str(),
                    inline,
                    stored.instance_id,
                ));
            }
            None => {
                if inline.is_nil() {
                    remote.instance_id = Ulid::new();
                }
                identities.mcp_remotes.insert(
                    remote.id.as_str().to_string(),
                    McpRemoteIdentity {
                        instance_id: remote.instance_id,
                        accepted_identity: accepted,
                    },
                );
                changed = true;
            }
        }
    }
    Ok(changed)
}

/// Records identities after a CLI mutation. A declaration the command
/// removed loses its identity, so registering the same ID again never
/// revives old API tokens or grants; identities of entries removed from the
/// file by hand stay until `vulcan daemon apply --prune`.
/// Records the identities of every entry in `after`. Removed entries keep
/// theirs as drift until `daemon apply --prune` or `vault remove --forget`
/// discards them.
fn record_identities(identities: &mut Identities, after: &DaemonConfig) -> bool {
    let original = identities.clone();
    for wiki in &after.vaults {
        identities.vaults.insert(
            wiki.id.to_string(),
            VaultIdentity {
                registration_id: wiki.registration_id,
            },
        );
    }
    for remote in &after.mcp_remotes {
        identities
            .mcp_remotes
            .entry(remote.id.as_str().to_string())
            .and_modify(|stored| stored.instance_id = remote.instance_id)
            .or_insert_with(|| McpRemoteIdentity {
                instance_id: remote.instance_id,
                accepted_identity: None,
            });
    }
    *identities != original
}

struct RegistryLock {
    _lock: DaemonConfigLock,
}

impl RegistryLock {
    fn acquire(config_path: &Path) -> Result<Self, RegistryError> {
        Ok(Self {
            _lock: DaemonConfigLock::acquire(config_path)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_remote::{McpRemoteAuthentication, McpRemoteVault};
    use std::fs::File;
    use tempfile::tempdir;

    #[test]
    fn shared_polling_reads_once_and_parses_only_changed_bytes() {
        let temporary = tempdir().unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry.set_bind("127.0.0.1:3210", false).unwrap();
        let notification = registry.clone();
        let baseline = registry.poll().unwrap();
        let (reads, parses) = {
            let cache = registry.snapshot.lock().unwrap();
            (cache.reads, cache.parses)
        };
        for _ in 0..60 {
            // Simulate one elapsed refresh window and both runtime consumers.
            registry.snapshot.lock().unwrap().checked = None;
            assert_eq!(registry.poll().unwrap(), baseline);
            assert_eq!(notification.poll().unwrap(), baseline);
        }
        let cache = registry.snapshot.lock().unwrap();
        assert_eq!(cache.reads - reads, 60);
        assert_eq!(cache.parses - parses, 0);
        eprintln!(
            "registry: 60 windows x 2 consumers: reads=60 (baseline 120), parses=0 (baseline 120)"
        );
    }

    // Elsewhere file stamps never prove a file unchanged, so polls read.
    #[cfg(unix)]
    #[test]
    fn polling_skips_reading_files_whose_metadata_proves_them_unchanged() {
        let temporary = tempdir().unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry.set_bind("127.0.0.1:3210", false).unwrap();
        let baseline = registry.poll().unwrap();
        // Until the files' timestamps are older than the racy window, a
        // same-size rewrite could leave them unchanged: every poll reads.
        registry.snapshot.lock().unwrap().checked = None;
        assert_eq!(registry.poll().unwrap(), baseline);
        std::thread::sleep(Duration::from_millis(2_100));
        registry.snapshot.lock().unwrap().checked = None;
        registry.poll().unwrap();
        let reads = registry.snapshot.lock().unwrap().reads;
        for _ in 0..10 {
            registry.snapshot.lock().unwrap().checked = None;
            assert_eq!(registry.poll().unwrap(), baseline);
        }
        assert_eq!(registry.snapshot.lock().unwrap().reads, reads);

        registry.set_bind("127.0.0.1:3211", false).unwrap();
        registry.snapshot.lock().unwrap().checked = None;
        assert_eq!(registry.poll().unwrap().bind, "127.0.0.1:3211");
        assert!(registry.snapshot.lock().unwrap().reads > reads);
    }

    #[test]
    fn shared_snapshot_observes_api_atomic_same_size_invalid_and_repaired_config() {
        let temporary = tempdir().unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry.set_bind("127.0.0.1:3210", false).unwrap();
        let other = registry.clone();
        registry.poll().unwrap();
        registry.set_bind("127.0.0.1:3211", false).unwrap();
        assert_eq!(other.poll().unwrap().bind, "127.0.0.1:3211");
        let source = fs::read_to_string(registry.path()).unwrap();
        let modified = fs::metadata(registry.path()).unwrap().modified().unwrap();
        fs::write(registry.path(), source.replace("3211", "3212")).unwrap();
        File::options()
            .write(true)
            .open(registry.path())
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert_eq!(
            fs::metadata(registry.path()).unwrap().modified().unwrap(),
            modified
        );
        registry.snapshot.lock().unwrap().checked = None;
        assert_eq!(other.poll().unwrap().bind, "127.0.0.1:3212");
        let mut config = other.load().unwrap();
        config.bind = "127.0.0.1:3213".into();
        save_config(
            registry.path(),
            read_optional(registry.path()).unwrap().as_deref(),
            &config,
        )
        .unwrap();
        registry.snapshot.lock().unwrap().checked = None;
        assert_eq!(other.poll().unwrap(), config);
        fs::write(registry.path(), "malformed = [").unwrap();
        assert!(registry.load().is_err());
        assert!(other.poll().is_err());
        save_config(registry.path(), None, &config).unwrap();
        assert_eq!(other.poll().unwrap(), config);
        fs::remove_file(registry.path()).unwrap();
        assert!(registry.load().unwrap().vaults.is_empty());
        assert!(other.poll().unwrap().vaults.is_empty());
    }

    fn absolute_notification_program() -> PathBuf {
        std::env::current_exe().expect("test executable path should be available")
    }

    fn request(id: &str, path: &Path) -> AddWikiRequest {
        AddWikiRequest {
            source: None,
            id: WikiId::parse(id).expect("valid ID"),
            path: path.to_path_buf(),
            profile: None,
            groups: vec!["zeta".to_string(), "daily".to_string(), "daily".to_string()],
            git_dir: None,
            permissions_profile: None,
            sync_backend: Some("git".to_string()),
            platform_profile: None,
        }
    }

    fn remote_request(
        id: &str,
        wiki_id: &str,
        bind: &str,
        public_url: &str,
    ) -> AddMcpRemoteRequest {
        AddMcpRemoteRequest {
            id: McpRemoteId::parse(id).expect("remote ID"),
            bind: bind.to_string(),
            public_url: public_url.to_string(),
            authentication: McpRemoteAuthentication::IndieAuth {
                identity: "https://identity.example.test/eric".to_string(),
            },
            vaults: vec![McpRemoteVault {
                wiki_id: WikiId::parse(wiki_id).expect("wiki ID"),
                ceiling_profile: "agent".to_string(),
                default_profile: "readonly".to_string(),
            }],
            redirect_hosts: Vec::new(),
        }
    }

    #[test]
    fn wiki_ids_are_url_safe_and_bounded() {
        for valid in ["personal", "work-2", "notes_2026", "a"] {
            assert_eq!(WikiId::parse(valid).expect("valid ID").as_str(), valid);
        }
        for invalid in ["", "Personal", "-work", "has space", "slash/wiki"] {
            assert!(WikiId::parse(invalid).is_err(), "accepted `{invalid}`");
        }
    }

    #[test]
    fn add_update_remove_round_trip_is_sorted_and_persistent() {
        let temporary = tempdir().expect("temporary directory");
        let first = temporary.path().join("first");
        let second = temporary.path().join("second");
        fs::create_dir(&first).expect("first wiki");
        fs::create_dir(&second).expect("second wiki");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));

        registry
            .add(&request("work", &second), false)
            .expect("add work");
        let personal = registry
            .add(&request("personal", &first), false)
            .expect("add personal");
        let loaded = registry.load().expect("load registry");
        assert_eq!(loaded.vaults[0].id.as_str(), "personal");
        assert_eq!(loaded.vaults[1].id.as_str(), "work");
        assert_eq!(loaded.vaults[0].groups, ["daily", "zeta"]);

        let updated = registry
            .update(
                &personal.id,
                &UpdateWikiRequest {
                    sync_backend: None,
                    groups_to_add: vec!["mobile".to_string()],
                    groups_to_remove: vec!["zeta".to_string()],
                    permissions_profile: Some(Some("readonly".to_string())),
                    sync_paused: Some(true),
                    profile: None,
                    execution_trust: None,
                    mcp_remote: None,
                },
                false,
            )
            .expect("update personal");
        assert_eq!(updated.groups, ["daily", "mobile"]);
        assert_eq!(updated.permissions_profile.as_deref(), Some("readonly"));
        assert!(updated.sync_paused);

        let removed = registry
            .remove(&personal.id, false, false)
            .expect("remove personal");
        assert_eq!(removed.registration_id, personal.registration_id);
        assert_eq!(registry.load().expect("reload").vaults.len(), 1);
        assert!(first.is_dir(), "unregistering must preserve the worktree");

        // The identity outlives the registration: adding the same ID again
        // restores it, so its tokens and remote keys keep working.
        let readded = registry
            .add(&request("personal", &first), false)
            .expect("add personal again");
        assert_eq!(readded.registration_id, personal.registration_id);
        assert_eq!(
            registry.load().expect("reload").vaults[0].registration_id,
            personal.registration_id
        );
        registry
            .remove(&personal.id, false, true)
            .expect("remove and forget personal");
        let fresh = registry
            .add(&request("personal", &first), false)
            .expect("add personal after forgetting");
        assert_ne!(fresh.registration_id, personal.registration_id);
    }

    #[test]
    fn registration_resolves_repository_pointers_and_records_the_work_tree() {
        let temporary = tempdir().expect("temporary directory");
        let repository = temporary.path().join("site");
        fs::create_dir_all(repository.join("docs")).expect("docs directory");
        fs::create_dir_all(repository.join(".git")).expect("git directory");
        fs::write(repository.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));
        let canonical_repository = fs::canonicalize(&repository).expect("repository");

        // Without a pointer, the named repository root is the vault.
        let preview = registry
            .add(&request("site", &repository), true)
            .expect("preview root registration");
        assert_eq!(preview.path, canonical_repository);
        assert_eq!(preview.work_tree, None);

        fs::write(
            repository.join(vulcan_core::vault_discovery::VAULT_POINTER_FILE_NAME),
            vulcan_core::vault_discovery::render_vault_pointer("docs"),
        )
        .expect("pointer");
        let added = registry
            .add(&request("site", &repository), false)
            .expect("pointer registration");
        assert_eq!(added.path, canonical_repository.join("docs"));
        assert_eq!(
            added.work_tree.as_deref(),
            Some(canonical_repository.as_path())
        );
        assert_eq!(added.work_tree(), canonical_repository);
        assert!(WikiRegistrationStatus::from_registration(&added).git_repository);

        // Naming the nested vault directly resolves to the same registration.
        let duplicate = registry
            .add(&request("docs", &repository.join("docs")), true)
            .expect_err("same vault");
        assert!(matches!(duplicate, RegistryError::DuplicatePath { .. }));

        fs::write(
            repository.join(vulcan_core::vault_discovery::VAULT_POINTER_FILE_NAME),
            "vault = \"../elsewhere\"\n",
        )
        .expect("invalid pointer");
        let invalid = registry
            .add(&request("broken", &repository), true)
            .expect_err("invalid pointer");
        assert!(matches!(invalid, RegistryError::InvalidVaultPointer(_)));
    }

    #[test]
    fn nested_vault_registered_directly_records_the_enclosing_work_tree() {
        let temporary = tempdir().expect("temporary directory");
        let repository = temporary.path().join("code");
        fs::create_dir_all(repository.join("notes")).expect("notes directory");
        fs::write(repository.join(".git"), "gitdir: /elsewhere/code.git\n").expect("git file");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));

        let added = registry
            .add(&request("notes", &repository.join("notes")), false)
            .expect("nested registration");

        let canonical_repository = fs::canonicalize(&repository).expect("repository");
        assert_eq!(added.path, canonical_repository.join("notes"));
        assert_eq!(added.work_tree(), canonical_repository);
        let reloaded = registry.load().expect("reload");
        assert_eq!(reloaded.vaults[0].work_tree, added.work_tree);
    }

    #[test]
    fn legacy_registration_defaults_to_knowledge_and_files_only_is_explicit() {
        let temporary = tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault directory");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));
        let added = registry
            .add(&request("vault", &vault), false)
            .expect("add legacy knowledge registration");
        assert_eq!(added.profile, ManagedDirectoryProfile::Knowledge);
        assert!(added.capabilities().markdown_index);
        let json = serde_json::to_value(&added).expect("registration JSON");
        assert!(
            json.get("profile").is_none(),
            "legacy JSON remains unchanged"
        );

        let updated = registry
            .update(
                &added.id,
                &UpdateWikiRequest {
                    sync_backend: None,
                    groups_to_add: Vec::new(),
                    groups_to_remove: Vec::new(),
                    permissions_profile: None,
                    sync_paused: None,
                    profile: Some(ManagedDirectoryProfile::FilesOnly),
                    execution_trust: None,
                    mcp_remote: None,
                },
                false,
            )
            .expect("select files-only profile");
        let capabilities = updated.capabilities();
        assert_eq!(
            capabilities.profile_version,
            MANAGED_DIRECTORY_PROFILE_VERSION
        );
        assert!(!capabilities.markdown_index);
        assert!(!capabilities.knowledge_services);
        assert!(!capabilities.scripts);
        assert!(!capabilities.agent_resolution);
        assert_eq!(
            serde_json::to_value(&updated).expect("files-only registration JSON")["profile"],
            "files_only"
        );
        assert_eq!(
            serde_json::to_value(&updated).expect("versioned registration JSON")["profile_version"],
            MANAGED_DIRECTORY_PROFILE_VERSION
        );
    }

    #[test]
    fn files_only_profile_cannot_be_enabled_for_configured_knowledge_workers() {
        let temporary = tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault directory");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));
        let registration = registry
            .add(&request("vault", &vault), false)
            .expect("add knowledge registration");
        registry
            .set_conflict_worker(
                DaemonConflictWorkerConfig {
                    wikis: vec![registration.id.clone()],
                    poll_seconds: 30,
                },
                false,
            )
            .expect("configure conflict worker");
        let before = fs::read(registry.path()).expect("capture registry before rejected update");

        let error = registry
            .update(
                &registration.id,
                &UpdateWikiRequest {
                    sync_backend: None,
                    groups_to_add: Vec::new(),
                    groups_to_remove: Vec::new(),
                    permissions_profile: None,
                    sync_paused: None,
                    profile: Some(ManagedDirectoryProfile::FilesOnly),
                    execution_trust: None,
                    mcp_remote: None,
                },
                false,
            )
            .expect_err("worker incompatibility must be rejected");
        assert!(error.to_string().contains("conflict worker"));
        assert_eq!(
            fs::read(registry.path()).expect("re-read registry after rejected update"),
            before,
            "a rejected capability change must not partially mutate persisted state"
        );
        assert_eq!(
            registry
                .show(&registration.id)
                .expect("show")
                .registration
                .profile,
            ManagedDirectoryProfile::Knowledge
        );
    }

    #[test]
    fn legacy_files_only_config_migrates_and_knowledge_config_rolls_back_unchanged() {
        let temporary = tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault directory");
        let config_path = temporary.path().join("daemon.toml");
        let registry = WikiRegistry::at(config_path.clone());
        let id = Ulid::new();
        let windows_path = r"C:\Users\Runner\vault";
        let encoded_windows_path = toml::Value::String(windows_path.to_string()).to_string();
        let parsed: toml::Value = toml::from_str(&format!("path = {encoded_windows_path}"))
            .expect("Windows paths must be escaped in TOML fixtures");
        assert_eq!(parsed["path"].as_str(), Some(windows_path));
        let encoded_path = toml::Value::String(vault.to_string_lossy().into_owned()).to_string();
        fs::write(
            &config_path,
            format!(
                r#"device_id = "{}"
bind = "127.0.0.1:3210"

[[vault]]
id = "archive"
registration_id = "{}"
path = {}
profile = "files_only"
"#,
                Ulid::new(),
                id,
                encoded_path
            ),
        )
        .expect("write pre-versioned files-only registry");

        let migrated = registry
            .show(&WikiId::parse("archive").expect("wiki id"))
            .expect("load legacy files-only config");
        assert_eq!(
            migrated.registration.profile_version,
            Some(MANAGED_DIRECTORY_PROFILE_VERSION)
        );
        assert_eq!(
            migrated
                .capabilities
                .expect("files-only capabilities")
                .profile_version,
            1
        );

        registry
            .add(
                &request("knowledge", &temporary.path().join("knowledge")),
                true,
            )
            .expect_err("nonexistent path must fail without config mutation");
        let legacy_text = fs::read_to_string(&config_path).expect("registry text");
        assert!(
            !legacy_text.contains("profile_version"),
            "migration remains read-only until a successful config write"
        );

        let knowledge_path = temporary.path().join("knowledge");
        fs::create_dir(&knowledge_path).expect("knowledge directory");
        registry
            .add(&request("knowledge", &knowledge_path), false)
            .expect("add knowledge wiki");
        let saved = fs::read_to_string(&config_path).expect("saved registry");
        assert!(
            saved.contains("profile_version = 1"),
            "files-only policy version is persisted on the next write"
        );
        let loaded = registry
            .show(&WikiId::parse("knowledge").expect("wiki id"))
            .expect("knowledge wiki");
        let knowledge_json = serde_json::to_value(loaded).expect("knowledge status JSON");
        assert!(knowledge_json.get("profile").is_none());
        assert!(knowledge_json.get("profile_version").is_none());
        assert!(knowledge_json.get("materialization").is_none());
    }

    #[test]
    fn unsupported_profile_versions_and_partial_materialization_fail_before_write() {
        let temporary = tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault directory");
        let config_path = temporary.path().join("daemon.toml");
        let registry = WikiRegistry::at(config_path.clone());
        registry
            .add(&request("archive", &vault), false)
            .expect("register wiki");
        let mut config = fs::read_to_string(&config_path).expect("registry text");
        config.push('\n');
        config.push_str("# malformed/future policy is not accepted\n");
        config = config.replace(
            "id = \"archive\"",
            "id = \"archive\"\nprofile = \"files_only\"\nprofile_version = 99",
        );
        fs::write(&config_path, &config).expect("write unsupported future profile");
        let before = fs::read(&config_path).expect("capture future config");
        let error = registry
            .load()
            .expect_err("future profile version must fail closed");
        assert!(error
            .to_string()
            .contains("unsupported managed-directory profile version 99"));
        assert_eq!(
            fs::read(&config_path).expect("verify config was not rewritten"),
            before
        );

        assert_eq!(
            fs::read(&config_path).expect("config remains intact"),
            before
        );

        let unsupported = r#"materialization = "sparse""#;
        let error = toml::from_str::<MaterializationProfile>(unsupported)
            .expect_err("sparse materialization is not implemented by this profile");
        assert!(error.to_string().contains("unknown variant"));
    }

    #[test]
    fn git_is_optional_for_registration_but_git_metadata_requires_a_backend() {
        let temporary = tempdir().expect("temporary directory");
        let wiki = temporary.path().join("wiki");
        fs::create_dir(&wiki).expect("wiki directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));

        let mut request_without_git = request("archive", &wiki);
        request_without_git.sync_backend = Some("none".to_string());
        let registration = registry
            .add(&request_without_git, false)
            .expect("register directory without initializing Git");
        assert_eq!(registration.sync_backend.as_deref(), Some("none"));
        assert!(!wiki.join(".git").exists());
        assert!(!wiki.join(".vulcan/cache.db").exists());

        let mut incompatible = request("other", &wiki);
        incompatible.sync_backend = Some("none".to_string());
        incompatible.git_dir = Some(wiki.clone());
        assert!(registry
            .add(&incompatible, false)
            .expect_err("detached Git metadata requires an enabled backend")
            .to_string()
            .contains("requires an enabled Git sync backend"));
        assert_eq!(registry.load().expect("reload registry").vaults.len(), 1);
    }

    #[test]
    fn dry_run_validates_but_does_not_create_registry_state() {
        let temporary = tempdir().expect("temporary directory");
        let wiki = temporary.path().join("wiki");
        fs::create_dir(&wiki).expect("wiki directory");
        let config = temporary.path().join("config/daemon.toml");
        let registry = WikiRegistry::at(config.clone());

        let planned = registry
            .add(&request("personal", &wiki), true)
            .expect("plan add");

        assert_eq!(planned.id.as_str(), "personal");
        assert!(!config.exists());
        assert!(registry.load().expect("load empty").vaults.is_empty());
    }

    #[test]
    fn named_mcp_remotes_round_trip_with_stable_isolated_instances() {
        let temporary = tempdir().expect("temporary directory");
        let personal = temporary.path().join("personal");
        let work = temporary.path().join("work");
        fs::create_dir(&personal).expect("personal wiki");
        fs::create_dir(&work).expect("work wiki");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));
        registry
            .add(&request("personal", &personal), false)
            .expect("register personal");
        registry
            .add(&request("work", &work), false)
            .expect("register work");

        let work_remote = registry
            .add_mcp_remote(
                remote_request(
                    "work-chatgpt",
                    "work",
                    "127.0.0.1:8766",
                    "https://mcp.example.test/work",
                ),
                false,
            )
            .expect("add work remote");
        let personal_remote = registry
            .add_mcp_remote(
                remote_request(
                    "personal-chatgpt",
                    "personal",
                    "127.0.0.1:8765",
                    "https://mcp.example.test/personal",
                ),
                false,
            )
            .expect("add personal remote");

        let remotes = registry.list_mcp_remotes().expect("list remotes");
        assert_eq!(remotes[0].id.as_str(), "personal-chatgpt");
        assert_eq!(remotes[1].id.as_str(), "work-chatgpt");
        assert_ne!(personal_remote.instance_id, work_remote.instance_id);
        assert_eq!(
            registry
                .show_mcp_remote(&personal_remote.id)
                .expect("show personal")
                .public_url,
            "https://mcp.example.test/personal"
        );

        let reloaded = WikiRegistry::at(registry.path().to_path_buf());
        assert_eq!(
            reloaded
                .show_mcp_remote(&work_remote.id)
                .expect("reload work")
                .instance_id,
            work_remote.instance_id
        );
    }

    #[test]
    fn named_mcp_remote_dry_run_and_removal_preserve_vaults() {
        let temporary = tempdir().expect("temporary directory");
        let wiki = temporary.path().join("wiki");
        fs::create_dir(&wiki).expect("wiki directory");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));
        let registration = registry
            .add(&request("personal", &wiki), false)
            .expect("register wiki");
        let remote = remote_request(
            "personal-chatgpt",
            "personal",
            "127.0.0.1:8765",
            "https://mcp.example.test/personal",
        );

        let planned = registry
            .add_mcp_remote(remote.clone(), true)
            .expect("plan remote");
        assert!(registry
            .list_mcp_remotes()
            .expect("empty remotes")
            .is_empty());
        let added = registry.add_mcp_remote(remote, false).expect("add remote");
        assert!(matches!(
            registry.remove(&registration.id, false, false),
            Err(RegistryError::McpRemoteInUse { .. })
        ));
        let removal = registry
            .remove_mcp_remote(&added.id, true)
            .expect("plan removal");
        assert_eq!(removal.instance_id, added.instance_id);
        assert_eq!(planned.id, added.id);
        assert_eq!(
            registry.list_mcp_remotes().expect("remote remains").len(),
            1
        );

        registry
            .remove_mcp_remote(&added.id, false)
            .expect("remove remote");
        registry
            .remove(&registration.id, false, false)
            .expect("remove wiki after remote");
        assert!(wiki.is_dir());
    }

    #[test]
    fn named_mcp_remotes_reject_collisions_and_unregistered_wikis() {
        let temporary = tempdir().expect("temporary directory");
        let wiki = temporary.path().join("wiki");
        fs::create_dir(&wiki).expect("wiki directory");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));
        registry
            .add(&request("personal", &wiki), false)
            .expect("register wiki");
        registry
            .add_mcp_remote(
                remote_request(
                    "personal-chatgpt",
                    "personal",
                    "127.0.0.1:8765",
                    "https://mcp.example.test/personal",
                ),
                false,
            )
            .expect("add remote");

        let duplicate_bind = remote_request(
            "second",
            "personal",
            "127.0.0.1:8765",
            "https://mcp.example.test/second",
        );
        assert!(matches!(
            registry.add_mcp_remote(duplicate_bind, false),
            Err(RegistryError::DuplicateMcpRemoteBind { .. })
        ));
        let unknown_wiki = remote_request(
            "unknown-wiki",
            "missing",
            "127.0.0.1:8767",
            "https://mcp.example.test/missing",
        );
        assert!(matches!(
            registry.add_mcp_remote(unknown_wiki, false),
            Err(RegistryError::InvalidMcpRemote(_))
        ));
    }

    #[test]
    fn named_mcp_remote_updates_preserve_identity_and_are_dry_run_safe() {
        let temporary = tempdir().expect("temporary directory");
        let wiki = temporary.path().join("wiki");
        fs::create_dir(&wiki).expect("wiki directory");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));
        registry
            .add(&request("personal", &wiki), false)
            .expect("register wiki");
        let added = registry
            .add_mcp_remote(
                remote_request(
                    "personal-chatgpt",
                    "personal",
                    "127.0.0.1:8765",
                    "https://mcp.example.test/personal",
                ),
                false,
            )
            .expect("add remote");

        let preview = registry
            .update_mcp_remote(
                &added.id,
                UpdateMcpRemoteRequest {
                    bind: Some("127.0.0.1:8770".to_string()),
                    public_url: Some("https://mcp.example.test/new".to_string()),
                    ..UpdateMcpRemoteRequest::default()
                },
                true,
            )
            .expect("preview update");
        assert_eq!(preview.instance_id, added.instance_id);
        assert_eq!(preview.bind, "127.0.0.1:8770");
        assert_eq!(
            registry
                .show_mcp_remote(&added.id)
                .expect("unchanged remote")
                .bind,
            "127.0.0.1:8765"
        );

        let updated = registry
            .update_mcp_remote(
                &added.id,
                UpdateMcpRemoteRequest {
                    bind: Some("127.0.0.1:8770".to_string()),
                    ..UpdateMcpRemoteRequest::default()
                },
                false,
            )
            .expect("update remote");
        assert_eq!(updated.instance_id, added.instance_id);
        assert_eq!(updated.bind, "127.0.0.1:8770");
    }

    #[test]
    fn duplicate_ids_and_paths_are_rejected() {
        let temporary = tempdir().expect("temporary directory");
        let wiki = temporary.path().join("wiki");
        fs::create_dir(&wiki).expect("wiki directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry
            .add(&request("personal", &wiki), false)
            .expect("first add");

        assert!(matches!(
            registry.add(&request("personal", &wiki), false),
            Err(RegistryError::DuplicateId(_))
        ));
        assert!(matches!(
            registry.add(&request("other", &wiki), false),
            Err(RegistryError::DuplicatePath { .. })
        ));

        let detached_git = temporary.path().join("git");
        let first_worktree = temporary.path().join("first-worktree");
        let second_worktree = temporary.path().join("second-worktree");
        fs::create_dir(&detached_git).expect("Git directory");
        fs::create_dir(&first_worktree).expect("first worktree");
        fs::create_dir(&second_worktree).expect("second worktree");
        let mut first = request("first", &first_worktree);
        first.git_dir = Some(detached_git.clone());
        registry.add(&first, false).expect("first detached wiki");
        let mut second = request("second", &second_worktree);
        second.git_dir = Some(detached_git);
        assert!(matches!(
            registry.add(&second, false),
            Err(RegistryError::DuplicateGitDir { .. })
        ));
    }

    #[test]
    fn registrations_can_be_resolved_by_canonical_path() {
        let temporary = tempdir().expect("temporary directory");
        let wiki = temporary.path().join("wiki");
        fs::create_dir(&wiki).expect("wiki directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let registered = registry
            .add(&request("personal", &wiki), false)
            .expect("register wiki");

        assert_eq!(
            registry
                .find_by_path(&wiki.join("."))
                .expect("resolve registered path"),
            registered
        );
        assert!(matches!(
            registry.find_by_path(temporary.path()),
            Err(RegistryError::UnregisteredPath(_))
        ));
    }

    #[test]
    fn auto_commit_agent_consent_is_previewed_validated_and_clearable() {
        let temporary = tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));
        let consent = DaemonAutoCommitAgentConfig {
            wikis: vec![WikiId::parse("personal").expect("wiki ID")],
        };
        let previewed = registry
            .set_auto_commit_agent(consent.clone(), true)
            .expect("preview auto-commit agent consent");
        assert_eq!(previewed.auto_commit_agent.as_ref(), Some(&consent));
        assert!(registry
            .load()
            .expect("load after preview")
            .auto_commit_agent
            .is_none());
        registry
            .set_auto_commit_agent(consent.clone(), false)
            .expect("set auto-commit agent consent");
        let loaded = registry.load().expect("load consent");
        assert!(loaded
            .auto_commit_agent
            .as_ref()
            .is_some_and(|agent| agent.allows(&consent.wikis[0])));
        for invalid in [
            DaemonAutoCommitAgentConfig { wikis: vec![] },
            DaemonAutoCommitAgentConfig {
                wikis: vec![consent.wikis[0].clone(), consent.wikis[0].clone()],
            },
        ] {
            assert!(registry.set_auto_commit_agent(invalid, true).is_err());
        }
        assert!(registry
            .clear_auto_commit_agent(false)
            .expect("clear consent")
            .auto_commit_agent
            .is_none());
    }

    #[test]
    fn daemon_settings_are_validated_persisted_and_clearable() {
        let temporary = tempdir().expect("temporary directory");
        let config_path = temporary.path().join("config/daemon.toml");
        let registry = WikiRegistry::at(config_path.clone());
        let agent = DaemonAgentConfig {
            base_url: "https://agents.example.test/v1".to_string(),
            model: "planner-1".to_string(),
            api_key_env: Some("VULCAN_AGENT_KEY".to_string()),
        };

        let preview = registry
            .set_agent(DaemonAgentKind::Resolution, agent.clone(), true)
            .expect("preview agent");
        assert_eq!(preview.resolution_agent.as_ref(), Some(&agent));
        assert!(!config_path.exists());

        registry
            .set_bind("[::1]:4321", false)
            .expect("set loopback bind");
        registry
            .set_agent(DaemonAgentKind::Semantic, agent.clone(), false)
            .expect("set semantic agent");
        let loaded = registry.load().expect("load configured registry");
        assert_eq!(loaded.bind, "[::1]:4321");
        assert_eq!(loaded.semantic_agent.as_ref(), Some(&agent));
        assert!(loaded.resolution_agent.is_none());

        let cleared = registry
            .clear_agent(DaemonAgentKind::Semantic, false)
            .expect("clear semantic agent");
        assert!(cleared.semantic_agent.is_none());
        assert!(registry
            .load()
            .expect("load cleared registry")
            .semantic_agent
            .is_none());

        let conflict_worker = DaemonConflictWorkerConfig {
            wikis: vec![WikiId::parse("personal").expect("wiki ID")],
            poll_seconds: 15,
        };
        let configured = registry
            .set_conflict_worker(conflict_worker.clone(), false)
            .expect("set conflict worker");
        assert_eq!(configured.conflict_worker.as_ref(), Some(&conflict_worker));
        assert!(registry
            .clear_conflict_worker(false)
            .expect("clear conflict worker")
            .conflict_worker
            .is_none());

        let preview = registry
            .set_desktop_notifications(true, true)
            .expect("preview notifications");
        assert!(preview.notifications.desktop);
        assert!(
            !registry
                .load()
                .expect("preview preserves configuration")
                .notifications
                .desktop
        );
        registry
            .set_desktop_notifications(true, false)
            .expect("enable notifications");
        assert!(
            registry
                .load()
                .expect("load notifications")
                .notifications
                .desktop
        );
    }

    #[test]
    fn old_daemon_configs_default_to_log_only_notifications() {
        let config: DaemonConfig = toml::from_str(
            "device_id = \"01ARZ3NDEKTSV4RRFFQ69G5FAV\"\nbind = \"127.0.0.1:3210\"\n",
        )
        .expect("legacy daemon config");
        assert_eq!(config.notifications, DaemonNotificationConfig::default());
        assert_eq!(
            config.notifications.network_mode,
            NetworkNotificationMode::Duration
        );
        assert_eq!(config.notifications.network_failure_count, 3);
        assert_eq!(config.notifications.network_failure_minutes, 15);
        let serialized = toml::to_string(&config).expect("serialize default config");
        assert!(!serialized.contains("notifications"));
        // The unused legacy device ULID is dropped on the next save.
        assert!(!serialized.contains("device_id"));
    }

    #[test]
    fn explicit_immediate_network_mode_survives_a_save() {
        let config: DaemonConfig = toml::from_str(
            "bind = \"127.0.0.1:3210\"\n[notifications]\nnetwork_mode = \"immediate\"\n",
        )
        .expect("daemon config");
        assert_eq!(
            config.notifications.network_mode,
            NetworkNotificationMode::Immediate
        );
        let serialized = toml::to_string(&config).expect("serialize");
        assert!(serialized.contains("network_mode = \"immediate\""));
        let reloaded: DaemonConfig = toml::from_str(&serialized).expect("reload");
        assert_eq!(
            reloaded.notifications.network_mode,
            NetworkNotificationMode::Immediate
        );

        let mut duration = DaemonConfig::default();
        duration.notifications.network_mode = NetworkNotificationMode::Duration;
        assert!(!toml::to_string(&duration)
            .expect("serialize default")
            .contains("network_mode"));
    }

    #[test]
    fn desktop_network_policy_is_device_local_validated_and_previewable() {
        let temporary = tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let preview = registry
            .set_desktop_notification_policy(
                Some(true),
                Some(NetworkNotificationMode::Count),
                Some(4),
                Some(10),
                true,
            )
            .expect("preview");
        assert_eq!(
            preview.notifications.network_mode,
            NetworkNotificationMode::Count
        );
        assert_eq!(preview.notifications.network_failure_count, 4);
        assert_eq!(
            registry.load().expect("unchanged").notifications,
            DaemonNotificationConfig::default()
        );
        let applied = registry
            .set_desktop_notification_policy(
                Some(true),
                Some(NetworkNotificationMode::Duration),
                Some(4),
                Some(10),
                false,
            )
            .expect("apply");
        assert_eq!(applied.notifications.network_failure_minutes, 10);
        let policy_only = registry
            .set_desktop_notification_policy(
                None,
                Some(NetworkNotificationMode::Ignore),
                None,
                None,
                true,
            )
            .expect("policy-only preview");
        assert!(policy_only.notifications.desktop);
        assert_eq!(
            registry
                .load()
                .expect("persisted")
                .notifications
                .network_mode,
            NetworkNotificationMode::Duration
        );
        assert!(registry
            .set_desktop_notification_policy(Some(true), None, Some(1), None, true)
            .is_err());
        assert!(registry
            .set_desktop_notification_policy(Some(true), None, None, Some(1441), true)
            .is_err());
    }

    #[test]
    fn notice_policy_defaults_round_trip_and_validate() {
        let config: DaemonConfig =
            toml::from_str("bind = \"127.0.0.1:3210\"\n").expect("daemon config");
        assert_eq!(config.notifications.transient_minutes, 15);
        assert!(config.notifications.reminders);

        let temporary = tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let applied = registry
            .set_notification_policy(
                NotificationPolicyChange {
                    transient_minutes: Some(30),
                    reminders: Some(false),
                    ..NotificationPolicyChange::default()
                },
                false,
            )
            .expect("apply");
        assert_eq!(applied.notifications.transient_minutes, 30);
        assert!(!applied.notifications.reminders);
        let saved = fs::read_to_string(temporary.path().join("daemon.toml")).expect("saved");
        assert!(saved.contains("transient_minutes = 30"), "{saved}");
        assert!(saved.contains("reminders = false"), "{saved}");
        let reloaded = registry.load().expect("reload");
        assert_eq!(reloaded.notifications, applied.notifications);
        for minutes in [0, 1441] {
            assert!(registry
                .set_notification_policy(
                    NotificationPolicyChange {
                        transient_minutes: Some(minutes),
                        ..NotificationPolicyChange::default()
                    },
                    true,
                )
                .is_err());
        }
        // Back to the defaults, nothing is written out.
        let defaults = registry
            .set_notification_policy(
                NotificationPolicyChange {
                    transient_minutes: Some(15),
                    reminders: Some(true),
                    ..NotificationPolicyChange::default()
                },
                false,
            )
            .expect("defaults");
        assert_eq!(defaults.notifications, DaemonNotificationConfig::default());
    }

    #[test]
    fn notification_sinks_validate_replace_remove_and_preserve_desktop() {
        let temporary = tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry
            .set_desktop_notifications(true, false)
            .expect("desktop");
        let webhook = DaemonWebhookNotificationConfig {
            name: "primary".to_string(),
            url: "https://ntfy.example.test/vulcan".to_string(),
            format: DaemonWebhookFormat::Ntfy,
            token_env: Some("VULCAN_NTFY_TOKEN".to_string()),
            secret_env: None,
            events: vec![NotificationEvent::Sync],
            hub_human: None,
        };
        let configured = registry
            .set_notification_webhook(webhook.clone(), false)
            .expect("webhook");
        assert!(configured.notifications.desktop);
        assert_eq!(configured.notifications.webhooks, [webhook]);

        let command = DaemonCommandNotificationConfig {
            name: "primary".to_string(),
            program: absolute_notification_program(),
            args: vec!["--stdin".to_string()],
            events: vec![NotificationEvent::Sync],
        };
        let replaced = registry
            .set_notification_command(command.clone(), false)
            .expect("replace sink kind");
        assert!(replaced.notifications.webhooks.is_empty());
        assert_eq!(replaced.notifications.commands, [command]);
        let removed = registry
            .remove_notification_sink("primary", false)
            .expect("remove sink");
        assert!(removed.notifications.commands.is_empty());
        assert!(removed.notifications.desktop);
    }

    #[test]
    fn hub_webhooks_need_the_hub_event_and_a_person_together() {
        let temporary = tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let webhook =
            |events: Vec<NotificationEvent>, human: Option<&str>| DaemonWebhookNotificationConfig {
                name: "phone".to_string(),
                url: "https://ntfy.example.test/eric".to_string(),
                format: DaemonWebhookFormat::Ntfy,
                token_env: None,
                secret_env: None,
                events,
                hub_human: human.map(str::to_string),
            };
        let configured = registry
            .set_notification_webhook(webhook(vec![NotificationEvent::Hub], Some("eric")), false)
            .expect("hub webhook");
        assert_eq!(
            configured.notifications.webhooks[0].hub_human.as_deref(),
            Some("eric")
        );
        for (events, human) in [
            (vec![NotificationEvent::Hub], None),
            (vec![NotificationEvent::Sync], Some("eric")),
            (vec![NotificationEvent::Hub], Some("not a name")),
        ] {
            assert!(registry
                .set_notification_webhook(webhook(events, human), true)
                .is_err());
        }
        assert!(registry
            .set_notification_command(
                DaemonCommandNotificationConfig {
                    name: "local".to_string(),
                    program: absolute_notification_program(),
                    args: vec![],
                    events: vec![NotificationEvent::Hub],
                },
                true,
            )
            .is_err());
    }

    #[test]
    fn notification_sinks_keep_their_events_and_signing_secret_name() {
        let temporary = tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let webhook = DaemonWebhookNotificationConfig {
            name: "n8n".to_string(),
            url: "https://n8n.example.test/webhook/routes".to_string(),
            format: DaemonWebhookFormat::Json,
            token_env: None,
            secret_env: Some("VULCAN_ROUTE_HOOK_SECRET".to_string()),
            events: vec![
                NotificationEvent::IntegrationRouteCompleted,
                NotificationEvent::IntegrationRouteFailed,
            ],
            hub_human: None,
        };
        registry
            .set_notification_webhook(webhook.clone(), false)
            .expect("webhook");
        let text = fs::read_to_string(temporary.path().join("daemon.toml")).expect("daemon.toml");
        assert!(
            text.contains("secret_env = \"VULCAN_ROUTE_HOOK_SECRET\""),
            "{text}"
        );
        assert!(text.contains("events = ["), "{text}");
        assert!(text.contains("\"integration_route_failed\""), "{text}");
        assert_eq!(
            registry.load().expect("load").notifications.webhooks,
            [webhook]
        );

        // The default, sync alerts only, stays out of the file.
        registry
            .set_notification_webhook(
                DaemonWebhookNotificationConfig {
                    name: "phone".to_string(),
                    url: "https://ntfy.example.test/vulcan".to_string(),
                    format: DaemonWebhookFormat::Ntfy,
                    token_env: None,
                    secret_env: None,
                    events: vec![NotificationEvent::Sync],
                    hub_human: None,
                },
                false,
            )
            .expect("sync webhook");
        let text = fs::read_to_string(temporary.path().join("daemon.toml")).expect("daemon.toml");
        assert_eq!(text.matches("events =").count(), 1, "{text}");

        for (events, secret) in [
            (Vec::new(), None),
            (vec![NotificationEvent::Sync, NotificationEvent::Sync], None),
            (
                vec![NotificationEvent::Sync],
                Some("not a name".to_string()),
            ),
        ] {
            assert!(matches!(
                registry.set_notification_webhook(
                    DaemonWebhookNotificationConfig {
                        name: "bad".to_string(),
                        url: "https://example.test/hook".to_string(),
                        format: DaemonWebhookFormat::Json,
                        token_env: None,
                        secret_env: secret,
                        events,
                        hub_human: None,
                    },
                    true,
                ),
                Err(RegistryError::InvalidDaemonSetting(_))
            ));
        }
    }

    #[test]
    fn the_email_channel_loads_from_daemon_toml_and_is_validated() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("daemon.toml");
        fs::write(
            &path,
            r#"[notifications.email]
host = "mail.tionis.dev"
username_env = "VULCAN_SMTP_USER"
password_env = "VULCAN_SMTP_PASSWORD"
from = "Vulcan <vulcan@tionis.dev>"
"#,
        )
        .expect("daemon.toml");
        let registry = WikiRegistry::at(path.clone());
        let email = registry
            .load()
            .expect("load")
            .notifications
            .email
            .expect("email channel");
        assert_eq!(email.port, 465);
        assert_eq!(
            email.effective_security(),
            vulcan_app::notify::email::EmailSecurity::Tls
        );
        fs::write(
            &path,
            "[notifications.email]\nhost = \"mail.example.org\"\nsecurity = \"none\"\nfrom = \"v@example.org\"\n",
        )
        .expect("daemon.toml");
        assert!(matches!(
            registry.load(),
            Err(RegistryError::InvalidDaemonSetting(message)) if message.contains("loopback")
        ));
    }

    #[test]
    fn the_home_assistant_channel_loads_from_daemon_toml_and_is_validated() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("daemon.toml");
        fs::write(
            &path,
            "[notifications.home_assistant]\nurl = \"https://ha.example.org\"\n",
        )
        .expect("daemon.toml");
        let registry = WikiRegistry::at(path.clone());
        let home_assistant = registry
            .load()
            .expect("load")
            .notifications
            .home_assistant
            .expect("home assistant channel");
        assert_eq!(home_assistant.token_env, "VULCAN_HA_TOKEN");
        assert!(!home_assistant.allow_permission);
        for bad in [
            "url = \"http://ha.example.org\"",
            "url = \"https://ha.example.org\"\ntoken = \"secret\"",
        ] {
            fs::write(&path, format!("[notifications.home_assistant]\n{bad}\n")).expect("toml");
            assert!(registry.load().is_err(), "{bad}");
        }
    }

    #[test]
    fn notification_sinks_reject_credential_urls_plaintext_and_unsafe_commands() {
        let temporary = tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        for url in [
            "http://example.test/topic",
            "https://token@example.test/topic",
            "https://example.test/topic?token=secret",
        ] {
            let result = registry.set_notification_webhook(
                DaemonWebhookNotificationConfig {
                    name: "bad".to_string(),
                    url: url.to_string(),
                    format: DaemonWebhookFormat::Json,
                    token_env: None,
                    secret_env: None,
                    events: vec![NotificationEvent::Sync],
                    hub_human: None,
                },
                true,
            );
            assert!(matches!(
                result,
                Err(RegistryError::InvalidDaemonSetting(_))
            ));
        }
        assert!(matches!(
            registry.set_notification_command(
                DaemonCommandNotificationConfig {
                    name: "bad".to_string(),
                    program: PathBuf::from("nats"),
                    args: Vec::new(),
                    events: vec![NotificationEvent::Sync],
                },
                true,
            ),
            Err(RegistryError::InvalidDaemonSetting(_))
        ));
    }

    #[test]
    fn forwarding_reads_and_checks_its_section() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("daemon.toml");
        let registry = WikiRegistry::at(path.clone());
        fs::write(
            &path,
            "[notifications.forward]\nendpoint = \"https://vulcan.example.org/\"\n\
             vault = \"grimoire\"\ntoken_env = \"VULCAN_FORWARD_TOKEN\"\n",
        )
        .expect("daemon.toml");
        let forward = registry
            .load()
            .expect("forward config")
            .notifications
            .forward
            .expect("forward section");
        assert_eq!(forward.heartbeat_minutes, 15);
        assert_eq!(forward.url(), "https://vulcan.example.org/notify/grimoire");
        let webhook = forward.webhook();
        assert_eq!(webhook.token_env.as_deref(), Some("VULCAN_FORWARD_TOKEN"));
        assert_eq!(webhook.events, [NotificationEvent::Sync]);
        for bad in [
            "endpoint = \"http://vulcan.example.org\"\nvault = \"grimoire\"\ntoken_env = \"T\"\n",
            "endpoint = \"https://vulcan.example.org\"\nvault = \"no vault\"\ntoken_env = \"T\"\n",
            "endpoint = \"https://vulcan.example.org\"\nvault = \"grimoire\"\ntoken_env = \"not a name\"\n",
            "endpoint = \"https://vulcan.example.org\"\nvault = \"grimoire\"\ntoken_env = \"T\"\nheartbeat_minutes = 1441\n",
            "endpoint = \"https://vulcan.example.org\"\nvault = \"grimoire\"\ntoken_env = \"T\"\nsecret = \"x\"\n",
        ] {
            fs::write(&path, format!("[notifications.forward]\n{bad}")).expect("daemon.toml");
            assert!(registry.load().is_err(), "{bad}");
        }
        fs::write(
            &path,
            "[notifications.forward]\nendpoint = \"http://127.0.0.1:8080\"\n\
             vault = \"grimoire\"\ntoken_env = \"T\"\nheartbeat_minutes = 0\n",
        )
        .expect("daemon.toml");
        assert_eq!(
            registry
                .load()
                .expect("loopback HTTP and no heartbeats")
                .notifications
                .forward
                .map(|forward| forward.heartbeat_minutes),
            Some(0)
        );
    }

    #[test]
    fn notification_sink_limit_rejects_the_extra_sink_without_losing_configuration() {
        let temporary = tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        for index in 0..16 {
            registry
                .set_notification_command(
                    DaemonCommandNotificationConfig {
                        name: format!("sink-{index}"),
                        program: absolute_notification_program(),
                        args: Vec::new(),
                        events: vec![NotificationEvent::Sync],
                    },
                    false,
                )
                .expect("sink within limit");
        }
        let result = registry.set_notification_command(
            DaemonCommandNotificationConfig {
                name: "sink-extra".to_string(),
                program: absolute_notification_program(),
                args: Vec::new(),
                events: vec![NotificationEvent::Sync],
            },
            false,
        );
        assert!(matches!(
            result,
            Err(RegistryError::InvalidDaemonSetting(_))
        ));
        assert_eq!(
            registry
                .load()
                .expect("configuration")
                .notifications
                .commands
                .len(),
            16
        );
    }

    #[test]
    fn daemon_settings_reject_remote_binds_embedded_credentials_and_invalid_env_names() {
        let temporary = tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        assert!(matches!(
            registry.set_bind("0.0.0.0:3210", true),
            Err(RegistryError::InvalidDaemonSetting(_))
        ));
        for agent in [
            DaemonAgentConfig {
                base_url: "https://secret@agents.example.test/v1".to_string(),
                model: "planner".to_string(),
                api_key_env: None,
            },
            DaemonAgentConfig {
                base_url: "https://agents.example.test/v1".to_string(),
                model: "planner".to_string(),
                api_key_env: Some("bad-name".to_string()),
            },
        ] {
            assert!(matches!(
                registry.set_agent(DaemonAgentKind::Resolution, agent, true),
                Err(RegistryError::InvalidDaemonSetting(_))
            ));
        }
        let invalid_worker = DaemonConflictWorkerConfig {
            wikis: Vec::new(),
            poll_seconds: 30,
        };
        assert!(matches!(
            registry.set_conflict_worker(invalid_worker, true),
            Err(RegistryError::InvalidDaemonSetting(_))
        ));
    }

    #[test]
    fn transcription_is_validated_and_stored_without_a_key() {
        let temporary = tempdir().unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let valid = DaemonTranscriptionConfig {
            base_url: "https://api.openai.com/v1".to_string(),
            model: "whisper-1".to_string(),
            api_key_env: Some("OPENAI_API_KEY".to_string()),
            language: Some("de".to_string()),
        };
        for invalid in [
            DaemonTranscriptionConfig {
                base_url: "http://speech.example.com/v1".to_string(),
                ..valid.clone()
            },
            DaemonTranscriptionConfig {
                model: " ".to_string(),
                ..valid.clone()
            },
            DaemonTranscriptionConfig {
                api_key_env: Some("not a name".to_string()),
                ..valid.clone()
            },
            DaemonTranscriptionConfig {
                language: Some("German".to_string()),
                ..valid.clone()
            },
        ] {
            assert!(
                matches!(
                    registry.set_transcription(invalid.clone(), false),
                    Err(RegistryError::InvalidDaemonSetting(_))
                ),
                "{invalid:?}"
            );
        }
        // Loopback HTTP is fine for a local server without a key.
        let local = DaemonTranscriptionConfig {
            base_url: "http://127.0.0.1:8000/v1".to_string(),
            api_key_env: None,
            language: None,
            ..valid.clone()
        };
        registry.set_transcription(local, false).unwrap();
        let config = registry.set_transcription(valid.clone(), false).unwrap();
        assert_eq!(config.bot.transcription.as_ref(), Some(&valid));
        assert!(config.bot.telegram.is_none(), "independent of the bot");
        let stored = fs::read_to_string(temporary.path().join("daemon.toml")).unwrap();
        assert!(stored.contains("[bot.transcription]"), "{stored}");
        assert!(
            stored.contains("api_key_env = \"OPENAI_API_KEY\""),
            "{stored}"
        );
        assert_eq!(registry.load().unwrap().bot.transcription, Some(valid));
        let config = registry.clear_transcription(false).unwrap();
        assert!(config.bot.is_default());
    }

    #[test]
    fn quiet_hours_are_two_different_times_and_may_run_over_midnight() {
        for span in ["22-07", "22:00", "07:00-07:00", "25:00-07:00"] {
            assert!(parse_quiet_hours(span).is_none(), "{span}");
        }
        let mut quiet = DaemonBotUser {
            telegram_id: 1,
            vaults: Vec::new(),
            default_vault: None,
            profile: "readonly".to_string(),
            reminders: false,
            alerts: false,
            digest: None,
            hub_human: None,
            quiet_hours: Some("22:00-07:00".to_string()),
        };
        let at = |time: &str| jiff::civil::Time::strptime("%H:%M", time).unwrap();
        assert!(quiet.in_quiet_hours(at("23:30")) && quiet.in_quiet_hours(at("06:59")));
        assert!(!quiet.in_quiet_hours(at("07:00")) && !quiet.in_quiet_hours(at("12:00")));
        quiet.quiet_hours = Some("13:00-14:00".to_string());
        assert!(quiet.in_quiet_hours(at("13:15")) && !quiet.in_quiet_hours(at("14:00")));
        quiet.quiet_hours = None;
        assert!(!quiet.in_quiet_hours(at("13:15")));
    }

    #[test]
    fn telegram_bot_users_are_validated_and_survive_reconfiguration() {
        let temporary = tempdir().unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let vault = temporary.path().join("vault");
        fs::create_dir_all(&vault).unwrap();
        registry
            .add(
                &AddWikiRequest {
                    source: None,
                    profile: None,
                    id: WikiId::parse("notes").unwrap(),
                    path: vault,
                    groups: vec![],
                    git_dir: None,
                    permissions_profile: None,
                    sync_backend: Some("none".to_string()),
                    platform_profile: None,
                },
                false,
            )
            .unwrap();
        let user = |id: i64, vaults: &[&str]| DaemonBotUser {
            telegram_id: id,
            vaults: vaults.iter().map(|v| WikiId::parse(*v).unwrap()).collect(),
            default_vault: None,
            profile: "readonly".to_string(),
            reminders: false,
            alerts: false,
            digest: None,
            hub_human: None,
            quiet_hours: None,
        };
        let invalid = |result: Result<DaemonConfig, RegistryError>| {
            matches!(result, Err(RegistryError::InvalidDaemonSetting(_)))
        };

        assert!(
            invalid(registry.set_bot_user(user(1, &["notes"]), false)),
            "bot first"
        );
        assert!(invalid(registry.set_telegram_bot(
            "not a name".into(),
            None,
            false
        )));
        assert!(invalid(registry.set_telegram_bot(
            "TOKEN".into(),
            Some("http://example.com".into()),
            false
        )));
        assert!(invalid(registry.set_telegram_bot(
            "TOKEN".into(),
            Some("https://user:pw@example.com".into()),
            false
        )));
        registry
            .set_telegram_bot("TOKEN".into(), Some("http://127.0.0.1:8081".into()), false)
            .unwrap();
        assert!(invalid(registry.set_bot_user(user(1, &["missing"]), false)));
        assert!(invalid(registry.set_bot_user(user(0, &["notes"]), false)));
        assert!(invalid(registry.set_bot_user(user(1, &[]), false)));
        let mut bad_default = user(1, &["notes"]);
        bad_default.default_vault = Some(WikiId::parse("other").unwrap());
        assert!(invalid(registry.set_bot_user(bad_default, false)));
        let mut bad_profile = user(1, &["notes"]);
        bad_profile.profile = "../x".to_string();
        assert!(invalid(registry.set_bot_user(bad_profile, false)));
        let mut bad_digest = user(1, &["notes"]);
        bad_digest.digest = Some("8am".to_string());
        assert!(invalid(registry.set_bot_user(bad_digest, false)));
        let mut digest = user(9, &["notes"]);
        digest.digest = Some("07:30".to_string());
        digest.alerts = true;
        registry.set_bot_user(digest, false).unwrap();
        let written = fs::read_to_string(registry.path()).unwrap();
        assert!(
            written.contains("digest = \"07:30\"") && written.contains("alerts = true"),
            "{written}"
        );
        registry.remove_bot_user(9, false).unwrap();

        registry.set_bot_user(user(7, &["notes"]), false).unwrap();
        let mut writer = user(7, &["notes"]);
        writer.profile = "agent".to_string();
        let config = registry.set_bot_user(writer, false).unwrap();
        let users = &config.bot.telegram.as_ref().unwrap().users;
        assert_eq!(users.len(), 1, "same id replaces");
        assert_eq!(users[0].profile, "agent");

        // Changing the token variable keeps the allowlist.
        let config = registry
            .set_telegram_bot("OTHER".into(), None, false)
            .unwrap();
        assert_eq!(config.bot.telegram.as_ref().unwrap().users.len(), 1);
        assert!(!fs::read_to_string(registry.path())
            .unwrap()
            .contains("api_base"));

        // Unregistering a vault is never blocked by the bot.
        registry
            .remove(&WikiId::parse("notes").unwrap(), false, false)
            .unwrap();
        assert!(invalid(registry.remove_bot_user(8, false)));
        let config = registry.remove_bot_user(7, false).unwrap();
        assert!(config.bot.telegram.as_ref().unwrap().users.is_empty());
        let config = registry.clear_telegram_bot(false).unwrap();
        assert!(config.bot.is_default());
    }

    fn identities_text(registry: &WikiRegistry) -> String {
        fs::read_to_string(config_file::identities_path(registry.path())).unwrap_or_default()
    }

    #[test]
    fn inline_identities_migrate_to_the_identities_file_once() {
        let temporary = tempdir().unwrap();
        let wiki = temporary.path().join("personal");
        fs::create_dir(&wiki).unwrap();
        let config_path = temporary.path().join("config/daemon.toml");
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let source = format!(
            "# my device\nbind = \"127.0.0.1:3210\"\n\n[[vault]]\nid = \"personal\" # main\nregistration_id = \"01M1VGCJ78TTEENPQ908PPQ6T6\"\npath = '{}'\n",
            wiki.display()
        );
        fs::write(&config_path, &source).unwrap();
        let registry = WikiRegistry::at(config_path.clone());

        let loaded = registry.load().unwrap();
        assert_eq!(
            loaded.vaults[0].registration_id.to_string(),
            "01M1VGCJ78TTEENPQ908PPQ6T6"
        );
        let migrated = fs::read_to_string(&config_path).unwrap();
        assert_eq!(
            migrated,
            source.replace("registration_id = \"01M1VGCJ78TTEENPQ908PPQ6T6\"\n", "")
        );
        assert!(identities_text(&registry).contains("01M1VGCJ78TTEENPQ908PPQ6T6"));

        // A second load changes nothing and keeps the identity.
        let again = WikiRegistry::at(config_path.clone()).load().unwrap();
        assert_eq!(again, loaded);
        assert_eq!(fs::read_to_string(&config_path).unwrap(), migrated);
    }

    #[test]
    fn conflicting_inline_and_stored_identities_fail_closed() {
        let temporary = tempdir().unwrap();
        let config_path = temporary.path().join("daemon.toml");
        fs::write(
            &config_path,
            "[[vault]]\nid = \"personal\"\nregistration_id = \"01M1VGCJ78TTEENPQ908PPQ6T6\"\npath = \"/tmp/personal\"\n",
        )
        .unwrap();
        fs::write(
            config_file::identities_path(&config_path),
            "[vault.personal]\nregistration_id = \"01M6SQPPJPNJ0TV6RMZXDCKMXJ\"\n",
        )
        .unwrap();
        let error = WikiRegistry::at(config_path)
            .load()
            .unwrap_err()
            .to_string();
        assert!(error.contains("01M1VGCJ78TTEENPQ908PPQ6T6"), "{error}");
        assert!(error.contains("01M6SQPPJPNJ0TV6RMZXDCKMXJ"), "{error}");
    }

    #[test]
    fn hand_declared_entries_get_stable_identities_and_cli_edits_keep_comments() {
        let temporary = tempdir().unwrap();
        let first = temporary.path().join("personal");
        let second = temporary.path().join("work");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        let config_path = temporary.path().join("daemon.toml");
        fs::write(
            &config_path,
            format!(
                "# rendered by hand\nbind = \"127.0.0.1:3210\" # loopback\n\n[[vault]]\n# the main one\nid = \"personal\"\npath = '{}'\n",
                first.display()
            ),
        )
        .unwrap();
        let registry = WikiRegistry::at(config_path.clone());
        let allocated = registry.load().unwrap().vaults[0].registration_id;
        assert!(!allocated.is_nil());
        assert_eq!(
            WikiRegistry::at(config_path.clone()).load().unwrap().vaults[0].registration_id,
            allocated
        );

        registry.add(&request("work", &second), false).unwrap();
        registry.set_bind("127.0.0.1:3211", false).unwrap();
        let text = fs::read_to_string(&config_path).unwrap();
        assert!(text.starts_with("# rendered by hand\nbind = \"127.0.0.1:3211\" # loopback\n"));
        assert!(text.contains("# the main one\nid = \"personal\""));
        assert!(!text.contains("registration_id"));
        let loaded = registry.load().unwrap();
        assert_eq!(loaded.vaults[0].registration_id, allocated);
        assert_eq!(loaded.vaults[1].id.as_str(), "work");
    }

    #[test]
    fn removal_keeps_the_identity_until_it_is_forgotten() {
        let temporary = tempdir().unwrap();
        let wiki = temporary.path().join("personal");
        fs::create_dir(&wiki).unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let first = registry.add(&request("personal", &wiki), false).unwrap();

        // Deleting the entry by hand leaves its identity for a later prune,
        // so declaring it again restores the same identity.
        fs::write(registry.path(), "bind = \"127.0.0.1:3210\"\n").unwrap();
        assert!(registry.load().unwrap().vaults.is_empty());
        assert!(identities_text(&registry).contains(&first.registration_id.to_string()));
        fs::write(
            registry.path(),
            format!(
                "[[vault]]\nid = \"personal\"\npath = '{}'\n",
                wiki.display()
            ),
        )
        .unwrap();
        assert_eq!(
            registry.load().unwrap().vaults[0].registration_id,
            first.registration_id
        );

        // `vault remove` keeps it the same way; only `--forget` drops it,
        // so registering again never revives old tokens or grants.
        registry
            .remove(&WikiId::parse("personal").unwrap(), false, false)
            .unwrap();
        assert!(identities_text(&registry).contains(&first.registration_id.to_string()));
        let again = registry.add(&request("personal", &wiki), false).unwrap();
        assert_eq!(again.registration_id, first.registration_id);
        registry
            .remove(&WikiId::parse("personal").unwrap(), false, true)
            .unwrap();
        assert!(!identities_text(&registry).contains(&first.registration_id.to_string()));
        let second = registry.add(&request("personal", &wiki), false).unwrap();
        assert_ne!(second.registration_id, first.registration_id);
    }

    #[test]
    fn a_moved_vault_keeps_its_id_and_identity() {
        let temporary = tempdir().unwrap();
        let old = temporary.path().join("personal");
        let new = temporary.path().join("moved");
        let other = temporary.path().join("other");
        fs::create_dir(&old).unwrap();
        fs::create_dir(&other).unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let first = registry.add(&request("personal", &old), false).unwrap();
        registry.add(&request("other", &other), false).unwrap();
        fs::rename(&old, &new).unwrap();
        let id = WikiId::parse("personal").unwrap();

        assert!(matches!(
            registry.relocate(&id, &other, false),
            Err(RegistryError::DuplicatePath { .. })
        ));
        let (before, after) = registry.relocate(&id, &new, false).unwrap();

        assert_eq!(
            before.path,
            fs::canonicalize(temporary.path()).unwrap().join("personal")
        );
        assert_eq!(after.path, fs::canonicalize(&new).unwrap());
        let loaded = registry.show(&id).unwrap();
        assert_eq!(loaded.registration.path, after.path);
        assert_eq!(loaded.registration.registration_id, first.registration_id);
    }

    #[test]
    fn a_renamed_vault_keeps_its_identities_and_references() {
        let temporary = tempdir().unwrap();
        let wiki = temporary.path().join("personal");
        fs::create_dir(&wiki).unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let first = registry.add(&request("personal", &wiki), false).unwrap();
        registry
            .add_mcp_remote(
                remote_request(
                    "personal-chatgpt",
                    "personal",
                    "0.0.0.0:8765",
                    "https://mcp.example.test/personal",
                ),
                false,
            )
            .unwrap();
        let old = WikiId::parse("personal").unwrap();
        let new = WikiId::parse("journal").unwrap();

        let dry = registry.rename(&old, &new, true).unwrap();
        assert_eq!(dry.id, new);
        assert!(registry.show(&old).is_ok(), "a dry run changes nothing");

        let renamed = registry.rename(&old, &new, false).unwrap();

        assert_eq!(renamed.registration_id, first.registration_id);
        assert!(registry.show(&old).is_err());
        assert_eq!(
            registry.show(&new).unwrap().registration.registration_id,
            first.registration_id
        );
        assert_eq!(
            registry.list_mcp_remotes().unwrap()[0].vaults[0].wiki_id,
            new
        );
        let identities = config_file::parse_identities(Some(&identities_text(&registry))).unwrap();
        assert!(!identities.vaults.contains_key("personal"));
        assert_eq!(
            identities.vaults["journal"].registration_id,
            first.registration_id
        );
        assert!(matches!(
            registry.rename(&new, &new, false),
            Err(RegistryError::DuplicateId(_))
        ));
    }

    #[test]
    fn named_remote_identities_live_outside_daemon_toml() {
        let temporary = tempdir().unwrap();
        let wiki = temporary.path().join("personal");
        fs::create_dir(&wiki).unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry.add(&request("personal", &wiki), false).unwrap();
        let remote = registry
            .add_mcp_remote(
                remote_request(
                    "personal-chatgpt",
                    "personal",
                    "0.0.0.0:8765",
                    "https://mcp.example.test/personal",
                ),
                false,
            )
            .unwrap();
        let text = fs::read_to_string(registry.path()).unwrap();
        assert!(!text.contains("instance_id"));
        assert!(identities_text(&registry).contains(&remote.instance_id.to_string()));
        assert_eq!(
            registry.list_mcp_remotes().unwrap()[0].instance_id,
            remote.instance_id
        );
        // Removing the remote keeps its identity (and so its keys and
        // grants) as drift for `daemon apply --prune`.
        registry
            .remove_mcp_remote(&McpRemoteId::parse("personal-chatgpt").unwrap(), false)
            .unwrap();
        assert!(identities_text(&registry).contains(&remote.instance_id.to_string()));
        registry
            .forget_undeclared_identities(&[], &["personal-chatgpt".to_string()])
            .unwrap();
        assert!(!identities_text(&registry).contains(&remote.instance_id.to_string()));
    }

    #[test]
    fn device_tables_and_home_relative_paths_survive_cli_edits() {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return;
        };
        let temporary = tempdir().unwrap();
        let config_path = temporary.path().join("daemon.toml");
        // The path need not exist: loading does not check it.
        let source = "bind = \"127.0.0.1:3210\"\n\n[permissions.profiles.device-rw]\nread = \"all\"\nwrite = \"all\"\n\n[embedding]\nmodel = \"device-model\"\n\n[[vault]]\nid = \"personal\"\npath = \"~/vulcan-test-missing/personal\"\n\n[vault.config.chunking]\ntarget_size = 256\n";
        fs::write(&config_path, source).unwrap();
        let registry = WikiRegistry::at(config_path.clone());
        let loaded = registry.load().unwrap();
        assert_eq!(
            loaded.vaults[0].path,
            home.join("vulcan-test-missing/personal")
        );
        assert!(loaded.permissions.is_some());
        assert!(loaded.embedding.is_some());
        assert!(loaded.vaults[0].config.is_some());
        registry.set_bind("127.0.0.1:3211", false).unwrap();
        assert_eq!(
            fs::read_to_string(&config_path).unwrap(),
            source.replace("3210", "3211")
        );
    }
}
