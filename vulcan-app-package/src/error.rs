//! Typed package validation errors with stable codes.

use std::fmt;

use serde::Serialize;

/// Stable machine-readable reason a Vulcan App package was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppPackageErrorCode {
    /// A configured or fixed v1 size, count, or ratio ceiling was exceeded.
    LimitExceeded,
    /// The bytes are not a well-formed single-disk ZIP archive.
    ZipStructure,
    /// The archive is well formed but outside the strict v1 ZIP profile.
    ZipProfile,
    /// An entry name is outside the canonical package path grammar.
    InvalidPath,
    /// Two entry names are equal or collide under ASCII case folding.
    PathCollision,
    /// `manifest.json` is not UTF-8 without a byte order mark.
    ManifestEncoding,
    /// `manifest.json` is not syntactically valid I-JSON.
    ManifestJson,
    /// An object in `manifest.json` repeats a member name.
    ManifestDuplicateKey,
    /// `manifest.json` contains a floating-point or non-integral number.
    ManifestFloat,
    /// An integer in `manifest.json` is outside the interoperable range.
    ManifestIntegerRange,
    /// `manifest.json` contains an explicit `null`.
    ManifestNull,
    /// `manifest.json` bytes differ from their RFC 8785 serialization.
    ManifestNotCanonical,
    /// The manifest names a format or API major version this host does not support.
    UnsupportedVersion,
    /// `manifest.json` does not validate against the closed v1 schema.
    ManifestSchema,
    /// The manifest is schema-valid but semantically inconsistent.
    ManifestSemantic,
    /// Archive entries and the manifest `files` inventory are not a bijection.
    InventoryMismatch,
    /// A payload's actual size or digest differs from its manifest entry.
    PayloadIntegrity,
    /// A packaged JSON Schema is invalid or outside the bounded profile.
    PayloadSchema,
    /// A detached signature record is malformed, mismatched, or invalid.
    SignatureInvalid,
    /// A signer required by the manifest signature policy has no valid record.
    SignatureMissing,
    /// Reading the package source failed.
    Io,
}

impl AppPackageErrorCode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LimitExceeded => "limit_exceeded",
            Self::ZipStructure => "zip_structure",
            Self::ZipProfile => "zip_profile",
            Self::InvalidPath => "invalid_path",
            Self::PathCollision => "path_collision",
            Self::ManifestEncoding => "manifest_encoding",
            Self::ManifestJson => "manifest_json",
            Self::ManifestDuplicateKey => "manifest_duplicate_key",
            Self::ManifestFloat => "manifest_float",
            Self::ManifestIntegerRange => "manifest_integer_range",
            Self::ManifestNull => "manifest_null",
            Self::ManifestNotCanonical => "manifest_not_canonical",
            Self::UnsupportedVersion => "unsupported_version",
            Self::ManifestSchema => "manifest_schema",
            Self::ManifestSemantic => "manifest_semantic",
            Self::InventoryMismatch => "inventory_mismatch",
            Self::PayloadIntegrity => "payload_integrity",
            Self::PayloadSchema => "payload_schema",
            Self::SignatureInvalid => "signature_invalid",
            Self::SignatureMissing => "signature_missing",
            Self::Io => "io",
        }
    }
}

impl fmt::Display for AppPackageErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A package validation failure: a stable code, an optional location (a
/// package path or JSON pointer), and a human-readable message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppPackageError {
    pub code: AppPackageErrorCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    pub message: String,
}

impl AppPackageError {
    pub fn new(code: AppPackageErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            location: None,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn at(mut self, location: impl Into<String>) -> Self {
        self.location = Some(location.into());
        self
    }
}

impl fmt::Display for AppPackageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.location {
            Some(location) => write!(formatter, "{}: {location}: {}", self.code, self.message),
            None => write!(formatter, "{}: {}", self.code, self.message),
        }
    }
}

impl std::error::Error for AppPackageError {}

pub(crate) fn semantic(location: impl Into<String>, message: impl Into<String>) -> AppPackageError {
    AppPackageError::new(AppPackageErrorCode::ManifestSemantic, message).at(location)
}
