//! The strict v1 ZIP profile (SPEC §3.3): structural scan of the end of
//! central directory, central directory, and local headers, and bounded
//! streaming decompression. Nothing here extracts or writes entries.
//!
//! The scan is hand-written rather than delegated to a general ZIP reader:
//! general readers accept prepended data, comments, data descriptors, and
//! other constructs the profile must reject, and after the scan only raw
//! Stored/Deflate decoding remains, which `flate2` provides.

use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom};

use super::error::{AppPackageError, AppPackageErrorCode};
use super::limits::{PackageLimits, MAX_DECOMPRESSION_RATIO};
use super::path::{
    case_fold_key, find_file_directory_collision, validate_package_path, MANIFEST_PATH,
};

const EOCD_SIGNATURE: u32 = 0x0605_4b50;
const CENTRAL_SIGNATURE: u32 = 0x0201_4b50;
const LOCAL_SIGNATURE: u32 = 0x0403_4b50;
const EOCD_LEN: usize = 22;
const CENTRAL_LEN: usize = 46;
const LOCAL_LEN: usize = 30;
/// The only general-purpose flag a v1 entry may set (UTF-8 names).
const UTF8_FLAG: u16 = 0x0800;
/// Highest "version needed to extract" (2.0: Deflate). ZIP64 needs 4.5.
const MAX_VERSION_NEEDED: u16 = 20;
const HOST_DOS: u8 = 0;
const HOST_UNIX: u8 = 3;
const UNIX_TYPE_MASK: u32 = 0o170_000;
const UNIX_REGULAR: u32 = 0o100_000;
/// setuid, setgid, sticky, and world-writable permission bits.
const UNIX_SPECIAL_BITS: u32 = 0o7_002;
/// DOS directory and volume-label attribute bits.
const DOS_NON_REGULAR: u32 = 0x18;
const CHUNK: usize = 64 * 1024;

/// ZIP compression methods the v1 profile accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZipMethod {
    Stored,
    Deflate,
}

/// One entry of a structurally valid strict-profile archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub method: ZipMethod,
    pub crc32: u32,
    pub compressed_size: u64,
    /// Size the headers declare; never trusted without counting actual bytes.
    pub declared_size: u64,
    /// Offset of the entry's compressed data.
    pub data_offset: u64,
}

fn structure(message: impl Into<String>) -> AppPackageError {
    AppPackageError::new(AppPackageErrorCode::ZipStructure, message)
}

fn profile(name: &str, message: impl Into<String>) -> AppPackageError {
    AppPackageError::new(AppPackageErrorCode::ZipProfile, message).at(name.to_owned())
}

fn limit(location: &str, message: impl Into<String>) -> AppPackageError {
    AppPackageError::new(AppPackageErrorCode::LimitExceeded, message).at(location.to_owned())
}

fn io_error(error: &std::io::Error) -> AppPackageError {
    AppPackageError::new(AppPackageErrorCode::Io, error.to_string())
}

fn read_at<R: Read + Seek>(
    source: &mut R,
    offset: u64,
    length: usize,
) -> Result<Vec<u8>, AppPackageError> {
    source
        .seek(SeekFrom::Start(offset))
        .map_err(|error| io_error(&error))?;
    let mut buffer = vec![0; length];
    source.read_exact(&mut buffer).map_err(|error| {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            structure("archive is truncated")
        } else {
            io_error(&error)
        }
    })?;
    Ok(buffer)
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Header fields that must agree between the central and local header.
#[derive(Debug, PartialEq, Eq)]
struct SharedFields {
    version_needed: u16,
    flags: u16,
    method: u16,
    time: u16,
    date: u16,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
}

impl SharedFields {
    /// Parse from a header where `version_needed` starts at `at`.
    fn parse(bytes: &[u8], at: usize) -> Self {
        Self {
            version_needed: u16_at(bytes, at),
            flags: u16_at(bytes, at + 2),
            method: u16_at(bytes, at + 4),
            time: u16_at(bytes, at + 6),
            date: u16_at(bytes, at + 8),
            crc32: u32_at(bytes, at + 10),
            compressed_size: u32_at(bytes, at + 14),
            uncompressed_size: u32_at(bytes, at + 18),
        }
    }
}

/// Scan the archive structure in the fixed order: blob limit, end of
/// central directory, central directory, ZIP profile, names/types/ranges,
/// then local headers. Returns the entries in archive order.
///
/// # Errors
///
/// Returns the first structural, profile, path, or limit violation.
#[allow(clippy::too_many_lines)] // One pass in the fixed validation order.
pub fn scan_archive<R: Read + Seek>(
    source: &mut R,
    limits: &PackageLimits,
) -> Result<Vec<ZipEntry>, AppPackageError> {
    let length = source
        .seek(SeekFrom::End(0))
        .map_err(|error| io_error(&error))?;
    if length > limits.blob_bytes {
        return Err(limit(
            "package",
            format!(
                "package is {length} bytes; the limit is {}",
                limits.blob_bytes
            ),
        ));
    }
    if length < EOCD_LEN as u64 {
        return Err(structure(
            "archive is shorter than an end of central directory record",
        ));
    }

    // The EOCD must end exactly at EOF: no archive comment, no trailing bytes.
    let eocd_offset = length - EOCD_LEN as u64;
    let eocd = read_at(source, eocd_offset, EOCD_LEN)?;
    if u32_at(&eocd, 0) != EOCD_SIGNATURE {
        return Err(structure(
            "no end of central directory record at the end of the archive",
        ));
    }
    let disk = u16_at(&eocd, 4);
    let central_disk = u16_at(&eocd, 6);
    let disk_entries = u16_at(&eocd, 8);
    let total_entries = u16_at(&eocd, 10);
    let central_size = u32_at(&eocd, 12);
    let central_offset = u32_at(&eocd, 16);
    let comment_length = u16_at(&eocd, 20);
    if comment_length != 0 {
        return Err(profile("package", "archive comments are not allowed"));
    }
    if [disk_entries, total_entries].contains(&0xffff)
        || [central_size, central_offset].contains(&0xffff_ffff)
    {
        return Err(profile("package", "ZIP64 is not allowed in v1"));
    }
    if disk != 0 || central_disk != 0 || disk_entries != total_entries {
        return Err(profile("package", "multi-disk archives are not allowed"));
    }
    if total_entries == 0 {
        return Err(structure("archive has no entries"));
    }
    if u32::from(total_entries) > limits.entries {
        return Err(limit(
            "package",
            format!(
                "archive has {total_entries} entries; the limit is {}",
                limits.entries
            ),
        ));
    }
    // The central directory must end where the EOCD starts: this rejects a
    // ZIP64 locator, padding, or any other bytes between them.
    if u64::from(central_offset) + u64::from(central_size) != eocd_offset {
        return Err(structure(
            "central directory does not end at the end of central directory record",
        ));
    }

    let central = read_at(source, u64::from(central_offset), central_size as usize)?;
    let mut entries = Vec::with_capacity(usize::from(total_entries));
    let mut headers = Vec::with_capacity(usize::from(total_entries));
    let mut folded = BTreeSet::new();
    let mut cursor = 0_usize;
    let mut expected_offset = 0_u64;
    let mut total_compressed = 0_u64;
    let mut total_declared = 0_u64;
    for index in 0..usize::from(total_entries) {
        let header = central
            .get(cursor..cursor + CENTRAL_LEN)
            .ok_or_else(|| structure("central directory is shorter than its entry count"))?;
        if u32_at(header, 0) != CENTRAL_SIGNATURE {
            return Err(structure(format!(
                "central directory entry {index} has a bad signature"
            )));
        }
        let made_by = u16_at(header, 4);
        let shared = SharedFields::parse(header, 6);
        let name_length = usize::from(u16_at(header, 28));
        let extra_length = u16_at(header, 30);
        let comment_length = u16_at(header, 32);
        let start_disk = u16_at(header, 34);
        let external = u32_at(header, 38);
        let local_offset = u32_at(header, 42);
        let name_bytes = central
            .get(cursor + CENTRAL_LEN..cursor + CENTRAL_LEN + name_length)
            .ok_or_else(|| {
                structure(format!("central directory entry {index} name is truncated"))
            })?;
        validate_package_path(name_bytes)?;
        // The grammar is ASCII, so this cannot fail after validation.
        let name = String::from_utf8(name_bytes.to_vec()).expect("package paths are ASCII");

        check_entry_profile(
            &name,
            made_by,
            &shared,
            extra_length,
            comment_length,
            start_disk,
            external,
        )?;

        if index == 0 && name != MANIFEST_PATH {
            return Err(profile(&name, "manifest.json must be the first entry"));
        }
        if let Some(previous) = entries.last().map(|entry: &ZipEntry| entry.name.as_str()) {
            if index > 1 && previous >= name.as_str() || index == 1 && name == MANIFEST_PATH {
                return Err(AppPackageError::new(
                    AppPackageErrorCode::PathCollision,
                    "entries after manifest.json must have unique names in ASCII order",
                )
                .at(name));
            }
        }
        if !folded.insert(case_fold_key(&name)) {
            return Err(AppPackageError::new(
                AppPackageErrorCode::PathCollision,
                "entry name collides with another under ASCII case folding",
            )
            .at(name));
        }

        let compressed_size = u64::from(shared.compressed_size);
        let declared_size = u64::from(shared.uncompressed_size);
        if compressed_size > limits.entry_compressed_bytes {
            return Err(limit(&name, "entry exceeds the compressed size limit"));
        }
        if declared_size > limits.entry_uncompressed_bytes {
            return Err(limit(&name, "entry exceeds the uncompressed size limit"));
        }
        if declared_size > compressed_size.saturating_mul(MAX_DECOMPRESSION_RATIO) {
            return Err(limit(&name, "entry exceeds the 100:1 decompression ratio"));
        }
        total_compressed += compressed_size;
        total_declared += declared_size;
        if total_declared > limits.total_uncompressed_bytes {
            return Err(limit(
                &name,
                "archive exceeds the total uncompressed size limit",
            ));
        }

        // Entries are contiguous from offset 0: no prepended bytes, gaps, or overlaps.
        if u64::from(local_offset) != expected_offset {
            return Err(structure(format!(
                "entry starts at offset {local_offset}, expected {expected_offset} (gap, overlap, or prepended data)"
            ))
            .at(name));
        }
        let data_offset = expected_offset + (LOCAL_LEN + name_length) as u64;
        expected_offset = data_offset + compressed_size;

        entries.push(ZipEntry {
            name,
            method: if shared.method == 0 {
                ZipMethod::Stored
            } else {
                ZipMethod::Deflate
            },
            crc32: shared.crc32,
            compressed_size,
            declared_size,
            data_offset,
        });
        headers.push((u64::from(local_offset), shared, name_length));
        cursor += CENTRAL_LEN + name_length;
    }
    if let Some(name) =
        find_file_directory_collision(entries.iter().map(|entry| entry.name.as_str()))
    {
        return Err(AppPackageError::new(
            AppPackageErrorCode::PathCollision,
            "entry name is also a directory of another entry",
        )
        .at(name.to_owned()));
    }
    if cursor != central.len() {
        return Err(structure("central directory has bytes beyond its entries"));
    }
    if expected_offset != u64::from(central_offset) {
        return Err(structure(
            "entry data does not end where the central directory starts",
        ));
    }
    if total_declared > total_compressed.saturating_mul(MAX_DECOMPRESSION_RATIO) {
        return Err(limit(
            "package",
            "archive exceeds the total 100:1 decompression ratio",
        ));
    }

    for (entry, (offset, shared, name_length)) in entries.iter().zip(headers) {
        let local = read_at(source, offset, LOCAL_LEN + name_length)?;
        if u32_at(&local, 0) != LOCAL_SIGNATURE {
            return Err(structure("local header has a bad signature").at(entry.name.clone()));
        }
        let local_name_length = usize::from(u16_at(&local, 26));
        let local_extra_length = u16_at(&local, 28);
        if SharedFields::parse(&local, 4) != shared
            || local_name_length != name_length
            || local_extra_length != 0
            || &local[LOCAL_LEN..] != entry.name.as_bytes()
        {
            return Err(profile(
                &entry.name,
                "local header disagrees with the central directory",
            ));
        }
    }
    Ok(entries)
}

fn check_entry_profile(
    name: &str,
    made_by: u16,
    shared: &SharedFields,
    extra_length: u16,
    comment_length: u16,
    start_disk: u16,
    external: u32,
) -> Result<(), AppPackageError> {
    if shared.flags & 0x0001 != 0 || shared.flags & 0x0040 != 0 {
        return Err(profile(name, "encrypted entries are not allowed"));
    }
    if shared.flags & 0x0008 != 0 {
        return Err(profile(name, "data descriptors are not allowed"));
    }
    if shared.flags & !UTF8_FLAG != 0 {
        return Err(profile(
            name,
            format!(
                "general-purpose flags 0x{:04x} are not allowed",
                shared.flags
            ),
        ));
    }
    match shared.method {
        0 if shared.compressed_size != shared.uncompressed_size => {
            return Err(profile(name, "Stored entry sizes disagree"));
        }
        0 | 8 => {}
        method => {
            return Err(profile(
                name,
                format!("compression method {method} is not allowed"),
            ))
        }
    }
    if shared.version_needed > MAX_VERSION_NEEDED {
        return Err(profile(
            name,
            format!("version needed {} is above 2.0", shared.version_needed),
        ));
    }
    if shared.compressed_size == 0xffff_ffff || shared.uncompressed_size == 0xffff_ffff {
        return Err(profile(name, "ZIP64 is not allowed in v1"));
    }
    if extra_length != 0 {
        return Err(profile(name, "extra fields are not allowed"));
    }
    if comment_length != 0 {
        return Err(profile(name, "entry comments are not allowed"));
    }
    if start_disk != 0 {
        return Err(profile(name, "multi-disk archives are not allowed"));
    }
    if (made_by >> 8) as u8 == HOST_UNIX && external >> 16 & UNIX_SPECIAL_BITS != 0 {
        return Err(profile(
            name,
            "setuid, setgid, sticky, or world-writable modes are not allowed",
        ));
    }
    let regular = match (made_by >> 8) as u8 {
        HOST_UNIX => {
            external >> 16 & UNIX_TYPE_MASK == UNIX_REGULAR && external & DOS_NON_REGULAR == 0
        }
        HOST_DOS => external & !0xff == 0 && external & DOS_NON_REGULAR == 0,
        _ => false,
    };
    if !regular {
        return Err(profile(
            name,
            "only regular files are allowed (no directories, links, or special files)",
        ));
    }
    Ok(())
}

/// Per-archive decompression budget shared across entries.
#[derive(Debug)]
pub struct DecompressionBudget {
    remaining: u64,
    compressed: u64,
    produced: u64,
}

impl DecompressionBudget {
    #[must_use]
    pub fn new(limits: &PackageLimits) -> Self {
        Self {
            remaining: limits.total_uncompressed_bytes,
            compressed: 0,
            produced: 0,
        }
    }
}

/// Stream one entry's uncompressed bytes into `sink`, counting actual
/// produced bytes against `max_bytes`, the 100:1 ratio, and the shared
/// budget, and verifying the Deflate stream ends exactly at the entry's
/// compressed size, the produced size equals the declared size, and the
/// CRC-32 matches.
///
/// # Errors
///
/// Returns a limit, structure, or I/O error; `sink` errors are passed through.
#[allow(clippy::too_many_lines)] // Stored and Deflate share the accounting.
pub fn stream_entry<R: Read + Seek>(
    source: &mut R,
    entry: &ZipEntry,
    max_bytes: u64,
    budget: &mut DecompressionBudget,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), AppPackageError>,
) -> Result<u64, AppPackageError> {
    source
        .seek(SeekFrom::Start(entry.data_offset))
        .map_err(|error| io_error(&error))?;
    let mut input = source.take(entry.compressed_size);
    let ratio_cap = entry
        .compressed_size
        .saturating_mul(MAX_DECOMPRESSION_RATIO);
    let cap = max_bytes.min(ratio_cap).min(budget.remaining);
    let mut crc = crc32fast::Hasher::new();
    let mut produced = 0_u64;
    let mut account = |chunk: &[u8], produced: &mut u64| -> Result<(), AppPackageError> {
        *produced += chunk.len() as u64;
        if *produced > cap {
            return Err(limit(
                &entry.name,
                "entry produced more bytes than its size, ratio, or total budget allows",
            ));
        }
        crc.update(chunk);
        sink(chunk)
    };
    let mut in_buffer = vec![0_u8; CHUNK];
    match entry.method {
        ZipMethod::Stored => loop {
            let read = input
                .read(&mut in_buffer)
                .map_err(|error| io_error(&error))?;
            if read == 0 {
                break;
            }
            account(&in_buffer[..read], &mut produced)?;
        },
        ZipMethod::Deflate => {
            let mut inflater = flate2::Decompress::new(false);
            let mut out_buffer = vec![0_u8; CHUNK];
            let (mut start, mut end, mut eof) = (0_usize, 0_usize, false);
            loop {
                if start == end && !eof {
                    end = input
                        .read(&mut in_buffer)
                        .map_err(|error| io_error(&error))?;
                    start = 0;
                    eof = end == 0;
                }
                let before_in = inflater.total_in();
                let before_out = inflater.total_out();
                let status = inflater
                    .decompress(
                        &in_buffer[start..end],
                        &mut out_buffer,
                        flate2::FlushDecompress::None,
                    )
                    .map_err(|error| {
                        structure(format!("corrupt Deflate stream: {error}")).at(entry.name.clone())
                    })?;
                // Both deltas are bounded by the CHUNK-sized buffers.
                let consumed = usize::try_from(inflater.total_in() - before_in).expect("bounded");
                let written = usize::try_from(inflater.total_out() - before_out).expect("bounded");
                start += consumed;
                account(&out_buffer[..written], &mut produced)?;
                if status == flate2::Status::StreamEnd {
                    break;
                }
                if consumed == 0 && written == 0 && (eof || start != end) {
                    return Err(structure("Deflate stream is truncated").at(entry.name.clone()));
                }
            }
            if inflater.total_in() != entry.compressed_size {
                return Err(
                    structure("Deflate stream ends before the entry's compressed size")
                        .at(entry.name.clone()),
                );
            }
        }
    }
    if produced != entry.declared_size {
        return Err(AppPackageError::new(
            AppPackageErrorCode::ZipStructure,
            format!(
                "entry produced {produced} bytes but declares {}",
                entry.declared_size
            ),
        )
        .at(entry.name.clone()));
    }
    if crc.finalize() != entry.crc32 {
        return Err(structure("CRC-32 mismatch").at(entry.name.clone()));
    }
    budget.remaining -= produced;
    budget.produced += produced;
    budget.compressed += entry.compressed_size;
    if budget.produced > budget.compressed.saturating_mul(MAX_DECOMPRESSION_RATIO) {
        return Err(limit(
            "package",
            "archive exceeds the total 100:1 decompression ratio",
        ));
    }
    Ok(produced)
}
