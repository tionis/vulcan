//! Files in the hub: content-addressed blobs that posts attach
//! (`docs/specs/agent-hub.md` §7). A blob is named by the SHA-256 of its
//! bytes, so storing the same file twice keeps one copy, and a descriptor
//! (`{sha256, size, type, uploaded, name?, url?}`) is what a post carries.
//!
//! The store is an interface. The default keeps blobs in the hub's
//! directory on this device; the S3-native Blob Store (Grimoire's *Blob
//! Store* note) is a later adapter. Local blobs are not replicated: a post
//! that reaches another device through a shared stream carries the
//! descriptor, and the bytes stay where they were uploaded.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::HubError;

/// The largest blob the hub accepts.
/// Uploads arrive in a request body capped at 4 MiB, so a base64 upload
/// holds about 3 MiB.
pub const MAX_BLOB_BYTES: usize = 4 * 1024 * 1024;
/// The most attachments one post may carry.
pub const MAX_ATTACHMENTS: usize = 16;
const MAX_NAME_CHARS: usize = 200;
const MAX_TYPE_CHARS: usize = 128;

/// What a post carries for one attached file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobDescriptor {
    /// Lowercase hex SHA-256 of the bytes.
    pub sha256: String,
    pub size: u64,
    /// The media type the uploader gave.
    #[serde(rename = "type")]
    pub media_type: String,
    /// When the bytes were first stored (RFC 3339).
    pub uploaded: String,
    /// A file name for the attachment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Where the bytes can be fetched, when the store has URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Where blobs live.
pub trait BlobStore: Send + Sync {
    /// Stores `bytes` (once per content) and describes them.
    /// The first upload's name is kept with the bytes.
    fn put(
        &self,
        bytes: &[u8],
        media_type: &str,
        name: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<BlobDescriptor, HubError>;
    /// The descriptor of a stored blob.
    fn describe(&self, sha256: &str) -> Result<Option<BlobDescriptor>, HubError>;
    /// A stored blob's bytes.
    fn get(&self, sha256: &str) -> Result<Option<Vec<u8>>, HubError>;
}

/// Blobs as files under one directory: `sha256/<ab>/<hex>` with a
/// `<hex>.json` descriptor beside each.
pub struct LocalBlobStore {
    root: PathBuf,
}

impl LocalBlobStore {
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, sha256: &str) -> PathBuf {
        self.root.join("sha256").join(&sha256[..2]).join(sha256)
    }
}

fn store_error(error: impl std::fmt::Display) -> HubError {
    HubError::Store(format!("blob store: {error}"))
}

impl BlobStore for LocalBlobStore {
    fn put(
        &self,
        bytes: &[u8],
        media_type: &str,
        name: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<BlobDescriptor, HubError> {
        let sha256 = sha256_hex(bytes);
        if let Some(existing) = self.describe(&sha256)? {
            return Ok(existing);
        }
        let path = self.path(&sha256);
        let directory = path.parent().expect("a blob path has a folder");
        fs::create_dir_all(directory).map_err(store_error)?;
        // Write to a temporary name first, so a crash never leaves a blob
        // whose bytes do not match its name.
        let temporary = directory.join(format!(".{sha256}.{}.tmp", ulid::Ulid::new()));
        let mut file = fs::File::create(&temporary).map_err(store_error)?;
        file.write_all(bytes).map_err(store_error)?;
        file.sync_all().map_err(store_error)?;
        drop(file);
        fs::rename(&temporary, &path).map_err(store_error)?;
        let descriptor = BlobDescriptor {
            sha256: sha256.clone(),
            size: bytes.len() as u64,
            media_type: media_type.to_string(),
            uploaded: super::format_time(now),
            name: name.map(str::to_string),
            url: None,
        };
        let json = serde_json::to_vec(&descriptor).map_err(store_error)?;
        let meta = path.with_extension("json");
        let meta_temporary = directory.join(format!(".{sha256}.{}.json.tmp", ulid::Ulid::new()));
        fs::write(&meta_temporary, json).map_err(store_error)?;
        fs::rename(&meta_temporary, &meta).map_err(store_error)?;
        Ok(descriptor)
    }

    fn describe(&self, sha256: &str) -> Result<Option<BlobDescriptor>, HubError> {
        if !valid_sha256(sha256) {
            return Ok(None);
        }
        let path = self.path(sha256);
        if !path.is_file() {
            return Ok(None);
        }
        match fs::read(path.with_extension("json")) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(store_error),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(store_error(error)),
        }
    }

    fn get(&self, sha256: &str) -> Result<Option<Vec<u8>>, HubError> {
        if !valid_sha256(sha256) {
            return Ok(None);
        }
        match fs::read(self.path(sha256)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(store_error(error)),
        }
    }
}

/// Lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// Whether `text` is a lowercase hex SHA-256.
#[must_use]
pub fn valid_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The hash an attachment reference names: `<hex>` or `sha256:<hex>`.
pub fn attachment_hash(reference: &str) -> Result<&str, HubError> {
    let hash = reference.strip_prefix("sha256:").unwrap_or(reference);
    if valid_sha256(hash) {
        Ok(hash)
    } else {
        Err(HubError::argument(
            "attachments",
            format!("`{reference}` is not a SHA-256 from `upload` (64 lowercase hex digits)"),
        ))
    }
}

/// A media type for a file name's extension, for uploads that name none.
#[must_use]
pub fn media_type_for_name(name: &str) -> &'static str {
    let extension = name
        .rsplit_once('.')
        .map_or_else(String::new, |(_, extension)| extension.to_ascii_lowercase());
    match extension.as_str() {
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "txt" | "log" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "toml" => "application/toml",
        "yaml" | "yml" => "application/yaml",
        "csv" => "text/csv; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "diff" | "patch" => "text/x-diff; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        _ => "application/octet-stream",
    }
}

/// Checks an upload's media type and name.
pub fn check_upload(media_type: &str, name: Option<&str>, size: usize) -> Result<(), HubError> {
    if size == 0 {
        return Err(HubError::argument("content", "the file is empty"));
    }
    if size > MAX_BLOB_BYTES {
        return Err(HubError::argument(
            "content",
            format!("the file has {size} bytes; the hub takes at most {MAX_BLOB_BYTES}"),
        ));
    }
    let valid_type = media_type.len() <= MAX_TYPE_CHARS
        && media_type.split_once('/').is_some_and(|(kind, subtype)| {
            !kind.is_empty()
                && !subtype.is_empty()
                && media_type.bytes().all(|byte| {
                    (byte.is_ascii_graphic() || byte == b' ') && byte != b'"' && byte != b'\\'
                })
        });
    if !valid_type {
        return Err(HubError::argument(
            "type",
            format!("`{media_type}` is not a media type such as `text/plain` or `image/png`"),
        ));
    }
    if let Some(name) = name {
        if name.is_empty()
            || name.chars().count() > MAX_NAME_CHARS
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
        {
            return Err(HubError::argument(
                "name",
                format!("use a file name of 1–{MAX_NAME_CHARS} characters without slashes"),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blobs_are_stored_once_by_content_and_read_back() {
        let temporary = tempfile::tempdir().unwrap();
        let store = LocalBlobStore::at(temporary.path());
        let now = jiff::Timestamp::from_second(1_765_000_000).unwrap();
        let first = store
            .put(b"hello", "text/plain", Some("hello.txt"), now)
            .unwrap();
        assert_eq!(
            first.sha256,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(first.size, 5);
        // The same bytes again keep the first descriptor.
        let later = jiff::Timestamp::from_second(1_765_000_100).unwrap();
        assert_eq!(
            store.put(b"hello", "text/markdown", None, later).unwrap(),
            first
        );
        assert_eq!(store.get(&first.sha256).unwrap().unwrap(), b"hello");
        assert_eq!(store.describe(&first.sha256).unwrap(), Some(first));
        assert_eq!(store.get(&"0".repeat(64)).unwrap(), None);
        assert_eq!(store.get("../../etc/passwd").unwrap(), None);
    }

    #[test]
    fn uploads_and_references_are_checked() {
        assert!(check_upload("text/plain", Some("notes.txt"), 10).is_ok());
        assert!(check_upload("text/plain", None, 0).is_err());
        assert!(check_upload("text/plain", None, MAX_BLOB_BYTES + 1).is_err());
        assert!(check_upload("plain", None, 1).is_err());
        assert!(check_upload("text/plain", Some("a/b.txt"), 1).is_err());
        let hash = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert_eq!(attachment_hash(hash).unwrap(), hash);
        assert_eq!(attachment_hash(&format!("sha256:{hash}")).unwrap(), hash);
        assert!(attachment_hash("nope").is_err());
    }
}
