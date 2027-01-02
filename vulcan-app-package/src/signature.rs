//! Detached Ed25519 signature records (`IMPLEMENTATION_CONTRACTS` §1):
//! canonical JSON under `META-INF/signatures/<key_id>.json` signing
//! `"vulcan-app-signature/v1" || 0x00 || raw AppContentId`.

use std::sync::OnceLock;

use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::canonical_json::parse_canonical_json;
use super::error::{AppPackageError, AppPackageErrorCode};
use super::identity::{decode_lower_hex, AppContentId};
use super::manifest::SignaturePolicy;
use super::path::SIGNATURE_DIRECTORY;

/// The closed v1 signature record schema.
pub const SIGNATURE_SCHEMA_JSON: &str =
    include_str!("../../docs/specs/vulcan-app/v1/signature.schema.json");

/// Domain-separation prefix of the signed statement, including its NUL.
pub const SIGNED_STATEMENT_PREFIX: &[u8] = b"vulcan-app-signature/v1\0";

/// A cryptographically verified signature record. Verification is evidence,
/// not trust: whether a publisher key is trusted is device policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignatureEvidence {
    pub key_id: String,
    /// Self-reported; never establishes identity on its own.
    pub publisher: String,
    pub public_key: String,
    /// Whether the manifest signature policy requires this signer.
    pub required: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignatureRecord {
    #[allow(dead_code)] // Pinned to 1 by the schema.
    version: u64,
    #[allow(dead_code)] // Pinned to "ed25519" by the schema.
    algorithm: String,
    publisher: String,
    key_id: String,
    public_key: String,
    app_content_id: String,
    signature: String,
}

/// The exact bytes a v1 signature signs.
#[must_use]
pub fn signed_statement(content_id: AppContentId) -> Vec<u8> {
    let mut statement = SIGNED_STATEMENT_PREFIX.to_vec();
    statement.extend_from_slice(content_id.as_bytes());
    statement
}

/// The key ID a signature entry name declares, if the name is exactly
/// `META-INF/signatures/<local-id>.json`.
#[must_use]
pub fn signature_key_id(path: &str) -> Option<&str> {
    let key_id = path
        .strip_prefix(SIGNATURE_DIRECTORY)?
        .strip_suffix(".json")?;
    is_local_id(key_id).then_some(key_id)
}

/// `[a-z][a-z0-9]*(?:[._-][a-z0-9]+)*`, at most 96 bytes.
fn is_local_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 96 || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let mut previous_separator = false;
    for byte in &bytes[1..] {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' => previous_separator = false,
            b'.' | b'_' | b'-' if !previous_separator => previous_separator = true,
            _ => return false,
        }
    }
    !previous_separator
}

fn signature_schema() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let schema: Value =
            serde_json::from_str(SIGNATURE_SCHEMA_JSON).expect("bundled signature schema is JSON");
        jsonschema::draft202012::new(&schema).expect("bundled signature schema compiles")
    })
}

fn invalid(path: &str, message: impl Into<String>) -> AppPackageError {
    AppPackageError::new(AppPackageErrorCode::SignatureInvalid, message).at(path.to_owned())
}

/// Verify every supplied record and the manifest's required signers.
///
/// Every supplied record must be well formed and valid; an unknown but
/// valid signer is returned as untrusted evidence.
///
/// # Errors
///
/// [`AppPackageErrorCode::SignatureInvalid`] for a malformed, mismatched, or
/// invalid record; [`AppPackageErrorCode::SignatureMissing`] when a
/// required signer has no valid matching record.
pub fn verify_signature_records(
    records: &[(String, Vec<u8>)],
    content_id: AppContentId,
    policy: Option<&SignaturePolicy>,
) -> Result<Vec<SignatureEvidence>, AppPackageError> {
    let statement = signed_statement(content_id);
    let required = policy.map_or(&[][..], |policy| policy.required_signers.as_slice());
    let mut evidence: Vec<SignatureEvidence> = Vec::with_capacity(records.len());
    for (path, bytes) in records {
        let value = parse_canonical_json(bytes, path).map_err(|error| {
            invalid(
                path,
                format!("record is not canonical strict JSON: {error}"),
            )
        })?;
        if let Some(error) = signature_schema().iter_errors(&value).next() {
            return Err(invalid(
                path,
                format!("record does not match the signature schema: {error}"),
            ));
        }
        let record: SignatureRecord = serde_json::from_value(value)
            .map_err(|error| invalid(path, format!("record is malformed: {error}")))?;
        if signature_key_id(path) != Some(record.key_id.as_str()) {
            return Err(invalid(path, "record key_id does not match its file name"));
        }
        if evidence.iter().any(|seen| seen.key_id == record.key_id) {
            return Err(invalid(path, "duplicate signature key ID"));
        }
        if record.app_content_id != content_id.to_string() {
            return Err(invalid(path, "record signs a different AppContentId"));
        }
        let public_key = decode_lower_hex::<32>(&record.public_key)
            .and_then(|bytes| VerifyingKey::from_bytes(&bytes).ok())
            .ok_or_else(|| invalid(path, "public key is not a valid Ed25519 key"))?;
        let signature = decode_lower_hex::<64>(&record.signature)
            .map(|bytes| Signature::from_bytes(&bytes))
            .ok_or_else(|| invalid(path, "signature is not 64 bytes of lowercase hex"))?;
        public_key
            .verify_strict(&statement, &signature)
            .map_err(|_| invalid(path, "Ed25519 signature does not verify"))?;
        let is_required = required.iter().any(|signer| {
            signer.key_id == record.key_id
                && signer.publisher == record.publisher
                && signer.public_key == record.public_key
        });
        evidence.push(SignatureEvidence {
            key_id: record.key_id,
            publisher: record.publisher,
            public_key: record.public_key,
            required: is_required,
        });
    }
    for signer in required {
        if !evidence
            .iter()
            .any(|seen| seen.required && seen.key_id == signer.key_id)
        {
            return Err(AppPackageError::new(
                AppPackageErrorCode::SignatureMissing,
                format!(
                    "required signer {} ({}) has no valid record with the pinned publisher and key",
                    signer.key_id, signer.publisher
                ),
            )
            .at(format!("{SIGNATURE_DIRECTORY}{}.json", signer.key_id)));
        }
    }
    Ok(evidence)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    #[test]
    fn signature_entry_names_must_be_direct_local_id_json_files() {
        assert_eq!(
            signature_key_id("META-INF/signatures/test-key.json"),
            Some("test-key")
        );
        for name in [
            "META-INF/signatures/Test.json",
            "META-INF/signatures/a/b.json",
            "META-INF/signatures/a.txt",
            "META-INF/signatures/.json",
            "META-INF/signatures/a-.json",
            "META-INF/signatures/a--b.json",
            "meta-inf/signatures/a.json",
        ] {
            assert_eq!(signature_key_id(name), None, "{name}");
        }
    }

    #[test]
    fn the_signed_statement_matches_the_fixture_vector() {
        let id: AppContentId =
            "blake3:193f4b3b94c2b83582eafb55b60fdcbf22e5c1546c6b25e3a683ded08aee58f4"
                .parse()
                .unwrap();
        let hex = signed_statement(id)
            .iter()
            .fold(String::new(), |mut out, byte| {
                let _ = write!(out, "{byte:02x}");
                out
            });
        assert_eq!(
            hex,
            "76756c63616e2d6170702d7369676e61747572652f763100193f4b3b94c2b83582eafb55b60fdcbf22e5c1546c6b25e3a683ded08aee58f4"
        );
    }
}
