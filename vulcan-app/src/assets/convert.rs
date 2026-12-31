//! `vulcan assets convert`: re-encode image attachments as PNG, JPEG, or
//! WebP on request, never as part of localization, which keeps downloaded
//! bytes as they are.
//!
//! Order of effects, as for localization and deduplication: each converted
//! file is written through a staged, synced file and read back against its
//! hash; then the links and embeds of the original are pointed at it in one
//! journaled note batch per original that refuses notes edited since they
//! were read. Originals stay unless `trash_originals` asks to move them to
//! `.trash/`, which happens only once no link to them is left. Every loss a
//! conversion causes is reported as a diagnostic, in a dry run too.

use super::maintenance::{html_referenced_files, indexed_assets, move_to_trash};
use super::{content_hash, existing_files, write_verified, AssetDiagnostic, AssetError};
use crate::note_writes::{apply_planned_note_write, PlannedNoteWrite};
use crate::AppError;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat};
use serde::Serialize;
use std::collections::BTreeSet;
use std::io::Cursor;
use std::path::Path;
use vulcan_core::assets::AssetPathPlanner;
use vulcan_core::permissions::{PermissionFilter, PermissionGuard, ProfilePermissionGuard};
use vulcan_core::VaultPaths;

/// The JPEG quality used unless a run sets one.
pub const DEFAULT_JPEG_QUALITY: u8 = 85;

/// A format conversion writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConvertFormat {
    Png,
    Jpeg,
    Webp,
}

impl ConvertFormat {
    /// The format a name (`png`, `jpeg` or `jpg`, `webp`) means.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpeg" | "jpg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    fn image_format(self) -> ImageFormat {
        match self {
            Self::Png => ImageFormat::Png,
            Self::Jpeg => ImageFormat::Jpeg,
            Self::Webp => ImageFormat::WebP,
        }
    }
}

/// The formats a conversion can read, by name.
const SOURCE_FORMATS: [(&str, ImageFormat); 5] = [
    ("bmp", ImageFormat::Bmp),
    ("gif", ImageFormat::Gif),
    ("jpeg", ImageFormat::Jpeg),
    ("png", ImageFormat::Png),
    ("webp", ImageFormat::WebP),
];

fn format_name(format: ImageFormat) -> &'static str {
    SOURCE_FORMATS
        .iter()
        .find(|(_, candidate)| *candidate == format)
        .map_or("other", |(name, _)| name)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetConvertRequest {
    /// Vault files or folders; every image attachment when empty.
    pub paths: Vec<String>,
    pub to: ConvertFormat,
    /// Only sources in these formats (`png`, `jpeg`, `gif`, `webp`, `bmp`);
    /// every readable format when empty.
    pub from: Vec<String>,
    /// JPEG quality, 1 to 100.
    pub quality: Option<u8>,
    /// Move each original to `.trash/` once no link to it is left.
    pub trash_originals: bool,
    pub dry_run: bool,
    pub permission_profile: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConvertStatus {
    /// Dry run: would be written at `target`.
    Planned,
    /// Written at `target` and verified.
    Converted,
    /// The converted bytes were already at `target`.
    Reused,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConvertedAsset {
    pub source: String,
    pub source_format: &'static str,
    pub source_bytes: u64,
    pub status: ConvertStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_bytes: Option<u64>,
    /// What the conversion loses: `alpha_dropped`, `lossy_reencode`,
    /// `animation_lost`, `metadata_stripped`, `bit_depth_reduced`, and
    /// `larger_output` when the result is bigger.
    pub diagnostics: Vec<AssetDiagnostic>,
    /// The notes whose links and embeds were (or would be) pointed at the
    /// converted file.
    pub notes: Vec<String>,
    /// Where the original went below `.trash/`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trashed: Option<String>,
    /// Why the original stayed although `trash_originals` was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<AssetError>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AssetConvertSummary {
    pub assets: usize,
    pub converted: usize,
    pub reused: usize,
    pub failed: usize,
    pub notes_updated: usize,
    pub trashed: usize,
    /// Assets with at least one loss diagnostic.
    pub lossy: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssetConvertReport {
    pub dry_run: bool,
    pub to: ConvertFormat,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
    pub summary: AssetConvertSummary,
    pub assets: Vec<ConvertedAsset>,
    /// Notes rewritten (or, in a dry run, that would be).
    pub updated: Vec<String>,
    /// Converted files written.
    pub written: Vec<String>,
    /// Originals moved to `.trash/`, as `(path, trash path)`.
    pub trashed: Vec<super::maintenance::TrashedAsset>,
}

/// Convert the selected image attachments.
///
/// # Errors
///
/// An invalid request, an unreadable cache, a permission denial on a note,
/// or a refused note write. A source that cannot be converted is reported
/// per asset.
#[allow(clippy::too_many_lines)]
pub fn convert_assets(
    paths: &VaultPaths,
    request: &AssetConvertRequest,
    filter: Option<&PermissionFilter>,
) -> Result<AssetConvertReport, AppError> {
    let quality = match (request.to, request.quality) {
        (ConvertFormat::Jpeg, quality) => Some(quality.unwrap_or(DEFAULT_JPEG_QUALITY)),
        (_, None) => None,
        (_, Some(_)) => {
            return Err(AppError::operation_with_code(
                "invalid_request",
                "a quality applies to JPEG output only; PNG and WebP output is lossless",
            ))
        }
    };
    if quality.is_some_and(|quality| !(1..=100).contains(&quality)) {
        return Err(AppError::operation_with_code(
            "invalid_request",
            "the JPEG quality must be between 1 and 100",
        ));
    }
    let mut from = BTreeSet::new();
    for name in &request.from {
        let name = name.trim().to_ascii_lowercase();
        let name = if name == "jpg" {
            "jpeg".to_string()
        } else {
            name
        };
        let Some((_, format)) = SOURCE_FORMATS.iter().find(|(known, _)| *known == name) else {
            return Err(AppError::operation_with_code(
                "invalid_request",
                format!(
                    "cannot convert from `{name}`; readable formats: bmp, gif, jpeg, png, webp"
                ),
            ));
        };
        from.insert(format_name(*format));
    }
    let selection =
        vulcan_core::resolve_permission_profile(paths, request.permission_profile.as_deref())
            .map_err(AppError::operation)?;
    let guard = ProfilePermissionGuard::new(paths, selection);

    let selected = indexed_assets(paths, filter)?
        .into_iter()
        .map(|asset| asset.path)
        .filter(|path| {
            request.paths.is_empty()
                || request.paths.iter().any(|wanted| {
                    let wanted = wanted.trim_matches('/');
                    path == wanted
                        || path
                            .strip_prefix(wanted)
                            .is_some_and(|rest| rest.starts_with('/'))
                })
        })
        .collect::<Vec<_>>();
    let html = html_referenced_files(paths)?;

    let mut planner = AssetPathPlanner::new(
        selected
            .iter()
            .filter_map(|path| path.rsplit_once('/').map(|(folder, _)| folder.to_string()))
            .chain(std::iter::once(String::new()))
            .collect::<BTreeSet<_>>()
            .iter()
            .flat_map(|folder| existing_files(paths, folder))
            .collect::<Vec<_>>(),
    );
    let mut report = AssetConvertReport {
        dry_run: request.dry_run,
        to: request.to,
        quality,
        summary: AssetConvertSummary::default(),
        assets: Vec::new(),
        updated: Vec::new(),
        written: Vec::new(),
        trashed: Vec::new(),
    };
    let mut updated = BTreeSet::new();
    let mut claimed = BTreeSet::new();

    for source in selected {
        let Ok(bytes) = vulcan_core::paths::secure_read(paths.vault_root(), Path::new(&source))
        else {
            continue;
        };
        let Ok(format) = image::guess_format(&bytes) else {
            continue;
        };
        let source_format = format_name(format);
        if source_format == "other"
            || format == request.to.image_format()
            || (!from.is_empty() && !from.contains(source_format))
        {
            continue;
        }
        let mut asset = ConvertedAsset {
            source: source.clone(),
            source_format,
            source_bytes: bytes.len() as u64,
            status: ConvertStatus::Failed,
            target: None,
            target_bytes: None,
            diagnostics: Vec::new(),
            notes: referencing_notes(paths, &source)?,
            trashed: None,
            kept: None,
            error: None,
        };
        let converted = match convert_bytes(&bytes, format, request.to, quality) {
            Ok(converted) => converted,
            Err(message) => {
                asset.error = Some(AssetError {
                    code: "conversion_failed".into(),
                    message: format!("`{source}`: {message}"),
                });
                report.assets.push(asset);
                continue;
            }
        };
        asset.diagnostics = converted.diagnostics;
        if converted.bytes.len() > bytes.len() {
            asset.diagnostics.push(AssetDiagnostic {
                code: "larger_output".into(),
                message: format!(
                    "the {} is {} bytes, the original {}",
                    request.to.extension(),
                    converted.bytes.len(),
                    bytes.len()
                ),
            });
        }
        let hash = content_hash(&converted.bytes);
        let (folder, name) = source.rsplit_once('/').unwrap_or(("", source.as_str()));
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let chosen = planner.plan(folder, stem, request.to.extension(), &hash, |path| {
            vulcan_core::paths::secure_read(paths.vault_root(), Path::new(path))
                .ok()
                .map(|bytes| content_hash(&bytes))
        });
        asset.target_bytes = Some(converted.bytes.len() as u64);
        if let Err(error) = guard.check_write_path(&chosen.path) {
            asset.error = Some(AssetError {
                code: "permission_denied".into(),
                message: error.to_string(),
            });
            report.assets.push(asset);
            continue;
        }
        for note in &asset.notes {
            guard.check_write_path(note).map_err(AppError::operation)?;
        }
        asset.target = Some(chosen.path.clone());

        if request.dry_run {
            asset.status = if chosen.reuse {
                ConvertStatus::Reused
            } else {
                ConvertStatus::Planned
            };
            updated.extend(asset.notes.iter().cloned());
            if request.trash_originals {
                if html.contains(&source) {
                    asset.kept = Some(html_kept_reason());
                } else {
                    match move_to_trash(paths, &source, true, &mut claimed) {
                        Ok(trashed) => {
                            asset.trashed = Some(trashed.trash_path.clone());
                            report.trashed.push(trashed);
                        }
                        Err(reason) => asset.kept = Some(reason),
                    }
                }
            }
            report.assets.push(asset);
            continue;
        }

        let written = {
            let _lock =
                vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
            write_verified(paths, &chosen.path, &converted.bytes, &hash)
        };
        match written {
            Ok(true) => {
                asset.status = ConvertStatus::Converted;
                report.written.push(chosen.path.clone());
            }
            Ok(false) => asset.status = ConvertStatus::Reused,
            Err(error) => {
                asset.error = Some(error);
                asset.target = None;
                report.assets.push(asset);
                continue;
            }
        }
        // The converted file must be indexed before links can point at it.
        vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
        let changes = vulcan_core::move_rewrite::plan_link_retarget_keeping_source(
            paths,
            &source,
            &chosen.path,
        )
        .map_err(AppError::operation)?;
        for change in &changes {
            guard
                .check_write_path(&change.path)
                .map_err(AppError::operation)?;
        }
        if !changes.is_empty() {
            apply_planned_note_write(
                paths,
                &PlannedNoteWrite::new(&changes, request.permission_profile.as_deref())
                    .rewrite_journal(),
            )
            .map_err(|error| {
                AppError::operation_with_code(
                    "notes_not_rewritten",
                    format!(
                        "{error}; the converted files already written stay in place: {}",
                        report.written.join(", ")
                    ),
                )
            })?;
        }
        asset.notes = changes.iter().map(|change| change.path.clone()).collect();
        updated.extend(asset.notes.iter().cloned());
        if request.trash_originals {
            // Read from the index the note write refreshed: a link the
            // rewrite missed still resolves to the original.
            let left = referencing_notes(paths, &source)?;
            if html.contains(&source) {
                asset.kept = Some(html_kept_reason());
            } else if !left.is_empty() {
                asset.kept = Some("some links to it could not be rewritten".to_string());
            } else if let Err(error) = guard.check_write_path(&source) {
                asset.kept = Some(error.to_string());
            } else {
                match move_to_trash(paths, &source, false, &mut claimed) {
                    Ok(trashed) => {
                        asset.trashed = Some(trashed.trash_path.clone());
                        report.trashed.push(trashed);
                    }
                    Err(reason) => asset.kept = Some(reason),
                }
            }
        }
        report.assets.push(asset);
    }
    if !request.dry_run && !report.trashed.is_empty() {
        vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
    }

    report.updated = updated.into_iter().collect();
    let assets = &report.assets;
    report.summary = AssetConvertSummary {
        assets: assets.len(),
        converted: assets
            .iter()
            .filter(|asset| {
                matches!(
                    asset.status,
                    ConvertStatus::Converted | ConvertStatus::Planned
                )
            })
            .count(),
        reused: assets
            .iter()
            .filter(|asset| asset.status == ConvertStatus::Reused)
            .count(),
        failed: assets
            .iter()
            .filter(|asset| asset.status == ConvertStatus::Failed)
            .count(),
        notes_updated: report.updated.len(),
        trashed: report.trashed.len(),
        lossy: assets
            .iter()
            .filter(|asset| {
                asset
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.code != "larger_output")
            })
            .count(),
    };
    Ok(report)
}

fn html_kept_reason() -> String {
    "an HTML <img> references it; link rewrites do not cover HTML, so it stays".to_string()
}

/// The notes with a resolved link or embed to `path`.
fn referencing_notes(paths: &VaultPaths, path: &str) -> Result<Vec<String>, AppError> {
    let connection = vulcan_core::open_cache_connection(paths).map_err(AppError::operation)?;
    let mut statement = connection
        .prepare(
            "SELECT DISTINCT source.path FROM links
             JOIN documents source ON source.id = links.source_document_id
             JOIN documents target ON target.id = links.resolved_target_id
             WHERE target.path = ?1 AND source.path <> ?1
             ORDER BY source.path",
        )
        .map_err(AppError::operation)?;
    let rows = statement
        .query_map([path], |row| row.get::<_, String>(0))
        .map_err(AppError::operation)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(AppError::operation)
}

struct Converted {
    bytes: Vec<u8>,
    diagnostics: Vec<AssetDiagnostic>,
}

fn diagnostic(code: &str, message: impl Into<String>) -> AssetDiagnostic {
    AssetDiagnostic {
        code: code.to_string(),
        message: message.into(),
    }
}

/// Whether the source holds more than one frame.
fn is_animated(bytes: &[u8], format: ImageFormat) -> bool {
    use image::AnimationDecoder;
    match format {
        ImageFormat::Gif => image::codecs::gif::GifDecoder::new(Cursor::new(bytes))
            .is_ok_and(|decoder| decoder.into_frames().take(2).count() > 1),
        ImageFormat::Png => image::codecs::png::PngDecoder::new(Cursor::new(bytes))
            .and_then(|decoder| decoder.is_apng())
            .unwrap_or(false),
        ImageFormat::WebP => image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
            .is_ok_and(|decoder| decoder.has_animation()),
        _ => false,
    }
}

/// Decode `bytes` and encode them as `to`, carrying the ICC profile and
/// EXIF data over and reporting what is lost.
fn convert_bytes(
    bytes: &[u8],
    format: ImageFormat,
    to: ConvertFormat,
    quality: Option<u8>,
) -> Result<Converted, String> {
    let mut diagnostics = Vec::new();
    let reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut decoder = reader.into_decoder().map_err(|error| error.to_string())?;
    let icc = decoder.icc_profile().ok().flatten();
    let exif = decoder.exif_metadata().ok().flatten();
    let image = DynamicImage::from_decoder(decoder).map_err(|error| error.to_string())?;
    if is_animated(bytes, format) {
        diagnostics.push(diagnostic(
            "animation_lost",
            "the animation is reduced to its first frame",
        ));
    }
    let sixteen_bit = matches!(
        image.color(),
        image::ColorType::L16
            | image::ColorType::La16
            | image::ColorType::Rgb16
            | image::ColorType::Rgba16
            | image::ColorType::Rgb32F
            | image::ColorType::Rgba32F
    );
    let translucent =
        image.color().has_alpha() && image.to_rgba8().pixels().any(|pixel| pixel[3] < 255);

    let mut out = Vec::new();
    let (width, height) = (image.width(), image.height());
    let mut kept_metadata = true;
    match to {
        ConvertFormat::Png => {
            let mut encoder = image::codecs::png::PngEncoder::new(&mut out);
            kept_metadata &= carry_metadata(&mut encoder, icc.clone(), exif.clone());
            encoder
                .write_image(image.as_bytes(), width, height, image.color().into())
                .map_err(|error| error.to_string())?;
        }
        ConvertFormat::Jpeg => {
            let quality = quality.unwrap_or(DEFAULT_JPEG_QUALITY);
            if translucent {
                diagnostics.push(diagnostic(
                    "alpha_dropped",
                    "JPEG has no transparency; transparent areas are flattened onto white",
                ));
            }
            diagnostics.push(diagnostic(
                "lossy_reencode",
                format!("JPEG at quality {quality} loses detail the original had"),
            ));
            if sixteen_bit {
                diagnostics.push(diagnostic(
                    "bit_depth_reduced",
                    "16-bit or floating-point samples are reduced to 8 bits",
                ));
            }
            let rgb = flatten_onto_white(&image);
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
            kept_metadata &= carry_metadata(&mut encoder, icc.clone(), exif.clone());
            encoder
                .write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
                .map_err(|error| error.to_string())?;
        }
        ConvertFormat::Webp => {
            if sixteen_bit {
                diagnostics.push(diagnostic(
                    "bit_depth_reduced",
                    "16-bit or floating-point samples are reduced to 8 bits",
                ));
            }
            let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut out);
            kept_metadata &= carry_metadata(&mut encoder, icc.clone(), exif.clone());
            if image.color().has_alpha() {
                let rgba = image.to_rgba8();
                encoder.write_image(
                    rgba.as_raw(),
                    width,
                    height,
                    image::ExtendedColorType::Rgba8,
                )
            } else {
                let rgb = image.to_rgb8();
                encoder.write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
            }
            .map_err(|error| error.to_string())?;
        }
    }
    if !kept_metadata {
        diagnostics.push(diagnostic(
            "metadata_stripped",
            "the ICC profile or EXIF data could not be carried over",
        ));
    }
    if xmp_or_comments(bytes, format) {
        diagnostics.push(diagnostic(
            "metadata_stripped",
            "XMP, text chunks, and comments are not carried over",
        ));
    }
    Ok(Converted {
        bytes: out,
        diagnostics,
    })
}

/// Give the encoder the source's ICC profile and EXIF data; `false` when
/// it refused either.
fn carry_metadata(
    encoder: &mut impl ImageEncoder,
    icc: Option<Vec<u8>>,
    exif: Option<Vec<u8>>,
) -> bool {
    let icc_ok = icc.is_none_or(|icc| encoder.set_icc_profile(icc).is_ok());
    let exif_ok = exif.is_none_or(|exif| encoder.set_exif_metadata(exif).is_ok());
    icc_ok && exif_ok
}

fn flatten_onto_white(image: &DynamicImage) -> image::RgbImage {
    let rgba = image.to_rgba8();
    image::RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let pixel = rgba.get_pixel(x, y);
        let alpha = u16::from(pixel[3]);
        let blend = |channel: u8| {
            u8::try_from((u16::from(channel) * alpha + 255 * (255 - alpha)) / 255).unwrap_or(255)
        };
        image::Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])])
    })
}

/// Whether the source carries metadata the encoders cannot write: XMP
/// packets, PNG text chunks, JPEG comments.
fn xmp_or_comments(bytes: &[u8], format: ImageFormat) -> bool {
    let contains = |needle: &[u8]| bytes.windows(needle.len()).any(|window| window == needle);
    if contains(b"http://ns.adobe.com/xap/1.0/") || contains(b"XML:com.adobe.xmp") {
        return true;
    }
    match format {
        ImageFormat::Png => png_chunk_types(bytes)
            .iter()
            .any(|kind| matches!(kind, b"tEXt" | b"iTXt" | b"zTXt")),
        // Entropy-coded data stuffs every 0xFF, so 0xFFFE is a COM marker.
        ImageFormat::Jpeg => contains(&[0xff, 0xfe]),
        _ => false,
    }
}

/// The chunk types of a PNG file, in order.
fn png_chunk_types(bytes: &[u8]) -> Vec<[u8; 4]> {
    let mut kinds = Vec::new();
    let mut offset = 8;
    while offset + 8 <= bytes.len() {
        let length = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let kind = [
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ];
        kinds.push(kind);
        if &kind == b"IEND" {
            break;
        }
        offset = offset.saturating_add(12).saturating_add(length);
    }
    kinds
}

#[cfg(test)]
mod tests;
