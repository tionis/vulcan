//! BLAKE3 package identities (SPEC §3.4). The v1 algorithm set is closed:
//! only BLAKE3 derive-key mode with the fixed contexts below is accepted.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Derive-key context for payload digests over uncompressed entry bytes.
pub const PAYLOAD_DIGEST_CONTEXT: &str = "dev.vulcan.app-payload.v1";
/// Derive-key context for `AppContentId` over the canonical manifest bytes.
pub const APP_CONTENT_ID_CONTEXT: &str = "dev.vulcan.app-content.v1";
/// Derive-key context for `PackageBlobId` over the exact ZIP bytes.
pub const PACKAGE_BLOB_ID_CONTEXT: &str = "dev.vulcan.app-package-blob.v1";

const PREFIX: &str = "blake3:";

/// Error returned when an identity string is not `blake3:` plus 64 lowercase hex digits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidIdentity;

impl fmt::Display for InvalidIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("expected `blake3:` followed by 64 lowercase hexadecimal characters")
    }
}

impl std::error::Error for InvalidIdentity {}

fn parse_tagged(value: &str) -> Result<[u8; 32], InvalidIdentity> {
    let hex = value.strip_prefix(PREFIX).ok_or(InvalidIdentity)?;
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return Err(InvalidIdentity);
    }
    let mut out = [0_u8; 32];
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        out[index] = (lower_hex_value(pair[0])? << 4) | lower_hex_value(pair[1])?;
    }
    Ok(out)
}

fn lower_hex_value(byte: u8) -> Result<u8, InvalidIdentity> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(InvalidIdentity),
    }
}

/// Decode lowercase hexadecimal of exactly `N` bytes.
#[allow(dead_code)] // Used by signature verification.
pub(crate) fn decode_lower_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    let bytes = value.as_bytes();
    if bytes.len() != N * 2 {
        return None;
    }
    let mut out = [0_u8; N];
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        out[index] = (lower_hex_value(pair[0]).ok()? << 4) | lower_hex_value(pair[1]).ok()?;
    }
    Some(out)
}

macro_rules! blake3_identity {
    ($(#[$doc:meta])* $name:ident, $context:expr) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name([u8; 32]);

        impl $name {
            /// Derive-key context this identity is computed under.
            pub const CONTEXT: &'static str = $context;

            /// Compute the identity of `bytes`.
            #[must_use]
            pub fn compute(bytes: &[u8]) -> Self {
                let mut hasher = Self::hasher();
                hasher.update(bytes);
                Self::from_hasher(&hasher)
            }

            /// A streaming hasher in this identity's derive-key mode.
            #[must_use]
            pub fn hasher() -> blake3::Hasher {
                blake3::Hasher::new_derive_key(Self::CONTEXT)
            }

            /// Finish a hasher obtained from [`Self::hasher`].
            #[must_use]
            pub fn from_hasher(hasher: &blake3::Hasher) -> Self {
                Self(*hasher.finalize().as_bytes())
            }

            #[must_use]
            pub const fn from_bytes(bytes: [u8; 32]) -> Self {
                Self(bytes)
            }

            #[must_use]
            pub const fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(PREFIX)?;
                for byte in self.0 {
                    write!(formatter, "{byte:02x}")?;
                }
                Ok(())
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "{}({self})", stringify!($name))
            }
        }

        impl FromStr for $name {
            type Err = InvalidIdentity;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                parse_tagged(value).map(Self)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = String::deserialize(deserializer)?;
                value.parse().map_err(serde::de::Error::custom)
            }
        }
    };
}

blake3_identity!(
    /// BLAKE3 digest of one payload's uncompressed bytes.
    PayloadDigest,
    PAYLOAD_DIGEST_CONTEXT
);
blake3_identity!(
    /// Logical package identity: the digest of the exact canonical manifest
    /// bytes, which inventory every payload digest. Repacking preserves it.
    AppContentId,
    APP_CONTENT_ID_CONTEXT
);
blake3_identity!(
    /// Identity of the exact ZIP bytes. Repacking may change it.
    PackageBlobId,
    PACKAGE_BLOB_ID_CONTEXT
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_round_trip_and_reject_noncanonical_spellings() {
        let id = AppContentId::compute(b"{}");
        let text = id.to_string();
        assert!(text.starts_with("blake3:"));
        assert_eq!(text.len(), 7 + 64);
        assert_eq!(text.parse::<AppContentId>().unwrap(), id);
        assert!(text.to_uppercase().parse::<AppContentId>().is_err());
        assert!(text
            .replace("blake3:", "sha256:")
            .parse::<AppContentId>()
            .is_err());
        assert!(text[..text.len() - 1].parse::<AppContentId>().is_err());
        assert!(format!("{text}0").parse::<AppContentId>().is_err());
        assert!(format!("{}A", &text[..text.len() - 1])
            .parse::<AppContentId>()
            .is_err());
    }

    #[test]
    fn contexts_separate_identity_domains() {
        let bytes = b"same bytes";
        let payload = PayloadDigest::compute(bytes);
        let content = AppContentId::compute(bytes);
        let blob = PackageBlobId::compute(bytes);
        assert_ne!(payload.as_bytes(), content.as_bytes());
        assert_ne!(content.as_bytes(), blob.as_bytes());
        assert_ne!(payload.as_bytes(), blake3::hash(bytes).as_bytes());
    }

    #[test]
    fn streaming_hasher_matches_one_shot() {
        let mut hasher = PackageBlobId::hasher();
        hasher.update(b"ab");
        hasher.update(b"cd");
        assert_eq!(
            PackageBlobId::from_hasher(&hasher),
            PackageBlobId::compute(b"abcd")
        );
    }
}
