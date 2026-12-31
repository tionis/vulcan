//! `vulcan assets localize`: downloads remote images and decodes `data:`
//! images that notes reference, stores them as vault attachments, and
//! rewrites the references that were materialized.
//!
//! Order of effects: every asset is written through a staged, synced file
//! and read back against its hash before any note changes; notes are then
//! rewritten in one planned write that refuses notes edited since they were
//! read. An interruption leaves either the remote reference or a verified
//! local file, never a reference to a partial file.

pub mod convert;
#[cfg(feature = "web")]
pub mod fetch;
pub mod maintenance;

use crate::export::execute_export_query;
use crate::note_writes::{apply_planned_note_write, PlannedNoteWrite};
use crate::AppError;
use base64::Engine;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use vulcan_core::assets::{
    apply_reference_rewrites, attachment_folder_for, discover_asset_references, expand_template,
    extension_for_image_type, extension_matches_type, is_data_url, local_reference_text,
    sanitize_file_stem, sniff_image_type, source_name_from_url_path, AssetCollision,
    AssetLocalizeConfig, AssetPathPlanner, AssetReference, AssetReferenceKind, NameContext,
};
use vulcan_core::ordinary_write::OrdinaryWriteChange;
use vulcan_core::permissions::{PermissionFilter, PermissionGuard, ProfilePermissionGuard};
use vulcan_core::{load_vault_config, VaultPaths};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssetLocalizeRequest {
    pub query: Option<String>,
    pub query_json: Option<String>,
    pub dry_run: bool,
    /// A credential profile of `[assets.localize.credentials]`.
    pub credentials: Option<String>,
    pub permission_profile: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetStatus {
    /// Dry run: a remote asset that would be downloaded.
    WouldDownload,
    /// Dry run: a data image that would be written at `path`.
    Planned,
    /// Written at `path` and verified.
    Written,
    /// The bytes were already at `path`.
    Reused,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssetError {
    pub code: String,
    pub message: String,
}

/// One source in one destination folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalizedAsset {
    /// The URL without query or fragment, or `data:<type>`.
    pub source: String,
    pub folder: String,
    pub status: AssetStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub collisions: Vec<AssetCollision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<AssetError>,
    /// The notes referencing it.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReferenceOutcome {
    pub kind: AssetReferenceKind,
    pub line: usize,
    pub source: String,
    pub status: AssetStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteLocalization {
    pub path: String,
    pub references: Vec<ReferenceOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssetDiagnostic {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AssetLocalizeSummary {
    pub notes: usize,
    pub references: usize,
    pub assets: usize,
    pub written: usize,
    pub reused: usize,
    pub failed: usize,
    pub notes_updated: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssetLocalizeReport {
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credentials: Option<String>,
    pub summary: AssetLocalizeSummary,
    pub notes: Vec<NoteLocalization>,
    pub assets: Vec<LocalizedAsset>,
    /// Notes rewritten (or, in a dry run, that would be).
    pub updated: Vec<String>,
    /// Asset files written.
    pub written: Vec<String>,
    pub diagnostics: Vec<AssetDiagnostic>,
}

/// Bytes obtained for a source, or why not.
type Obtained = Result<ObtainedBytes, AssetError>;

#[derive(Debug, Clone)]
struct ObtainedBytes {
    bytes: Vec<u8>,
    content_type: Option<String>,
}

/// The source key: a remote URL without its fragment, or the data URL.
fn source_key(url: &str) -> String {
    if is_data_url(url) {
        url.to_string()
    } else {
        url.split('#').next().unwrap_or(url).to_string()
    }
}

/// How a source is shown: no query, fragment, or user information, and
/// `data:<type>` for data URLs.
fn shown_source(url: &str) -> String {
    if is_data_url(url) {
        let header = url[5..].split(',').next().unwrap_or_default();
        let mime = header.split(';').next().unwrap_or_default();
        return format!("data:{}", if mime.is_empty() { "text/plain" } else { mime });
    }
    redacted_url(url)
}

/// `scheme://host[:port]/path` of `url`: no user information, query, or
/// fragment, which may carry tokens.
#[must_use]
pub fn redacted_url(url: &str) -> String {
    use std::fmt::Write as _;
    match url::Url::parse(url) {
        Ok(parsed) => {
            let mut text = format!("{}://{}", parsed.scheme(), parsed.host_str().unwrap_or("?"));
            if let Some(port) = parsed.port() {
                let _ = write!(text, ":{port}");
            }
            text.push_str(parsed.path());
            if parsed.query().is_some() {
                text.push_str("?…");
            }
            text
        }
        Err(_) => "(invalid URL)".to_string(),
    }
}

struct NoteWork {
    path: String,
    text: String,
    /// Each reference with the destination folder it belongs to.
    references: Vec<(AssetReference, String)>,
}

/// Localize the remote and `data:` images of the selected notes (every
/// note without a query).
///
/// # Errors
///
/// An invalid configuration, an unknown or unavailable credential profile,
/// a permission denial on a note or asset path, or a refused note write.
/// Failed downloads are reported per asset, not as errors.
#[allow(clippy::too_many_lines)]
pub fn localize_assets(
    paths: &VaultPaths,
    request: &AssetLocalizeRequest,
    filter: Option<&PermissionFilter>,
) -> Result<AssetLocalizeReport, AppError> {
    let loaded = load_vault_config(paths).config;
    let config = loaded.assets.localize.clone();
    config
        .validate()
        .map_err(|error| AppError::operation_with_code("invalid_config", error))?;
    let folder_setting = config
        .folder
        .clone()
        .unwrap_or_else(|| loaded.attachment_folder.to_string_lossy().into_owned());
    let selection =
        vulcan_core::resolve_permission_profile(paths, request.permission_profile.as_deref())
            .map_err(AppError::operation)?;
    let guard = ProfilePermissionGuard::new(paths, selection);
    let credential_profile = match &request.credentials {
        Some(name) => Some(config.credentials.get(name).ok_or_else(|| {
            AppError::operation_with_code(
                "unknown_credentials",
                format!(
                    "no credential profile `{name}` in [assets.localize.credentials] (profiles are read from config.local.toml)"
                ),
            )
        })?),
        None => None,
    };

    let mut diagnostics = Vec::new();
    // A browser source needs its own permission and a store that exists,
    // checked in a dry run too; its cookies are read only when downloads
    // start.
    let browser_store = match (credential_profile, &request.credentials) {
        (Some(profile), Some(name)) => match &profile.browser {
            Some(source) => {
                guard.check_browser_cookies().map_err(AppError::operation)?;
                let store = locate_browser_store(name, source)?;
                if request.dry_run {
                    diagnostics.push(AssetDiagnostic {
                        code: "browser_cookies_planned".into(),
                        message: format!(
                            "credential profile `{name}` would read the cookies for {} from {}; a dry run reads none",
                            profile.domains.join(", "),
                            describe_browser_store(&store)
                        ),
                    });
                }
                Some(store)
            }
            None => None,
        },
        _ => None,
    };

    let notes = select_notes(paths, request, filter, &config, &folder_setting)?;
    // Every note a run may rewrite is checked before anything is downloaded
    // or written, so a denied note cannot leave assets behind.
    for note in notes.iter().filter(|note| !note.references.is_empty()) {
        guard
            .check_write_path(&note.path)
            .map_err(AppError::operation)?;
    }

    // Group references by destination folder and source.
    let mut groups = BTreeMap::<(String, String), BTreeSet<String>>::new();
    let mut sources = BTreeSet::new();
    for note in &notes {
        for (reference, folder) in &note.references {
            let key = source_key(&reference.url);
            sources.insert(key.clone());
            groups
                .entry((folder.clone(), key))
                .or_default()
                .insert(note.path.clone());
        }
    }

    // Obtain bytes: data images always (decoding is local), remote sources
    // only when not a dry run.
    let mut obtained = BTreeMap::<String, Obtained>::new();
    let remote = sources
        .iter()
        .filter(|source| !is_data_url(source))
        .cloned()
        .collect::<Vec<_>>();
    for source in sources.iter().filter(|source| is_data_url(source)) {
        obtained.insert(source.clone(), decode_data_url(source, config.max_bytes));
    }
    if !request.dry_run && !remote.is_empty() {
        let credentials = match (credential_profile, &request.credentials) {
            (Some(profile), Some(name)) => Some(resolve_credentials(
                name,
                profile,
                browser_store.as_ref(),
                &mut diagnostics,
            )?),
            _ => None,
        };
        for (source, result) in download_all(
            &remote,
            &config,
            &loaded.web.user_agent,
            credentials.as_ref(),
            &guard,
        ) {
            obtained.insert(source, result);
        }
    }

    // Plan paths for every (folder, source) with bytes.
    let mut planner_existing = BTreeSet::new();
    for (folder, _) in groups.keys() {
        planner_existing.insert(folder.clone());
    }
    let existing = planner_existing
        .iter()
        .flat_map(|folder| existing_files(paths, folder))
        .collect::<Vec<_>>();
    let mut planner = AssetPathPlanner::new(existing);
    let mut assets = Vec::new();
    for ((folder, source), referencing) in &groups {
        let first_note = referencing.iter().next().cloned().unwrap_or_default();
        let mut asset = LocalizedAsset {
            source: shown_source(source),
            folder: folder.clone(),
            status: AssetStatus::WouldDownload,
            path: None,
            content_type: None,
            bytes: None,
            hash: None,
            collisions: Vec::new(),
            error: None,
            notes: referencing.iter().cloned().collect(),
        };
        match obtained.get(source) {
            None => {}
            Some(Err(error)) => {
                asset.status = AssetStatus::Failed;
                asset.error = Some(error.clone());
            }
            Some(Ok(bytes)) => match plan_asset(
                paths,
                &mut planner,
                &config,
                folder,
                source,
                &first_note,
                bytes,
                &mut diagnostics,
            ) {
                Ok((chosen, mime, hash)) => {
                    if let Err(error) = guard.check_write_path(&chosen.path) {
                        asset.status = AssetStatus::Failed;
                        asset.error = Some(AssetError {
                            code: "permission_denied".into(),
                            message: error.to_string(),
                        });
                    } else {
                        asset.status = if chosen.reuse {
                            AssetStatus::Reused
                        } else {
                            AssetStatus::Planned
                        };
                        asset.path = Some(chosen.path);
                        asset.collisions = chosen.collisions;
                        asset.content_type = Some(mime.to_string());
                        asset.bytes = Some(bytes.bytes.len() as u64);
                        asset.hash = Some(hash);
                    }
                }
                Err(error) => {
                    asset.status = AssetStatus::Failed;
                    asset.error = Some(error);
                }
            },
        }
        assets.push(asset);
    }

    // Write planned assets, verified, before any note changes.
    let mut written = Vec::new();
    if !request.dry_run {
        let _lock =
            vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
        for ((_, source), asset) in groups.keys().zip(assets.iter_mut()) {
            if asset.status != AssetStatus::Planned {
                continue;
            }
            let path = asset.path.clone().unwrap_or_default();
            let hash = asset.hash.clone().unwrap_or_default();
            let Some(Ok(bytes)) = obtained.get(source) else {
                continue;
            };
            match write_verified(paths, &path, &bytes.bytes, &hash) {
                Ok(true) => {
                    asset.status = AssetStatus::Written;
                    written.push(path);
                }
                Ok(false) => asset.status = AssetStatus::Reused,
                Err(error) => {
                    asset.status = AssetStatus::Failed;
                    asset.error = Some(error);
                    asset.path = None;
                }
            }
        }
    }

    // Rewrite the references whose asset exists (or, in a dry run, would).
    let materialized = |status: AssetStatus| {
        matches!(
            status,
            AssetStatus::Written | AssetStatus::Reused | AssetStatus::Planned
        )
    };
    let by_key = groups
        .keys()
        .zip(assets.iter())
        .map(|(key, asset)| (key.clone(), asset))
        .collect::<BTreeMap<_, _>>();
    let mut changes = Vec::new();
    let mut note_reports = Vec::new();
    for note in &notes {
        let mut edits = Vec::new();
        let mut outcomes = Vec::new();
        for (reference, folder) in &note.references {
            let key = (folder.clone(), source_key(&reference.url));
            let Some(asset) = by_key.get(&key) else {
                continue;
            };
            if materialized(asset.status) {
                if let Some(path) = &asset.path {
                    edits.push((
                        reference.span.clone(),
                        local_reference_text(reference, &note.path, path),
                    ));
                }
            }
            outcomes.push(ReferenceOutcome {
                kind: reference.kind,
                line: reference.line,
                source: asset.source.clone(),
                status: asset.status,
                path: asset.path.clone(),
            });
        }
        if !edits.is_empty() {
            let after = apply_reference_rewrites(&note.text, &edits);
            if after != note.text {
                guard
                    .check_write_path(&note.path)
                    .map_err(AppError::operation)?;
                changes.push(OrdinaryWriteChange {
                    path: note.path.clone(),
                    before: Some(note.text.clone()),
                    after: Some(after),
                });
            }
        }
        note_reports.push(NoteLocalization {
            path: note.path.clone(),
            references: outcomes,
        });
    }
    if !changes.is_empty() {
        apply_planned_note_write(
            paths,
            &PlannedNoteWrite::new(&changes, request.permission_profile.as_deref())
                .rewrite_journal()
                .dry_run(request.dry_run),
        )
        .map_err(|error| {
            if written.is_empty() {
                error
            } else {
                AppError::operation_with_code(
                    "notes_not_rewritten",
                    format!(
                        "{error}; the verified assets already written stay in place: {}",
                        written.join(", ")
                    ),
                )
            }
        })?;
    } else if !written.is_empty() {
        vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
    }

    let updated = changes
        .into_iter()
        .map(|change| change.path)
        .collect::<Vec<_>>();
    let summary = AssetLocalizeSummary {
        notes: note_reports.len(),
        references: note_reports.iter().map(|note| note.references.len()).sum(),
        assets: assets.len(),
        written: assets
            .iter()
            .filter(|asset| asset.status == AssetStatus::Written)
            .count(),
        reused: assets
            .iter()
            .filter(|asset| asset.status == AssetStatus::Reused)
            .count(),
        failed: assets
            .iter()
            .filter(|asset| asset.status == AssetStatus::Failed)
            .count(),
        notes_updated: updated.len(),
    };
    Ok(AssetLocalizeReport {
        dry_run: request.dry_run,
        credentials: request.credentials.clone(),
        summary,
        notes: note_reports,
        assets,
        updated,
        written,
        diagnostics,
    })
}

fn select_notes(
    paths: &VaultPaths,
    request: &AssetLocalizeRequest,
    filter: Option<&PermissionFilter>,
    config: &AssetLocalizeConfig,
    folder_setting: &str,
) -> Result<Vec<NoteWork>, AppError> {
    let report = execute_export_query(
        paths,
        request.query.as_deref(),
        request.query_json.as_deref(),
        filter,
    )?;
    let exclusions = config.url_exclusions();
    let mut notes = Vec::new();
    let mut seen = BTreeSet::new();
    for note in report.notes {
        let path = note.document_path;
        if !is_markdown(&path) || config.excludes_path(&path) || !seen.insert(path.clone()) {
            continue;
        }
        let Ok(text) =
            vulcan_core::paths::secure_read_to_string(paths.vault_root(), Path::new(&path))
        else {
            continue;
        };
        let stem = path
            .rsplit('/')
            .next()
            .unwrap_or(&path)
            .trim_end_matches(".md")
            .to_string();
        let folder_template = expand_template(
            folder_setting,
            &NameContext {
                note: &stem,
                ..NameContext::default()
            },
        );
        let folder = attachment_folder_for(&folder_template, &path);
        let references = discover_asset_references(&text, config)
            .into_iter()
            .filter(|reference| {
                !exclusions
                    .iter()
                    .any(|pattern| pattern.is_match(&reference.url))
            })
            .map(|reference| (reference, folder.clone()))
            .collect::<Vec<_>>();
        if references.is_empty() {
            continue;
        }
        notes.push(NoteWork {
            path,
            text,
            references,
        });
    }
    Ok(notes)
}

fn is_markdown(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

/// The files directly in a vault folder, as vault paths.
fn existing_files(paths: &VaultPaths, folder: &str) -> Vec<String> {
    let directory = paths.vault_root().join(folder);
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            vulcan_core::assets::naming::join(folder, &name)
        })
        .collect()
}

fn content_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Check the bytes are an image, pick the extension and name, and plan the
/// path.
#[allow(clippy::too_many_arguments)]
fn plan_asset(
    paths: &VaultPaths,
    planner: &mut AssetPathPlanner,
    config: &AssetLocalizeConfig,
    folder: &str,
    source: &str,
    note_path: &str,
    obtained: &ObtainedBytes,
    diagnostics: &mut Vec<AssetDiagnostic>,
) -> Result<(vulcan_core::assets::PlannedAssetPath, &'static str, String), AssetError> {
    let shown = shown_source(source);
    let Some(mime) = sniff_image_type(&obtained.bytes) else {
        return Err(AssetError {
            code: "not_an_image".into(),
            message: format!(
                "{shown} is not a recognized image ({})",
                obtained
                    .content_type
                    .as_deref()
                    .unwrap_or("no content type")
            ),
        });
    };
    if let Some(declared) = &obtained.content_type {
        let declared_normal = if declared == "image/jpg" {
            "image/jpeg"
        } else {
            declared
        };
        if declared_normal != mime && declared != "application/octet-stream" {
            diagnostics.push(AssetDiagnostic {
                code: "content_type_mismatch".into(),
                message: format!("{shown} was sent as {declared} but contains {mime}"),
            });
        }
    }
    let (source_stem, source_extension) = if is_data_url(source) {
        (String::new(), None)
    } else {
        url::Url::parse(source).map_or_else(
            |_| (String::new(), None),
            |url| source_name_from_url_path(url.path()),
        )
    };
    let canonical = extension_for_image_type(mime).unwrap_or("bin");
    let extension = match source_extension {
        Some(extension) if extension_matches_type(&extension, mime) => extension,
        Some(extension) => {
            diagnostics.push(AssetDiagnostic {
                code: "extension_mismatch".into(),
                message: format!(
                    "{shown} ends in .{extension} but contains {mime}; saved as .{canonical}"
                ),
            });
            canonical.to_string()
        }
        None => canonical.to_string(),
    };
    let hash = content_hash(&obtained.bytes);
    let note_stem = note_path
        .rsplit('/')
        .next()
        .unwrap_or(note_path)
        .trim_end_matches(".md");
    let stem = expand_template(
        &config.name,
        &NameContext {
            hash: &hash,
            source: &sanitize_file_stem(&source_stem, ""),
            note: note_stem,
        },
    );
    let stem = sanitize_file_stem(&stem, &hash[..16]);
    let chosen = planner.plan(folder, &stem, &extension, &hash, |path| {
        vulcan_core::paths::secure_read(paths.vault_root(), Path::new(path))
            .ok()
            .map(|bytes| content_hash(&bytes))
    });
    Ok((chosen, mime, hash))
}

/// Publish `bytes` at `path` through a staged, synced file, then read it
/// back against `hash`. `Ok(false)` when an identical file appeared there
/// meanwhile.
fn write_verified(
    paths: &VaultPaths,
    path: &str,
    bytes: &[u8],
    hash: &str,
) -> Result<bool, AssetError> {
    let failed = |message: String| AssetError {
        code: "write_failed".into(),
        message,
    };
    let created = match vulcan_core::paths::secure_create_atomic(
        paths.vault_root(),
        Path::new(path),
        bytes,
    ) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(failed(format!("failed to write `{path}`: {error}"))),
    };
    let stored = vulcan_core::paths::secure_read(paths.vault_root(), Path::new(path))
        .map_err(|error| failed(format!("failed to read back `{path}`: {error}")))?;
    if content_hash(&stored) != hash {
        return Err(failed(if created {
            format!("`{path}` did not read back as written")
        } else {
            format!("`{path}` appeared with different content during the run")
        }));
    }
    Ok(created)
}

/// Decode a `data:` URL, base64 or percent-encoded, up to `max_bytes`.
fn decode_data_url(url: &str, max_bytes: u64) -> Obtained {
    let error = |code: &str, message: String| AssetError {
        code: code.into(),
        message,
    };
    let rest = &url[5..];
    let Some((header, payload)) = rest.split_once(',') else {
        return Err(error(
            "invalid_data_url",
            "a data URL without a comma".into(),
        ));
    };
    let mut parts = header.split(';');
    let mime = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
    let base64 = parts.any(|part| part.trim().eq_ignore_ascii_case("base64"));
    let estimate = if base64 {
        payload.len() as u64 / 4 * 3
    } else {
        payload.len() as u64
    };
    if estimate > max_bytes.saturating_add(3) {
        return Err(error(
            "too_large",
            format!("a data image is larger than {max_bytes} bytes"),
        ));
    }
    let bytes = if base64 {
        let cleaned = payload
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>();
        let cleaned = percent_decode_ascii(&cleaned);
        base64::engine::general_purpose::STANDARD
            .decode(cleaned.trim_end_matches('='))
            .or_else(|_| {
                base64::engine::general_purpose::STANDARD_NO_PAD
                    .decode(cleaned.trim_end_matches('='))
            })
            .or_else(|_| {
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(cleaned.trim_end_matches('='))
            })
            .map_err(|_| {
                error(
                    "invalid_data_url",
                    "a data image is not valid base64".into(),
                )
            })?
    } else {
        percent_decode_ascii(payload).into_bytes()
    };
    if bytes.len() as u64 > max_bytes {
        return Err(error(
            "too_large",
            format!("a data image is larger than {max_bytes} bytes"),
        ));
    }
    Ok(ObtainedBytes {
        bytes,
        content_type: (!mime.is_empty()).then_some(mime),
    })
}

fn percent_decode_ascii(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = |byte: u8| char::from(byte).to_digit(16);
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push(u8::try_from(high * 16 + low).unwrap_or_default());
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(feature = "web")]
type ResolvedCredentials = fetch::FetchCredentials;
#[cfg(not(feature = "web"))]
type ResolvedCredentials = ();

#[cfg(feature = "browser-cookies")]
type BrowserStore = crate::browser_cookies::StoreLocation;
/// No store can be located without browser-cookie support.
#[cfg(not(feature = "browser-cookies"))]
enum BrowserStore {}

/// Find the cookie store a profile's browser source names, reading no
/// cookies.
#[cfg(feature = "browser-cookies")]
fn locate_browser_store(
    name: &str,
    source: &vulcan_core::assets::AssetBrowserSource,
) -> Result<BrowserStore, AppError> {
    use crate::browser_cookies::{locate_store, Browser, BrowserDirs, Platform};
    let browser = Browser::parse(&source.name).ok_or_else(|| {
        AppError::operation_with_code(
            "invalid_config",
            format!(
                "credential profile `{name}` names an unsupported browser `{}`",
                source.name
            ),
        )
    })?;
    locate_store(
        browser,
        source.profile.as_deref(),
        source.path.as_deref(),
        &BrowserDirs::from_env(),
        Platform::current(),
    )
    .map_err(|error| {
        AppError::operation_with_code(
            error.code,
            format!("credential profile `{name}`: {}", error.message),
        )
    })
}

#[cfg(not(feature = "browser-cookies"))]
fn locate_browser_store(
    name: &str,
    _source: &vulcan_core::assets::AssetBrowserSource,
) -> Result<BrowserStore, AppError> {
    Err(AppError::operation_with_code(
        "browser_cookies_unavailable",
        format!(
            "credential profile `{name}` reads browser cookies, which this build does not support"
        ),
    ))
}

#[cfg(feature = "browser-cookies")]
fn describe_browser_store(store: &BrowserStore) -> String {
    format!(
        "the {} profile {}",
        store.browser.name(),
        store.profile_dir.display()
    )
}

#[cfg(not(feature = "browser-cookies"))]
fn describe_browser_store(store: &BrowserStore) -> String {
    match *store {}
}

/// Read a profile's secrets from the environment, and its browser cookies
/// from their store, at execution only.
#[cfg(feature = "web")]
fn resolve_credentials(
    name: &str,
    profile: &vulcan_core::assets::AssetCredentialProfile,
    browser_store: Option<&BrowserStore>,
    diagnostics: &mut Vec<AssetDiagnostic>,
) -> Result<ResolvedCredentials, AppError> {
    let read = |env: &str| {
        std::env::var(env).ok().filter(|value| !value.is_empty()).ok_or_else(|| {
            AppError::operation_with_code(
                "credentials_unavailable",
                format!("credential profile `{name}` reads the environment variable {env}, which is not set"),
            )
        })
    };
    let mut headers = Vec::new();
    for (header, source) in &profile.headers {
        headers.push((header.clone(), read(&source.env)?));
    }
    if let Some(cookie) = &profile.cookie {
        headers.push(("Cookie".to_string(), read(&cookie.env)?));
    }
    let cookies = match browser_store {
        Some(store) => Some(read_browser_cookies(
            name,
            profile,
            store,
            headers.is_empty(),
            diagnostics,
        )?),
        None => None,
    };
    Ok(fetch::FetchCredentials {
        profile: name.to_string(),
        domains: profile.domains.clone(),
        headers,
        cookies,
    })
}

/// Read and decrypt the store's cookies for the profile's domains; the
/// report gets counts only.
#[cfg(feature = "browser-cookies")]
fn read_browser_cookies(
    name: &str,
    profile: &vulcan_core::assets::AssetCredentialProfile,
    store: &BrowserStore,
    required: bool,
    diagnostics: &mut Vec<AssetDiagnostic>,
) -> Result<fetch::CookieSource, AppError> {
    let jar = crate::browser_cookies::read_cookies(
        store,
        &profile.domains,
        &crate::browser_cookies::SystemKeys::default(),
        unix_now(),
    )
    .map_err(|error| {
        AppError::operation_with_code(
            error.code,
            format!("credential profile `{name}`: {}", error.message),
        )
    })?;
    let summary = &jar.summary;
    diagnostics.push(AssetDiagnostic {
        code: "browser_cookies".into(),
        message: format!(
            "credential profile `{name}` uses {} cookies from {} ({} in scope, {} expired, {} undecryptable, {} with unsupported encryption)",
            jar.len(),
            describe_browser_store(store),
            summary.in_scope,
            summary.expired,
            summary.undecryptable,
            summary.unsupported
        ),
    });
    if jar.is_empty() && required {
        return Err(AppError::operation_with_code(
            "credentials_unavailable",
            format!(
                "credential profile `{name}` found no usable cookies for {} in {}; sign in with the browser first",
                profile.domains.join(", "),
                describe_browser_store(store)
            ),
        ));
    }
    Ok(std::sync::Arc::new(move |url: &url::Url| {
        jar.header_for(url, unix_now())
    }))
}

#[cfg(all(feature = "web", not(feature = "browser-cookies")))]
fn read_browser_cookies(
    _name: &str,
    _profile: &vulcan_core::assets::AssetCredentialProfile,
    store: &BrowserStore,
    _required: bool,
    _diagnostics: &mut Vec<AssetDiagnostic>,
) -> Result<fetch::CookieSource, AppError> {
    match *store {}
}

#[cfg(feature = "browser-cookies")]
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

#[cfg(not(feature = "web"))]
#[allow(clippy::unnecessary_wraps)]
fn resolve_credentials(
    _name: &str,
    _profile: &vulcan_core::assets::AssetCredentialProfile,
    _browser_store: Option<&BrowserStore>,
    _diagnostics: &mut Vec<AssetDiagnostic>,
) -> Result<ResolvedCredentials, AppError> {
    Ok(())
}

/// Download every source with at most `config.concurrency` in flight.
#[cfg(feature = "web")]
fn download_all(
    sources: &[String],
    config: &AssetLocalizeConfig,
    user_agent: &str,
    credentials: Option<&ResolvedCredentials>,
    guard: &ProfilePermissionGuard,
) -> Vec<(String, Obtained)> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    let policy = fetch::FetchPolicy::from_config(config, user_agent);
    let gate = |url: &str| guard.check_network(url).map_err(|error| error.to_string());
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    let workers = config.concurrency.min(sources.len()).max(1);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::SeqCst);
                let Some(source) = sources.get(index) else {
                    break;
                };
                let result = fetch::fetch_asset(source, &policy, credentials, &gate)
                    .map(|fetched| ObtainedBytes {
                        bytes: fetched.bytes,
                        content_type: fetched.content_type,
                    })
                    .map_err(|error| AssetError {
                        code: error.code.to_string(),
                        message: error.message,
                    });
                results
                    .lock()
                    .expect("results lock")
                    .push((source.clone(), result));
            });
        }
    });
    results.into_inner().expect("results lock")
}

#[cfg(not(feature = "web"))]
fn download_all(
    sources: &[String],
    _config: &AssetLocalizeConfig,
    _user_agent: &str,
    _credentials: Option<&ResolvedCredentials>,
    _guard: &ProfilePermissionGuard,
) -> Vec<(String, Obtained)> {
    sources
        .iter()
        .map(|source| {
            (
                source.clone(),
                Err(AssetError {
                    code: "network_unavailable".into(),
                    message: "this build has no web support; only data images can be localized"
                        .into(),
                }),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests;
