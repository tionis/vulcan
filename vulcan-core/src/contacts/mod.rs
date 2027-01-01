//! Contact records: people, organizations, and groups kept as ordinary
//! Markdown notes, and their vCard interchange (`docs/guide/contacts.md`).
//!
//! The native model ([`ContactRecord`]) is format-neutral. Two note formats
//! carry it in frontmatter: Vulcan's plain keys (`email`, `phone`,
//! `birthday`, …) and, as a persisted-format adapter, the bracketed vCard keys
//! of the VCF Contacts Obsidian plugin (`EMAIL[HOME]`, `N.GN`, …). vCard 3.0
//! and 4.0 are read through the lossless content lines of [`crate::pim`];
//! vCard 4.0 is written.

mod notes;
mod record;
mod vcard;

pub use notes::{
    contact_from_note, contact_note_format, contact_to_note, is_contact_note, is_person_note,
    merge_note_keys, notes_text, person_keys, replace_notes_section, validate_contact_note,
    ContactNote, ContactNoteIssue, PersonKeys, NATIVE_CONTACT_KEYS,
};
pub use record::{
    link_display_text, ContactAddress, ContactAvatar, ContactDate, ContactLoss, ContactRecord,
    ContactValue, NameParts,
};
pub use vcard::{
    contact_to_vcard, contacts_from_vcf, contacts_to_vcf, derived_uid, ParsedCard, VcfParse,
};

use serde::{Deserialize, Serialize};

/// The frontmatter layout of contact notes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContactNoteFormat {
    /// Vulcan's plain keys: `name`, `email`, `phone`, `birthday`, …
    #[default]
    Native,
    /// The VCF Contacts plugin's `KEY[index:TYPE].SUBKEY` vCard keys.
    VcfContacts,
}

impl ContactNoteFormat {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::VcfContacts => "vcf-contacts",
        }
    }
}

/// What importing does with a card's inline photo.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactAvatarPolicy {
    /// Write inline photos as files under `avatar_folder` and link them.
    #[default]
    Extract,
    /// Keep the photo as the card gave it: a URL or an inline `data:` URI.
    Keep,
    /// Leave photos out.
    Omit,
}

/// `[contacts]`: where contact notes live and how they are written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContactsConfig {
    /// Folder that holds contact notes; empty means the whole vault.
    pub folder: String,
    /// Frontmatter layout for new and imported notes.
    pub format: ContactNoteFormat,
    /// Note stem for new contacts. `{{name}}`, `{{given_name}}`,
    /// `{{family_name}}`, `{{organization}}`, and `{{uid}}` expand.
    pub filename: String,
    /// A note whose frontmatter and body new contact notes start from.
    pub template: Option<String>,
    /// Folder for extracted avatar images.
    pub avatar_folder: String,
    pub avatars: ContactAvatarPolicy,
    /// Tag that marks contact notes (`tags` in the native format, a body
    /// hashtag in the VCF Contacts format). Empty for none.
    pub tag: String,
    /// Keys written empty into new notes, in the configured format.
    pub default_fields: Vec<String>,
    /// Heading of the body section that holds the vCard `NOTE`.
    pub notes_heading: String,
    /// Give imported cards without a `UID` a stable one derived from the card.
    pub assign_uids: bool,
}

impl Default for ContactsConfig {
    fn default() -> Self {
        Self {
            folder: "Contacts".to_string(),
            format: ContactNoteFormat::Native,
            filename: "{{name}}".to_string(),
            template: None,
            avatar_folder: "Contacts/Avatars".to_string(),
            avatars: ContactAvatarPolicy::Extract,
            tag: "contact".to_string(),
            default_fields: Vec::new(),
            notes_heading: "Notes".to_string(),
            assign_uids: true,
        }
    }
}

impl ContactsConfig {
    /// Reject settings that would write outside the vault or malformed notes.
    ///
    /// # Errors
    ///
    /// Returns a message naming the offending key.
    pub fn validate(&self) -> Result<(), String> {
        for (key, value) in [
            ("contacts.folder", self.folder.as_str()),
            ("contacts.avatar_folder", self.avatar_folder.as_str()),
        ] {
            if value.starts_with('/') || value.split(['/', '\\']).any(|part| part == "..") {
                return Err(format!("{key} must be a vault-relative folder"));
            }
        }
        if self.filename.trim().is_empty() {
            return Err("contacts.filename must not be empty".to_string());
        }
        if self.filename.contains('/') || self.filename.contains('\\') {
            return Err("contacts.filename is a note stem and must not contain `/`".to_string());
        }
        if self.notes_heading.trim().is_empty() || self.notes_heading.contains('\n') {
            return Err("contacts.notes_heading must be one non-empty line".to_string());
        }
        if self.tag.chars().any(char::is_whitespace) {
            return Err("contacts.tag must not contain whitespace".to_string());
        }
        Ok(())
    }

    /// The tag without a leading `#`, if any.
    #[must_use]
    pub fn tag_name(&self) -> Option<&str> {
        let tag = self.tag.trim().trim_start_matches('#');
        (!tag.is_empty()).then_some(tag)
    }

    /// The folder without surrounding slashes; empty for the whole vault.
    #[must_use]
    pub fn folder_prefix(&self) -> &str {
        self.folder.trim_matches('/')
    }

    /// Whether `path` lies in the contacts folder.
    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        let folder = self.folder_prefix();
        folder.is_empty()
            || path
                .strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// A file-name-safe stem, following VCF Contacts: characters illegal on
/// common file systems and control characters become spaces, runs of
/// whitespace collapse, trailing dots go, and reserved Windows names are
/// refused.
#[must_use]
pub fn sanitize_file_stem(input: &str) -> String {
    let replaced: String = input
        .chars()
        .map(|character| {
            if matches!(
                character,
                '/' | '?' | '<' | '>' | '\\' | ':' | '*' | '|' | '"' | '#' | '^' | '[' | ']'
            ) || character.is_control()
            {
                ' '
            } else {
                character
            }
        })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_end_matches(['.', ' ']).trim().to_string();
    let reserved = {
        let lower = trimmed.to_ascii_lowercase();
        let base = lower.split('.').next().unwrap_or_default();
        matches!(base, "con" | "prn" | "aux" | "nul")
            || ((base.starts_with("com") || base.starts_with("lpt"))
                && base.len() == 4
                && base.as_bytes()[3].is_ascii_digit())
    };
    if reserved || trimmed.chars().all(|character| character == '.') {
        String::new()
    } else {
        trimmed
    }
}

/// The note stem `config.filename` gives for `record`, sanitized; `None`
/// when it expands to nothing usable.
#[must_use]
pub fn contact_file_stem(config: &ContactsConfig, record: &ContactRecord) -> Option<String> {
    let parts = record.name_parts.clone().unwrap_or_default();
    let expanded = config
        .filename
        .replace("{{name}}", &record.file_name().unwrap_or_default())
        .replace("{{given_name}}", &parts.given.join(" "))
        .replace("{{family_name}}", &parts.family.join(" "))
        .replace(
            "{{organization}}",
            record.organization.first().map_or("", String::as_str),
        )
        .replace(
            "{{uid}}",
            record
                .uid
                .as_deref()
                .map_or("", |uid| uid.trim_start_matches("urn:uuid:")),
        );
    let stem = sanitize_file_stem(&expanded);
    (!stem.is_empty()).then_some(stem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_overrides_are_checked() {
        assert!(ContactsConfig::default().validate().is_ok());
        let mut config = ContactsConfig {
            folder: "../outside".to_string(),
            ..ContactsConfig::default()
        };
        assert!(config.validate().unwrap_err().contains("contacts.folder"));
        config.folder = "People".to_string();
        config.filename = "a/b".to_string();
        assert!(config.validate().is_err());
        config.filename = "{{family_name}}, {{given_name}}".to_string();
        config.tag = "#Contact".to_string();
        assert!(config.validate().is_ok());
        assert_eq!(config.tag_name(), Some("Contact"));
        assert!(config.contains("People/Ada.md"));
        assert!(!config.contains("Peoples/Ada.md"));
    }

    #[test]
    fn sanitizes_file_stems_like_vcf_contacts() {
        assert_eq!(
            sanitize_file_stem("Ada: \"Countess\"/Lovelace."),
            "Ada Countess Lovelace"
        );
        assert_eq!(sanitize_file_stem("Zoë   Ünal"), "Zoë Ünal");
        assert_eq!(sanitize_file_stem("CON"), "");
        assert_eq!(sanitize_file_stem("com1.txt"), "");
        assert_eq!(sanitize_file_stem("..."), "");
        assert_eq!(sanitize_file_stem("[[Link]] #tag"), "Link tag");
    }
}
