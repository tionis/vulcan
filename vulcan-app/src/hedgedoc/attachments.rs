//! Attachments under `links = "translate"` (`attachments = "pull"` or
//! `"both"`, `docs/specs/hedgedoc-connector.md`, "Attachments").
//!
//! Images uploaded to the route's HedgeDoc server are downloaded into the
//! vault's attachment folder and become embeds; under `"both"`, embedded
//! vault images are uploaded and reach HedgeDoc as their upload URL. The
//! route's state maps each upload URL to its vault file and the file's
//! content hash, so a file is downloaded or uploaded once, and a changed
//! file is a new upload.
//!
//! Transfers happen before rendering: [`Attachments::fetch`] downloads the
//! uploads a HedgeDoc text names, [`Attachments::upload`] sends one vault
//! file, and rendering and unrendering then only look the table up.
//! Downloaded files are kept in memory until the run writes them
//! ([`Attachments::take_writes`]), under the vault write lock.

use super::HedgeDocApi;
use crate::AppError;
use hedgesync_core::markdown::{split_image_size, upload_name, ImageSize};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use vulcan_core::VaultPaths;

/// The largest attachment a route downloads or uploads.
pub(super) const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;

/// One upload the route knows: the vault file it is, and that file's
/// content hash when they last agreed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct AttachmentRecord {
    pub(super) path: String,
    pub(super) hash: String,
}

/// Which way attachments travel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// HedgeDoc uploads are downloaded into the vault.
    Pull,
    /// Also, vault images are uploaded.
    Both,
}

/// One file a run downloaded or uploaded, or would.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HedgeDocTransfer {
    /// The vault file.
    pub path: String,
    /// The upload's URL; unknown for an upload a dry run would make.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub kind: HedgeDocTransferKind,
    /// Why the transfer did not happen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HedgeDocTransferKind {
    /// A HedgeDoc upload becomes a vault file.
    Download,
    /// A vault file becomes a HedgeDoc upload.
    Upload,
}

/// An image in Markdown text: `![alt](url =WxH)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Image {
    pub(super) range: Range<usize>,
    pub(super) alt: String,
    pub(super) url: String,
    pub(super) size: Option<ImageSize>,
}

/// The inline images of `text`, as HedgeDoc writes them.
pub(super) fn images(text: &str) -> Vec<Image> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find("![") {
        let start = from + offset;
        from = start + 2;
        let Some(close) = text[start + 2..].find(']').map(|i| start + 2 + i) else {
            break;
        };
        let alt = &text[start + 2..close];
        if alt.contains('\n') || !text[close + 1..].starts_with('(') {
            continue;
        }
        let Some(end) = text[close + 2..].find(')').map(|i| close + 2 + i) else {
            continue;
        };
        let destination = &text[close + 2..end];
        if destination.contains('\n') {
            continue;
        }
        let (rest, size) = split_image_size(destination);
        let url = rest
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .trim_start_matches('<')
            .trim_end_matches('>');
        if url.is_empty() {
            continue;
        }
        found.push(Image {
            range: start..end + 1,
            alt: alt.to_string(),
            url: url.to_string(),
            size,
        });
        from = end + 1;
    }
    found
}

/// Obsidian's size after an embed's `|`: `200` or `200x100`.
pub(super) fn obsidian_size(text: &str) -> Option<ImageSize> {
    let (width, height) = text.trim().split_once('x').unwrap_or((text.trim(), ""));
    let number = |value: &str| -> Option<Option<u32>> {
        if value.is_empty() {
            Some(None)
        } else {
            value.parse::<u32>().ok().filter(|v| *v > 0).map(Some)
        }
    };
    let size = ImageSize {
        width: number(width)?,
        height: number(height)?,
    };
    (size.width.is_some() || size.height.is_some()).then_some(size)
}

/// Obsidian's form of a size: `200` or `200x100`.
pub(super) fn obsidian_size_text(size: ImageSize) -> String {
    match (size.width, size.height) {
        (Some(width), None) => width.to_string(),
        (width, height) => format!(
            "{}x{}",
            width.map_or_default(|v| v.to_string()),
            height.map_or_default(|v| v.to_string())
        ),
    }
}

/// The type HedgeDoc accepts a file of this name as, for the image types
/// it takes by default.
fn image_type(path: &str) -> Option<&'static str> {
    let extension = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        _ => return None,
    })
}

/// What a run knows and does about attachments.
pub(super) struct Attachments {
    mode: Mode,
    server_url: String,
    /// The vault's attachment folder setting (`.`, `./sub`, or a path).
    folder: String,
    vault: VaultPaths,
    /// Upload URL to vault file: the state's, plus this run's transfers.
    records: RefCell<BTreeMap<String, AttachmentRecord>>,
    /// Downloads by upload URL; `None` when one could not be fetched.
    fetched: RefCell<BTreeMap<String, Option<Vec<u8>>>>,
    /// Downloaded files not written yet, by vault path.
    writes: RefCell<BTreeMap<String, Vec<u8>>>,
    /// Content hashes of vault files read so far.
    hashes: RefCell<BTreeMap<String, Option<String>>>,
    transfers: RefCell<Vec<HedgeDocTransfer>>,
}

impl Attachments {
    pub(super) fn new(
        mode: Mode,
        server_url: &str,
        folder: &Path,
        vault: &VaultPaths,
        records: BTreeMap<String, AttachmentRecord>,
    ) -> Self {
        Self {
            mode,
            server_url: server_url.to_string(),
            folder: folder.to_string_lossy().replace('\\', "/"),
            vault: vault.clone(),
            records: RefCell::new(records),
            fetched: RefCell::new(BTreeMap::new()),
            writes: RefCell::new(BTreeMap::new()),
            hashes: RefCell::new(BTreeMap::new()),
            transfers: RefCell::new(Vec::new()),
        }
    }

    pub(super) const fn uploads(&self) -> bool {
        matches!(self.mode, Mode::Both)
    }

    /// The content hash of a vault file (or of one this run will write).
    fn file_hash(&self, path: &str) -> Option<String> {
        if let Some(bytes) = self.writes.borrow().get(path) {
            return Some(super::state::local_hash(bytes));
        }
        self.hashes
            .borrow_mut()
            .entry(path.to_string())
            .or_insert_with(|| {
                vulcan_core::paths::secure_read(self.vault.vault_root(), Path::new(path))
                    .ok()
                    .map(|bytes| super::state::local_hash(&bytes))
            })
            .clone()
    }

    /// The upload of the vault file `path` as it is now, if there is one.
    pub(super) fn url_for(&self, path: &str) -> Option<String> {
        let hash = self.file_hash(path)?;
        self.records
            .borrow()
            .iter()
            .find(|(_, record)| record.path == path && record.hash == hash)
            .map(|(url, _)| url.clone())
    }

    /// Downloads the uploads `text` names that the vault does not hold
    /// yet, so unrendering can turn them into embeds. A download that
    /// fails leaves its image as a URL.
    pub(super) fn fetch(&self, api: &dyn HedgeDocApi, text: &str) {
        for image in images(text) {
            let Some(name) = upload_name(&self.server_url, &image.url) else {
                continue;
            };
            if self.known_file(&image.url).is_some()
                || self.fetched.borrow().contains_key(&image.url)
            {
                continue;
            }
            let data = match api.download_upload(&name, MAX_ATTACHMENT_BYTES) {
                Ok(data) => Some(data),
                Err(error) => {
                    self.transfers.borrow_mut().push(HedgeDocTransfer {
                        path: String::new(),
                        url: Some(image.url.clone()),
                        kind: HedgeDocTransferKind::Download,
                        message: Some(format!("{error}; HedgeDoc's image stays a URL")),
                    });
                    None
                }
            };
            self.fetched.borrow_mut().insert(image.url.clone(), data);
        }
    }

    /// The vault file a known upload is, while that file still exists.
    fn known_file(&self, url: &str) -> Option<String> {
        let records = self.records.borrow();
        let record = records.get(url)?;
        self.file_hash(&record.path)
            .is_some()
            .then(|| record.path.clone())
    }

    /// The vault file the upload `url` is (downloaded already, or planned
    /// for this run), for the note `source`; `None` when it is not an
    /// upload of the route's server or could not be downloaded.
    pub(super) fn vault_file(&self, source: &str, url: &str) -> Option<String> {
        let name = upload_name(&self.server_url, url)?;
        if let Some(path) = self.known_file(url) {
            return Some(path);
        }
        let data = self.fetched.borrow().get(url).cloned().flatten()?;
        let hash = super::state::local_hash(&data);
        // The same bytes under another upload: one file.
        let same = self
            .records
            .borrow()
            .values()
            .find(|record| record.hash == hash)
            .map(|record| record.path.clone());
        if let Some(path) = same.filter(|path| self.file_hash(path).as_deref() == Some(&hash)) {
            self.records.borrow_mut().insert(
                url.to_string(),
                AttachmentRecord {
                    path: path.clone(),
                    hash,
                },
            );
            return Some(path);
        }
        let folder = self.folder_for(source);
        let mut path = join(&folder, &name);
        if self
            .file_hash(&path)
            .is_some_and(|existing| existing != hash)
        {
            let (stem, extension) = name.rsplit_once('.').unwrap_or((&name, ""));
            let renamed = if extension.is_empty() {
                format!("{stem}-{}", &hash[..8.min(hash.len())])
            } else {
                format!("{stem}-{}.{extension}", &hash[..8.min(hash.len())])
            };
            path = join(&folder, &renamed);
        }
        self.writes.borrow_mut().insert(path.clone(), data);
        self.records.borrow_mut().insert(
            url.to_string(),
            AttachmentRecord {
                path: path.clone(),
                hash,
            },
        );
        self.transfers.borrow_mut().push(HedgeDocTransfer {
            path: path.clone(),
            url: Some(url.to_string()),
            kind: HedgeDocTransferKind::Download,
            message: None,
        });
        Some(path)
    }

    /// The folder new attachments of the note `source` go in, as Obsidian
    /// reads the setting: `.` is the vault root, `./sub` is relative to the
    /// note's folder.
    fn folder_for(&self, source: &str) -> String {
        let folder = self.folder.trim_end_matches('/');
        let note_folder = source.rsplit_once('/').map_or("", |(folder, _)| folder);
        match folder {
            "" | "." | "/" => String::new(),
            "./" => note_folder.to_string(),
            _ => match folder.strip_prefix("./") {
                Some(rest) => join(note_folder, rest),
                None => folder.trim_start_matches('/').to_string(),
            },
        }
    }

    /// Uploads the vault file `path` unless HedgeDoc has it as it is now
    /// (under `"both"`; images only, up to [`MAX_ATTACHMENT_BYTES`]). A dry
    /// run only reports the upload.
    pub(super) fn upload(&self, api: &dyn HedgeDocApi, path: &str, dry_run: bool) {
        if !self.uploads() || self.url_for(path).is_some() {
            return;
        }
        let Some(content_type) = image_type(path) else {
            return;
        };
        if self
            .transfers
            .borrow()
            .iter()
            .any(|transfer| transfer.kind == HedgeDocTransferKind::Upload && transfer.path == path)
        {
            return;
        }
        let Ok(data) = vulcan_core::paths::secure_read(self.vault.vault_root(), Path::new(path))
        else {
            return;
        };
        let mut transfer = HedgeDocTransfer {
            path: path.to_string(),
            url: None,
            kind: HedgeDocTransferKind::Upload,
            message: None,
        };
        if data.len() > MAX_ATTACHMENT_BYTES {
            transfer.message = Some(format!(
                "larger than {} MiB; HedgeDoc shows its label",
                MAX_ATTACHMENT_BYTES / 1024 / 1024
            ));
        } else if !dry_run {
            let name = path.rsplit('/').next().unwrap_or(path);
            match api.upload(&data, name, content_type) {
                Ok(url) => {
                    self.records.borrow_mut().insert(
                        url.clone(),
                        AttachmentRecord {
                            path: path.to_string(),
                            hash: super::state::local_hash(&data),
                        },
                    );
                    transfer.url = Some(url);
                }
                Err(error) => {
                    transfer.message = Some(format!("{error}; HedgeDoc shows its label"));
                }
            }
        }
        self.transfers.borrow_mut().push(transfer);
    }

    /// Downloaded files to write, by vault path; taken once.
    pub(super) fn take_writes(&self) -> BTreeMap<String, Vec<u8>> {
        std::mem::take(&mut self.writes.borrow_mut())
    }

    /// Downloaded files not written yet.
    pub(super) fn pending_paths(&self) -> Vec<String> {
        self.writes.borrow().keys().cloned().collect()
    }

    /// The table to keep in the route's state.
    pub(super) fn records(&self) -> BTreeMap<String, AttachmentRecord> {
        self.records.borrow().clone()
    }

    /// What this run transferred, or would.
    pub(super) fn transfers(&self) -> Vec<HedgeDocTransfer> {
        self.transfers.borrow().clone()
    }
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

/// Writes downloaded files that are not in the vault yet. Call under the
/// vault write lock; returns whether anything was written.
///
/// # Errors
///
/// When a file cannot be written.
pub(super) fn write_files(
    paths: &VaultPaths,
    files: BTreeMap<String, Vec<u8>>,
) -> Result<bool, AppError> {
    let mut written = false;
    for (path, data) in files {
        let existing = vulcan_core::paths::secure_read(paths.vault_root(), Path::new(&path)).ok();
        if existing.as_deref() == Some(data.as_slice()) {
            continue;
        }
        vulcan_core::paths::secure_write(paths.vault_root(), Path::new(&path), &data)
            .map_err(|error| AppError::operation(format!("failed to write `{path}`: {error}")))?;
        written = true;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_are_found_with_their_sizes() {
        let text = "a ![one](http://h/uploads/a.png =200x) b ![](x.png) [no](z) ![bad\n](q)";
        let found = images(text);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].alt, "one");
        assert_eq!(found[0].url, "http://h/uploads/a.png");
        assert_eq!(found[0].size.map(|s| s.width), Some(Some(200)));
        assert_eq!(
            &text[found[0].range.clone()],
            "![one](http://h/uploads/a.png =200x)"
        );
        assert_eq!(found[1].url, "x.png");
    }

    #[test]
    fn obsidian_sizes_parse_and_print() {
        let size = obsidian_size("200").unwrap();
        assert_eq!((size.width, size.height), (Some(200), None));
        let size = obsidian_size("200x100").unwrap();
        assert_eq!(obsidian_size_text(size), "200x100");
        assert_eq!(obsidian_size_text(obsidian_size("200").unwrap()), "200");
        assert!(obsidian_size("wide").is_none());
        assert!(obsidian_size("Caption").is_none());
    }
}
