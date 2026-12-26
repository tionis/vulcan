//! SilverBullet 3.0 spaces as an integration connector (appendix SB of the
//! roadmap): the pinned server version, the HTTP file API (`/.fs`) behind
//! the [`SpaceApi`] trait, and the space's path rules.
//!
//! A space is a folder of ordinary Markdown and assets at a URL such as
//! `https://host/notes/`. Vulcan reads and writes it only through `/.fs` with
//! an account API token, conditions every write on the content revision
//! (`sha256:` of the bytes) it last saw, and never uses SilverBullet's own
//! index, runtime, or `share.*` frontmatter as state.

#[cfg(feature = "web")]
mod client;
mod conflicts;
mod inbound;
mod memory;
mod pull;
mod push;
mod state;
pub(crate) mod transform;

#[cfg(feature = "web")]
pub use client::{HttpSpaceClient, SpaceClientOptions};
pub use conflicts::{
    space_conflicts, SpaceConflictFile, SpaceConflictOperation, SpaceConflictReport,
};
pub use memory::MemorySpace;
pub use pull::{
    pull_space, SpaceMissingPolicy, SpacePullAction, SpacePullActionKind, SpacePullAuthority,
    SpacePullReport, SpacePullRequest,
};
pub use push::{
    collect_push_sources, push_space, CollectedSources, PushSelection, PushSource, SpaceLinks,
    SpacePushAction, SpacePushActionKind, SpacePushReport, SpacePushRequest,
};
pub use state::pulled_file_count;
pub(crate) use state::route_bindings;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::{self, Display, Formatter};

/// The upstream release this connector was reviewed against
/// (`docs/investigations/silverbullet-3.md`), MIT licensed.
pub const PINNED_VERSION: &str = "3.0.0";
/// The commit of [`PINNED_VERSION`].
pub const PINNED_COMMIT: &str = "0f9b90bb896ccb996208ebdfcfce004623f38a6f";

/// The release series whose servers the connector talks to: patch releases
/// of a reviewed `major.minor` are accepted, anything else is refused until
/// it has been reviewed.
pub const SUPPORTED_SERIES: &[&str] = &["3.0"];

/// What the connector supports, per reviewed release series. Capabilities
/// not listed here are refused rather than approximated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Compatibility {
    pub series: &'static str,
    pub pinned_version: &'static str,
    pub pinned_commit: &'static str,
    /// Route capabilities: `pull`, `push`, `mirror`.
    pub routes: &'static [&'static str],
    /// Remote state the connector relies on.
    pub features: &'static [&'static str],
    /// Upstream features the connector deliberately does not use.
    pub unsupported: &'static [&'static str],
}

/// The compatibility matrix, one row per supported series.
pub const COMPATIBILITY: &[Compatibility] = &[Compatibility {
    series: "3.0",
    pinned_version: PINNED_VERSION,
    pinned_commit: PINNED_COMMIT,
    routes: &["pull", "push", "mirror"],
    features: &[
        "fs-listing",
        "fs-read",
        "fs-conditional-write",
        "fs-conditional-delete",
        "sha256-revisions",
        "api-token-auth",
        "ping-version",
    ],
    unsupported: &[
        "mcp",
        "runtime-api",
        "revisions-api",
        "search-api",
        "share-frontmatter",
        "space-lua-execution",
    ],
}];

/// Refuses a server version outside [`SUPPORTED_SERIES`].
///
/// # Errors
///
/// [`SpaceError::Incompatible`] when the version is missing, malformed, or
/// from an unreviewed series.
pub fn check_server_version(version: &str) -> Result<(), SpaceError> {
    let version = version.trim();
    let series = version
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .and_then(|core| {
            let mut parts = core.split('.');
            let major = parts.next()?;
            let minor = parts.next()?;
            [major, minor]
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| format!("{major}.{minor}"))
        });
    match series {
        Some(series) if SUPPORTED_SERIES.contains(&series.as_str()) => Ok(()),
        _ => Err(SpaceError::Incompatible {
            version: version.chars().take(64).collect(),
        }),
    }
}

/// One file in a space listing (`GET /.fs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceFileMeta {
    pub name: String,
    #[serde(default)]
    pub created: i64,
    /// Milliseconds since the epoch.
    #[serde(default)]
    pub last_modified: i64,
    #[serde(default)]
    pub content_type: String,
    #[serde(default)]
    pub size: u64,
    /// `rw` or `ro`.
    #[serde(default)]
    pub perm: String,
}

/// A file read from a space, with the content revision it was read at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceFile {
    pub bytes: Vec<u8>,
    /// The `sha256` of `bytes`, as the server reported and Vulcan verified.
    pub revision: String,
    pub content_type: String,
    pub last_modified: i64,
}

/// The precondition of a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteCondition {
    /// Create only: refused if the file exists (`If-None-Match: *`).
    Create,
    /// Replace only the revision last seen (`If-Match`).
    Matches(String),
}

/// A space request that did not succeed. Messages never contain tokens or
/// response bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpaceError {
    /// The token was missing or refused.
    Unauthorized,
    /// The account may not write there.
    Forbidden,
    NotFound,
    /// The file changed (or exists, for a create) since it was last seen.
    /// `current` is the revision the server reported, if any.
    PreconditionFailed {
        current: Option<String>,
    },
    /// The server runs a release the connector has not been reviewed for.
    Incompatible {
        version: String,
    },
    /// A listing or body exceeded the configured bound.
    TooLarge {
        limit: u64,
    },
    /// The server answered something the connector cannot trust, such as a
    /// body whose hash differs from its revision.
    Protocol(String),
    /// The request could not be completed.
    Transport(String),
}

impl Display for SpaceError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized => formatter.write_str("SilverBullet refused the API token (401)"),
            Self::Forbidden => formatter.write_str(
                "SilverBullet refused the request (403): the account may not write there",
            ),
            Self::NotFound => formatter.write_str("the remote has no such file (404)"),
            Self::PreconditionFailed { .. } => formatter.write_str(
                "the remote file changed since Vulcan last saw it (412 Precondition Failed)",
            ),
            Self::Incompatible { version } => write!(
                formatter,
                "SilverBullet server version `{version}` has not been reviewed; supported: {}",
                SUPPORTED_SERIES
                    .iter()
                    .map(|series| format!("{series}.x"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::TooLarge { limit } => {
                write!(
                    formatter,
                    "a remote response or file exceeded {limit} bytes"
                )
            }
            Self::Protocol(detail) | Self::Transport(detail) => formatter.write_str(detail),
        }
    }
}

impl std::error::Error for SpaceError {}

impl SpaceError {
    /// The connector-neutral category of this error.
    #[must_use]
    pub const fn kind(&self) -> crate::remote_error::RemoteErrorKind {
        use crate::remote_error::RemoteErrorKind;
        match self {
            Self::Unauthorized => RemoteErrorKind::Unauthorized,
            Self::Forbidden => RemoteErrorKind::Forbidden,
            Self::NotFound => RemoteErrorKind::NotFound,
            Self::PreconditionFailed { .. } => RemoteErrorKind::Conflict,
            Self::Incompatible { .. } => RemoteErrorKind::Incompatible,
            Self::TooLarge { .. } => RemoteErrorKind::TooLarge,
            Self::Protocol(_) => RemoteErrorKind::Protocol,
            Self::Transport(_) => RemoteErrorKind::Transport,
        }
    }
}

impl From<SpaceError> for crate::AppError {
    fn from(error: SpaceError) -> Self {
        error.kind().error(&error)
    }
}

/// Something in a page a route converted, kept as it was, or could not
/// place, reported with the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceDiagnostic {
    /// The space path (pull) or vault path (push) concerned.
    pub path: String,
    /// `admonition`, `callout`, `callout-kept`, `anchor`, `anchor-kept`,
    /// `link`, `link-kept`, `space-lua`, `space-style`, `expression`,
    /// `baked-section`, `non-utf8-page`, `path-collision`,
    /// `outside-local-root`, or `attachment-outside-local-root`.
    pub kind: String,
    pub message: String,
}

/// The file operations a SilverBullet route needs. [`HttpSpaceClient`]
/// talks to a server; [`MemorySpace`] stands in for one in tests.
pub trait SpaceApi {
    /// What kind of remote this is, which decides its path rules,
    /// transforms, and where its route state lives.
    fn kind(&self) -> SpaceKind {
        SpaceKind::SilverBullet
    }

    /// The server's release (`X-Server-Version` from `/.ping`), already
    /// checked against [`SUPPORTED_SERIES`].
    ///
    /// # Errors
    ///
    /// When the server is unreachable or unreviewed.
    fn server_version(&self) -> Result<String, SpaceError>;

    /// Every file in the space.
    ///
    /// # Errors
    ///
    /// On transport, auth, or size failures, or an unsafe path in the listing.
    fn list(&self) -> Result<Vec<SpaceFileMeta>, SpaceError>;

    /// One file with its verified revision.
    ///
    /// # Errors
    ///
    /// On transport, auth, or size failures, or a body that does not hash to
    /// its revision.
    fn read(&self, path: &str) -> Result<SpaceFile, SpaceError>;

    /// Writes `bytes` under `condition` and returns the new revision.
    ///
    /// # Errors
    ///
    /// [`SpaceError::PreconditionFailed`] when the file changed (or exists,
    /// for a create), and other failures as for reads.
    fn write(
        &self,
        path: &str,
        bytes: &[u8],
        condition: &WriteCondition,
    ) -> Result<String, SpaceError>;

    /// Deletes the file if it is still at `revision`.
    ///
    /// # Errors
    ///
    /// [`SpaceError::PreconditionFailed`] when it changed.
    fn delete(&self, path: &str, revision: &str) -> Result<(), SpaceError>;
}

/// The kinds of remote folder the pull, push, and mirror engines work
/// against through [`SpaceApi`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SpaceKind {
    /// A SilverBullet 3.0 space over its HTTP file API.
    #[serde(rename = "silverbullet")]
    SilverBullet,
    /// A clone of a Git-backed wiki (`crate::gitwiki`).
    #[serde(rename = "gitwiki")]
    GitWiki,
}

impl SpaceKind {
    /// The name people know the system by, for messages.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::SilverBullet => "SilverBullet",
            Self::GitWiki => "Git wiki",
        }
    }

    /// The label the remote side of diff3 conflict markers carries, before
    /// the remote path.
    #[must_use]
    pub(crate) fn marker_label(self) -> &'static str {
        match self {
            Self::SilverBullet => "SILVERBULLET ",
            Self::GitWiki => "GITWIKI ",
        }
    }

    /// The folder of the operational state directory route state lives in.
    #[must_use]
    pub(crate) fn state_dir(self) -> &'static str {
        match self {
            Self::SilverBullet => "silverbullet",
            Self::GitWiki => "gitwiki",
        }
    }

    /// Whether pages pass through the SilverBullet admonition and callout
    /// transforms; a Git wiki's pages are kept byte for byte.
    #[must_use]
    pub(crate) fn transforms(self) -> bool {
        self == Self::SilverBullet
    }

    /// Files a route leaves alone: see [`is_space_control_path`] for
    /// SilverBullet; hidden files and folders in a Git wiki.
    #[must_use]
    pub fn is_control_path(self, path: &str) -> bool {
        match self {
            Self::SilverBullet => is_space_control_path(path),
            Self::GitWiki => path.split('/').any(|segment| segment.starts_with('.')),
        }
    }
}

/// The content revision SilverBullet reports for `bytes`: lowercase hex
/// SHA-256.
#[must_use]
pub fn content_revision(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The revision in an `ETag` or `X-SilverBullet-Revision` value
/// (`"sha256:<hex>"`). Weak tags (`W/`) and other forms are not revisions.
#[must_use]
pub fn revision_from_etag(etag: &str) -> Option<String> {
    let value = etag.trim();
    if value.starts_with("W/") {
        return None;
    }
    let hash = value.trim_matches('"').strip_prefix("sha256:")?;
    (hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
}

/// The `If-Match` value for `revision`.
#[must_use]
pub fn etag_for_revision(revision: &str) -> String {
    format!("\"sha256:{revision}\"")
}

/// Percent-encodes each segment of a space path, as upstream
/// `encode_page_uri` does: everything but ASCII letters and digits.
#[must_use]
pub fn encode_space_path(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            segment.bytes().fold(String::new(), |mut encoded, byte| {
                if byte.is_ascii_alphanumeric() {
                    encoded.push(char::from(byte));
                } else {
                    use std::fmt::Write as _;
                    let _ = write!(encoded, "%{byte:02X}");
                }
                encoded
            })
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether `path` is a space file path Vulcan will read or write: relative,
/// `/`-separated, without empty, `.`, or `..` segments, backslashes, or
/// control characters, and at most 1024 bytes.
#[must_use]
pub fn is_safe_space_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 1024
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// Files a route leaves alone unless it selects them explicitly:
/// SilverBullet's `Library/` (configuration, bundled code, and scripts),
/// hidden files, and the conflict copies its server writes
/// (`<page>.conflicted-<sha8>.md`).
#[must_use]
pub fn is_space_control_path(path: &str) -> bool {
    path == "Library"
        || path.starts_with("Library/")
        || path.split('/').any(|segment| segment.starts_with('.'))
        || is_conflict_copy(path)
}

/// Whether `path` is a conflict copy SilverBullet's server wrote.
#[must_use]
pub fn is_conflict_copy(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    stem.rsplit_once(".conflicted-")
        .is_some_and(|(page, hash)| {
            !page.is_empty() && hash.len() == 8 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

/// Normalizes a configured space URL: HTTP(S), no credentials, query, or
/// fragment, and a trailing `/` so `.fs` and `.ping` join under it.
///
/// # Errors
///
/// When the URL is unusable as a space root.
pub fn normalize_space_url(url: &str) -> Result<String, SpaceError> {
    let invalid = || {
        SpaceError::Protocol(
            "a SilverBullet `space_url` must be an HTTP(S) URL without credentials, query, or fragment"
                .to_string(),
        )
    };
    let trimmed = url.trim();
    let (scheme, rest) = trimmed.split_once("://").ok_or_else(invalid)?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https")
        || rest.is_empty()
        || rest.contains(['?', '#', '@'])
        || rest.starts_with('/')
        || rest.chars().any(char::is_whitespace)
    {
        return Err(invalid());
    }
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let path = path.trim_end_matches('/');
    let mut normalized = format!("{scheme}://{}/", host.to_ascii_lowercase());
    if !path.is_empty() {
        normalized.push_str(path);
        normalized.push('/');
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_errors_carry_connector_neutral_codes() {
        let cases = [
            (SpaceError::Unauthorized, "remote_unauthorized"),
            (SpaceError::Forbidden, "remote_forbidden"),
            (SpaceError::NotFound, "remote_not_found"),
            (
                SpaceError::PreconditionFailed { current: None },
                "remote_conflict",
            ),
            (
                SpaceError::Incompatible {
                    version: "9.0.0".into(),
                },
                "remote_incompatible",
            ),
            (SpaceError::TooLarge { limit: 1 }, "remote_too_large"),
            (SpaceError::Protocol("p".into()), "remote_protocol"),
            (SpaceError::Transport("t".into()), "remote_transport"),
        ];
        for (error, code) in cases {
            assert_eq!(crate::AppError::from(error).code(), Some(code));
        }
    }

    #[test]
    fn only_reviewed_release_series_are_accepted() {
        for version in [
            "3.0.0",
            "3.0.7",
            "v3.0.1",
            "3.0.0-rc.1",
            // What a 3.0.1 release binary reports in `x-server-version`.
            "3.0.1-0-g1a4e3ad6-2026-11-26T10-51-36Z",
        ] {
            assert_eq!(check_server_version(version), Ok(()), "{version}");
        }
        for version in ["2.6.1", "3.1.0", "4.0.0", "", "dev", "3", "3.x.0"] {
            assert!(
                matches!(
                    check_server_version(version),
                    Err(SpaceError::Incompatible { .. })
                ),
                "{version}"
            );
        }
        let message = check_server_version("3.1.0").unwrap_err().to_string();
        assert!(
            message.contains("`3.1.0`") && message.contains("3.0.x"),
            "{message}"
        );
    }

    #[test]
    fn revisions_parse_strong_sha256_etags_only() {
        let hash = content_revision(b"hello");
        assert_eq!(
            hash,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(
            revision_from_etag(&etag_for_revision(&hash)),
            Some(hash.clone())
        );
        assert_eq!(
            revision_from_etag(&format!("sha256:{}", hash.to_ascii_uppercase())),
            Some(hash.clone())
        );
        assert_eq!(revision_from_etag(&format!("W/\"sha256:{hash}\"")), None);
        assert_eq!(
            revision_from_etag(&format!("\"sha256-typed:{hash}\"")),
            None
        );
        assert_eq!(revision_from_etag("\"sha256:abc\""), None);
    }

    #[test]
    fn paths_encode_per_segment_like_upstream() {
        assert_eq!(
            encode_space_path("Notes/My Page.md"),
            "Notes/My%20Page%2Emd"
        );
        assert_eq!(encode_space_path("Ä/ö+x.md"), "%C3%84/%C3%B6%2Bx%2Emd");
        assert_eq!(encode_space_path("a-b_c"), "a%2Db%5Fc");
    }

    #[test]
    fn unsafe_and_control_paths_are_recognized() {
        for path in ["Notes/a.md", "a.md", "Folder/Sub/b.png"] {
            assert!(is_safe_space_path(path), "{path}");
        }
        for path in [
            "", "/abs.md", "a//b.md", "../up.md", "a/./b.md", "a\\b.md", "a\nb.md",
        ] {
            assert!(!is_safe_space_path(path), "{path:?}");
        }
        for path in [
            "Library/Config.md",
            "Library",
            ".hidden.md",
            "Notes/.git/config",
            "Notes/Page.conflicted-0a1b2c3d.md",
        ] {
            assert!(is_space_control_path(path), "{path}");
        }
        for path in [
            "Libraryish/page.md",
            "Notes/Page.md",
            "Notes/Page.conflicted-xyz.md",
        ] {
            assert!(!is_space_control_path(path), "{path}");
        }
        assert!(!is_conflict_copy("Notes/.conflicted-0a1b2c3d.md"));
    }

    #[test]
    fn space_urls_normalize_to_a_trailing_slash_root() {
        assert_eq!(
            normalize_space_url("https://SB.example.com/notes").unwrap(),
            "https://sb.example.com/notes/"
        );
        assert_eq!(
            normalize_space_url("http://localhost:3000").unwrap(),
            "http://localhost:3000/"
        );
        for url in [
            "ftp://host/",
            "https://user:pw@host/",
            "https://host/?q=1",
            "https://host/#x",
            "host/notes",
            "https:///notes",
        ] {
            assert!(normalize_space_url(url).is_err(), "{url}");
        }
    }

    #[test]
    fn listings_deserialize_from_the_documented_json() {
        let files: Vec<SpaceFileMeta> = serde_json::from_str(
            r#"[{"name":"Notes/a.md","created":1,"lastModified":2,"contentType":"text/markdown","size":3,"perm":"rw"}]"#,
        )
        .unwrap();
        assert_eq!(files[0].name, "Notes/a.md");
        assert_eq!(files[0].last_modified, 2);
        assert_eq!(files[0].size, 3);
    }
}
