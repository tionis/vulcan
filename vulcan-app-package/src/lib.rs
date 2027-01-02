//! Vulcan App package format (Phase 19 Gates A–B): identities, the
//! canonical package path grammar, strict canonical JSON, the v1 manifest
//! model and validator, the strict ZIP profile, detached signatures, and
//! the single validation boundary that yields a [`ValidatedAppPackage`].
//! Normative contract: `docs/specs/vulcan-app/v1/`.
//!
//! Package inspection and validation stay usable without any executable
//! runtime. The "Vulcan Apps" domain is unrelated to the `vulcan-app`
//! workflow crate.

pub mod canonical_json;
pub mod error;
pub mod identity;
pub mod limits;
pub mod manifest;
pub mod package;
pub mod packaged_schema;
pub mod path;
pub mod schema_bounds;
pub mod signature;
#[cfg(test)]
mod test_support;
pub mod zip_profile;

pub use error::{AppPackageError, AppPackageErrorCode};
pub use identity::{AppContentId, PackageBlobId, PayloadDigest};
pub use limits::PackageLimits;
pub use manifest::{validate_manifest_bytes, AppPackageManifest, ValidatedManifest};
pub use package::{validate_app_package, validate_app_package_bytes, ValidatedAppPackage};
pub use signature::SignatureEvidence;
