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
//! This module implements the read half: the capability check, the listing,
//! single pages, the change feed, and a pull route into a vault review
//! folder. Push and mirror routes wait for rpg-engine's writes (its step 13d).

#[cfg(feature = "web")]
mod client;
mod memory;
mod pull;
mod state;
mod transform;

#[cfg(feature = "web")]
pub use client::{HttpRpgEngineClient, RpgEngineClientOptions};
pub use memory::MemoryRpgEngine;
pub use pull::{
    pull_rpgengine, RpgMissingPolicy, RpgPullAction, RpgPullActionKind, RpgPullAuthority,
    RpgPullReport, RpgPullRequest,
};
pub use state::mapped_page_count;
pub use transform::heading_slug;

use serde::{Deserialize, Serialize};
use std::fmt::{self, Display, Formatter};

/// The API name the capability document must announce.
pub const API_NAME: &str = "rpg-engine/wiki-sync";
/// The API version this connector was written against.
pub const API_VERSION: u32 = 1;
/// Features the read half relies on; a server missing one is refused.
pub const REQUIRED_FEATURES: &[&str] =
    &["canonical", "links:id", "anchors", "strict-codes", "feed"];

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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenInfo {
    /// The integration the token belongs to; events it caused carry it in
    /// `by.integration`.
    pub integration: String,
    #[serde(default)]
    pub name: String,
    pub wiki: String,
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub write: bool,
    /// `["all"]` (a players' route) or `["all", "restricted"]` (a GM route).
    #[serde(default)]
    pub audiences: Vec<String>,
}

/// Refuses a server whose API, version, or features this connector does not
/// know, and a token that cannot read `wiki`.
///
/// # Errors
///
/// [`RpgError::Incompatible`] naming what is missing.
pub fn check_capabilities(capabilities: &Capabilities, wiki: &str) -> Result<(), RpgError> {
    if capabilities.api != API_NAME || capabilities.version != API_VERSION {
        return Err(RpgError::Incompatible(format!(
            "the server speaks `{}` version {}, not `{API_NAME}` version {API_VERSION}",
            capabilities.api.chars().take(64).collect::<String>(),
            capabilities.version
        )));
    }
    let missing = REQUIRED_FEATURES
        .iter()
        .filter(|feature| !capabilities.features.iter().any(|have| have == *feature))
        .copied()
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(RpgError::Incompatible(format!(
            "the server lacks the sync feature(s) {}",
            missing.join(", ")
        )));
    }
    let Some(token) = &capabilities.token else {
        return Err(RpgError::Unauthorized);
    };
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

/// `GET /v1/sync/wikis/{wiki}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wiki {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub shelves: Vec<Shelf>,
    /// The feed's cursor now.
    pub cursor: String,
}

/// A shelf: a top-level page with a role, the parent of a wiki's pages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shelf {
    pub id: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub audience: String,
    #[serde(default)]
    pub readers: String,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
}

/// `GET …/pages/{id}`: an entry and its canonical Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    #[serde(flatten)]
    pub entry: PageEntry,
    pub markdown: String,
}

/// One page of `GET …/pages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    #[serde(default)]
    pub pages: Vec<PageEntry>,
    #[serde(default)]
    pub next: Option<String>,
    /// The feed's cursor, taken before this page was read.
    pub cursor: String,
}

/// One event of the feed. Fields beyond `page` and `kind` depend on the kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedEvent {
    #[serde(default)]
    pub at: Option<String>,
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
    #[serde(default)]
    pub replaced_by: Option<String>,
    #[serde(default)]
    pub cause: Option<String>,
    #[serde(default)]
    pub by: Option<By>,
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
    /// `files-not-pulled`, `path-collision`, `parent-unknown`,
    /// `link-kept`, or `restricted-readers`.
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
                {"at": "…", "page": "p5", "kind": "move", "parent": "s2", "order": "a1", "shelf": "gm",
                 "rev": "rB", "hash": "sha256:bb", "by": {"user": null, "integration": null}}
            ],
            "cursor": "c2",
            "more": false
        }))
        .expect("feed page");
        assert_eq!(page.events.len(), 4);
        assert_eq!(page.events[0].entry.as_ref().unwrap().page_type, "article");
        assert_eq!(page.events[2].replaced_by.as_deref(), Some("p4"));
        assert_eq!(page.events[3].parent.as_deref(), Some("s2"));
    }
}
