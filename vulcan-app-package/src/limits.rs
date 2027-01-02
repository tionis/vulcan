//! Fixed v1 validation ceilings (SPEC §3.2). Administrators may configure
//! lower limits through [`PackageLimits`] but never larger ones.

use super::error::{AppPackageError, AppPackageErrorCode};

pub const MAX_BLOB_BYTES: u64 = 268_435_456;
pub const MAX_MANIFEST_BYTES: u64 = 1_048_576;
pub const MAX_ENTRIES: u32 = 4_096;
pub const MAX_ENTRY_COMPRESSED_BYTES: u64 = 134_217_728;
pub const MAX_ENTRY_UNCOMPRESSED_BYTES: u64 = 134_217_728;
pub const MAX_TOTAL_UNCOMPRESSED_BYTES: u64 = 536_870_912;
/// Maximum decompression ratio, per entry and in total (100:1).
pub const MAX_DECOMPRESSION_RATIO: u64 = 100;
pub const MAX_PATH_BYTES: usize = 240;
pub const MAX_PATH_COMPONENTS: usize = 16;
pub const MAX_SIGNATURE_RECORDS: u32 = 32;
/// Maximum bytes of one packaged JSON Schema (`application/schema+json`).
pub const MAX_SCHEMA_BYTES: u64 = 262_144;
/// Maximum bytes of all packaged JSON Schemas together.
pub const MAX_TOTAL_SCHEMA_BYTES: u64 = 1_048_576;
/// Maximum length of the longest path of keyword nesting plus `$ref` hops
/// through the packaged JSON Schemas the manifest reaches.
pub const MAX_SCHEMA_DEPTH: u32 = 64;
/// Maximum number of JSON values in one packaged JSON Schema document.
pub const MAX_SCHEMA_NODES: u32 = 100_000;
/// Maximum number of `$ref` members across the packaged JSON Schemas the manifest reaches.
pub const MAX_SCHEMA_REFS: u32 = 1_024;
/// Maximum bytes of one detached signature record (`IMPLEMENTATION_CONTRACTS` §1).
pub const MAX_SIGNATURE_RECORD_BYTES: u64 = 16_384;

/// Effective validation ceilings. [`PackageLimits::default`] is the v1 maximum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageLimits {
    pub blob_bytes: u64,
    pub manifest_bytes: u64,
    pub entries: u32,
    pub entry_compressed_bytes: u64,
    pub entry_uncompressed_bytes: u64,
    pub total_uncompressed_bytes: u64,
    pub signature_records: u32,
    pub schema_bytes: u64,
    pub total_schema_bytes: u64,
    pub schema_depth: u32,
    pub schema_nodes: u32,
    pub schema_refs: u32,
}

impl Default for PackageLimits {
    fn default() -> Self {
        Self {
            blob_bytes: MAX_BLOB_BYTES,
            manifest_bytes: MAX_MANIFEST_BYTES,
            entries: MAX_ENTRIES,
            entry_compressed_bytes: MAX_ENTRY_COMPRESSED_BYTES,
            entry_uncompressed_bytes: MAX_ENTRY_UNCOMPRESSED_BYTES,
            total_uncompressed_bytes: MAX_TOTAL_UNCOMPRESSED_BYTES,
            signature_records: MAX_SIGNATURE_RECORDS,
            schema_bytes: MAX_SCHEMA_BYTES,
            total_schema_bytes: MAX_TOTAL_SCHEMA_BYTES,
            schema_depth: MAX_SCHEMA_DEPTH,
            schema_nodes: MAX_SCHEMA_NODES,
            schema_refs: MAX_SCHEMA_REFS,
        }
    }
}

impl PackageLimits {
    /// Reject limits above the fixed v1 ceilings.
    ///
    /// # Errors
    ///
    /// Returns [`AppPackageErrorCode::LimitExceeded`] naming the first limit above its ceiling.
    pub fn check(&self) -> Result<(), AppPackageError> {
        let ceiling = Self::default();
        let checks = [
            ("blob_bytes", self.blob_bytes, ceiling.blob_bytes),
            (
                "manifest_bytes",
                self.manifest_bytes,
                ceiling.manifest_bytes,
            ),
            (
                "entries",
                u64::from(self.entries),
                u64::from(ceiling.entries),
            ),
            (
                "entry_compressed_bytes",
                self.entry_compressed_bytes,
                ceiling.entry_compressed_bytes,
            ),
            (
                "entry_uncompressed_bytes",
                self.entry_uncompressed_bytes,
                ceiling.entry_uncompressed_bytes,
            ),
            (
                "total_uncompressed_bytes",
                self.total_uncompressed_bytes,
                ceiling.total_uncompressed_bytes,
            ),
            (
                "signature_records",
                u64::from(self.signature_records),
                u64::from(ceiling.signature_records),
            ),
            ("schema_bytes", self.schema_bytes, ceiling.schema_bytes),
            (
                "total_schema_bytes",
                self.total_schema_bytes,
                ceiling.total_schema_bytes,
            ),
            (
                "schema_depth",
                u64::from(self.schema_depth),
                u64::from(ceiling.schema_depth),
            ),
            (
                "schema_nodes",
                u64::from(self.schema_nodes),
                u64::from(ceiling.schema_nodes),
            ),
            (
                "schema_refs",
                u64::from(self.schema_refs),
                u64::from(ceiling.schema_refs),
            ),
        ];
        for (name, value, max) in checks {
            if value > max {
                return Err(AppPackageError::new(
                    AppPackageErrorCode::LimitExceeded,
                    format!("configured {name} {value} exceeds the v1 ceiling {max}"),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lower_limits_are_allowed_and_higher_ones_rejected() {
        PackageLimits::default().check().unwrap();
        PackageLimits {
            blob_bytes: 1024,
            ..PackageLimits::default()
        }
        .check()
        .unwrap();
        let error = PackageLimits {
            entries: MAX_ENTRIES + 1,
            ..PackageLimits::default()
        }
        .check()
        .unwrap_err();
        assert_eq!(error.code, AppPackageErrorCode::LimitExceeded);
    }
}
