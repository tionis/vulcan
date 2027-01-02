//! The agent hub's configuration (`[hub]`) and its permission on profiles
//! (`hub = …`). See `docs/specs/agent-hub.md`.
//!
//! The shared vault config declares what a hub *is* (topics, kinds, humans,
//! roles, limits). Where its state lives (`[hub.store]`) is device-local: the
//! shared file is synced to every clone, so its `[hub.store]` is ignored.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The post kinds a hub offers when the vault declares none.
pub const DEFAULT_HUB_KINDS: &[(&str, &str)] = &[
    ("message", "An ordinary message."),
    ("question", "Asks for an answer; set expects_reply."),
    ("proposal", "Proposes a change for review."),
    ("decision", "Records a decision."),
];

/// The longest topic, kind, human, role or grant name.
pub const HUB_NAME_MAX: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HubConfig {
    /// Whether this vault's MCP server is also a hub.
    #[serde(default)]
    pub enabled: bool,
    /// Declared post kinds with descriptions; `None` means the defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub topics: BTreeMap<String, HubTopicConfig>,
    #[serde(default)]
    pub humans: BTreeMap<String, HubHumanConfig>,
    /// Roles: `[hub.roles] <role> = [<addresses>]`, or `[hub.roles.<role>]`
    /// with `holders` and a `description` agents read.
    #[serde(default)]
    pub roles: BTreeMap<String, HubRoleConfig>,
    /// `[hub.role_descriptions] <role> = "..."`: descriptions for roles
    /// written as lists, which Vulcan versions before the table form
    /// ignore (with a warning) instead of failing to load the config. A
    /// role table's own `description` wins.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_descriptions: BTreeMap<String, String>,
    /// Open reading (`docs/specs/agent-hub.md` §8): every grant reads every
    /// direct thread, read-only, as operators do, and a permission ask is
    /// shown whole to everyone who reads its thread. Meant for a hub whose
    /// agents are all the operator's own; off, a grant reads only its
    /// topics, the direct threads it takes part in and its roles' threads.
    #[serde(default)]
    pub open_reading: bool,
    #[serde(default)]
    pub limits: HubLimitsConfig,
    /// Device-local: where the hub's records live.
    #[serde(default)]
    pub store: HubStoreConfig,
    /// Device-local: use the hub on a Vulcan MCP listener instead of this
    /// device's own, for `vulcan hub` and the hub tools of a local
    /// `vulcan mcp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<HubRemoteConfig>,
    /// Webhooks agents register for their own feed.
    #[serde(default)]
    pub webhooks: HubWebhooksConfig,
    /// Task reminders delivered to agents as hub posts.
    #[serde(default)]
    pub reminders: HubRemindersConfig,
    /// The task-note property naming a task's project, shown with task
    /// references and on Work (`docs/specs/hub-attention.md` §6.2): opaque
    /// text, or a wikilink shown by its alias or target name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_property: Option<String>,
    /// Roles whose holders, besides operators, may set any thread metadata
    /// (archive, pin, rename, project, type) in threads they read
    /// (`docs/specs/hub-rethink.md` §4.1). The core names no role itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triage_roles: Vec<String>,
    /// The thread types a thread may have; `None` means
    /// [`DEFAULT_THREAD_TYPES`]. A thread without a type is `chat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_types: Option<Vec<String>>,
    /// Thread types whose `expects_reply` posts never become asks; `None`
    /// means [`DEFAULT_NO_ASK_TYPES`] (`docs/specs/hub-rethink.md` §12.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_ask_types: Option<Vec<String>>,
    /// `[hub.projects]`: the project names threads may belong to.
    #[serde(default, skip_serializing_if = "HubProjectsConfig::is_empty")]
    pub projects: HubProjectsConfig,
}

/// The thread types a hub offers when the vault declares none.
pub const DEFAULT_THREAD_TYPES: &[&str] =
    &["incident", "standup", "report", "handoff", "test", "chat"];
/// The thread types whose `expects_reply` posts make no asks by default.
pub const DEFAULT_NO_ASK_TYPES: &[&str] = &["standup", "test"];
/// Type names that are derived for display (`ask`, `task`) or reserved for
/// a later slice (`main`), never configured.
pub const RESERVED_THREAD_TYPES: &[&str] = &["main", "ask", "task"];
/// The longest thread type name.
pub const THREAD_TYPE_MAX: usize = 24;
/// The longest project name (characters): records hold no longer one, so
/// a longer configured name is refused rather than cut.
pub const PROJECT_NAME_MAX: usize = 24;

/// `[hub.projects]`: project names, listed and/or read from a vault file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HubProjectsConfig {
    /// Project names given directly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    /// A TOML or YAML file in the vault whose table keys are project names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The table in `from` whose keys are the names; unset, the top level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
}

impl HubProjectsConfig {
    /// Whether no project source is configured, so `project` is free text.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.from.is_none()
    }
}

/// A role: who holds it (`human:<name>` or `grant:<name>`) and what it is
/// for. Written either as the list of holders or as a table with
/// `holders` and `description`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HubRoleConfig {
    pub holders: Vec<String>,
    /// What the role is for, written for agents: shown with the role
    /// wherever topic descriptions are.
    pub description: Option<String>,
}

impl HubRoleConfig {
    /// Whether `address` (`human:<name>` or `grant:<name>`) holds the role.
    #[must_use]
    pub fn holds(&self, address: &str) -> bool {
        self.holders.iter().any(|holder| holder == address)
    }
}

impl From<Vec<String>> for HubRoleConfig {
    fn from(holders: Vec<String>) -> Self {
        Self {
            holders,
            description: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum HubRoleForm {
    Holders(Vec<String>),
    Table(HubRoleTable),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HubRoleTable {
    #[serde(default)]
    holders: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

impl Serialize for HubRoleConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.description {
            None => HubRoleForm::Holders(self.holders.clone()),
            Some(description) => HubRoleForm::Table(HubRoleTable {
                holders: self.holders.clone(),
                description: Some(description.clone()),
            }),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for HubRoleConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(
            match HubRoleForm::deserialize(deserializer).map_err(|_| {
                serde::de::Error::custom(
                    "a role is a list of holders or a table with `holders` and `description`",
                )
            })? {
                HubRoleForm::Holders(holders) => holders.into(),
                HubRoleForm::Table(table) => Self {
                    holders: table.holders,
                    description: table
                        .description
                        .map(|text| text.trim().to_string())
                        .filter(|text| !text.is_empty()),
                },
            },
        )
    }
}

/// `[hub.reminders]`: task reminders that are for agents, posted to the
/// hub by the daemon instead of (or besides) reaching a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubRemindersConfig {
    #[serde(default)]
    pub enabled: bool,
    /// The task property that says whom a task is for (`TaskNotes`
    /// frontmatter or an inline field such as `[owner:: agent]`).
    #[serde(default = "default_reminder_field")]
    pub field: String,
    /// Values of `field` and the hub address their reminders go to, e.g.
    /// `agent = "@dispatcher"`. A value that is itself an address
    /// (`@role`, `grant:`, `session:`, `topic:`) needs no entry; any
    /// other value is not the hub's.
    #[serde(default)]
    pub recipients: BTreeMap<String, String>,
    /// Missed reminders older than this are not posted.
    #[serde(default = "default_reminder_catch_up")]
    pub catch_up_window: String,
}

impl Default for HubRemindersConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            field: default_reminder_field(),
            recipients: BTreeMap::new(),
            catch_up_window: default_reminder_catch_up(),
        }
    }
}

fn default_reminder_field() -> String {
    "owner".to_string()
}

fn default_reminder_catch_up() -> String {
    "24h".to_string()
}

/// `[hub.webhooks]`: where agents may have their doorbells rung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HubWebhooksConfig {
    /// Hosts a registered webhook may point at: `host`, or `*.domain` for
    /// any host below it. Empty refuses every registration.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
}

impl HubWebhooksConfig {
    /// Whether `host` is on the allowlist, and whether it matched by name
    /// (`Some(true)`) or only through a wildcard (`Some(false)`).
    #[must_use]
    pub fn allows(&self, host: &str) -> Option<bool> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let mut found = None;
        for pattern in &self.allowed_hosts {
            let pattern = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
            if let Some(domain) = pattern.strip_prefix("*.") {
                if host.len() > domain.len() + 1
                    && host.ends_with(domain)
                    && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
                {
                    found = found.or(Some(false));
                }
            } else if !pattern.is_empty() && pattern == host {
                return Some(true);
            }
        }
        found
    }
}

/// `[hub.remote]`: the hub this device's CLI and local MCP server forward
/// to. The remote stamps the sender from the bearer token, so a client
/// cannot post as anyone else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HubRemoteConfig {
    /// The MCP endpoint URL, such as `https://vault.example/mcp`.
    pub url: String,
    /// Environment variable holding the bearer token; empty when
    /// `token_file` holds it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token_env: String,
    /// A file holding the bearer token, as `vulcan hub pair` writes it:
    /// an absolute path or one under `~/`. Vulcan versions before it refuse
    /// a `[hub.remote]` that sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<String>,
    /// The vault on a named remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
}

impl HubRemoteConfig {
    /// What is wrong with the remote's settings: a URL, and exactly one of
    /// `token_env` and `token_file`, the file absolute or under `~/`.
    fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.url.is_empty() {
            problems.push("hub.remote.url must not be empty".to_string());
        }
        match (&self.token_file, self.token_env.is_empty()) {
            (None, true) => problems
                .push("hub.remote needs token_env or token_file for its bearer token".to_string()),
            (Some(_), false) => {
                problems.push("hub.remote takes token_env or token_file, not both".to_string());
            }
            (Some(path), true)
                if !(std::path::Path::new(path).is_absolute() || path.starts_with("~/")) =>
            {
                problems.push(format!(
                    "hub.remote.token_file `{path}` must be an absolute path or start with `~/`"
                ));
            }
            _ => {}
        }
        problems
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HubTopicConfig {
    #[serde(default)]
    pub description: String,
    /// Kinds allowed in this topic; empty allows every declared kind. Kinds
    /// named here and nowhere else are declared for this topic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HubHumanConfig {
    /// The person's `IndieAuth` identity URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub me: Option<String>,
    /// Delivery adapter instances (`web`, `telegram:<instance>`, …).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery: Vec<String>,
    /// The permission profile bounding what this person reads and writes
    /// through the web app, capped by a named remote's ceiling; unset, the
    /// remote's default profile (`docs/specs/web-app.md` §4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubLimitsConfig {
    /// Posts per grant and hour.
    #[serde(default = "default_posts_per_hour")]
    pub posts_per_hour: u32,
    /// Posts per grant and hour that reach a human, directly or by role.
    #[serde(default = "default_human_posts_per_hour")]
    pub human_posts_per_hour: u32,
    /// Consecutive agent posts after which a thread stops triggering pushes.
    #[serde(default = "default_agent_only_streak")]
    pub agent_only_streak: u32,
    /// `urgent` posts per grant and hour, for grants allowed to send them.
    #[serde(default = "default_urgent_per_hour")]
    pub urgent_per_hour: u32,
    /// Asks one asker may have open (not settled) with one addressee.
    #[serde(default = "default_open_asks")]
    pub open_asks: u32,
    /// Timers (delayed posts to oneself) one grant may have waiting.
    #[serde(default = "default_pending_timers")]
    pub pending_timers: u32,
    /// The shortest delay of a timer, in minutes.
    #[serde(default = "default_min_timer_delay_minutes")]
    pub min_timer_delay_minutes: u32,
    /// Thread metadata changes (`thread.meta_set`) per grant and hour.
    #[serde(default = "default_meta_per_hour")]
    pub meta_per_hour: u32,
    /// The longest an MCP `wait` call blocks, in seconds.
    #[serde(default = "default_wait_seconds")]
    pub wait_seconds: u32,
}

/// The largest `meta_per_hour`.
pub const HUB_META_PER_HOUR_MAX: u32 = 1000;

const fn default_meta_per_hour() -> u32 {
    30
}

/// The largest `open_asks` and `pending_timers`.
pub const HUB_LIMIT_COUNT_MAX: u32 = 100;
/// The longest `min_timer_delay_minutes`: a day.
pub const HUB_TIMER_DELAY_MAX_MINUTES: u32 = 24 * 60;

/// The longest `wait_seconds`: five minutes.
pub const HUB_WAIT_MAX_SECONDS: u32 = 300;

const fn default_wait_seconds() -> u32 {
    60
}

const fn default_open_asks() -> u32 {
    5
}

const fn default_pending_timers() -> u32 {
    5
}

const fn default_min_timer_delay_minutes() -> u32 {
    5
}

const fn default_urgent_per_hour() -> u32 {
    2
}

const fn default_posts_per_hour() -> u32 {
    120
}

const fn default_human_posts_per_hour() -> u32 {
    12
}

const fn default_agent_only_streak() -> u32 {
    8
}

impl HubLimitsConfig {
    /// The bounds of a bounded `[hub.limits]` key, inclusive.
    #[must_use]
    pub fn bounds(key: &str) -> Option<(u32, u32)> {
        match key {
            "open_asks" | "pending_timers" => Some((1, HUB_LIMIT_COUNT_MAX)),
            "min_timer_delay_minutes" => Some((1, HUB_TIMER_DELAY_MAX_MINUTES)),
            "meta_per_hour" => Some((1, HUB_META_PER_HOUR_MAX)),
            "wait_seconds" => Some((1, HUB_WAIT_MAX_SECONDS)),
            _ => None,
        }
    }

    /// Brings the bounded limits within their bounds, so one value out of
    /// range never stops the hub. Returns a message per value changed.
    pub fn clamp(&mut self) -> Vec<String> {
        let mut messages = Vec::new();
        for (key, value) in [
            ("open_asks", &mut self.open_asks),
            ("pending_timers", &mut self.pending_timers),
            ("min_timer_delay_minutes", &mut self.min_timer_delay_minutes),
            ("meta_per_hour", &mut self.meta_per_hour),
            ("wait_seconds", &mut self.wait_seconds),
        ] {
            let Some((min, max)) = Self::bounds(key) else {
                continue;
            };
            let clamped = (*value).clamp(min, max);
            if clamped != *value {
                messages.push(format!(
                    "hub.limits.{key} must be between {min} and {max}; {value} is used as {clamped}"
                ));
                *value = clamped;
            }
        }
        messages
    }
}

impl Default for HubLimitsConfig {
    fn default() -> Self {
        Self {
            posts_per_hour: default_posts_per_hour(),
            human_posts_per_hour: default_human_posts_per_hour(),
            agent_only_streak: default_agent_only_streak(),
            urgent_per_hour: default_urgent_per_hour(),
            open_asks: default_open_asks(),
            pending_timers: default_pending_timers(),
            min_timer_delay_minutes: default_min_timer_delay_minutes(),
            meta_per_hour: default_meta_per_hour(),
            wait_seconds: default_wait_seconds(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HubStoreBackend {
    /// An append-only log in the device's state directory.
    #[default]
    Local,
    /// A `PicoMQ` stream.
    Picomq,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HubStoreConfig {
    #[serde(default)]
    pub backend: HubStoreBackend,
    /// `PicoMQ` base URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// `PicoMQ` stream path, such as `/vulcan/grimoire/hub`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    /// Environment variable holding the `PicoMQ` bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
}

impl HubConfig {
    /// Gives roles without a description of their own the one in
    /// `role_descriptions`.
    pub fn apply_role_descriptions(&mut self) {
        for (name, role) in &mut self.roles {
            if role.description.is_none() {
                role.description = self
                    .role_descriptions
                    .get(name)
                    .map(|text| text.trim().to_string())
                    .filter(|text| !text.is_empty());
            }
        }
    }

    /// The declared kinds: the vault's, or the defaults, plus kinds that
    /// only topics name.
    #[must_use]
    pub fn effective_kinds(&self) -> BTreeMap<String, String> {
        let mut kinds = self.kinds.clone().unwrap_or_else(|| {
            DEFAULT_HUB_KINDS
                .iter()
                .map(|(name, description)| ((*name).to_string(), (*description).to_string()))
                .collect()
        });
        for topic in self.topics.values() {
            for kind in &topic.kinds {
                kinds.entry(kind.clone()).or_default();
            }
        }
        kinds
    }

    /// The thread types: the vault's, or [`DEFAULT_THREAD_TYPES`].
    #[must_use]
    pub fn effective_thread_types(&self) -> Vec<String> {
        self.thread_types.clone().unwrap_or_else(|| {
            DEFAULT_THREAD_TYPES
                .iter()
                .map(|name| (*name).to_string())
                .collect()
        })
    }

    /// The thread types whose `expects_reply` posts make no asks: the
    /// vault's, or [`DEFAULT_NO_ASK_TYPES`].
    #[must_use]
    pub fn effective_no_ask_types(&self) -> Vec<String> {
        self.no_ask_types.clone().unwrap_or_else(|| {
            DEFAULT_NO_ASK_TYPES
                .iter()
                .map(|name| (*name).to_string())
                .collect()
        })
    }

    /// Whether `address` (`human:<name>` or `grant:<name>`) holds one of
    /// the `triage_roles`.
    #[must_use]
    pub fn holds_triage_role(&self, address: &str) -> bool {
        self.triage_roles
            .iter()
            .filter_map(|role| self.roles.get(role))
            .any(|role| role.holds(address))
    }

    /// Problems in the thread metadata settings (`triage_roles`,
    /// `thread_types`, `no_ask_types`, `[hub.projects]`).
    fn thread_metadata_problems(&self, problems: &mut Vec<String>) {
        for role in &self.triage_roles {
            if !self.roles.contains_key(role) {
                problems.push(format!(
                    "hub.triage_roles: `{role}` is not a role in [hub.roles]"
                ));
            }
        }
        for (key, types) in [
            ("thread_types", &self.thread_types),
            ("no_ask_types", &self.no_ask_types),
        ] {
            for name in types.iter().flatten() {
                if RESERVED_THREAD_TYPES.contains(&name.as_str()) {
                    problems.push(format!(
                        "hub.{key}: `{name}` is reserved (`ask` and `task` are shown, never set; `main` is the vault's main chat)"
                    ));
                } else if !valid_thread_type(name) {
                    problems.push(format!(
                        "hub.{key}: `{name}`: use 1–{THREAD_TYPE_MAX} lowercase letters, digits, `_` or `-`"
                    ));
                }
            }
        }
        for name in &self.projects.names {
            if name.trim().is_empty() || name.contains(['\n', '\r']) {
                problems.push(format!(
                    "hub.projects.names: `{name}` is not a project name"
                ));
            } else if name.trim().chars().count() > PROJECT_NAME_MAX {
                problems.push(format!(
                    "hub.projects.names: `{name}` is longer than {PROJECT_NAME_MAX} characters"
                ));
            }
        }
        if let Some(from) = &self.projects.from {
            if project_file_format(from).is_none() {
                problems.push(format!(
                    "hub.projects.from: `{from}` must be a .toml, .yaml or .yml file in the vault"
                ));
            }
        }
        if self.projects.table.is_some() && self.projects.from.is_none() {
            problems.push("hub.projects.table needs hub.projects.from".to_string());
        }
    }

    /// Problems that make the hub configuration unusable, as messages naming
    /// the offending key. An empty list means it is valid.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let mut check_name = |what: &str, name: &str| {
            if !valid_hub_name(name) {
                problems.push(format!(
                    "hub {what} `{name}`: use 1–{HUB_NAME_MAX} letters, digits, `.`, `_`, `-`, `@` or `+`"
                ));
            }
        };
        for name in self.kinds.iter().flat_map(BTreeMap::keys) {
            check_name("kind", name);
        }
        for (name, topic) in &self.topics {
            check_name("topic", name);
            for kind in &topic.kinds {
                check_name("kind", kind);
            }
        }
        for name in self.humans.keys() {
            check_name("human", name);
        }
        for name in self.roles.keys() {
            check_name("role", name);
        }
        for role in self.role_descriptions.keys() {
            if !self.roles.contains_key(role) {
                problems.push(format!(
                    "hub.role_descriptions.{role}: no such role in [hub.roles]"
                ));
            }
        }
        for (role, members) in &self.roles {
            for member in &members.holders {
                match member.split_once(':') {
                    Some(("human", name)) if self.humans.contains_key(name) => {}
                    Some(("human", name)) => problems.push(format!(
                        "hub.roles.{role}: `human:{name}` is not declared in [hub.humans]"
                    )),
                    Some(("grant", name)) if valid_hub_name(name) => {}
                    _ => problems.push(format!(
                        "hub.roles.{role}: `{member}` must be `human:<name>` or `grant:<name>`"
                    )),
                }
            }
        }
        for pattern in &self.webhooks.allowed_hosts {
            let bare = pattern.trim().strip_prefix("*.").unwrap_or(pattern.trim());
            if bare.is_empty() || bare.contains(['*', '/', ':', '@', ' ']) {
                problems.push(format!(
                    "hub.webhooks.allowed_hosts: `{pattern}` must be a host name or `*.<domain>`"
                ));
            }
        }
        self.thread_metadata_problems(&mut problems);
        if self.reminders.field.trim().is_empty() {
            problems.push("hub.reminders.field must not be empty".to_string());
        }
        for (value, address) in &self.reminders.recipients {
            let address = address.trim();
            let known = address.strip_prefix('@').is_some_and(valid_hub_name)
                || ["role:", "grant:", "session:", "topic:", "human:"]
                    .iter()
                    .any(|prefix| address.len() > prefix.len() && address.starts_with(prefix));
            if !known {
                problems.push(format!(
                    "hub.reminders.recipients.{value}: `{address}` is not a hub address (`@<role>`, `grant:<name>`, `session:<label>/<grant>`, `topic:<name>` or `human:<name>`)"
                ));
            }
        }
        if let Some(remote) = &self.remote {
            problems.extend(remote.problems());
        }
        if self.store.backend == HubStoreBackend::Picomq {
            for (key, value) in [
                ("url", &self.store.url),
                ("stream", &self.store.stream),
                ("token_env", &self.store.token_env),
            ] {
                if value.as_deref().is_none_or(str::is_empty) {
                    problems.push(format!(
                        "hub.store.{key} is required for backend \"picomq\""
                    ));
                }
            }
        }
        problems
    }
}

/// Whether `name` is a valid topic, kind, human, role, grant or session name.
#[must_use]
pub fn valid_hub_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= HUB_NAME_MAX
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '@' | '+'))
}

/// The format of a `[hub.projects] from` file by its extension: `"toml"`
/// or `"yaml"`, or `None` for any other file.
#[must_use]
pub fn project_file_format(path: &str) -> Option<&'static str> {
    let extension = std::path::Path::new(path).extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("toml") {
        Some("toml")
    } else if extension.eq_ignore_ascii_case("yaml") || extension.eq_ignore_ascii_case("yml") {
        Some("yaml")
    } else {
        None
    }
}

/// Whether `name` is a valid thread type: 1–24 lowercase letters, digits,
/// `_` or `-`.
#[must_use]
pub fn valid_thread_type(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= THREAD_TYPE_MAX
        && name
            .chars()
            .all(|c| c.is_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
}

/// What a profile may do in the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HubAccess {
    #[default]
    None,
    Read,
    Post,
}

/// A set of names: all of them, or the listed ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HubNameScopeConfig {
    Keyword(HubScopeKeyword),
    Names(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HubScopeKeyword {
    All,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // independent capability switches
pub struct HubPermissionRules {
    #[serde(default)]
    pub access: HubAccess,
    #[serde(default = "all_names")]
    pub topics: HubNameScopeConfig,
    #[serde(default = "no_names")]
    pub address: HubNameScopeConfig,
    /// May send `urgent` posts, which buzz a person even in quiet hours.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub urgent: bool,
    /// May offer `choices` on a question, which people answer with a tap.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub choices: bool,
    /// May ask (`docs/specs/hub-attention.md` §4): on by default wherever
    /// the profile may post, so profiles written before asks keep asking
    /// questions; `asks = false` turns it off.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub asks: bool,
    /// May ask permission asks, which ask a person to allow one stated
    /// action. Only `unrestricted` and profiles that add it have it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask_permission: bool,
}

const fn default_true() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)] // shaped for `skip_serializing_if`
const fn is_true(value: &bool) -> bool {
    *value
}

fn all_names() -> HubNameScopeConfig {
    HubNameScopeConfig::Keyword(HubScopeKeyword::All)
}

fn no_names() -> HubNameScopeConfig {
    HubNameScopeConfig::Names(Vec::new())
}

/// `hub = "none" | "read" | "post"` or `hub = { access, topics, address }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HubPermissionConfig {
    Access(HubAccess),
    Rules(HubPermissionRules),
}

impl Default for HubPermissionConfig {
    fn default() -> Self {
        Self::Access(HubAccess::None)
    }
}

impl HubPermissionConfig {
    /// Posting in every topic and addressing every human and role.
    #[must_use]
    pub fn post_all() -> Self {
        Self::Rules(HubPermissionRules {
            access: HubAccess::Post,
            topics: all_names(),
            address: all_names(),
            urgent: false,
            choices: false,
            asks: true,
            ask_permission: false,
        })
    }

    /// [`Self::post_all`] with every capability (urgent posts, choices,
    /// permission asks): the `unrestricted` profile.
    #[must_use]
    pub fn everything() -> Self {
        Self::Rules(HubPermissionRules {
            access: HubAccess::Post,
            topics: all_names(),
            address: all_names(),
            urgent: true,
            choices: true,
            asks: true,
            ask_permission: true,
        })
    }

    #[must_use]
    pub fn rules(&self) -> HubPermissionRules {
        match self {
            Self::Access(access) => HubPermissionRules {
                access: *access,
                topics: all_names(),
                address: no_names(),
                urgent: false,
                choices: false,
                asks: true,
                ask_permission: false,
            },
            Self::Rules(rules) => rules.clone(),
        }
    }

    #[must_use]
    pub fn is_default(&self) -> bool {
        self.rules().access == HubAccess::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_shorthand_and_rules_parse() {
        #[derive(Deserialize)]
        struct Wrapper {
            hub: HubPermissionConfig,
        }
        let short: Wrapper = toml::from_str("hub = \"read\"").unwrap();
        let rules = short.hub.rules();
        assert_eq!(rules.access, HubAccess::Read);
        assert_eq!(rules.topics, all_names());
        assert_eq!(rules.address, no_names());

        let full: Wrapper = toml::from_str(
            "hub = { access = \"post\", topics = [\"coordination\"], address = [\"owner\"] }",
        )
        .unwrap();
        let rules = full.hub.rules();
        assert_eq!(rules.access, HubAccess::Post);
        assert_eq!(
            rules.topics,
            HubNameScopeConfig::Names(vec!["coordination".to_string()])
        );
        assert_eq!(
            rules.address,
            HubNameScopeConfig::Names(vec!["owner".to_string()])
        );
        assert!(toml::from_str::<Wrapper>("hub = { access = \"post\", bogus = 1 }").is_err());
    }

    #[test]
    fn effective_kinds_default_and_topic_kinds() {
        let mut config = HubConfig::default();
        let kinds = config.effective_kinds();
        assert_eq!(
            kinds.keys().map(String::as_str).collect::<Vec<_>>(),
            ["decision", "message", "proposal", "question"]
        );
        config.topics.insert(
            "feedback".to_string(),
            HubTopicConfig {
                description: "Feedback.".to_string(),
                kinds: vec!["bug".to_string()],
            },
        );
        assert_eq!(config.effective_kinds().get("bug"), Some(&String::new()));
        config.kinds = Some(BTreeMap::from([(
            "note".to_string(),
            "A note.".to_string(),
        )]));
        assert_eq!(
            config.effective_kinds().keys().collect::<Vec<_>>(),
            ["bug", "note"]
        );
    }

    #[test]
    fn roles_are_lists_of_holders_or_tables_with_descriptions() {
        let config: HubConfig = toml::from_str(
            "[roles]\nowner = [\"human:eric\"]\n\n\
             [roles.dispatcher]\nholders = [\"grant:hub-sprite\"]\n\
             description = \"  Hand it coding work.  \"\n\n\
             [roles.quiet]\nholders = []\ndescription = \" \"\n",
        )
        .unwrap();
        assert_eq!(config.roles["owner"], vec!["human:eric".to_string()].into());
        assert_eq!(
            config.roles["dispatcher"].description.as_deref(),
            Some("Hand it coding work.")
        );
        assert!(config.roles["dispatcher"].holds("grant:hub-sprite"));
        assert_eq!(config.roles["quiet"].description, None);
        let written = toml::to_string(&config).unwrap();
        let again: HubConfig = toml::from_str(&written).unwrap();
        assert_eq!(again.roles, config.roles);

        // The spelling older versions ignore: descriptions beside a list.
        let mut config: HubConfig = toml::from_str(
            "[humans.eric]\n\n[roles]\nowner = [\"human:eric\"]\n\
             dispatcher = [\"grant:hub-sprite\"]\n\n\
             [role_descriptions]\ndispatcher = \" Hand it coding work. \"\nghost = \"x\"\n",
        )
        .unwrap();
        config.apply_role_descriptions();
        assert_eq!(
            config.roles["dispatcher"].description.as_deref(),
            Some("Hand it coding work.")
        );
        assert_eq!(config.roles["owner"].description, None);
        assert_eq!(
            config.problems(),
            ["hub.role_descriptions.ghost: no such role in [hub.roles]"]
        );
        let error = toml::from_str::<HubConfig>("[roles.x]\nholders = []\nmembers = []\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("list of holders or a table"), "{error}");
    }

    #[test]
    fn problems_report_bad_names_roles_and_store() {
        let mut config = HubConfig::default();
        assert!(config.problems().is_empty());
        config
            .topics
            .insert("bad name".to_string(), HubTopicConfig::default());
        config.roles.insert(
            "owner".to_string(),
            vec![
                "human:eric".to_string(),
                "grant:claude.ai".to_string(),
                "eric".to_string(),
            ]
            .into(),
        );
        config.store.backend = HubStoreBackend::Picomq;
        let problems = config.problems();
        assert!(problems.iter().any(|p| p.contains("topic `bad name`")));
        assert!(problems
            .iter()
            .any(|p| p.contains("`human:eric` is not declared")));
        assert!(problems.iter().any(|p| p.contains("`eric` must be")));
        assert!(problems.iter().any(|p| p.contains("hub.store.url")));
        assert!(!problems.iter().any(|p| p.contains("grant:claude.ai")));
    }

    #[test]
    fn limits_default_to_the_old_caps_and_are_clamped_to_their_bounds() {
        let limits = HubLimitsConfig::default();
        assert_eq!(
            (
                limits.open_asks,
                limits.pending_timers,
                limits.min_timer_delay_minutes
            ),
            (5, 5, 5)
        );
        let parsed: HubLimitsConfig =
            toml::from_str("open_asks = 20\npending_timers = 10\nmin_timer_delay_minutes = 2")
                .unwrap();
        assert_eq!(parsed.open_asks, 20);
        assert_eq!(parsed.posts_per_hour, 120);
        let mut config = HubConfig {
            limits: parsed,
            ..HubConfig::default()
        };
        assert!(config.problems().is_empty());
        config.limits.open_asks = 0;
        config.limits.pending_timers = 101;
        config.limits.min_timer_delay_minutes = 24 * 60 + 1;
        // Out of range is no config problem: the values are clamped.
        assert!(config.problems().is_empty());
        let messages = config.limits.clamp();
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert!(messages[0].contains("hub.limits.open_asks"));
        assert_eq!(
            (
                config.limits.open_asks,
                config.limits.pending_timers,
                config.limits.min_timer_delay_minutes
            ),
            (1, 100, 24 * 60)
        );
        assert!(config.limits.clamp().is_empty());
        assert_eq!(HubLimitsConfig::bounds("open_asks"), Some((1, 100)));
        assert_eq!(HubLimitsConfig::bounds("posts_per_hour"), None);
    }

    #[test]
    fn thread_metadata_settings_default_and_override() {
        let config = HubConfig::default();
        assert_eq!(
            config.effective_thread_types(),
            ["incident", "standup", "report", "handoff", "test", "chat"]
        );
        assert_eq!(config.effective_no_ask_types(), ["standup", "test"]);
        assert!(config.triage_roles.is_empty());
        assert!(config.projects.is_empty());
        assert_eq!(config.limits.meta_per_hour, 30);

        let config: HubConfig = toml::from_str(
            "triage_roles = [\"dispatcher\"]\nthread_types = [\"bug\", \"chat\"]\n\
             no_ask_types = []\n\n[humans.eric]\n\n[roles]\n\
             dispatcher = [\"grant:hub-agent\"]\n\n[projects]\n\
             names = [\"shop-app\"]\nfrom = \"wiki/projects.toml\"\ntable = \"project\"\n\n\
             [limits]\nmeta_per_hour = 60\n",
        )
        .unwrap();
        assert_eq!(config.effective_thread_types(), ["bug", "chat"]);
        assert!(config.effective_no_ask_types().is_empty());
        assert!(config.holds_triage_role("grant:hub-agent"));
        assert!(!config.holds_triage_role("grant:other"));
        assert!(!config.projects.is_empty());
        assert_eq!(config.projects.table.as_deref(), Some("project"));
        assert_eq!(config.limits.meta_per_hour, 60);
        assert!(config.problems().is_empty(), "{:?}", config.problems());
        assert!(toml::from_str::<HubConfig>("[projects]\nbogus = 1\n").is_err());
    }

    #[test]
    fn problems_refuse_reserved_types_unknown_triage_roles_and_bad_projects() {
        let config = HubConfig {
            triage_roles: vec!["ghost".to_string()],
            thread_types: Some(vec![
                "main".to_string(),
                "ask".to_string(),
                "Bad Type".to_string(),
            ]),
            no_ask_types: Some(vec!["task".to_string()]),
            projects: HubProjectsConfig {
                names: vec![" ".to_string()],
                from: Some("projects.json".to_string()),
                table: None,
            },
            ..HubConfig::default()
        };
        let problems = config.problems();
        assert!(problems
            .iter()
            .any(|p| p.contains("hub.triage_roles: `ghost`")));
        assert!(problems
            .iter()
            .any(|p| p.contains("hub.thread_types: `main` is reserved")));
        assert!(problems
            .iter()
            .any(|p| p.contains("hub.thread_types: `ask` is reserved")));
        assert!(problems
            .iter()
            .any(|p| p.contains("hub.thread_types: `Bad Type`")));
        assert!(problems
            .iter()
            .any(|p| p.contains("hub.no_ask_types: `task` is reserved")));
        assert!(problems.iter().any(|p| p.contains("hub.projects.names")));
        assert!(problems.iter().any(|p| p.contains("hub.projects.from")));
        let config = HubConfig {
            projects: HubProjectsConfig {
                table: Some("project".to_string()),
                ..HubProjectsConfig::default()
            },
            ..HubConfig::default()
        };
        assert_eq!(
            config.problems(),
            ["hub.projects.table needs hub.projects.from"]
        );
        // A name a record could not hold whole is refused, not cut.
        let config = HubConfig {
            projects: HubProjectsConfig {
                names: vec!["a".repeat(24), "b".repeat(25)],
                ..HubProjectsConfig::default()
            },
            ..HubConfig::default()
        };
        assert_eq!(
            config.problems(),
            [format!(
                "hub.projects.names: `{}` is longer than 24 characters",
                "b".repeat(25)
            )]
        );
    }

    #[test]
    fn meta_per_hour_is_bounded_and_clamped() {
        assert_eq!(HubLimitsConfig::bounds("meta_per_hour"), Some((1, 1000)));
        let mut limits = HubLimitsConfig {
            meta_per_hour: 0,
            ..HubLimitsConfig::default()
        };
        let messages = limits.clamp();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("hub.limits.meta_per_hour"));
        assert_eq!(limits.meta_per_hour, 1);
    }

    #[test]
    fn wait_seconds_defaults_to_a_minute_and_is_bounded() {
        assert_eq!(HubLimitsConfig::default().wait_seconds, 60);
        assert_eq!(HubLimitsConfig::bounds("wait_seconds"), Some((1, 300)));
        let mut limits = HubLimitsConfig {
            wait_seconds: 3600,
            ..HubLimitsConfig::default()
        };
        let messages = limits.clamp();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("hub.limits.wait_seconds"));
        assert_eq!(limits.wait_seconds, 300);
    }

    #[test]
    fn hub_names() {
        assert!(valid_hub_name("claude-code@normandy"));
        assert!(valid_hub_name("claude.ai"));
        assert!(!valid_hub_name(""));
        assert!(!valid_hub_name("a b"));
        assert!(!valid_hub_name("a/b"));
        assert!(!valid_hub_name(&"x".repeat(65)));
    }
}
