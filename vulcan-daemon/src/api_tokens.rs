//! Per-vault API tokens for the daemon REST API (Roadmap 10.2).
//!
//! A token is `vat_<token-id>_<secret>`. The store, outside vault content in
//! the device-local state directory, keeps only the BLAKE3 hash of each
//! secret: the secrets are 256 random bits, so a slow password hash would add
//! cost without adding resistance (see `docs/specs/daemon-rest-api.md`).
//! Tokens bind to a registration ID, so a re-added wiki with the same ID does
//! not revive them.
//!
//! A token's scope says what it may do: a `vault` token calls the vault's REST
//! routes, a `read` token only their reads (`GET`), so a client outside this
//! device, such as the companion's remote calendar views behind a
//! path-limited proxy, cannot write, and a `feed` token only reads its task
//! calendar feed, so it can sit in a calendar subscription URL without
//! exposing anything else. A `notify` token only sends notifications to the
//! vault's notification ingress (`POST <endpoint>/notify/<vault>` on the MCP
//! listener, `docs/design/notifications.md` §3.5) as one person, and is
//! refused by every REST route. A `forward` token is a device token
//! (`docs/design/central-sync-notifications.md` §4): it sends only one
//! device's sync notices and heartbeats to the same ingress, and is refused
//! everywhere else.
//!
//! A token of a scope this binary does not know, written by a newer one, is
//! kept as an opaque entry: it authenticates nothing, but survives when the
//! store is rewritten, so a downgrade never loses it.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use ulid::Ulid;

/// The store version written while every token has the `vault` scope, which
/// older daemons understand.
pub const API_TOKEN_STORE_VERSION: u32 = 1;
/// The store version written once a `feed`, `read`, `notify` or `forward`
/// token (or one of a scope this binary does not know) exists,
/// so a daemon that predates scopes refuses the store instead of treating
/// any as a full vault token. (A daemon older than the `forward` scope
/// refuses a token of an unknown scope the same way; later ones keep it as
/// an opaque entry.)
pub const SCOPED_API_TOKEN_STORE_VERSION: u32 = 2;
pub const API_TOKEN_PREFIX: &str = "vat_";
const STORE_FILE: &str = "api-tokens.json";
const LOCK_FILE: &str = "api-tokens.lock";
const MAX_STORE_BYTES: u64 = 1024 * 1024;
const MAX_TOKENS: usize = 1024;
const MAX_LABEL_CHARS: usize = 128;
const SECRET_BYTES: usize = 32;
/// The ingress rate limit of a `notify` token unless it names one.
pub const DEFAULT_NOTIFY_PER_HOUR: u32 = 30;
/// The highest ingress rate limit a `notify` token may name.
pub const MAX_NOTIFY_PER_HOUR: u32 = 3_600;
const MAX_PERSON_CHARS: usize = 64;
const MAX_DEVICE_CHARS: usize = 63;

/// The store as written: tokens stay raw JSON until sorted into known
/// records and opaque entries.
#[derive(Serialize, Deserialize)]
struct StoreFile {
    version: u32,
    tokens: Vec<serde_json::Value>,
}

/// The store as read.
struct Store {
    tokens: Vec<ApiTokenRecord>,
    /// Tokens of scopes this binary does not know, kept as written.
    opaque: Vec<serde_json::Value>,
}

/// Whether the opaque-token warning was logged in this process; the store
/// is read on every request.
static OPAQUE_WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What a token may do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiTokenScope {
    /// The vault's REST routes, under its permission profile.
    #[default]
    Vault,
    /// The vault's REST reads (`GET`), under its permission profile: every
    /// write route is refused, whatever the profile allows.
    Read,
    /// Only the vault's calendar feeds: `GET /{id}/tasks.ics` and
    /// `GET /{id}/agenda.ics`.
    Feed,
    /// Only the vault's notification ingress on the MCP listener, as the
    /// person its [`NotifyTokenSettings`] name; refused by the REST API.
    Notify,
    /// Only one device's sync notices and heartbeats to the vault's
    /// notification ingress, as its [`ForwardTokenSettings`] say; refused by
    /// the REST API, MCP and the `notify` formats.
    Forward,
}

/// The scopes this binary knows, as stored.
const KNOWN_SCOPES: [&str; 5] = ["vault", "read", "feed", "notify", "forward"];

impl ApiTokenScope {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Vault => "vault",
            Self::Read => "read",
            Self::Feed => "feed",
            Self::Notify => "notify",
            Self::Forward => "forward",
        }
    }
}

/// What a `notify` token's notifications are (design §3.5): for whom, how
/// loud they may be, and how many an hour are taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifyTokenSettings {
    /// A `[notifications.people]` name of the vault.
    pub person: String,
    /// Records may be `alert`; otherwise they are capped at `notify`.
    #[serde(default)]
    pub may_alert: bool,
    /// Notifications taken per rolling hour.
    pub per_hour: u32,
}

impl NotifyTokenSettings {
    fn validate(self) -> Result<Self, ApiTokenError> {
        let person = self.person.trim().to_string();
        if person.is_empty()
            || person.chars().count() > MAX_PERSON_CHARS
            || person.chars().any(char::is_control)
        {
            return Err(ApiTokenError::Invalid(format!(
                "a notify token's person is 1 to {MAX_PERSON_CHARS} characters without control characters"
            )));
        }
        if self.per_hour == 0 || self.per_hour > MAX_NOTIFY_PER_HOUR {
            return Err(ApiTokenError::Invalid(format!(
                "a notify token takes 1 to {MAX_NOTIFY_PER_HOUR} notifications an hour"
            )));
        }
        Ok(Self { person, ..self })
    }
}

/// What a `forward` token is for (design §4): one device, the one person
/// its records go to, and whether they may alert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardTokenSettings {
    /// The device's name: its identity in every key, whatever token it
    /// holds.
    pub device: String,
    /// A `[notifications.people]` name of the vault.
    pub person: String,
    /// Records may be `alert`; otherwise they are capped at `notify`.
    #[serde(default)]
    pub may_alert: bool,
}

impl ForwardTokenSettings {
    fn validate(self) -> Result<Self, ApiTokenError> {
        validate_device_name(&self.device)?;
        let person = self.person.trim().to_string();
        if person.is_empty()
            || person.chars().count() > MAX_PERSON_CHARS
            || person.chars().any(char::is_control)
        {
            return Err(ApiTokenError::Invalid(format!(
                "a forward token's person is 1 to {MAX_PERSON_CHARS} characters without control characters"
            )));
        }
        Ok(Self { person, ..self })
    }
}

/// A device name: 1 to 63 ASCII letters, digits, `.`, `-` or `_`, starting
/// with a letter or digit, so it is safe in record keys and TOML tables.
pub fn validate_device_name(device: &str) -> Result<(), ApiTokenError> {
    let valid = !device.is_empty()
        && device.len() <= MAX_DEVICE_CHARS
        && device.starts_with(|character: char| character.is_ascii_alphanumeric())
        && device
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
    if valid {
        Ok(())
    } else {
        Err(ApiTokenError::Invalid(format!(
            "a device name is 1 to {MAX_DEVICE_CHARS} ASCII letters, digits, `.`, `-` or `_`, starting with a letter or digit"
        )))
    }
}

/// One stored token. The hash never leaves the store: listings use
/// [`ApiTokenSummary`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiTokenRecord {
    pub id: Ulid,
    pub registration_id: Ulid,
    /// The wiki ID when the token was created, for listings of orphaned tokens.
    pub wiki_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "is_vault_scope")]
    pub scope: ApiTokenScope,
    /// Set exactly on `notify` tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<NotifyTokenSettings>,
    /// Set exactly on `forward` tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<ForwardTokenSettings>,
    pub created_unix_ms: u64,
    secret_blake3: String,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_vault_scope(scope: &ApiTokenScope) -> bool {
    *scope == ApiTokenScope::Vault
}

impl std::fmt::Debug for ApiTokenRecord {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ApiTokenRecord")
            .field("id", &self.id)
            .field("registration_id", &self.registration_id)
            .field("wiki_id", &self.wiki_id)
            .field("label", &self.label)
            .field("scope", &self.scope)
            .field("notify", &self.notify)
            .field("forward", &self.forward)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiTokenSummary {
    pub id: Ulid,
    pub wiki_id: String,
    pub registration_id: Ulid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub scope: ApiTokenScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify: Option<NotifyTokenSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forward: Option<ForwardTokenSettings>,
    pub created_unix_ms: u64,
}

impl From<&ApiTokenRecord> for ApiTokenSummary {
    fn from(record: &ApiTokenRecord) -> Self {
        Self {
            id: record.id,
            wiki_id: record.wiki_id.clone(),
            registration_id: record.registration_id,
            label: record.label.clone(),
            scope: record.scope,
            notify: record.notify.clone(),
            forward: record.forward.clone(),
            created_unix_ms: record.created_unix_ms,
        }
    }
}

/// A newly created token. `token` is the only copy of the secret; a dry run
/// leaves it out.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct CreatedApiToken {
    #[serde(flatten)]
    pub summary: ApiTokenSummary,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// A `forward` token made by [`ApiTokenStore::create_forward`], with the
/// device's earlier tokens it replaced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreatedForwardToken {
    #[serde(flatten)]
    pub created: CreatedApiToken,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replaced: Vec<ApiTokenSummary>,
}

impl std::fmt::Debug for CreatedApiToken {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CreatedApiToken")
            .field("summary", &self.summary)
            .field("dry_run", &self.dry_run)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct ApiTokenStore {
    path: PathBuf,
    lock_path: PathBuf,
}

impl ApiTokenStore {
    #[must_use]
    pub fn at(state_root: impl AsRef<Path>) -> Self {
        let directory = state_root.as_ref().join("daemon");
        Self {
            path: directory.join(STORE_FILE),
            lock_path: directory.join(LOCK_FILE),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every stored token, oldest first.
    pub fn list(&self) -> Result<Vec<ApiTokenRecord>, ApiTokenError> {
        Ok(self.read()?.tokens)
    }

    /// Creates a token for one registration and returns its secret once.
    /// A `notify` token needs [`Self::create_notify`].
    pub fn create(
        &self,
        registration_id: Ulid,
        wiki_id: &str,
        label: Option<&str>,
        scope: ApiTokenScope,
        dry_run: bool,
    ) -> Result<CreatedApiToken, ApiTokenError> {
        match scope {
            ApiTokenScope::Notify => Err(ApiTokenError::Invalid(
                "a notify token needs its person and limits".to_string(),
            )),
            ApiTokenScope::Forward => Err(ApiTokenError::Invalid(
                "a forward token needs its device and person".to_string(),
            )),
            _ => {
                let (created, _) =
                    self.create_record(registration_id, wiki_id, label, scope, None, dry_run)?;
                Ok(created)
            }
        }
    }

    /// Creates a `notify` token, which needs a label: the label is the
    /// source its notifications are shown with.
    pub fn create_notify(
        &self,
        registration_id: Ulid,
        wiki_id: &str,
        label: &str,
        settings: NotifyTokenSettings,
        dry_run: bool,
    ) -> Result<CreatedApiToken, ApiTokenError> {
        let settings = settings.validate()?;
        let (created, _) = self.create_record(
            registration_id,
            wiki_id,
            Some(label),
            ApiTokenScope::Notify,
            Some(TokenSettings::Notify(settings)),
            dry_run,
        )?;
        Ok(created)
    }

    /// Creates a device's `forward` token. A device has one live token per
    /// vault: a second is refused unless `replace`, which revokes the old
    /// ones in the same write, so the device keeps its identity (its name)
    /// while the secret changes.
    pub fn create_forward(
        &self,
        registration_id: Ulid,
        wiki_id: &str,
        label: Option<&str>,
        settings: ForwardTokenSettings,
        replace: bool,
        dry_run: bool,
    ) -> Result<CreatedForwardToken, ApiTokenError> {
        let settings = settings.validate()?;
        let label = label.map_or_else(|| format!("device {}", settings.device), str::to_string);
        let (created, replaced) = self.create_record(
            registration_id,
            wiki_id,
            Some(&label),
            ApiTokenScope::Forward,
            Some(TokenSettings::Forward { settings, replace }),
            dry_run,
        )?;
        Ok(CreatedForwardToken { created, replaced })
    }

    fn create_record(
        &self,
        registration_id: Ulid,
        wiki_id: &str,
        label: Option<&str>,
        scope: ApiTokenScope,
        settings: Option<TokenSettings>,
        dry_run: bool,
    ) -> Result<(CreatedApiToken, Vec<ApiTokenSummary>), ApiTokenError> {
        let label = label.map(validate_label).transpose()?;
        let (notify, forward, replace) = match settings {
            Some(TokenSettings::Notify(settings)) => (Some(settings), None, false),
            Some(TokenSettings::Forward { settings, replace }) => (None, Some(settings), replace),
            None => (None, None, false),
        };
        let mut secret = [0_u8; SECRET_BYTES];
        getrandom::fill(&mut secret).map_err(|error| ApiTokenError::Random(error.to_string()))?;
        let secret = URL_SAFE_NO_PAD.encode(secret);
        let record = ApiTokenRecord {
            id: Ulid::new(),
            registration_id,
            wiki_id: wiki_id.to_string(),
            label,
            scope,
            notify,
            forward,
            created_unix_ms: unix_time_ms(),
            secret_blake3: blake3::hash(secret.as_bytes()).to_hex().to_string(),
        };
        let summary = ApiTokenSummary::from(&record);
        let token = format!("{API_TOKEN_PREFIX}{}_{secret}", record.id);
        let mut replaced = Vec::new();
        let mut change = |tokens: &mut Vec<ApiTokenRecord>| {
            if let Some(device) = record.forward.as_ref().map(|forward| &forward.device) {
                // Keys and state on the collector are per device name, not
                // per vault: one name holds live tokens in one vault only.
                if let Some(other) = tokens.iter().find(|token| {
                    token.registration_id != record.registration_id
                        && token
                            .forward
                            .as_ref()
                            .is_some_and(|forward| &forward.device == device)
                }) {
                    return Err(ApiTokenError::Invalid(format!(
                        "device `{device}` already has a forward token for `{}`; a device \
                         forwards to one vault (revoke that token first)",
                        other.wiki_id
                    )));
                }
                let same_device = |token: &ApiTokenRecord| {
                    token.registration_id == record.registration_id
                        && token
                            .forward
                            .as_ref()
                            .is_some_and(|forward| &forward.device == device)
                };
                if tokens.iter().any(same_device) && !replace {
                    return Err(ApiTokenError::Invalid(format!(
                        "device `{device}` already has a forward token for `{wiki_id}`; pass `--replace` to revoke it in the same step"
                    )));
                }
                replaced = tokens
                    .iter()
                    .filter(|token| same_device(token))
                    .map(ApiTokenSummary::from)
                    .collect();
                tokens.retain(|token| !same_device(token));
            }
            if tokens.len() >= MAX_TOKENS {
                return Err(ApiTokenError::Invalid(format!(
                    "at most {MAX_TOKENS} API tokens may exist"
                )));
            }
            tokens.push(record.clone());
            Ok(())
        };
        if dry_run {
            let Store { mut tokens, opaque } = self.read()?;
            change(&mut tokens)?;
            check_token_count(tokens.len() + opaque.len())?;
            return Ok((
                CreatedApiToken {
                    summary,
                    dry_run,
                    token: None,
                },
                replaced,
            ));
        }
        self.mutate(change)?;
        Ok((
            CreatedApiToken {
                summary,
                dry_run,
                token: Some(token),
            },
            replaced,
        ))
    }

    /// Revokes every token of `scope`, in every vault: before a downgrade
    /// past the release that introduced it, say.
    pub fn revoke_scope(
        &self,
        scope: ApiTokenScope,
        dry_run: bool,
    ) -> Result<Vec<ApiTokenSummary>, ApiTokenError> {
        let matching = |tokens: &[ApiTokenRecord]| {
            tokens
                .iter()
                .filter(|token| token.scope == scope)
                .map(ApiTokenSummary::from)
                .collect::<Vec<_>>()
        };
        if dry_run {
            return Ok(matching(&self.read()?.tokens));
        }
        let mut revoked = Vec::new();
        self.mutate(|tokens| {
            revoked = matching(tokens);
            tokens.retain(|token| token.scope != scope);
            Ok(())
        })?;
        Ok(revoked)
    }

    /// Deletes one token. Its holder is refused from the next request on.
    pub fn revoke(&self, id: Ulid, dry_run: bool) -> Result<ApiTokenSummary, ApiTokenError> {
        if dry_run {
            return self
                .read()?
                .tokens
                .iter()
                .find(|token| token.id == id)
                .map(ApiTokenSummary::from)
                .ok_or(ApiTokenError::UnknownToken(id));
        }
        let mut revoked = None;
        self.mutate(|tokens| {
            let position = tokens
                .iter()
                .position(|token| token.id == id)
                .ok_or(ApiTokenError::UnknownToken(id))?;
            revoked = Some(ApiTokenSummary::from(&tokens.remove(position)));
            Ok(())
        })?;
        Ok(revoked.expect("a revoked token was recorded"))
    }

    /// The record a presented bearer token proves, if any. The secret is
    /// compared by hash in constant time.
    pub fn authenticate(&self, presented: &str) -> Result<Option<ApiTokenRecord>, ApiTokenError> {
        let Some((id, secret)) = parse_token(presented) else {
            return Ok(None);
        };
        let expected = blake3::hash(secret.as_bytes()).to_hex().to_string();
        Ok(self.read()?.tokens.into_iter().find(|token| {
            token.id == id && bool::from(token.secret_blake3.as_bytes().ct_eq(expected.as_bytes()))
        }))
    }

    fn read(&self) -> Result<Store, ApiTokenError> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Store {
                    tokens: Vec::new(),
                    opaque: Vec::new(),
                });
            }
            Err(error) => return Err(ApiTokenError::Io(error)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(ApiTokenError::Invalid(format!(
                "API token store at {} is not a regular file",
                self.path.display()
            )));
        }
        if metadata.len() > MAX_STORE_BYTES {
            return Err(ApiTokenError::Invalid(format!(
                "API token store exceeds the {MAX_STORE_BYTES} byte limit"
            )));
        }
        validate_owner_only(&metadata, &self.path)?;
        let store: StoreFile = serde_json::from_slice(&fs::read(&self.path)?)
            .map_err(|error| ApiTokenError::Invalid(format!("API token store: {error}")))?;
        if store.version != API_TOKEN_STORE_VERSION
            && store.version != SCOPED_API_TOKEN_STORE_VERSION
        {
            return Err(ApiTokenError::Invalid(format!(
                "unsupported API token store version {}",
                store.version
            )));
        }
        if store.tokens.len() > MAX_TOKENS {
            return Err(invalid_record());
        }
        let mut tokens = Vec::new();
        let mut opaque = Vec::new();
        for value in store.tokens {
            let unknown_scope = value
                .get("scope")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|scope| !KNOWN_SCOPES.contains(&scope));
            if unknown_scope {
                opaque.push(value);
                continue;
            }
            let token: ApiTokenRecord =
                serde_json::from_value(value).map_err(|_| invalid_record())?;
            if token.secret_blake3.len() != 64
                || (token.scope == ApiTokenScope::Notify) != token.notify.is_some()
                || (token.scope == ApiTokenScope::Forward) != token.forward.is_some()
            {
                return Err(invalid_record());
            }
            tokens.push(token);
        }
        if !opaque.is_empty() && !OPAQUE_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            eprintln!(
                "level=warning event=api_tokens_unknown_scope path={} count={}; tokens of scopes this version does not know are kept but authenticate nothing",
                self.path.display(),
                opaque.len()
            );
        }
        Ok(Store { tokens, opaque })
    }

    fn mutate(
        &self,
        change: impl FnOnce(&mut Vec<ApiTokenRecord>) -> Result<(), ApiTokenError>,
    ) -> Result<(), ApiTokenError> {
        if let Some(parent) = self.lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.lock_path)?;
        lock.lock_exclusive()?;
        let mut store = self.read()?;
        change(&mut store.tokens)?;
        // Opaque entries count too: `read` refuses a store over the limit.
        check_token_count(store.tokens.len() + store.opaque.len())?;
        let version = if !store.opaque.is_empty()
            || store
                .tokens
                .iter()
                .any(|token| token.scope != ApiTokenScope::Vault)
        {
            SCOPED_API_TOKEN_STORE_VERSION
        } else {
            API_TOKEN_STORE_VERSION
        };
        let mut tokens = store
            .tokens
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ApiTokenError::Invalid(error.to_string()))?;
        tokens.extend(store.opaque);
        let mut bytes = serde_json::to_vec_pretty(&StoreFile { version, tokens })
            .map_err(|error| ApiTokenError::Invalid(error.to_string()))?;
        bytes.push(b'\n');
        // Unix files are created owner-only; on Windows the file inherits the
        // per-user state directory's ACL, which `read` verifies.
        vulcan_core::durable::replace(&self.path, &bytes, vulcan_core::durable::Durability::Full)?;
        Ok(())
    }
}

/// The settings a scoped token is created with.
enum TokenSettings {
    Notify(NotifyTokenSettings),
    Forward {
        settings: ForwardTokenSettings,
        replace: bool,
    },
}

fn check_token_count(count: usize) -> Result<(), ApiTokenError> {
    if count > MAX_TOKENS {
        return Err(ApiTokenError::Invalid(format!(
            "at most {MAX_TOKENS} API tokens may exist, tokens of unknown scopes included"
        )));
    }
    Ok(())
}

fn invalid_record() -> ApiTokenError {
    ApiTokenError::Invalid("API token store holds an invalid token record".to_string())
}

/// Splits `vat_<ulid>_<secret>` into its ID and secret.
fn parse_token(presented: &str) -> Option<(Ulid, &str)> {
    let rest = presented.strip_prefix(API_TOKEN_PREFIX)?;
    let (id, secret) = rest.split_once('_')?;
    let id = Ulid::from_string(id).ok()?;
    (secret.len() >= 40
        && secret
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    .then_some((id, secret))
}

/// Whether a bearer value has the shape of an API token, so the caller can
/// tell it from a companion credential.
#[must_use]
pub fn looks_like_api_token(presented: &str) -> bool {
    presented.starts_with(API_TOKEN_PREFIX)
}

fn validate_label(label: &str) -> Result<String, ApiTokenError> {
    let label = label.trim();
    if label.is_empty()
        || label.chars().count() > MAX_LABEL_CHARS
        || label.chars().any(char::is_control)
    {
        return Err(ApiTokenError::Invalid(format!(
            "API token labels are 1 to {MAX_LABEL_CHARS} characters without control characters"
        )));
    }
    Ok(label.to_string())
}

#[cfg(unix)]
fn validate_owner_only(metadata: &fs::Metadata, path: &Path) -> Result<(), ApiTokenError> {
    use std::os::unix::fs::PermissionsExt;
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(ApiTokenError::Invalid(format!(
            "API token store at {} is accessible by group or other users",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(windows)]
fn validate_owner_only(_metadata: &fs::Metadata, path: &Path) -> Result<(), ApiTokenError> {
    vulcan_app::windows_acl::verify_private_path(path).map_err(|error| {
        ApiTokenError::Invalid(format!(
            "API token store at {} is not private to the current user: {error}",
            path.display()
        ))
    })
}

#[cfg(not(any(unix, windows)))]
#[allow(clippy::unnecessary_wraps)]
fn validate_owner_only(_metadata: &fs::Metadata, _path: &Path) -> Result<(), ApiTokenError> {
    Ok(())
}

fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[derive(Debug)]
pub enum ApiTokenError {
    UnknownToken(Ulid),
    Random(String),
    Invalid(String),
    Io(std::io::Error),
}

impl Display for ApiTokenError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownToken(id) => write!(formatter, "unknown API token `{id}`"),
            Self::Random(detail) | Self::Invalid(detail) => formatter.write_str(detail),
            Self::Io(error) => Display::fmt(error, formatter),
        }
    }
}

impl Error for ApiTokenError {}

impl From<std::io::Error> for ApiTokenError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_created_token_authenticates_until_it_is_revoked() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        let registration = Ulid::new();
        let created = store
            .create(
                registration,
                "notes",
                Some("phone"),
                ApiTokenScope::Vault,
                false,
            )
            .unwrap();
        let token = created.token.clone().unwrap();
        assert!(token.starts_with("vat_"));
        assert!(!format!("{created:?}").contains(&token));

        let record = store.authenticate(&token).unwrap().unwrap();
        assert_eq!(record.registration_id, registration);
        assert_eq!(record.label.as_deref(), Some("phone"));
        let stored = fs::read_to_string(store.path()).unwrap();
        // The secret follows the ID and may itself contain `_`.
        let (_, secret) = parse_token(&token).unwrap();
        assert!(!stored.contains(secret), "the secret is never stored");

        let mut forged = token.clone();
        forged.pop();
        forged.push(if token.ends_with('A') { 'B' } else { 'A' });
        assert!(store.authenticate(&forged).unwrap().is_none());
        assert!(store.authenticate("not-a-token").unwrap().is_none());

        store.revoke(created.summary.id, false).unwrap();
        assert!(store.authenticate(&token).unwrap().is_none());
        assert!(matches!(
            store.revoke(created.summary.id, false),
            Err(ApiTokenError::UnknownToken(_))
        ));
    }

    fn forward(device: &str) -> ForwardTokenSettings {
        ForwardTokenSettings {
            device: device.to_string(),
            person: " eric ".to_string(),
            may_alert: true,
        }
    }

    #[test]
    fn a_device_has_one_forward_token_unless_replaced() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        let registration = Ulid::new();
        let first = store
            .create_forward(
                registration,
                "grimoire",
                None,
                forward("mako"),
                false,
                false,
            )
            .unwrap();
        let record = store
            .authenticate(first.created.token.as_deref().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(record.scope, ApiTokenScope::Forward);
        assert_eq!(record.label.as_deref(), Some("device mako"));
        let settings = record.forward.unwrap();
        assert_eq!(
            (settings.device.as_str(), settings.person.as_str()),
            ("mako", "eric")
        );
        assert!(settings.may_alert);

        let refused = store
            .create_forward(
                registration,
                "grimoire",
                None,
                forward("mako"),
                false,
                false,
            )
            .unwrap_err();
        assert!(refused.to_string().contains("--replace"), "{refused}");
        // The same name in another vault is refused, even with
        // `--replace`: keys on the collector are per device name.
        for replace in [false, true] {
            let other = store
                .create_forward(Ulid::new(), "saga", None, forward("mako"), replace, false)
                .unwrap_err();
            assert!(other.to_string().contains("grimoire"), "{other}");
        }
        // Another device is independent.
        store
            .create_forward(
                registration,
                "grimoire",
                None,
                forward("normandy"),
                false,
                false,
            )
            .unwrap();

        let dry = store
            .create_forward(registration, "grimoire", None, forward("mako"), true, true)
            .unwrap();
        assert_eq!(dry.replaced.len(), 1);
        assert!(dry.created.token.is_none());
        assert!(store
            .authenticate(first.created.token.as_deref().unwrap())
            .unwrap()
            .is_some());

        let second = store
            .create_forward(registration, "grimoire", None, forward("mako"), true, false)
            .unwrap();
        assert_eq!(
            second
                .replaced
                .iter()
                .map(|token| token.id)
                .collect::<Vec<_>>(),
            [first.created.summary.id]
        );
        assert!(store
            .authenticate(first.created.token.as_deref().unwrap())
            .unwrap()
            .is_none());
        assert!(store
            .authenticate(second.created.token.as_deref().unwrap())
            .unwrap()
            .is_some());
    }

    #[test]
    fn forward_tokens_need_a_valid_device_and_person() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        for device in ["", "-lead", "has space", "ümlaut", &"x".repeat(64)] {
            assert!(
                store
                    .create_forward(Ulid::new(), "grimoire", None, forward(device), false, true)
                    .is_err(),
                "{device:?}"
            );
        }
        let mut nobody = forward("mako");
        nobody.person = " ".to_string();
        assert!(store
            .create_forward(Ulid::new(), "grimoire", None, nobody, false, true)
            .is_err());
        assert!(store
            .create(Ulid::new(), "grimoire", None, ApiTokenScope::Forward, true)
            .is_err());
    }

    #[test]
    fn revoking_a_scope_removes_its_tokens_in_every_vault() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        let vault = store
            .create(Ulid::new(), "grimoire", None, ApiTokenScope::Vault, false)
            .unwrap();
        for (wiki, device) in [("grimoire", "mako"), ("saga", "normandy")] {
            store
                .create_forward(Ulid::new(), wiki, None, forward(device), false, false)
                .unwrap();
        }
        assert_eq!(
            store
                .revoke_scope(ApiTokenScope::Forward, true)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(store.list().unwrap().len(), 3, "a dry run revokes nothing");
        let revoked = store.revoke_scope(ApiTokenScope::Forward, false).unwrap();
        assert_eq!(revoked.len(), 2);
        let left = store.list().unwrap();
        assert_eq!(
            left.iter().map(|token| token.id).collect::<Vec<_>>(),
            [vault.summary.id]
        );
        let stored: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(stored["version"], API_TOKEN_STORE_VERSION);
    }

    #[test]
    fn tokens_of_unknown_scopes_count_against_the_limit() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        store
            .create(Ulid::new(), "grimoire", None, ApiTokenScope::Vault, false)
            .unwrap();
        let mut stored: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        let template = stored["tokens"][0].clone();
        let tokens = stored["tokens"].as_array_mut().unwrap();
        while tokens.len() < MAX_TOKENS {
            let mut future = template.clone();
            future["id"] = serde_json::json!(Ulid::new().to_string());
            future["scope"] = serde_json::json!("teleport");
            tokens.push(future);
        }
        vulcan_core::durable::replace(
            store.path(),
            &serde_json::to_vec(&stored).unwrap(),
            vulcan_core::durable::Durability::Full,
        )
        .unwrap();
        for dry_run in [true, false] {
            assert!(store
                .create(Ulid::new(), "saga", None, ApiTokenScope::Vault, dry_run)
                .is_err());
        }
        assert_eq!(store.list().unwrap().len(), 1, "the store stays readable");
    }

    #[test]
    fn a_token_of_an_unknown_scope_is_kept_through_a_rewrite() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        let vault = store
            .create(Ulid::new(), "grimoire", None, ApiTokenScope::Vault, false)
            .unwrap();
        let mut stored: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        let mut future = stored["tokens"][0].clone();
        future["id"] = serde_json::json!(Ulid::new().to_string());
        future["scope"] = serde_json::json!("teleport");
        future["teleport"] = serde_json::json!({ "to": "mars" });
        stored["tokens"]
            .as_array_mut()
            .unwrap()
            .push(future.clone());
        vulcan_core::durable::replace(
            store.path(),
            &serde_json::to_vec(&stored).unwrap(),
            vulcan_core::durable::Durability::Full,
        )
        .unwrap();

        assert_eq!(
            store.list().unwrap().len(),
            1,
            "the unknown token is not listed"
        );
        assert!(store
            .authenticate(vault.token.as_deref().unwrap())
            .unwrap()
            .is_some());
        store
            .create(Ulid::new(), "saga", None, ApiTokenScope::Vault, false)
            .unwrap();
        let rewritten: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert!(rewritten["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .any(|token| token == &future));
        assert_eq!(
            rewritten["version"], SCOPED_API_TOKEN_STORE_VERSION,
            "an older daemon refuses the store instead of taking the token for a vault token"
        );
    }

    #[test]
    fn feed_tokens_keep_their_scope_and_mark_the_store() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        let vault = store
            .create(Ulid::new(), "notes", None, ApiTokenScope::Vault, false)
            .unwrap();
        let version = || -> u32 {
            let stored: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
            u32::try_from(stored["version"].as_u64().unwrap()).unwrap()
        };
        assert_eq!(version(), API_TOKEN_STORE_VERSION);
        assert!(!fs::read_to_string(store.path()).unwrap().contains("scope"));

        let feed = store
            .create(
                Ulid::new(),
                "notes",
                Some("phone calendar"),
                ApiTokenScope::Feed,
                false,
            )
            .unwrap();
        assert_eq!(feed.summary.scope, ApiTokenScope::Feed);
        // A daemon that predates scopes refuses the store rather than
        // treating the feed token as a vault token.
        assert_eq!(version(), SCOPED_API_TOKEN_STORE_VERSION);
        let record = store.authenticate(&feed.token.unwrap()).unwrap().unwrap();
        assert_eq!(record.scope, ApiTokenScope::Feed);
        let record = store.authenticate(&vault.token.unwrap()).unwrap().unwrap();
        assert_eq!(record.scope, ApiTokenScope::Vault);

        store.revoke(feed.summary.id, false).unwrap();
        assert_eq!(version(), API_TOKEN_STORE_VERSION);
    }

    #[test]
    fn read_tokens_keep_their_scope_and_mark_the_store() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        let read = store
            .create(
                Ulid::new(),
                "notes",
                Some("laptop agenda"),
                ApiTokenScope::Read,
                false,
            )
            .unwrap();
        assert_eq!(read.summary.scope, ApiTokenScope::Read);
        let stored: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(stored["version"], SCOPED_API_TOKEN_STORE_VERSION);
        assert_eq!(stored["tokens"][0]["scope"], "read");
        let record = store.authenticate(&read.token.unwrap()).unwrap().unwrap();
        assert_eq!(record.scope, ApiTokenScope::Read);
    }

    #[test]
    fn notify_tokens_carry_their_person_and_limits() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        let settings = NotifyTokenSettings {
            person: " eric ".to_string(),
            may_alert: true,
            per_hour: DEFAULT_NOTIFY_PER_HOUR,
        };
        assert!(matches!(
            store.create(Ulid::new(), "notes", None, ApiTokenScope::Notify, false),
            Err(ApiTokenError::Invalid(_))
        ));
        for invalid in [
            NotifyTokenSettings {
                person: " ".to_string(),
                ..settings.clone()
            },
            NotifyTokenSettings {
                per_hour: 0,
                ..settings.clone()
            },
            NotifyTokenSettings {
                per_hour: MAX_NOTIFY_PER_HOUR + 1,
                ..settings.clone()
            },
        ] {
            assert!(store
                .create_notify(Ulid::new(), "notes", "alertmanager", invalid, false)
                .is_err());
        }
        let created = store
            .create_notify(Ulid::new(), "notes", "alertmanager", settings, false)
            .unwrap();
        assert_eq!(created.summary.scope, ApiTokenScope::Notify);
        let stored: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(stored["version"], SCOPED_API_TOKEN_STORE_VERSION);
        assert_eq!(stored["tokens"][0]["scope"], "notify");
        assert_eq!(stored["tokens"][0]["notify"]["person"], "eric");
        let record = store
            .authenticate(&created.token.unwrap())
            .unwrap()
            .unwrap();
        let notify = record.notify.unwrap();
        assert_eq!(notify.person, "eric");
        assert!(notify.may_alert);
        assert_eq!(notify.per_hour, 30);
    }

    #[test]
    fn a_notify_scope_without_its_settings_is_refused() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        store
            .create(Ulid::new(), "notes", None, ApiTokenScope::Read, false)
            .unwrap();
        let text = fs::read_to_string(store.path())
            .unwrap()
            .replace("\"read\"", "\"notify\"");
        vulcan_core::durable::replace(
            store.path(),
            text.as_bytes(),
            vulcan_core::durable::Durability::Full,
        )
        .unwrap();
        assert!(matches!(store.list(), Err(ApiTokenError::Invalid(_))));
    }

    #[test]
    fn dry_runs_neither_store_nor_reveal_a_token() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        let preview = store
            .create(Ulid::new(), "notes", None, ApiTokenScope::Vault, true)
            .unwrap();
        assert!(preview.token.is_none());
        assert!(store.list().unwrap().is_empty());

        let created = store
            .create(Ulid::new(), "notes", None, ApiTokenScope::Vault, false)
            .unwrap();
        store.revoke(created.summary.id, true).unwrap();
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn labels_are_bounded_single_line_text() {
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        for label in ["", "line\nbreak", &"x".repeat(129)] {
            assert!(store
                .create(
                    Ulid::new(),
                    "notes",
                    Some(label),
                    ApiTokenScope::Vault,
                    false
                )
                .is_err());
        }
        assert!(store.list().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_store_readable_by_others_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let temporary = tempfile::tempdir().unwrap();
        let store = ApiTokenStore::at(temporary.path());
        let created = store
            .create(Ulid::new(), "notes", None, ApiTokenScope::Vault, false)
            .unwrap();
        fs::set_permissions(store.path(), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store
            .authenticate(created.token.as_deref().unwrap())
            .is_err());
    }
}
