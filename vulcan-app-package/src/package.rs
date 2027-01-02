//! The single complete validation boundary (SPEC §3.4). Only
//! [`validate_app_package`] constructs a [`ValidatedAppPackage`]; runtimes,
//! installers, and asset servers receive that type, never a raw archive.

use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::sync::Arc;

use super::error::{AppPackageError, AppPackageErrorCode};
use super::identity::{AppContentId, PackageBlobId, PayloadDigest};
use super::limits::{PackageLimits, MAX_SIGNATURE_RECORD_BYTES};
use super::manifest::{
    validate_manifest_bytes, AppPackageManifest, PayloadDelivery, ValidatedManifest,
    SCHEMA_MEDIA_TYPE,
};
use super::packaged_schema::PackagedSchemas;
use super::path::{is_signature_path, MANIFEST_PATH};
use super::signature::{signature_key_id, verify_signature_records, SignatureEvidence};
use super::zip_profile::{scan_archive, stream_entry, DecompressionBudget, ZipEntry, ZipMethod};

/// A package that passed every v1 check, in the fixed order. It cannot be
/// constructed any other way. It owns a private immutable copy of the exact
/// validated bytes, so `PackageBlobId`, the checks, and later reads always
/// describe the same bytes. Reads stay bounded and re-verify digests.
#[derive(Debug)]
pub struct ValidatedAppPackage {
    bytes: Arc<[u8]>,
    manifest: ValidatedManifest,
    blob_id: PackageBlobId,
    payloads: BTreeMap<String, ZipEntry>,
    signatures: Vec<SignatureEvidence>,
    limits: PackageLimits,
}

impl ValidatedAppPackage {
    #[must_use]
    pub fn manifest(&self) -> &AppPackageManifest {
        self.manifest.manifest()
    }

    /// The exact canonical manifest bytes.
    #[must_use]
    pub fn manifest_bytes(&self) -> &[u8] {
        self.manifest.bytes()
    }

    #[must_use]
    pub fn content_id(&self) -> AppContentId {
        self.manifest.content_id()
    }

    #[must_use]
    pub fn blob_id(&self) -> PackageBlobId {
        self.blob_id
    }

    /// Cryptographically valid signature records. Trust is device policy.
    #[must_use]
    pub fn signatures(&self) -> &[SignatureEvidence] {
        &self.signatures
    }

    /// Read one inventoried payload, bounded by its manifest size and
    /// re-verified against its manifest digest.
    ///
    /// # Errors
    ///
    /// [`AppPackageErrorCode::InventoryMismatch`] for a path outside the
    /// inventory, or a streaming/integrity error (which validation rules out).
    pub fn read_payload(&self, path: &str) -> Result<Vec<u8>, AppPackageError> {
        let Some(entry) = self.payloads.get(path) else {
            return Err(AppPackageError::new(
                AppPackageErrorCode::InventoryMismatch,
                "path is not an inventoried payload",
            )
            .at(path.to_owned()));
        };
        let expected = &self.manifest.manifest().files[path];
        let mut budget = DecompressionBudget::new(&self.limits);
        let (bytes, digest) = read_entry(
            &mut Cursor::new(&*self.bytes),
            entry,
            expected.size,
            &mut budget,
            true,
        )?;
        if digest != expected.digest {
            return Err(AppPackageError::new(
                AppPackageErrorCode::PayloadIntegrity,
                "payload digest changed since validation",
            )
            .at(path.to_owned()));
        }
        Ok(bytes)
    }
}

/// Validate package bytes held in memory. The bytes are copied into the
/// package's private immutable buffer.
///
/// # Errors
///
/// See [`validate_app_package`].
pub fn validate_app_package_bytes(
    bytes: &[u8],
    limits: &PackageLimits,
) -> Result<ValidatedAppPackage, AppPackageError> {
    limits.check()?;
    check_blob_length(bytes.len() as u64, limits)?;
    validate_owned(Arc::from(bytes), limits)
}

/// Validate a package read once, in one bounded sequential pass, into a
/// private immutable buffer. Validation then runs in the fixed order:
/// transport limit, central directory, ZIP profile, names/types/ranges,
/// bounded manifest read, strict parse and canonical comparison, schema and
/// semantic validation, archive/manifest bijection, streamed payload
/// size/digest verification (then packaged schema compilation), identities,
/// and detached signatures. Nothing is extracted or written.
///
/// # Errors
///
/// The first violation, with a stable [`AppPackageErrorCode`].
pub fn validate_app_package<R: Read>(
    source: R,
    limits: &PackageLimits,
) -> Result<ValidatedAppPackage, AppPackageError> {
    limits.check()?;
    let mut bytes = Vec::new();
    source
        .take(limits.blob_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| AppPackageError::new(AppPackageErrorCode::Io, error.to_string()))?;
    check_blob_length(bytes.len() as u64, limits)?;
    validate_owned(Arc::from(bytes), limits)
}

fn check_blob_length(length: u64, limits: &PackageLimits) -> Result<(), AppPackageError> {
    if length > limits.blob_bytes {
        return Err(AppPackageError::new(
            AppPackageErrorCode::LimitExceeded,
            format!("package exceeds the {}-byte limit", limits.blob_bytes),
        )
        .at("package"));
    }
    Ok(())
}

#[allow(clippy::too_many_lines)] // The single boundary, step by step in spec order.
fn validate_owned(
    bytes: Arc<[u8]>,
    limits: &PackageLimits,
) -> Result<ValidatedAppPackage, AppPackageError> {
    let mut source = Cursor::new(&*bytes);
    let entries = scan_archive(&mut source, limits)?;
    let mut budget = DecompressionBudget::new(limits);

    let manifest_entry = &entries[0];
    if manifest_entry.declared_size > limits.manifest_bytes {
        return Err(AppPackageError::new(
            AppPackageErrorCode::LimitExceeded,
            format!(
                "manifest declares {} bytes; the limit is {}",
                manifest_entry.declared_size, limits.manifest_bytes
            ),
        )
        .at(MANIFEST_PATH));
    }
    let (manifest_bytes, _) = read_entry(
        &mut source,
        manifest_entry,
        limits.manifest_bytes,
        &mut budget,
        true,
    )?;
    let manifest = validate_manifest_bytes(&manifest_bytes)?;
    let files = &manifest.manifest().files;

    // Bijection between archive entries and the manifest inventory.
    let mut payloads = BTreeMap::new();
    let mut signature_entries = Vec::new();
    for entry in &entries[1..] {
        if is_signature_path(&entry.name) {
            if signature_key_id(&entry.name).is_none() {
                return Err(inventory(
                    &entry.name,
                    "signature entries must be META-INF/signatures/<key-id>.json",
                ));
            }
            signature_entries.push(entry);
        } else if let Some(file) = files.get(&entry.name) {
            if file.delivery == PayloadDelivery::ByteRange && entry.method != ZipMethod::Stored {
                return Err(AppPackageError::new(
                    AppPackageErrorCode::ZipProfile,
                    "byte-range-delivered entries must be Stored",
                )
                .at(entry.name.clone()));
            }
            if file.size != entry.declared_size {
                return Err(AppPackageError::new(
                    AppPackageErrorCode::PayloadIntegrity,
                    format!(
                        "archive declares {} bytes; the manifest lists {}",
                        entry.declared_size, file.size
                    ),
                )
                .at(entry.name.clone()));
            }
            payloads.insert(entry.name.clone(), entry.clone());
        } else {
            return Err(inventory(
                &entry.name,
                "archive entry is not listed in the manifest files",
            ));
        }
    }
    if let Some(missing) = files.keys().find(|path| !payloads.contains_key(*path)) {
        return Err(inventory(
            missing,
            "manifest file is missing from the archive",
        ));
    }
    if signature_entries.len() > limits.signature_records as usize {
        return Err(AppPackageError::new(
            AppPackageErrorCode::LimitExceeded,
            format!(
                "package has more than {} signature records",
                limits.signature_records
            ),
        ));
    }

    // Packaged JSON Schemas are kept in memory for compilation, so they have
    // their own small per-file and total ceilings, checked before streaming.
    let mut schema_total = 0_u64;
    for (path, file) in files {
        if file.media_essence() != SCHEMA_MEDIA_TYPE {
            continue;
        }
        schema_total += file.size;
        if file.size > limits.schema_bytes || schema_total > limits.total_schema_bytes {
            return Err(AppPackageError::new(
                AppPackageErrorCode::LimitExceeded,
                format!(
                    "packaged JSON Schemas are limited to {} bytes each and {} in total",
                    limits.schema_bytes, limits.total_schema_bytes
                ),
            )
            .at(path.clone()));
        }
    }

    // Streamed payload verification, in archive order.
    let mut schema_payloads = BTreeMap::new();
    for entry in &entries[1..] {
        let Some(file) = files.get(&entry.name) else {
            continue;
        };
        let keep = file.media_essence() == SCHEMA_MEDIA_TYPE;
        let (bytes, digest) = read_entry(&mut source, entry, file.size, &mut budget, keep)?;
        if digest != file.digest {
            return Err(AppPackageError::new(
                AppPackageErrorCode::PayloadIntegrity,
                "payload digest does not match the manifest",
            )
            .at(entry.name.clone()));
        }
        if keep {
            schema_payloads.insert(entry.name.clone(), bytes);
        }
    }
    PackagedSchemas::new(schema_payloads, limits).check_manifest(manifest.manifest())?;

    // Identities: over the same immutable bytes every check read.
    let blob_id = PackageBlobId::compute(&bytes);

    // Detached signatures.
    let mut records = Vec::with_capacity(signature_entries.len());
    for entry in signature_entries {
        if entry.declared_size > MAX_SIGNATURE_RECORD_BYTES {
            return Err(AppPackageError::new(
                AppPackageErrorCode::LimitExceeded,
                "signature record exceeds 16 KiB",
            )
            .at(entry.name.clone()));
        }
        let (bytes, _) = read_entry(
            &mut source,
            entry,
            MAX_SIGNATURE_RECORD_BYTES,
            &mut budget,
            true,
        )?;
        records.push((entry.name.clone(), bytes));
    }
    let signatures = verify_signature_records(
        &records,
        manifest.content_id(),
        manifest.manifest().signature_policy.as_ref(),
    )?;

    Ok(ValidatedAppPackage {
        bytes,
        manifest,
        blob_id,
        payloads,
        signatures,
        limits: *limits,
    })
}

fn inventory(path: &str, message: &str) -> AppPackageError {
    AppPackageError::new(AppPackageErrorCode::InventoryMismatch, message.to_owned())
        .at(path.to_owned())
}

/// Stream one entry, returning its bytes (when `keep`) and payload digest.
fn read_entry<R: Read + std::io::Seek>(
    source: &mut R,
    entry: &ZipEntry,
    max_bytes: u64,
    budget: &mut DecompressionBudget,
    keep: bool,
) -> Result<(Vec<u8>, PayloadDigest), AppPackageError> {
    let mut hasher = PayloadDigest::hasher();
    let mut bytes = Vec::new();
    if keep {
        // Bounded: declared sizes were checked against the limits by the scan.
        bytes.reserve(usize::try_from(entry.declared_size.min(max_bytes)).unwrap_or(0));
    }
    stream_entry(source, entry, max_bytes, budget, &mut |chunk| {
        hasher.update(chunk);
        if keep {
            bytes.extend_from_slice(chunk);
        }
        Ok(())
    })?;
    Ok((bytes, PayloadDigest::from_hasher(&hasher)))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod fixtures;
