//! Subscriptions: what a principal wants in its inbox besides the threads
//! it takes part in. Topic, thread and principal terms bring posts; path
//! globs bring `wiki.changed` events, and `source:<name>` terms among the
//! paths `source.changed` events. Matches are only ever inbox items:
//! delivery adapters decide what to push.

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use super::index::{
    change_matches, path_glob, path_subscriptions, source_subscriptions, source_term, sql,
};
use super::record::{
    HubRecord, SourceChangedData, SubscriptionData, SubscriptionRemovedData, WikiChange,
    WikiChangedData, TYPE_SOURCE_CHANGED, TYPE_SUBSCRIPTION_REMOVED, TYPE_SUBSCRIPTION_SET,
    TYPE_WIKI_CHANGED,
};
use super::{grant_key_by_name, Address, Hub, HubCaller, HubError};

/// Most subscriptions one owner may hold.
pub const MAX_SUBSCRIPTIONS: usize = 50;
/// Most terms (paths, topics, threads, principals together) in one.
pub const MAX_TERMS: usize = 64;
/// Most changes one `wiki.changed` record carries; more are split.
pub const MAX_CHANGES_PER_RECORD: usize = 500;
const MAX_GLOB_CHARS: usize = 256;
/// A change without a commit is dropped when Git sync recorded the same
/// path with its commit this recently: the watcher sees what sync applied.
const SYNC_ECHO_SECONDS: i64 = 120;

/// What [`Hub::subscribe`] does: add or replace a subscription when any
/// term is given, remove one with `remove`, and always list the caller's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubscribeRequest {
    /// Replace this subscription instead of adding one.
    pub id: Option<String>,
    pub paths: Vec<String>,
    pub topics: Vec<String>,
    pub threads: Vec<String>,
    /// Addresses of senders: `grant:<name>`, `session:<label>/<grant>`,
    /// `human:<name>`.
    pub principals: Vec<String>,
    pub remove: Option<String>,
    /// Register a webhook for the caller's feed, or renew its lease.
    pub webhook: Option<super::webhooks::WebhookRequest>,
    /// Drop one of the caller's webhooks.
    pub remove_webhook: Option<String>,
}

impl SubscribeRequest {
    pub(crate) fn has_terms(&self) -> bool {
        !(self.paths.is_empty()
            && self.topics.is_empty()
            && self.threads.is_empty()
            && self.principals.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionView {
    pub id: String,
    pub owner: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threads: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub principals: Vec<String>,
    /// Matches start after this position.
    pub since: u64,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionList {
    pub subscriptions: Vec<SubscriptionView>,
    /// The subscription this call added or replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
    /// The subscription this call removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<String>,
    /// The caller's live webhooks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub webhooks: Vec<super::webhooks::WebhookView>,
}

/// A `wiki.changed` event in an inbox, with the changes one subscription
/// matched, or a `source.changed` event, with the source change and no
/// path changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxEvent {
    pub position: u64,
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub time: String,
    pub subscription: String,
    #[serde(default)]
    pub changes: Vec<WikiChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceChangedData>,
}

impl Hub {
    /// Adds, replaces or removes one of the caller's subscriptions, and
    /// lists them all.
    pub fn subscribe(
        &self,
        caller: &HubCaller,
        request: &SubscribeRequest,
        now: jiff::Timestamp,
    ) -> Result<SubscriptionList, HubError> {
        Self::require_read(caller)?;
        if let Some(webhook) = &request.webhook {
            self.register_webhook(caller, webhook, now)?;
        }
        if let Some(id) = &request.remove_webhook {
            self.remove_webhook(caller, id, now)?;
        }
        let owners = caller.owners();
        let connection = self.connection(now)?;
        let mut set = None;
        let mut removed = None;
        if let Some(id) = &request.remove {
            if request.has_terms() {
                return Err(HubError::argument(
                    "remove",
                    "remove a subscription in a call of its own",
                ));
            }
            let owner = owned_subscription(&connection, &owners, id)?.ok_or_else(|| {
                HubError::argument("remove", format!("no subscription `{id}` of yours"))
            })?;
            let record = HubRecord::new(
                TYPE_SUBSCRIPTION_REMOVED,
                None,
                &SubscriptionRemovedData {
                    id: id.clone(),
                    owner,
                },
                now,
            )?;
            self.append(&[record], now)?;
            removed = Some(id.clone());
        } else if request.has_terms() {
            let data = self.check_subscription(&connection, caller, &owners, request)?;
            let current: Option<String> = connection
                .query_row(
                    "SELECT data FROM subscriptions WHERE id = ?1",
                    [&data.id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql)?;
            let unchanged = current
                .and_then(|current| serde_json::from_str::<SubscriptionData>(&current).ok())
                .is_some_and(|current| current == data);
            if !unchanged {
                let record = HubRecord::new(TYPE_SUBSCRIPTION_SET, None, &data, now)?;
                self.append(&[record], now)?;
            }
            set = Some(data.id);
        }
        let connection = self.connection(now)?;
        Ok(SubscriptionList {
            subscriptions: subscriptions_of(&connection, &owners)?,
            set,
            removed,
            webhooks: self.webhooks(caller, now)?,
        })
    }

    /// The caller's subscriptions.
    pub fn subscriptions(
        &self,
        caller: &HubCaller,
        now: jiff::Timestamp,
    ) -> Result<Vec<SubscriptionView>, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        subscriptions_of(&connection, &caller.owners())
    }

    /// Records changed vault paths that some subscription matches; returns
    /// how many records were appended. Unmatched changes are not recorded,
    /// so a hub nobody watches paths in stays quiet.
    pub fn record_wiki_changes(
        &self,
        changes: &[WikiChange],
        commit: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<usize, HubError> {
        if changes.is_empty() {
            return Ok(0);
        }
        let connection = self.connection(now)?;
        let subscriptions = path_subscriptions(&connection)?;
        drop(connection);
        if subscriptions.is_empty() {
            return Ok(0);
        }
        let echoes = if commit.is_none() {
            let connection = self.connection(now)?;
            recently_synced_paths(&connection, now)?
        } else {
            std::collections::BTreeSet::new()
        };
        let matched: Vec<WikiChange> = changes
            .iter()
            .filter(|change| !echoes.contains(&change.path))
            .filter(|change| {
                subscriptions
                    .iter()
                    .any(|(_, _, globs)| change_matches(globs, change))
            })
            .cloned()
            .collect();
        let mut records = Vec::new();
        for chunk in matched.chunks(MAX_CHANGES_PER_RECORD) {
            records.push(HubRecord::new(
                TYPE_WIKI_CHANGED,
                None,
                &WikiChangedData {
                    changes: chunk.to_vec(),
                    commit: commit.map(str::to_string),
                },
                now,
            )?);
        }
        if !records.is_empty() {
            self.append(&records, now)?;
        }
        Ok(records.len())
    }

    /// Records a source change when some subscription names its source;
    /// returns whether a record was appended. Baseline deltas are not
    /// changes and are never recorded.
    pub fn record_source_change(
        &self,
        change: &SourceChangedData,
        now: jiff::Timestamp,
    ) -> Result<bool, HubError> {
        if change.baseline || change.added + change.changed + change.removed == 0 {
            return Ok(false);
        }
        let connection = self.connection(now)?;
        let watched = !source_subscriptions(&connection, &change.source)?.is_empty();
        drop(connection);
        if !watched {
            return Ok(false);
        }
        let record = HubRecord::new(
            TYPE_SOURCE_CHANGED,
            Some(format!("source:{}", change.source)),
            change,
            now,
        )?;
        self.append(&[record], now)?;
        Ok(true)
    }

    fn check_subscription(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        owners: &[String],
        request: &SubscribeRequest,
    ) -> Result<SubscriptionData, HubError> {
        let terms = request.paths.len()
            + request.topics.len()
            + request.threads.len()
            + request.principals.len();
        if terms > MAX_TERMS {
            return Err(HubError::Invalid(format!(
                "a subscription holds at most {MAX_TERMS} terms; this one has {terms}"
            )));
        }
        let (id, owner) = if let Some(id) = &request.id {
            let owner = owned_subscription(connection, owners, id)?.ok_or_else(|| {
                HubError::argument("id", format!("no subscription `{id}` of yours"))
            })?;
            (id.clone(), owner)
        } else {
            let held: usize = subscriptions_of(connection, owners)?.len();
            if held >= MAX_SUBSCRIPTIONS {
                return Err(HubError::Invalid(format!(
                    "you hold {held} subscriptions, the most allowed; remove one first"
                )));
            }
            (Ulid::new().to_string(), caller.reader())
        };
        for glob in &request.paths {
            match source_term(glob) {
                Some(source) => check_source_term(caller, source)?,
                None => check_glob(caller, glob)?,
            }
        }
        let topics: Vec<String> = request
            .topics
            .iter()
            .map(|topic| super::bare_topic(topic).to_string())
            .collect();
        for topic in &topics {
            if !self.config.topics.contains_key(topic) {
                return Err(HubError::argument(
                    "topics",
                    format!("no topic `{topic}`; topics: {}", self.topic_names(caller)),
                ));
            }
            if !caller.access.topics.allows(topic) {
                return Err(HubError::PermissionDenied(format!(
                    "this connection may not read topic `{topic}`"
                )));
            }
        }
        for thread in &request.threads {
            // A thread read only through the operator view or open reading
            // keeps its read-only refusal.
            self.visible_thread(connection, caller, thread)
                .map_err(|error| match error {
                    HubError::PermissionDenied(_) => error,
                    _ => HubError::argument(
                        "threads",
                        format!("no thread `{thread}` visible to this connection"),
                    ),
                })?;
        }
        let principals = request
            .principals
            .iter()
            .map(|principal| self.resolve_principal(connection, principal))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(SubscriptionData {
            id,
            owner,
            paths: dedupe(&request.paths),
            topics: dedupe(&topics),
            threads: dedupe(&request.threads),
            principals: dedupe(&principals),
        })
    }

    fn resolve_principal(&self, connection: &Connection, text: &str) -> Result<String, HubError> {
        let address: Address = text
            .parse()
            .map_err(|message: String| HubError::argument("principals", message))?;
        let rename = |error: HubError| match error {
            HubError::Argument { message, .. } => HubError::argument("principals", message),
            other => other,
        };
        match address {
            Address::Grant(name) => Ok(format!(
                "grant:{}",
                grant_key_by_name(connection, &name).map_err(rename)?
            )),
            Address::Session { label, grant } => Ok(format!(
                "session:{label}/{}",
                grant_key_by_name(connection, &grant).map_err(rename)?
            )),
            Address::Human(name) => {
                if self.config.humans.contains_key(&name) {
                    Ok(format!("human:{name}"))
                } else {
                    Err(HubError::argument(
                        "principals",
                        format!("`{name}` is not a person this hub declares"),
                    ))
                }
            }
            Address::Role(_) | Address::Topic(_) => Err(HubError::argument(
                "principals",
                format!("`{text}` is not a sender: use `grant:`, `session:` or `human:`"),
            )),
        }
    }

    /// Unread `wiki.changed` and `source.changed` matches after `position`,
    /// oldest first, at most `limit`; changes the caller may not read are
    /// dropped, and so are events left with none and changes of sources the
    /// caller may not read.
    pub(super) fn inbox_events(
        connection: &Connection,
        caller: &HubCaller,
        position: u64,
        limit: Option<usize>,
    ) -> Result<Vec<InboxEvent>, HubError> {
        let owners = caller.owners();
        let marks = vec!["?"; owners.len()].join(", ");
        let mut values: Vec<rusqlite::types::Value> = vec![rusqlite::types::Value::Integer(
            i64::try_from(position).unwrap_or(i64::MAX),
        )];
        values.extend(owners.into_iter().map(rusqlite::types::Value::Text));
        let limit_clause = limit.map_or(String::new(), |limit| format!(" LIMIT {limit}"));
        let mut statement = connection
            .prepare(&format!(
                "SELECT m.seq, m.subscription, m.changes, e.id, e.kind, e.data, e.time
                 FROM event_matches m JOIN events e ON e.seq = m.seq
                 WHERE m.seq > ? AND m.owner IN ({marks})
                 ORDER BY m.seq, m.subscription{limit_clause}"
            ))
            .map_err(sql)?;
        let rows = statement
            .query_map(params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, u64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let mut events = Vec::new();
        for (position, subscription, changes, id, kind, data, time) in rows {
            if kind == "source.changed" {
                let Ok(source) = serde_json::from_str::<SourceChangedData>(&data) else {
                    continue;
                };
                if !caller.may_read_source(&source.source) {
                    continue;
                }
                events.push(InboxEvent {
                    position,
                    id,
                    kind,
                    time,
                    subscription,
                    changes: Vec::new(),
                    commit: None,
                    source: Some(source),
                });
                continue;
            }
            let mut changes: Vec<WikiChange> = serde_json::from_str(&changes).unwrap_or_default();
            changes.retain(|change| caller.may_read_path(&change.path));
            if changes.is_empty() {
                continue;
            }
            let commit = serde_json::from_str::<WikiChangedData>(&data)
                .ok()
                .and_then(|data| data.commit);
            events.push(InboxEvent {
                position,
                id,
                kind,
                time,
                subscription,
                changes,
                commit,
                source: None,
            });
        }
        Ok(events)
    }
}

/// Records changed vault-relative paths in the vault's hub, when it has one
/// enabled: a path that no longer exists is `deleted`, any other `modified`.
/// Best effort for callers: a vault without a hub records nothing.
pub fn record_vault_changes<I, S>(
    paths: &vulcan_core::VaultPaths,
    changed: I,
    commit: Option<&str>,
) -> Result<usize, HubError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let config = vulcan_core::load_vault_config(paths).config.hub;
    if !config.enabled {
        return Ok(0);
    }
    let recorded: Vec<WikiChange> = changed
        .into_iter()
        .map(Into::into)
        .filter(|path: &String| !path.starts_with(".vulcan/") && !path.starts_with(".git/"))
        .map(|path| WikiChange {
            change: if paths.vault_root().join(&path).exists() {
                super::record::ChangeKind::Modified
            } else {
                super::record::ChangeKind::Deleted
            },
            path,
            from: None,
        })
        .collect();
    if recorded.is_empty() {
        return Ok(0);
    }
    Hub::open(paths, &config)?.record_wiki_changes(&recorded, commit, jiff::Timestamp::now())
}

/// Paths Git sync recorded (with a commit) in the last
/// [`SYNC_ECHO_SECONDS`].
fn recently_synced_paths(
    connection: &Connection,
    now: jiff::Timestamp,
) -> Result<std::collections::BTreeSet<String>, HubError> {
    let since = super::record::format_time(
        now.checked_sub(jiff::SignedDuration::from_secs(SYNC_ECHO_SECONDS))
            .unwrap_or(jiff::Timestamp::UNIX_EPOCH),
    );
    let mut statement = connection
        .prepare("SELECT data FROM events WHERE kind = 'wiki.changed' AND time >= ?1")
        .map_err(sql)?;
    let rows = statement
        .query_map([since], |row| row.get::<_, String>(0))
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    Ok(rows
        .iter()
        .filter_map(|data| serde_json::from_str::<WikiChangedData>(data).ok())
        .filter(|data| data.commit.is_some())
        .flat_map(|data| data.changes.into_iter().map(|change| change.path))
        .collect())
}

/// The owner of subscription `id` when it is one of `owners`.
fn owned_subscription(
    connection: &Connection,
    owners: &[String],
    id: &str,
) -> Result<Option<String>, HubError> {
    let owner: Option<String> = connection
        .query_row(
            "SELECT owner FROM subscriptions WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    Ok(owner.filter(|owner| owners.contains(owner)))
}

fn subscriptions_of(
    connection: &Connection,
    owners: &[String],
) -> Result<Vec<SubscriptionView>, HubError> {
    let marks = vec!["?"; owners.len()].join(", ");
    let mut statement = connection
        .prepare(&format!(
            "SELECT data, since, updated_at FROM subscriptions WHERE owner IN ({marks}) ORDER BY id"
        ))
        .map_err(sql)?;
    let rows = statement
        .query_map(params_from_iter(owners.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    Ok(rows
        .into_iter()
        .filter_map(|(data, since, updated_at)| {
            let data: SubscriptionData = serde_json::from_str(&data).ok()?;
            Some(SubscriptionView {
                id: data.id,
                owner: data.owner,
                paths: data.paths,
                topics: data.topics,
                threads: data.threads,
                principals: data.principals,
                since,
                updated_at,
            })
        })
        .collect())
}

fn check_glob(caller: &HubCaller, glob: &str) -> Result<(), HubError> {
    let invalid = |message: String| HubError::argument("paths", message);
    if glob.is_empty() || glob.chars().count() > MAX_GLOB_CHARS {
        return Err(invalid(format!(
            "a path glob is 1–{MAX_GLOB_CHARS} characters"
        )));
    }
    if glob.starts_with('/') || glob.split('/').any(|segment| segment == "..") {
        return Err(invalid(format!(
            "`{glob}` must be relative to the vault, without `..`"
        )));
    }
    path_glob(glob).map_err(|error| invalid(format!("`{glob}`: {error}")))?;
    if let Some(paths) = &caller.read_paths {
        if !paths.is_unrestricted() && !paths.covers_path_namespace(glob) {
            return Err(HubError::PermissionDenied(format!(
                "this connection may not read every path `{glob}` matches"
            )));
        }
    }
    Ok(())
}

/// A `source:<name>` subscription term: a route name, or `*` for every
/// source, which the caller must be allowed to read.
fn check_source_term(caller: &HubCaller, source: &str) -> Result<(), HubError> {
    let valid = source == "*"
        || (!source.is_empty()
            && source
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')));
    if !valid {
        return Err(HubError::argument(
            "paths",
            format!("`source:{source}` must name a source (`source:<name>`) or `source:*`"),
        ));
    }
    let allowed = if source == "*" {
        caller.may_read_every_source()
    } else {
        caller.may_read_source(source)
    };
    if !allowed {
        return Err(HubError::PermissionDenied(format!(
            "this connection may not read source `{source}`"
        )));
    }
    Ok(())
}

fn dedupe(values: &[String]) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    values
        .iter()
        .filter(|value| seen.insert(value.as_str()))
        .cloned()
        .collect()
}
