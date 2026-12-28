//! The format-neutral contact record.

use std::collections::BTreeMap;

use serde::{Serialize, Serializer};

/// A value with its vCard types, preference, label, and any other
/// parameters, such as one email address.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ContactValue {
    pub value: String,
    /// Lower-cased `TYPE` values other than `pref`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// Preference from 1 (most preferred) to 100; vCard 3.0's `TYPE=PREF` is 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pref: Option<u8>,
    /// A custom label, such as Apple's grouped `X-ABLabel`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Other parameters by upper-cased name, kept for the round trip.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Vec<String>>,
}

impl ContactValue {
    #[must_use]
    pub fn plain(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            ..Self::default()
        }
    }

    /// Whether only the value is set.
    #[must_use]
    pub fn is_plain(&self) -> bool {
        self.types.is_empty()
            && self.pref.is_none()
            && self.label.is_none()
            && self.params.is_empty()
    }
}

/// The structured name (`N`). Each component may hold several values.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct NameParts {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub family: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub given: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub additional: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prefixes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub suffixes: Vec<String>,
}

impl NameParts {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.family.is_empty()
            && self.given.is_empty()
            && self.additional.is_empty()
            && self.prefixes.is_empty()
            && self.suffixes.is_empty()
    }

    /// Prefixes, given, additional, family, and suffixes joined with spaces.
    #[must_use]
    pub fn joined(&self) -> String {
        self.prefixes
            .iter()
            .chain(&self.given)
            .chain(&self.additional)
            .chain(&self.family)
            .chain(&self.suffixes)
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A postal address (`ADR`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ContactAddress {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub po_box: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub extended: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub street: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub locality: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub region: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub postal_code: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub country: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pref: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Vec<String>>,
}

impl ContactAddress {
    /// The seven components in vCard order.
    #[must_use]
    pub fn components(&self) -> [&str; 7] {
        [
            &self.po_box,
            &self.extended,
            &self.street,
            &self.locality,
            &self.region,
            &self.postal_code,
            &self.country,
        ]
    }

    pub(crate) fn component_mut(&mut self, index: usize) -> Option<&mut String> {
        Some(match index {
            0 => &mut self.po_box,
            1 => &mut self.extended,
            2 => &mut self.street,
            3 => &mut self.locality,
            4 => &mut self.region,
            5 => &mut self.postal_code,
            6 => &mut self.country,
            _ => return None,
        })
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.components().iter().all(|part| part.is_empty())
    }
}

/// A birthday or anniversary. Dates are kept in ISO 8601 form (`1815-12-10`,
/// `--12-10` without a year); a date-time or text value is kept as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContactDate {
    pub value: String,
    /// The value is free text (`VALUE=text`), such as `circa 1800`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub text: bool,
}

/// A contact's photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContactAvatar {
    /// A URL, kept as written.
    Uri(String),
    /// Inline image bytes with their media type.
    Data { media_type: String, bytes: Vec<u8> },
    /// A vault-relative path to an attachment.
    Attachment(String),
}

impl ContactAvatar {
    /// Parse a `data:` URI with base64 content.
    #[must_use]
    pub fn from_data_uri(uri: &str) -> Option<Self> {
        let rest = uri.trim().strip_prefix("data:")?;
        let (header, data) = rest.split_once(',')?;
        let media_type = header.strip_suffix(";base64")?;
        let bytes = base64_decode(data)?;
        Some(Self::Data {
            media_type: if media_type.is_empty() {
                "application/octet-stream".to_string()
            } else {
                media_type.to_ascii_lowercase()
            },
            bytes,
        })
    }

    /// The `data:` URI of inline bytes.
    #[must_use]
    pub fn data_uri(media_type: &str, bytes: &[u8]) -> String {
        format!("data:{media_type};base64,{}", base64_encode(bytes))
    }

    /// The file extension for an image media type.
    #[must_use]
    pub fn extension_for(media_type: &str) -> &'static str {
        match media_type {
            "image/jpeg" | "image/jpg" => "jpg",
            "image/png" => "png",
            "image/gif" => "gif",
            "image/webp" => "webp",
            "image/svg+xml" => "svg",
            "image/heic" => "heic",
            "image/bmp" => "bmp",
            _ => "bin",
        }
    }

    /// The media type for a file extension.
    #[must_use]
    pub fn media_type_for(path: &str) -> &'static str {
        let extension = path
            .rsplit_once('.')
            .map_or_default(|(_, extension)| extension.to_ascii_lowercase());
        match extension.as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "png" => "image/png",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "svg" => "image/svg+xml",
            "heic" => "image/heic",
            "bmp" => "image/bmp",
            _ => "application/octet-stream",
        }
    }
}

impl Serialize for ContactAvatar {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(2))?;
        match self {
            Self::Uri(uri) => {
                map.serialize_entry("kind", "uri")?;
                map.serialize_entry("uri", uri)?;
            }
            Self::Data { media_type, bytes } => {
                map.serialize_entry("kind", "inline")?;
                map.serialize_entry("media_type", media_type)?;
                map.serialize_entry("bytes", &bytes.len())?;
            }
            Self::Attachment(path) => {
                map.serialize_entry("kind", "attachment")?;
                map.serialize_entry("path", path)?;
            }
        }
        map.end()
    }
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding (RFC 4648 §4). vulcan-core keeps the
/// `base64` crate behind the `oauth` feature, and inline photos need only this.
#[must_use]
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let triple = chunk.iter().enumerate().fold(0_u32, |acc, (index, byte)| {
            acc | (u32::from(*byte) << (16 - 8 * index))
        });
        for index in 0..4 {
            if index <= chunk.len() {
                let sextet = (triple >> (18 - 6 * index)) & 0x3f;
                output.push(char::from(BASE64_ALPHABET[sextet as usize]));
            } else {
                output.push('=');
            }
        }
    }
    output
}

/// Decode standard base64, ignoring whitespace and accepting missing
/// padding; `None` for any other character or a dangling sextet.
#[must_use]
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer = 0_u32;
    let mut bits = 0;
    let mut padding = false;
    for byte in text.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            padding = true;
            continue;
        }
        if padding {
            return None;
        }
        let value = BASE64_ALPHABET
            .iter()
            .position(|candidate| *candidate == byte)?;
        buffer = (buffer << 6) | u32::try_from(value).ok()?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push(u8::try_from((buffer >> bits) & 0xff).ok()?);
        }
    }
    (bits < 6).then_some(output)
}

/// Information a mapping could not carry over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContactLoss {
    /// The vCard property or note key concerned.
    pub property: String,
    pub message: String,
}

impl ContactLoss {
    pub fn new(property: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            property: property.into(),
            message: message.into(),
        }
    }
}

/// One person, organization, group, or location.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ContactRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// `individual`, `org`, `group`, or `location`; absent means individual.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The formatted name (`FN`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_parts: Option<NameParts>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nicknames: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub emails: Vec<ContactValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub phones: Vec<ContactValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<ContactValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<ContactAddress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub birthday: Option<ContactDate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anniversary: Option<ContactDate>,
    /// The organization, then its units (`ORG`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub organization: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Members of a group card, as URIs (`urn:uuid:…`, `mailto:…`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<ContactAvatar>,
    /// The free-text note (`NOTE`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Every other property as an unfolded vCard content line, escapes and
    /// parameters as written, such as `X-CUSTOM:value` or `GENDER:F`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
}

impl ContactRecord {
    /// `FN`, else the structured name, else the organization, else the first
    /// email address.
    #[must_use]
    pub fn display_name(&self) -> Option<String> {
        if let Some(name) = self.name.as_ref().filter(|name| !name.trim().is_empty()) {
            return Some(name.trim().to_string());
        }
        self.structured_or_fallback_name()
    }

    /// The name a file is named after, as VCF Contacts does: the structured
    /// name of an individual, else `FN`, else the fallbacks of
    /// [`Self::display_name`].
    #[must_use]
    pub fn file_name(&self) -> Option<String> {
        if self.is_individual() {
            if let Some(joined) = self
                .name_parts
                .as_ref()
                .map(NameParts::joined)
                .filter(|joined| !joined.is_empty())
            {
                return Some(joined);
            }
        }
        self.display_name()
    }

    fn structured_or_fallback_name(&self) -> Option<String> {
        self.name_parts
            .as_ref()
            .map(NameParts::joined)
            .filter(|joined| !joined.is_empty())
            .or_else(|| {
                self.organization
                    .first()
                    .map(|organization| link_display_text(organization))
                    .filter(|organization| !organization.is_empty())
            })
            .or_else(|| self.emails.first().map(|email| email.value.clone()))
    }

    #[must_use]
    pub fn is_individual(&self) -> bool {
        self.kind
            .as_deref()
            .is_none_or(|kind| kind.is_empty() || kind.eq_ignore_ascii_case("individual"))
    }
}

/// The text a reader sees for a value written as a link, as an
/// organization often is (`organization: "[[Acme]]"`): a wikilink's alias,
/// else the name of the note it targets (`[[Clients/Acme#Team]]` is `Acme`),
/// and a Markdown link's label. Other text is returned trimmed.
#[must_use]
pub fn link_display_text(value: &str) -> String {
    let trimmed = value.trim();
    if let Some(link) = crate::expression::functions::parse_wikilink(trimmed) {
        if let Some(display) = link.display.as_deref().map(str::trim) {
            if !display.is_empty() {
                return display.to_string();
            }
        }
        let name = link.path.rsplit('/').next().unwrap_or(&link.path);
        let name = name
            .strip_suffix(".md")
            .or_else(|| name.strip_suffix(".MD"))
            .unwrap_or(name)
            .trim();
        if !name.is_empty() {
            return name.to_string();
        }
        return link.subpath.unwrap_or_default();
    }
    if let Some(label) = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("]("))
        .filter(|(_, destination)| destination.ends_with(')'))
        .map(|(label, _)| label.trim())
    {
        return label.to_string();
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_read_as_their_display_text() {
        assert_eq!(link_display_text("[[Acme]]"), "Acme");
        assert_eq!(
            link_display_text("[[Clients/Acme Corp.md#Team]]"),
            "Acme Corp"
        );
        assert_eq!(
            link_display_text("[[Clients/Acme|Acme, Inc.]]"),
            "Acme, Inc."
        );
        assert_eq!(link_display_text("[Acme](Clients/Acme.md)"), "Acme");
        assert_eq!(link_display_text(" Acme [Ltd] "), "Acme [Ltd]");
        assert_eq!(link_display_text("[[#Team]]"), "Team");
        let organization = ContactRecord {
            organization: vec!["[[Clients/Engines]]".to_string()],
            ..ContactRecord::default()
        };
        assert_eq!(organization.display_name().as_deref(), Some("Engines"));
    }

    #[test]
    fn names_follow_vcf_contacts() {
        let mut record = ContactRecord {
            name: Some("Ada Lovelace".to_string()),
            name_parts: Some(NameParts {
                family: vec!["Lovelace".to_string()],
                given: vec!["Ada".to_string()],
                prefixes: vec!["Countess".to_string()],
                ..NameParts::default()
            }),
            ..ContactRecord::default()
        };
        assert_eq!(record.display_name().as_deref(), Some("Ada Lovelace"));
        assert_eq!(record.file_name().as_deref(), Some("Countess Ada Lovelace"));
        record.kind = Some("org".to_string());
        assert_eq!(record.file_name().as_deref(), Some("Ada Lovelace"));
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(plain.as_bytes()), encoded);
            assert_eq!(base64_decode(encoded).as_deref(), Some(plain.as_bytes()));
        }
        assert_eq!(
            base64_decode("Zm9v\r\n YmFy").as_deref(),
            Some(&b"foobar"[..])
        );
        assert_eq!(base64_decode("Zm9vYg").as_deref(), Some(&b"foob"[..]));
        assert!(base64_decode("Zm9v!").is_none());
        assert!(base64_decode("Zg==Zg").is_none());
        let bytes: Vec<u8> = (0..=255).collect();
        assert_eq!(base64_decode(&base64_encode(&bytes)), Some(bytes));
    }

    #[test]
    fn data_uris_round_trip() {
        let avatar = ContactAvatar::from_data_uri("data:image/PNG;base64,iVBO Rw==").unwrap();
        let ContactAvatar::Data { media_type, bytes } = &avatar else {
            panic!("inline avatar expected");
        };
        assert_eq!(media_type, "image/png");
        assert_eq!(
            ContactAvatar::data_uri(media_type, bytes),
            "data:image/png;base64,iVBORw=="
        );
        assert!(ContactAvatar::from_data_uri("https://example.com/a.png").is_none());
        assert_eq!(ContactAvatar::extension_for("image/jpeg"), "jpg");
        assert_eq!(ContactAvatar::media_type_for("a/b.JPEG"), "image/jpeg");
    }
}
