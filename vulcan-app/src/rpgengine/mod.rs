//! rpg-engine wikis as an integration connector (roadmap 15.8).
//!
//! rpg-engine (Eric's tabletop app) serves its written wikis to integrations
//! over its sync API, `/v1/sync` (rpg-engine's step 13, contract in
//! `docs/specs/rpg-engine-connector.md`). A GM mints an integration token for
//! one wiki; the token reads the pages its audiences allow. Pages have stable
//! ids, a parent (a shelf or another page), a revision (`rev`) and the
//! `sha256:` hash of their canonical Markdown, whose links name pages by id
//! (`[text](rpg:page:<id>#slug)`).
//!
//! Pull routes follow the change feed into a vault review folder. Push routes
//! publish vault notes as pages the vault leads (rpg-engine's step 13d
//! writes): created with client `UUIDv7` ids and an audience, updated with
//! `If-Match`, widened only by replacing, files uploaded by BLAKE3.

mod bind;
#[cfg(feature = "web")]
mod client;
mod inbound;
mod memory;
mod outbound;
pub(crate) mod pull;
mod push;
mod state;
mod transform;

pub use bind::{adopt_rpgengine_page, detach_rpgengine_page, RpgBindReport};
#[cfg(feature = "web")]
pub use client::{HttpRpgEngineClient, RpgEngineClientOptions};
pub use memory::MemoryRpgEngine;
pub use pull::{
    pull_rpgengine, RpgMissingPolicy, RpgPullAction, RpgPullActionKind, RpgPullAuthority,
    RpgPullReport, RpgPullRequest,
};
pub use push::{
    push_rpgengine, RpgPushAction, RpgPushActionKind, RpgPushDiagnostic, RpgPushReport,
    RpgPushRequest,
};
pub(crate) use state::route_bindings;
pub use state::{mapped_page_count, pulled_note_paths, pulled_page_paths, pushed_page_ids};
pub use transform::heading_slug;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter, Write as _};

/// The API name the capability document must announce.
pub const API_NAME: &str = "rpg-engine/wiki-sync";
/// The API version this connector was first written against (`/v1/sync`).
pub const API_VERSION: u32 = 1;
/// The second version (`/v2/sync`, RFC 0003): tokens over several wikis in
/// one reader class, a feed over all of them, tombstones, typed props.
pub const API_VERSION_2: u32 = 2;
/// Features the read half relies on; a server missing one is refused.
pub const REQUIRED_FEATURES: &[&str] =
    &["canonical", "links:id", "anchors", "strict-codes", "feed"];
/// What the read half relies on over `/v2/sync`.
pub const REQUIRED_FEATURES_V2: &[&str] = &[
    "classes",
    "canonical",
    "links:id",
    "anchors",
    "strict-codes",
    "feed",
];
/// Features a push route relies on beyond [`REQUIRED_FEATURES`] (rpg-engine's
/// step 13d writes).
pub const PUSH_FEATURES: &[&str] = &[
    "write",
    "modes",
    "idempotency",
    "files",
    "dry-run",
    "replace",
    "redirects",
    "conflicts",
];
/// What a push relies on over `/v2/sync` beyond [`REQUIRED_FEATURES_V2`]:
/// v1's write features, with files uploaded wiki by wiki (`files:wiki`) and
/// every write's precondition checked (`preconditions`).
pub const PUSH_FEATURES_V2: &[&str] = &[
    "write",
    "modes",
    "idempotency",
    "dry-run",
    "preconditions",
    "replace",
    "redirects",
    "conflicts",
    "files:wiki",
];
/// The v2 feature that carries typed `props`, `note_name` and `entity_id`
/// on entries and writes (RFC 0003 §6, §7).
pub const FEATURE_PROPERTIES: &str = "properties";
/// What a push sends as `allow` beside `strict: true`: a link to a page made
/// later in the same run, and a file whose bytes go up after its page.
pub const PUSH_ALLOWED_CODES: &[&str] = &["link.forward", "file.missing"];

/// `GET /v1/sync`, the capability document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub api: String,
    pub version: u32,
    #[serde(default)]
    pub server: Option<ServerInfo>,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub limits: Limits,
    /// What the presented token may do; absent without a token.
    #[serde(default)]
    pub token: Option<TokenInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ServerInfo {
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub protocol: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Limits {
    #[serde(default)]
    pub reads_per_minute: Option<u32>,
    #[serde(default)]
    pub list_max: Option<u32>,
    #[serde(default)]
    pub feed_max: Option<u32>,
    #[serde(default)]
    pub feed_days: Option<u32>,
    /// Writes a minute for this integration.
    #[serde(default)]
    pub writes_per_minute: Option<u32>,
    /// Writes a minute for all integrations of the wiki's home together.
    #[serde(default)]
    pub campaign_writes_per_minute: Option<u32>,
    #[serde(default)]
    pub markdown_chars: Option<u64>,
    #[serde(default)]
    pub request_bytes: Option<u64>,
    #[serde(default)]
    pub file_bytes: Option<u64>,
    /// Writes let through at once before the per-minute pacing applies.
    #[serde(default)]
    pub write_burst: Option<u32>,
    /// v2's read budget, in read units (one a request, more for many bodies).
    #[serde(default)]
    pub read_units_per_minute: Option<u32>,
    /// v2's write budget per token, in write units (one a write of up to
    /// 64 KiB).
    #[serde(default)]
    pub write_units_per_minute: Option<u32>,
    /// v2's write budget for all tokens of a wiki's home together.
    #[serde(default)]
    pub home_write_units_per_minute: Option<u32>,
}

impl Limits {
    /// The writes a minute one client keeps to: the lower of its own budget
    /// and the campaign's, which all its integrations share (so this client
    /// can never count on more than that), or `None` when neither is given.
    #[must_use]
    pub fn write_budget(&self) -> Option<u32> {
        let own = self.writes_per_minute.or(self.write_units_per_minute);
        let shared = self
            .campaign_writes_per_minute
            .or(self.home_write_units_per_minute);
        match (own, shared) {
            (Some(own), Some(shared)) => Some(own.min(shared)),
            (own, shared) => own.or(shared),
        }
    }

    /// The reads a minute one client keeps to: v1's requests or v2's read
    /// units (a client that reads one body a request spends one unit each).
    #[must_use]
    pub fn read_budget(&self) -> Option<u32> {
        self.reads_per_minute.or(self.read_units_per_minute)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenInfo {
    /// The integration the token belongs to; events it caused carry it in
    /// `by.integration`.
    pub integration: String,
    #[serde(default)]
    pub name: String,
    /// v1's one wiki; empty on v2, whose token names `wikis`.
    #[serde(default)]
    pub wiki: String,
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub write: bool,
    /// `["all"]` (a players' route) or `["all", "restricted"]` (a GM route);
    /// v2 says `class` instead.
    #[serde(default)]
    pub audiences: Vec<String>,
    /// v2's reader class: `gm` or `readers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// v2's wikis, each with its status for this token.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wikis: Vec<TokenWiki>,
}

/// One wiki of a v2 token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenWiki {
    pub id: String,
    /// `ok`, `archived` (read only), or why it is not served:
    /// `minterGone`, `trashed`, `detached`.
    #[serde(default)]
    pub status: String,
}

impl TokenInfo {
    /// The audiences the token reads: v1's list, or v2's class as one
    /// (`gm` reads GM and player pages, `readers` the players' alone).
    #[must_use]
    pub fn read_audiences(&self) -> Vec<String> {
        if !self.audiences.is_empty() {
            return self.audiences.clone();
        }
        match self.class.as_deref() {
            Some("gm") => vec!["all".to_string(), "restricted".to_string()],
            Some("readers") => vec!["all".to_string()],
            _ => Vec::new(),
        }
    }

    /// The status of `wiki` for a v2 token, `None` when it does not hold it.
    #[must_use]
    pub fn wiki_status(&self, wiki: &str) -> Option<&str> {
        self.wikis
            .iter()
            .find(|held| held.id == wiki)
            .map(|held| held.status.as_str())
    }
}

/// Refuses a server whose API, version, or features this connector does not
/// know, and a token that cannot read `wiki`.
///
/// # Errors
///
/// [`RpgError::Incompatible`] naming what is missing.
pub fn check_capabilities(capabilities: &Capabilities, wiki: &str) -> Result<(), RpgError> {
    let required = match capabilities.version {
        API_VERSION if capabilities.api == API_NAME => REQUIRED_FEATURES,
        API_VERSION_2 if capabilities.api == API_NAME => REQUIRED_FEATURES_V2,
        _ => {
            return Err(RpgError::Incompatible(format!(
                "the server speaks `{}` version {}, not `{API_NAME}` version {API_VERSION} or {API_VERSION_2}",
                capabilities.api.chars().take(64).collect::<String>(),
                capabilities.version
            )))
        }
    };
    let missing = missing_features(capabilities, required);
    if !missing.is_empty() {
        return Err(RpgError::Incompatible(format!(
            "the server lacks the sync feature(s) {}",
            missing.join(", ")
        )));
    }
    let Some(token) = &capabilities.token else {
        return Err(RpgError::Unauthorized);
    };
    if capabilities.version == API_VERSION_2 {
        return match token.wiki_status(wiki) {
            None => Err(RpgError::Incompatible(format!(
                "the token does not hold the profile's wiki `{wiki}` (it holds {})",
                token
                    .wikis
                    .iter()
                    .map(|held| format!("`{}`", held.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
            Some("ok" | "archived") => Ok(()),
            Some(status) => Err(RpgError::Incompatible(format!(
                "rpg-engine does not serve wiki `{wiki}` to this token: {}",
                wiki_status_reason(status)
            ))),
        };
    }
    if token.wiki != wiki {
        return Err(RpgError::Incompatible(format!(
            "the token belongs to wiki `{}`, not the profile's `{wiki}`",
            token.wiki
        )));
    }
    if !token.read {
        return Err(RpgError::Forbidden);
    }
    Ok(())
}

fn missing_features(capabilities: &Capabilities, required: &[&'static str]) -> Vec<&'static str> {
    required
        .iter()
        .filter(|feature| !capabilities.features.iter().any(|have| have == *feature))
        .copied()
        .collect()
}

/// What a v2 wiki status other than `ok` or `archived` means.
fn wiki_status_reason(status: &str) -> String {
    match status {
        "minterGone" => {
            "the GM who minted the token may no longer read it; mint a new token".to_string()
        }
        "trashed" => "the wiki or its campaign is in the trash".to_string(),
        "detached" => "its campaign is no longer attached to the token's world".to_string(),
        other => format!("status `{}`", other.chars().take(32).collect::<String>()),
    }
}

/// [`check_capabilities`] plus what a push needs: the write features and a
/// token that may write.
///
/// # Errors
///
/// [`RpgError::Incompatible`] naming what is missing.
pub fn check_push_capabilities(capabilities: &Capabilities, wiki: &str) -> Result<(), RpgError> {
    check_capabilities(capabilities, wiki)?;
    let v2 = capabilities.version == API_VERSION_2;
    let missing = missing_features(
        capabilities,
        if v2 { PUSH_FEATURES_V2 } else { PUSH_FEATURES },
    );
    if !missing.is_empty() {
        return Err(RpgError::Incompatible(format!(
            "the server lacks the sync write feature(s) {}",
            missing.join(", ")
        )));
    }
    if !capabilities.token.as_ref().is_some_and(|token| token.write) {
        return Err(RpgError::Incompatible(
            "the integration token may not write; a push route needs a token minted with write access"
                .to_string(),
        ));
    }
    if v2
        && capabilities
            .token
            .as_ref()
            .and_then(|token| token.wiki_status(wiki))
            == Some("archived")
    {
        return Err(RpgError::Incompatible(format!(
            "wiki `{wiki}` belongs to an archived campaign, which rpg-engine serves read-only"
        )));
    }
    Ok(())
}

/// `GET /v1/sync/wikis/{wiki}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wiki {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub shelves: Vec<Shelf>,
    /// The feed's cursor now (v2's client takes it from `GET /cursor`).
    #[serde(default)]
    pub cursor: String,
    /// v2: whether typed `props` may be written here (the home has a
    /// world).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed: Option<bool>,
}

/// A shelf: a top-level page, the parent of a wiki's pages.
///
/// A campaign's shelves have roles (`handouts`, `journal`, `people`,
/// `links`, `gm`). A world's wiki lists every shelf with its settings and
/// gives a role only to its locked shelf (`gm`); the others have `null`,
/// read here as an empty role, so a client finds them by id (RFC 0003 §6.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shelf {
    pub id: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub role: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub title: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub audience: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub readers: String,
    /// A world shelf's settings: the page type a new page on it takes.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub page_type: Option<String>,
    /// The entity type a new entity on it takes, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// `gm` when a new page on it starts as the authors' alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
}

impl Shelf {
    /// The shelf's role, or its title when it has none (a world's shelf),
    /// for messages.
    #[must_use]
    pub fn label(&self) -> &str {
        if self.role.is_empty() {
            &self.title
        } else {
            &self.role
        }
    }
}

/// A string field the server may send as `null`, read as empty.
fn null_as_empty<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// Who caused a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct By {
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub integration: Option<String>,
}

/// A file a page names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageFile {
    pub hash: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, rename = "type")]
    pub content_type: String,
    #[serde(default)]
    pub size: u64,
}

/// One page as the listing and the feed show it, without its body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageEntry {
    pub id: String,
    /// A shelf's or another page's id.
    pub parent: String,
    #[serde(default)]
    pub shelf: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default, rename = "type")]
    pub page_type: String,
    #[serde(default)]
    pub order: Option<String>,
    /// `inherit`, `restricted`, or `some`.
    #[serde(default)]
    pub audience: String,
    /// Who reads it, computed: `all`, `restricted`, or `some`.
    #[serde(default)]
    pub readers: String,
    pub rev: String,
    pub hash: String,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub integration: Option<String>,
    #[serde(default)]
    pub modified: Option<String>,
    #[serde(default)]
    pub by: Option<By>,
    #[serde(default)]
    pub files: Vec<PageFile>,
    /// How many of `files` have no bytes up yet.
    #[serde(default)]
    pub files_missing: u64,
    /// The vault hash the app declined ("Keep mine"), on pages bound to the
    /// token's integration.
    #[serde(default)]
    pub declined: Option<String>,
    /// v2's `live` or `tombstone` (a page a vault deleted, frozen and
    /// narrowed to its GMs); absent on v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// v2 `properties`: the entity's id, on pages with `props`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    /// v2 `properties`: the vault note's name, on the GMs' route only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_name: Option<String>,
    /// v2 `properties`: the hash of the props the token's class is served,
    /// full on single reads and write answers, short on listings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub props_hash: Option<String>,
}

/// `GET …/pages/{id}`: an entry and its canonical Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    #[serde(flatten)]
    pub entry: PageEntry,
    pub markdown: String,
    /// v2 `properties`: the props the token's class is served, as ordered
    /// JSON (`JSON.stringify` form); the client reads them apart, since a
    /// JSON value would sort their keys.
    #[serde(skip)]
    pub props: Option<String>,
}

/// One page of `GET …/pages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    #[serde(default)]
    pub pages: Vec<PageEntry>,
    #[serde(default)]
    pub next: Option<String>,
    /// The feed's cursor, taken before this page was read (v2's client takes
    /// it from `GET /cursor` before the first page).
    #[serde(default)]
    pub cursor: String,
}

/// One event of the feed. Fields beyond `page` and `kind` depend on the kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedEvent {
    #[serde(default)]
    pub at: Option<String>,
    /// v2's wiki the event belongs to (its feed covers every wiki of the
    /// token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wiki: Option<String>,
    pub page: String,
    pub kind: String,
    #[serde(default)]
    pub parts: Vec<String>,
    #[serde(default)]
    pub rev: Option<String>,
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub entry: Option<PageEntry>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub order: Option<String>,
    #[serde(default)]
    pub shelf: Option<String>,
    #[serde(default)]
    pub audience: Option<String>,
    #[serde(default)]
    pub readers: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub integration: Option<String>,
    /// v1 names the new page; v2 `{wiki, page}`, read as its page.
    #[serde(default, deserialize_with = "page_ref")]
    pub replaced_by: Option<String>,
    /// The old id, on an `update` a replace caused.
    #[serde(default)]
    pub replaced: Option<String>,
    /// Set on an `update` the server made with no one editing: `readers`,
    /// `replaced`, `redirect`, or `form`. An update without one is an edit.
    #[serde(default)]
    pub cause: Option<String>,
    /// A `settled` event's `app` ("Keep mine") or `vault`.
    #[serde(default)]
    pub resolution: Option<String>,
    /// The vault hash the app declined, on `settled` with `app`.
    #[serde(default)]
    pub declined: Option<String>,
    #[serde(default)]
    pub by: Option<By>,
}

/// A canonicalisation diagnostic (`{code, text, line}`), `fatal` when a
/// strict write was refused for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteDiagnostic {
    pub code: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fatal: bool,
    /// v2 props diagnostics: `error`, `warning` or `info`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    /// v2 props diagnostics: where in `props`, keys and indices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<serde_json::Value>,
}

impl WriteDiagnostic {
    /// Where a props diagnostic points, as `cites[0]`; empty for a body's.
    #[must_use]
    pub fn props_path(&self) -> String {
        let mut out = String::new();
        for part in &self.path {
            match part {
                serde_json::Value::Number(index) => {
                    let _ = write!(out, "[{index}]");
                }
                serde_json::Value::String(key) if out.is_empty() => out.push_str(key),
                serde_json::Value::String(key) => {
                    out.push('.');
                    out.push_str(key);
                }
                other => out.push_str(&other.to_string()),
            }
        }
        out
    }
}

/// `POST …/pages`: a page made by the token's integration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreatePage {
    /// The client's `UUIDv7`.
    pub id: String,
    pub parent: String,
    pub title: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub page_type: Option<String>,
    /// `inherit` or `restricted`; always sent (no shelf default).
    pub audience: String,
    pub mode: String,
    pub markdown: String,
    pub files: Vec<PageFile>,
    pub strict: bool,
    pub allow: Vec<String>,
    /// The page this one replaces, widening it (§3.9 3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// v2 `properties`: the note's frontmatter as ordered JSON
    /// (`JSON.stringify` form), which the client splices in as `props`
    /// unchanged, since a JSON value would reorder its keys.
    #[serde(skip)]
    pub props: Option<String>,
    /// v2 `properties`: the vault note's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note_name: Option<String>,
}

/// `PUT …/pages/{id}`: the fields to change; absent ones stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct UpdatePage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub page_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<PageFile>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    pub strict: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// The body hash last agreed, which v2's client sends as `base.hash`
    /// beside `If-Match`: a write whose body moved since is then refused as
    /// `moved: ["body"]`, and rpg-engine records the conflict for its GM to
    /// settle (with `If-Match` alone v2 says only that the revision moved,
    /// and records none). v1 has no `base` and never sends it.
    #[serde(skip)]
    pub base_hash: Option<String>,
    /// v2 `properties`: new props, as [`CreatePage::props`].
    #[serde(skip)]
    pub props: Option<String>,
    /// The props hash last agreed, sent as `base.props_hash` with `props`
    /// (`null` when the page had none): props are conditioned on it, never
    /// on `If-Match` alone.
    #[serde(skip)]
    pub base_props_hash: Option<String>,
}

impl UpdatePage {
    /// Whether the update changes nothing but would still be sent.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.markdown.is_none()
            && self.page_type.is_none()
            && self.files.is_none()
            && self.parent.is_none()
            && self.audience.is_none()
            && self.props.is_none()
    }
}

/// A write's answer: the page as it is now, its canonical Markdown, and the
/// canonicalisation's diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Written {
    pub page: PageEntry,
    #[serde(default)]
    pub markdown: String,
    #[serde(default)]
    pub diagnostics: Vec<WriteDiagnostic>,
    #[serde(default)]
    pub replayed: bool,
    /// v2 `properties`: `{provisional id: minted id}` for every `props.id`
    /// the server minted for this write (RFC 0003 §9.5); the client writes
    /// the minted id back into its note.
    #[serde(default)]
    pub minted: BTreeMap<String, String>,
}

/// What a write gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteResult {
    Written(Box<Written>),
    /// 412 `sync.stale`: the page changed since the revision named.
    Stale {
        rev: String,
        hash: String,
        modified: Option<String>,
        by: Option<By>,
    },
    /// Any other refusal, with its catalogue code.
    Refused(Box<Refusal>),
}

/// A refusal the API answered (`{error, params, message}`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Refusal {
    pub status: u16,
    /// `sync.widen`, `sync.widen.children`, `sync.declined`,
    /// `sync.diagnostics`, `sync.replaced`, `taken`, `sync.appLeads`, …
    pub code: String,
    pub message: String,
    /// `params.pages` of a widening refusal.
    pub pages: Vec<String>,
    /// `params.replaced_by` of `sync.replaced`.
    pub replaced_by: Option<String>,
    /// `params.field` of `sync.invalid`: the field the server refused.
    pub field: Option<String>,
    /// The strict refusal's diagnostics.
    pub diagnostics: Vec<WriteDiagnostic>,
    /// A tighten-first update whose second step failed: the page as the
    /// first left it.
    pub partial: Option<Box<Written>>,
}

impl Refusal {
    /// Whether the server refused the page type it was sent: one it does
    /// not know, or does not let a token give.
    #[must_use]
    pub fn refuses_type(&self) -> bool {
        self.code == "sync.invalid" && self.field.as_deref() == Some("type")
    }
}

/// `POST …/canonical`: a body's canonical form as a page there would keep
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Canonical {
    pub markdown: String,
    pub hash: String,
    #[serde(default)]
    pub diagnostics: Vec<WriteDiagnostic>,
}

/// One page of `GET …/changes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedPage {
    #[serde(default)]
    pub events: Vec<FeedEvent>,
    pub cursor: String,
    #[serde(default)]
    pub more: bool,
}

/// What reading the feed from a cursor gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedResult {
    Events(FeedPage),
    /// 410 `sync.resync`: list the wiki again and follow from the listing's
    /// cursor.
    Resync,
}

/// What reading one page gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageResult {
    Found(Box<Page>),
    /// 404: unreadable, trashed, or never there.
    Missing,
    /// 410 `sync.replaced`: widened into a new page.
    Replaced {
        replaced_by: String,
    },
}

/// The reads a pull route needs. [`HttpRpgEngineClient`] talks to a server;
/// [`MemoryRpgEngine`] stands in for one in tests.
pub trait RpgEngineApi {
    /// The capability document, with the token's part.
    ///
    /// # Errors
    ///
    /// On transport or protocol failures.
    fn capabilities(&self) -> Result<Capabilities, RpgError>;

    /// The token's wiki and its shelves.
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures.
    fn wiki(&self, wiki: &str) -> Result<Wiki, RpgError>;

    /// One page of the listing, after `after` (the previous page's `next`).
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures.
    fn list_pages(&self, wiki: &str, after: Option<&str>, limit: u32) -> Result<Listing, RpgError>;

    /// One page with its canonical Markdown.
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures.
    fn page(&self, wiki: &str, id: &str) -> Result<PageResult, RpgError>;

    /// The feed after `cursor`.
    ///
    /// # Errors
    ///
    /// [`RpgError::InvalidCursor`] for a cursor the server does not accept,
    /// and transport, auth, or protocol failures.
    fn changes(&self, wiki: &str, cursor: &str, limit: u32) -> Result<FeedResult, RpgError>;

    /// Creates a page (`POST …/pages`). Every write carries an
    /// `Idempotency-Key` derived from the request, so a retry replays.
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures; refusals are a
    /// [`WriteResult`].
    fn create_page(
        &self,
        wiki: &str,
        page: &CreatePage,
        dry_run: bool,
    ) -> Result<WriteResult, RpgError>;

    /// Updates a page against `if_match` (`PUT …/pages/{id}`).
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures; refusals are a
    /// [`WriteResult`].
    fn update_page(
        &self,
        wiki: &str,
        id: &str,
        if_match: &str,
        update: &UpdatePage,
        dry_run: bool,
    ) -> Result<WriteResult, RpgError>;

    /// Moves a page the vault leads to the trash (`DELETE …/pages/{id}`).
    /// The answer names no page, so a success is `Ok(None)`; a refusal is
    /// the [`WriteResult`] it gave.
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures.
    fn delete_page(
        &self,
        wiki: &str,
        id: &str,
        if_match: &str,
    ) -> Result<Option<WriteResult>, RpgError>;

    /// Renames the vault note a page stands for (`PUT …/pages/{id}/note_name`,
    /// v2 `properties`), against the name last agreed (`base`) or, without
    /// one, against `if_match`.
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures, and on a server that does
    /// not speak v2.
    fn set_note_name(
        &self,
        wiki: &str,
        id: &str,
        note_name: &str,
        base: Option<&str>,
        if_match: &str,
    ) -> Result<WriteResult, RpgError>;

    /// Binds a page to the integration in `mode` (`vault` adopts it) or
    /// changes its mode (`PUT …/pages/{id}/mode`). The answer's `markdown`
    /// is empty.
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures.
    fn set_mode(
        &self,
        wiki: &str,
        id: &str,
        if_match: &str,
        mode: &str,
    ) -> Result<WriteResult, RpgError>;

    /// Detaches a page from the integration (`DELETE …/pages/{id}/binding`).
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures.
    fn detach(&self, wiki: &str, id: &str, if_match: &str) -> Result<WriteResult, RpgError>;

    /// The canonical form of `markdown` as a page under `parent` with
    /// `audience` would keep it (`POST …/canonical`); nothing is written.
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures.
    fn canonical(
        &self,
        wiki: &str,
        markdown: &str,
        parent: Option<&str>,
        audience: Option<&str>,
    ) -> Result<Canonical, RpgError>;

    /// Which of `hashes` (`blake3:<hex>`) the page names but has no bytes
    /// for (`POST …/pages/{id}/files/missing`).
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures.
    fn files_missing(
        &self,
        wiki: &str,
        id: &str,
        hashes: &[String],
    ) -> Result<Vec<String>, RpgError>;

    /// Uploads a file's bytes (`PUT …/pages/{id}/files/{hash}`); the server
    /// checks them against the hash.
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures, or a refusal.
    fn put_file(&self, wiki: &str, id: &str, hash: &str, bytes: &[u8]) -> Result<(), RpgError>;

    /// A file's bytes (`GET …/pages/{id}/files/{hash}`), checked against the
    /// hash; `None` when the page names no such file or has no bytes yet.
    ///
    /// # Errors
    ///
    /// On transport, auth, or protocol failures.
    fn get_file(&self, wiki: &str, id: &str, hash: &str) -> Result<Option<Vec<u8>>, RpgError>;
}

/// A page named as v1 names it (its id) or as v2 does (`{wiki, page}`).
pub(crate) fn page_ref<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum PageRef {
        Id(String),
        Ref { page: String },
    }
    Ok(
        match <Option<PageRef> as Deserialize>::deserialize(deserializer)? {
            None => None,
            Some(PageRef::Id(id) | PageRef::Ref { page: id }) => Some(id),
        },
    )
}

/// The file hash the API names: `blake3:<lowercase hex>`.
#[must_use]
pub fn file_hash(bytes: &[u8]) -> String {
    format!("blake3:{}", blake3::hash(bytes).to_hex())
}

/// Whether `hash` has the form the API names files by: `blake3:` and 64
/// lowercase hex digits.
pub(super) fn is_file_hash(hash: &str) -> bool {
    hash.strip_prefix("blake3:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// The canonical hash of `markdown`: `sha256:` over its UTF-8 bytes.
#[must_use]
pub fn canonical_hash(markdown: &str) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(markdown.as_bytes());
    let mut hex = String::with_capacity(71);
    hex.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// A new page id: a `UUIDv7` (48 bits of Unix milliseconds, then random).
#[must_use]
pub fn new_page_id() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let mut bytes = [0_u8; 16];
    if getrandom::fill(&mut bytes[6..]).is_err() {
        // No system randomness: the clock's nanoseconds, the process, and a
        // counter, hashed, still keep ids from colliding.
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seed = format!(
            "{:?}{}{}",
            std::time::SystemTime::now(),
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        bytes[6..].copy_from_slice(&blake3::hash(seed.as_bytes()).as_bytes()[..10]);
    }
    let millis = u64::try_from(millis).unwrap_or(u64::MAX).to_be_bytes();
    bytes[..6].copy_from_slice(&millis[2..]);
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes
        .iter()
        .fold(String::with_capacity(32), |mut hex, byte| {
            let _ = std::fmt::Write::write_fmt(&mut hex, format_args!("{byte:02x}"));
            hex
        });
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// Why a request to rpg-engine failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpgError {
    /// The token was missing, unknown, or revoked.
    Unauthorized,
    /// The token may not do this.
    Forbidden,
    NotFound,
    /// The server is not a sync API this connector knows.
    Incompatible(String),
    /// A response exceeded the configured bound.
    TooLarge {
        limit: u64,
    },
    /// 400 `sync.invalid` for the cursor: malformed, forged, or another
    /// wiki's.
    InvalidCursor,
    /// The server answered something the connector cannot trust.
    Protocol(String),
    /// The request could not be completed.
    Transport(String),
}

impl RpgError {
    fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized => "rpgengine_unauthorized",
            Self::Forbidden => "rpgengine_forbidden",
            Self::NotFound => "rpgengine_not_found",
            Self::Incompatible(_) => "rpgengine_incompatible",
            Self::TooLarge { .. } => "remote_too_large",
            Self::InvalidCursor => "rpgengine_invalid_cursor",
            Self::Protocol(_) => "rpgengine_protocol",
            Self::Transport(_) => "rpgengine_transport",
        }
    }
}

impl Display for RpgError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized => formatter.write_str(
                "rpg-engine refused the integration token (401): it is missing, unknown, or revoked",
            ),
            Self::Forbidden => {
                formatter.write_str("rpg-engine refused the request (403): the token may not read this")
            }
            Self::NotFound => formatter.write_str("rpg-engine has no such wiki for this token (404)"),
            Self::Incompatible(reason) => {
                write!(formatter, "rpg-engine is not a sync API this Vulcan supports: {reason}")
            }
            Self::TooLarge { limit } => {
                write!(formatter, "an rpg-engine response exceeded the limit of {limit} bytes")
            }
            Self::InvalidCursor => formatter.write_str(
                "rpg-engine refused the stored feed cursor (400 sync.invalid); this is a Vulcan bug or the route state belongs to another wiki",
            ),
            Self::Protocol(reason) | Self::Transport(reason) => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for RpgError {}

impl From<RpgError> for crate::AppError {
    fn from(error: RpgError) -> Self {
        crate::AppError::operation_with_code(error.code(), error.to_string())
    }
}

/// Something a pull converted, kept, or could not place, reported with the
/// run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RpgDiagnostic {
    /// The page's id.
    pub page: String,
    /// `path-collision`, `parent-unknown`, `link-kept`,
    /// `restricted-readers`, or for files `file-missing`, `file-edited`,
    /// `file-conflict`, `file-too-large`, or `file-invalid`.
    pub kind: String,
    pub message: String,
}

/// The base URL as route state keys it: `http(s)://host[:port]` plus any
/// path, without a trailing slash.
///
/// # Errors
///
/// When the URL is not `http` or `https`, has no host, or carries a query,
/// fragment, or credentials.
pub fn normalize_base_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    let (scheme, rest) = url
        .split_once("://")
        .map(|(scheme, rest)| (scheme.to_ascii_lowercase(), rest))
        .filter(|(scheme, _)| scheme == "https" || scheme == "http")
        .ok_or_else(|| "`base_url` must start with `https://` or `http://`".to_string())?;
    if rest.is_empty() || rest.starts_with('/') {
        return Err("`base_url` has no host".to_string());
    }
    if rest.contains(['?', '#', '@']) || rest.chars().any(char::is_whitespace) {
        return Err(
            "`base_url` must not carry a query, fragment, credentials, or spaces".to_string(),
        );
    }
    let host_end = rest.find('/').unwrap_or(rest.len());
    let host = rest[..host_end].to_ascii_lowercase();
    let path = rest[host_end..].trim_end_matches('/');
    Ok(format!("{scheme}://{host}{path}"))
}

/// Whether `id` is an id the API can name: `[\w-]{1,100}`.
#[must_use]
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A world's wiki as rpg-engine's shelf redesign serves it (RFC 0003
    /// §6.7): every shelf, a role only on the locked one, and settings.
    #[test]
    fn a_world_wiki_reads_shelves_without_roles_and_their_settings() {
        let wiki: Wiki = serde_json::from_str(
            r#"{"id":"w2","name":"World","kind":"world","typed":true,"shelves":[
            {"id":"s1","role":null,"title":"People","audience":"inherit","readers":"all",
             "type":"article","entity":"npc","start":null},
            {"id":"s2","role":null,"title":"Maps","audience":"inherit","readers":"all",
             "type":"handout","entity":null,"start":"gm"},
            {"id":"s3","role":"gm","title":"Authors only","audience":"restricted",
             "readers":"restricted","type":"article","entity":null,"start":"gm"}]}"#,
        )
        .expect("a world wiki should parse");
        let people = &wiki.shelves[0];
        assert_eq!(people.role, "");
        assert_eq!(people.label(), "People");
        assert_eq!(people.page_type.as_deref(), Some("article"));
        assert_eq!(people.entity.as_deref(), Some("npc"));
        assert_eq!(people.start, None);
        assert_eq!(wiki.shelves[1].start.as_deref(), Some("gm"));
        assert_eq!(wiki.shelves[2].label(), "gm");
        // A campaign's shelf, without settings, reads as before.
        let shelf: Shelf = serde_json::from_str(
            r#"{"id":"s4","role":"people","title":"People","audience":"inherit","readers":"all"}"#,
        )
        .expect("a campaign shelf should parse");
        assert_eq!(shelf.label(), "people");
        assert_eq!(shelf.page_type, None);
    }

    #[test]
    fn the_write_budget_is_the_lower_of_the_integrations_and_the_campaigns() {
        let limits = |own, campaign| Limits {
            writes_per_minute: own,
            campaign_writes_per_minute: campaign,
            ..Limits::default()
        };
        assert_eq!(limits(Some(120), Some(120)).write_budget(), Some(120));
        assert_eq!(limits(Some(300), Some(120)).write_budget(), Some(120));
        assert_eq!(limits(Some(60), Some(120)).write_budget(), Some(60));
        assert_eq!(limits(None, Some(120)).write_budget(), Some(120));
        assert_eq!(limits(Some(120), None).write_budget(), Some(120));
        assert_eq!(limits(None, None).write_budget(), None);
    }

    fn capabilities() -> Capabilities {
        serde_json::from_value(serde_json::json!({
            "api": "rpg-engine/wiki-sync",
            "version": 1,
            "server": {"revision": "18ec38ee", "protocol": 18},
            "features": ["links:id", "anchors", "canonical", "strict", "strict-codes", "feed"],
            "canonical": {"encoding": "utf-8"},
            "audiences": {"inherit": "as its place"},
            "limits": {"reads_per_minute": 600, "list_max": 500, "feed_max": 1000, "feed_days": 90},
            "token": {"integration": "int_1", "name": "vault", "wiki": "w1",
                      "home": {"kind": "campaign", "id": "c1"},
                      "read": true, "write": false, "audiences": ["all"]}
        }))
        .expect("capabilities")
    }

    #[test]
    fn a_complete_capability_document_passes() {
        let capabilities = capabilities();
        assert_eq!(capabilities.limits.reads_per_minute, Some(600));
        check_capabilities(&capabilities, "w1").expect("accepted");
    }

    #[test]
    fn a_missing_feature_or_another_api_fails_closed() {
        let mut missing = capabilities();
        missing.features.retain(|feature| feature != "feed");
        let error = check_capabilities(&missing, "w1").unwrap_err();
        assert!(error.to_string().contains("feed"), "{error}");

        let mut other = capabilities();
        other.version = 2;
        assert!(matches!(
            check_capabilities(&other, "w1"),
            Err(RpgError::Incompatible(_))
        ));
        other.version = 1;
        other.api = "something-else".to_string();
        assert!(matches!(
            check_capabilities(&other, "w1"),
            Err(RpgError::Incompatible(_))
        ));
    }

    /// rpg-engine 17p's v2 capability document (`sync:seed`, 2026-12-26).
    fn capabilities_v2(class: &str, write: bool, status: &str) -> Capabilities {
        serde_json::from_value(serde_json::json!({
            "api": "rpg-engine/wiki-sync", "version": 2,
            "server": {"revision": null, "protocol": 18},
            "features": ["classes", "read-batch", "etag", "gzip", "write", "dry-run", "idempotency",
                         "preconditions", "batch", "feed", "restore", "files:wiki", "tombstones",
                         "worlds", "entities", "links:id", "anchors", "strict", "strict-codes",
                         "replace", "redirects", "conflicts", "canonical", "modes"],
            "reserved": ["plans"],
            "limits": {"list_max": 500, "feed_max": 1000, "read_units_per_minute": 1200,
                       "read_burst": 200, "write_units_per_minute": 1200, "write_burst": 300,
                       "home_write_units_per_minute": 2400, "home_write_burst": 600,
                       "batch_ops": {"atomic": 100, "non_atomic": 250},
                       "costs": {"op": 1, "per_64KiB": 1}},
            "token": {"integration": "int_1", "name": "Vault v2 (GM)", "class": class,
                      "write": write, "domain_reader": false,
                      "wikis": [{"id": "w1", "home": {"kind": "campaign", "id": "c1"},
                                 "world": "wd", "class": class, "status": status}]}
        }))
        .expect("v2 capabilities")
    }

    #[test]
    fn a_v2_capability_document_passes_for_the_wikis_its_token_holds() {
        let gm = capabilities_v2("gm", true, "ok");
        check_capabilities(&gm, "w1").expect("read");
        check_push_capabilities(&gm, "w1").expect("push");
        let token = gm.token.as_ref().expect("token");
        assert_eq!(token.read_audiences(), ["all", "restricted"]);
        assert_eq!(gm.limits.read_budget(), Some(1200));
        assert_eq!(gm.limits.write_budget(), Some(1200));
        assert!(check_capabilities(&gm, "w2")
            .unwrap_err()
            .to_string()
            .contains("`w1`"));

        let readers = capabilities_v2("readers", false, "ok");
        check_capabilities(&readers, "w1").expect("read");
        assert_eq!(
            readers.token.as_ref().expect("token").read_audiences(),
            ["all"]
        );
        assert!(check_push_capabilities(&readers, "w1")
            .unwrap_err()
            .to_string()
            .contains("may not write"));
    }

    #[test]
    fn a_v2_wiki_not_served_or_archived_is_refused_as_it_should_be() {
        let gone = capabilities_v2("gm", true, "minterGone");
        assert!(check_capabilities(&gone, "w1")
            .unwrap_err()
            .to_string()
            .contains("mint a new token"));
        // An archived campaign's wiki is read, never written.
        let archived = capabilities_v2("gm", true, "archived");
        check_capabilities(&archived, "w1").expect("read");
        assert!(check_push_capabilities(&archived, "w1")
            .unwrap_err()
            .to_string()
            .contains("archived"));
        let mut lacking = capabilities_v2("gm", true, "ok");
        lacking.features.retain(|feature| feature != "files:wiki");
        assert!(check_push_capabilities(&lacking, "w1")
            .unwrap_err()
            .to_string()
            .contains("files:wiki"));
    }

    #[test]
    fn a_token_for_another_wiki_or_none_is_refused() {
        let capabilities = capabilities();
        assert!(check_capabilities(&capabilities, "w2")
            .unwrap_err()
            .to_string()
            .contains("w2"));
        let mut anonymous = capabilities;
        anonymous.token = None;
        assert_eq!(
            check_capabilities(&anonymous, "w1"),
            Err(RpgError::Unauthorized)
        );
    }

    #[test]
    fn base_urls_normalize_and_unsafe_ones_are_refused() {
        assert_eq!(
            normalize_base_url("HTTPS://Sync.RPG.example/").unwrap(),
            "https://sync.rpg.example"
        );
        assert_eq!(
            normalize_base_url("http://127.0.0.1:41234").unwrap(),
            "http://127.0.0.1:41234"
        );
        assert_eq!(
            normalize_base_url("https://host/prefix/").unwrap(),
            "https://host/prefix"
        );
        for bad in [
            "ftp://host",
            "https://",
            "https://user:pw@host",
            "https://host/?a",
            "host",
        ] {
            assert!(normalize_base_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn page_ids_follow_the_api_grammar() {
        assert!(is_valid_id("0193a000-0000-7000-8000-000000000001"));
        assert!(is_valid_id("int_x"));
        assert!(!is_valid_id(""));
        assert!(!is_valid_id("../x"));
        assert!(!is_valid_id(&"a".repeat(101)));
    }

    #[test]
    fn feed_events_parse_every_kind_the_server_sends() {
        let page: FeedPage = serde_json::from_value(serde_json::json!({
            "events": [
                {"at": "2026-12-03T10:00:00Z", "page": "p1", "kind": "update", "parts": ["body"],
                 "rev": "rA", "hash": "sha256:aa", "by": {"user": null, "integration": "int_1"},
                 "entry": {"id": "p1", "parent": "s1", "shelf": "people", "title": "T", "type": "article",
                           "order": "a0", "audience": "inherit", "readers": "all", "rev": "rA",
                           "hash": "sha256:aa", "mode": null, "integration": null,
                           "modified": "2026-12-03T10:00:00Z", "by": {"user": "u", "integration": null},
                           "files": []}},
                {"at": "…", "page": "p2", "kind": "removed"},
                {"at": "…", "page": "p3", "kind": "delete", "replaced_by": "p4"},
                {"at": "…", "wiki": "w1", "page": "p6", "kind": "delete",
                 "replaced_by": {"wiki": "w1", "page": "p7"}},
                {"at": "…", "page": "p5", "kind": "move", "parent": "s2", "order": "a1", "shelf": "gm",
                 "rev": "rB", "hash": "sha256:bb", "by": {"user": null, "integration": null}}
            ],
            "cursor": "c2",
            "more": false
        }))
        .expect("feed page");
        assert_eq!(page.events.len(), 5);
        assert_eq!(page.events[0].entry.as_ref().unwrap().page_type, "article");
        assert_eq!(page.events[2].replaced_by.as_deref(), Some("p4"));
        assert_eq!(page.events[3].replaced_by.as_deref(), Some("p7"));
        assert_eq!(page.events[4].parent.as_deref(), Some("s2"));
    }
}
