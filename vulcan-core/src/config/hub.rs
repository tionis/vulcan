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
    /// Environment variable holding the bearer token.
    pub token_env: String,
    /// The vault on a named remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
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
}

/// The largest `open_asks` and `pending_timers`.
pub const HUB_LIMIT_COUNT_MAX: u32 = 100;
/// The longest `min_timer_delay_minutes`: a day.
pub const HUB_TIMER_DELAY_MAX_MINUTES: u32 = 24 * 60;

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
            for (key, value) in [("url", &remote.url), ("token_env", &remote.token_env)] {
                if value.is_empty() {
                    problems.push(format!("hub.remote.{key} must not be empty"));
                }
            }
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
    fn hub_names() {
        assert!(valid_hub_name("claude-code@normandy"));
        assert!(valid_hub_name("claude.ai"));
        assert!(!valid_hub_name(""));
        assert!(!valid_hub_name("a b"));
        assert!(!valid_hub_name("a/b"));
        assert!(!valid_hub_name(&"x".repeat(65)));
    }
}
