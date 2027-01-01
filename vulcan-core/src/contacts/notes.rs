//! Contact records in note frontmatter and body: Vulcan's plain keys and the
//! VCF Contacts plugin's bracketed vCard keys.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value};

use super::record::{
    ContactAddress, ContactAvatar, ContactDate, ContactLoss, ContactRecord, ContactValue, NameParts,
};
use super::vcard::iso_date;
use super::{ContactNoteFormat, ContactsConfig};
use crate::pim::contentline::{escape_text, split_unescaped, unescape_text, Document};
use crate::pim::vcard::PartialDate;

/// Frontmatter keys of the native format, in the order they are written.
pub const NATIVE_CONTACT_KEYS: &[&str] = &[
    "name",
    "name_prefix",
    "given_name",
    "additional_names",
    "family_name",
    "name_suffix",
    "nickname",
    "kind",
    "email",
    "phone",
    "url",
    "address",
    "birthday",
    "anniversary",
    "organization",
    "department",
    "title",
    "role",
    "categories",
    "members",
    "avatar",
    "uid",
    "vcard",
];

/// The person schema's list of further addresses, read into the record's
/// emails after `email`. Writing puts every address under `email`.
const PERSON_EMAILS_KEY: &str = "emails";

/// Native keys that alone mark a note as a contact outside the contacts
/// folder only together with the contact tag; inside it, any of them does.
const NATIVE_MARKERS: &[&str] = &[
    "email",
    "phone",
    "birthday",
    "organization",
    "uid",
    "given_name",
    "family_name",
    "vcard",
];

/// vCard property names VCF Contacts reads (its `VCardSupportedKey`), which
/// mark a note as being in its format. `X-` keys also count.
const VCF_KEYS: &[&str] = &[
    "VERSION",
    "N",
    "FN",
    "NICKNAME",
    "ADR",
    "AGENT",
    "ANNIVERSARY",
    "BDAY",
    "CATEGORIES",
    "CLASS",
    "EMAIL",
    "GENDER",
    "GEO",
    "KIND",
    "LANG",
    "MEMBER",
    "NAME",
    "NOTE",
    "ORG",
    "PHOTO",
    "REV",
    "ROLE",
    "SOURCE",
    "TEL",
    "TITLE",
    "TZ",
    "UID",
    "URL",
    "SOCIALPROFILE",
];

const N_SUBKEYS: [&str; 5] = ["FN", "GN", "MN", "PREFIX", "SUFFIX"];
const ADR_SUBKEYS: [&str; 7] = [
    "PO", "EXT", "STREET", "LOCALITY", "REGION", "POSTAL", "COUNTRY",
];

/// A problem with a contact note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContactNoteIssue {
    /// Stable code, such as `invalid-email`.
    pub code: String,
    /// `error` or `warning`.
    pub severity: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub message: String,
}

impl ContactNoteIssue {
    #[must_use]
    pub fn new(
        code: &str,
        severity: &'static str,
        key: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.to_string(),
            severity,
            key: key.map(str::to_string),
            message: message.into(),
        }
    }

    fn error(code: &str, key: Option<&str>, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            severity: "error",
            key: key.map(str::to_string),
            message: message.into(),
        }
    }

    fn warning(code: &str, key: Option<&str>, message: impl Into<String>) -> Self {
        Self {
            severity: "warning",
            ..Self::error(code, key, message)
        }
    }
}

/// A contact read from a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContactNote {
    pub format: ContactNoteFormat,
    pub record: ContactRecord,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<ContactNoteIssue>,
}

/// A parsed VCF Contacts key: `KEY[index:TYPE].SUBKEY`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct VcfKey {
    key: String,
    index: Option<u32>,
    types: Option<String>,
    subkey: Option<String>,
}

fn parse_vcf_key(input: &str) -> Result<Option<VcfKey>, String> {
    let (main, subkey) = match input.find('.') {
        Some(dot) if !input[..dot].contains('[') || input[..dot].contains(']') => {
            (&input[..dot], Some(input[dot + 1..].to_string()))
        }
        _ => match input.find("].") {
            Some(close) => (&input[..=close], Some(input[close + 2..].to_string())),
            None => (input, None),
        },
    };
    let (key, bracket) = match main.find('[') {
        Some(open) => {
            let Some(close) = main[open..].find(']').map(|close| open + close) else {
                return Err(format!("`{input}` has an unclosed `[`"));
            };
            (&main[..open], Some(&main[open + 1..close]))
        }
        None => (main, None),
    };
    let is_vcard = !key.is_empty()
        && key.starts_with(|character: char| character.is_ascii_uppercase())
        && key.chars().all(|character| {
            character.is_ascii_uppercase() || character.is_ascii_digit() || character == '-'
        })
        && (VCF_KEYS.contains(&key) || key.starts_with("X-"));
    if !is_vcard {
        return Ok(None);
    }
    let (index, types) = match bracket {
        Some(content) => match content.split_once(':') {
            Some((index, types)) => (
                Some(
                    index
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| format!("`{input}` has an invalid index `{index}`"))?,
                ),
                Some(types.to_string()).filter(|types| !types.is_empty()),
            ),
            None => (
                None,
                Some(content.to_string()).filter(|types| !types.is_empty()),
            ),
        },
        None => (None, None),
    };
    Ok(Some(VcfKey {
        key: key.to_string(),
        index,
        types,
        subkey: subkey.filter(|subkey| !subkey.is_empty()),
    }))
}

/// Which format the keys of a frontmatter use, if any.
#[must_use]
pub fn contact_note_format(frontmatter: &[(String, Value)]) -> Option<ContactNoteFormat> {
    let vcf = frontmatter.iter().any(|(key, _)| match parse_vcf_key(key) {
        Ok(found) => found.is_some(),
        Err(_) => key.starts_with(|character: char| character.is_ascii_uppercase()),
    });
    if vcf {
        return Some(ContactNoteFormat::VcfContacts);
    }
    frontmatter
        .iter()
        .any(|(key, _)| NATIVE_CONTACT_KEYS.contains(&key.as_str()))
        .then_some(ContactNoteFormat::Native)
}

fn has_tag(frontmatter: &[(String, Value)], body: &str, tag: &str) -> bool {
    let in_tags = frontmatter
        .iter()
        .filter(|(key, _)| key == "tags" || key == "tag")
        .flat_map(|(_, value)| match value {
            Value::String(text) => text
                .split([',', ' '])
                .map(str::to_string)
                .collect::<Vec<_>>(),
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        })
        .any(|candidate| {
            candidate
                .trim()
                .trim_start_matches('#')
                .eq_ignore_ascii_case(tag)
        });
    in_tags
        || body.split_whitespace().any(|word| {
            word.strip_prefix('#')
                .is_some_and(|word| word.eq_ignore_ascii_case(tag))
        })
}

/// Whether the frontmatter says `type: person`, the person schema's marker
/// (case-insensitive; a list containing `person` counts).
#[must_use]
pub fn is_person_note(frontmatter: &[(String, Value)]) -> bool {
    frontmatter
        .iter()
        .filter(|(key, _)| key == "type")
        .flat_map(|(_, value)| strings(value))
        .any(|value| value.eq_ignore_ascii_case("person"))
}

/// Whether a note is a contact: it is a person note (`type: person`), it is
/// in the contacts folder and carries contact keys of either format, or it
/// is anywhere and carries VCF Contacts keys or the contact tag together
/// with native contact keys.
#[must_use]
pub fn is_contact_note(
    config: &ContactsConfig,
    path: &str,
    frontmatter: &[(String, Value)],
    body: &str,
) -> bool {
    if is_person_note(frontmatter) {
        return true;
    }
    let vcf = frontmatter
        .iter()
        .any(|(key, _)| matches!(parse_vcf_key(key), Ok(Some(_))));
    let native = frontmatter
        .iter()
        .any(|(key, _)| NATIVE_MARKERS.contains(&key.as_str()));
    let tagged = config
        .tag_name()
        .is_some_and(|tag| has_tag(frontmatter, body, tag));
    if config.contains(path) && !config.folder_prefix().is_empty() {
        vcf || native || tagged
    } else {
        vcf || (native && tagged)
    }
}

fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::Null | Value::Object(_) => Vec::new(),
        Value::Array(items) => items.iter().flat_map(strings).collect(),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![text.to_string()]
            }
        }
        Value::Number(number) => vec![number.to_string()],
        Value::Bool(flag) => vec![flag.to_string()],
    }
}

fn one(value: &Value) -> Option<String> {
    strings(value).into_iter().next()
}

fn single_or_list(values: &[String]) -> Value {
    match values {
        [] => Value::Null,
        [single] => Value::String(single.clone()),
        many => Value::Array(many.iter().cloned().map(Value::String).collect()),
    }
}

fn types_value(types: &[String]) -> Value {
    single_or_list(types)
}

fn params_value(params: &BTreeMap<String, Vec<String>>) -> Value {
    Value::Object(
        params
            .iter()
            .map(|(name, values)| (name.clone(), single_or_list(values)))
            .collect(),
    )
}

fn native_entry(entry: &ContactValue) -> Value {
    if entry.is_plain() {
        return Value::String(entry.value.clone());
    }
    let mut object = Map::new();
    object.insert("value".to_string(), Value::String(entry.value.clone()));
    if !entry.types.is_empty() {
        object.insert("type".to_string(), types_value(&entry.types));
    }
    if let Some(pref) = entry.pref {
        object.insert("pref".to_string(), Value::from(pref));
    }
    if let Some(label) = &entry.label {
        object.insert("label".to_string(), Value::String(label.clone()));
    }
    if !entry.params.is_empty() {
        object.insert("params".to_string(), params_value(&entry.params));
    }
    Value::Object(object)
}

fn native_entries(entries: &[ContactValue]) -> Value {
    match entries {
        [] => Value::Null,
        [single] => native_entry(single),
        many => Value::Array(many.iter().map(native_entry).collect()),
    }
}

fn native_address(address: &ContactAddress) -> Value {
    let mut object = Map::new();
    for (key, value) in [
        ("street", &address.street),
        ("extended", &address.extended),
        ("po_box", &address.po_box),
        ("locality", &address.locality),
        ("region", &address.region),
        ("postal_code", &address.postal_code),
        ("country", &address.country),
    ] {
        if !value.is_empty() {
            object.insert(key.to_string(), Value::String(value.clone()));
        }
    }
    if !address.types.is_empty() {
        object.insert("type".to_string(), types_value(&address.types));
    }
    if let Some(pref) = address.pref {
        object.insert("pref".to_string(), Value::from(pref));
    }
    if let Some(label) = &address.label {
        object.insert("label".to_string(), Value::String(label.clone()));
    }
    if !address.params.is_empty() {
        object.insert("params".to_string(), params_value(&address.params));
    }
    Value::Object(object)
}

fn date_value(date: &ContactDate) -> Value {
    if date.text {
        let mut object = Map::new();
        object.insert("text".to_string(), Value::String(date.value.clone()));
        Value::Object(object)
    } else {
        Value::String(date.value.clone())
    }
}

fn avatar_value(avatar: &ContactAvatar) -> String {
    match avatar {
        ContactAvatar::Uri(uri) => uri.clone(),
        ContactAvatar::Data { media_type, bytes } => ContactAvatar::data_uri(media_type, bytes),
        ContactAvatar::Attachment(path) => format!("[[{path}]]"),
    }
}

#[allow(clippy::too_many_lines)]
fn native_keys(record: &ContactRecord) -> Vec<(String, Value)> {
    let parts = record.name_parts.clone().unwrap_or_default();
    let mut keys: Vec<(String, Value)> = vec![
        (
            "name".into(),
            record.name.clone().map_or(Value::Null, Value::String),
        ),
        ("name_prefix".into(), single_or_list(&parts.prefixes)),
        ("given_name".into(), single_or_list(&parts.given)),
        ("additional_names".into(), single_or_list(&parts.additional)),
        ("family_name".into(), single_or_list(&parts.family)),
        ("name_suffix".into(), single_or_list(&parts.suffixes)),
        ("nickname".into(), single_or_list(&record.nicknames)),
        (
            "kind".into(),
            record.kind.clone().map_or(Value::Null, Value::String),
        ),
        ("email".into(), native_entries(&record.emails)),
        ("phone".into(), native_entries(&record.phones)),
        ("url".into(), native_entries(&record.urls)),
        (
            "address".into(),
            match record.addresses.as_slice() {
                [] => Value::Null,
                [single] => native_address(single),
                many => Value::Array(many.iter().map(native_address).collect()),
            },
        ),
        (
            "birthday".into(),
            record.birthday.as_ref().map_or(Value::Null, date_value),
        ),
        (
            "anniversary".into(),
            record.anniversary.as_ref().map_or(Value::Null, date_value),
        ),
        (
            "organization".into(),
            record
                .organization
                .first()
                .cloned()
                .map_or(Value::Null, Value::String),
        ),
        (
            "department".into(),
            single_or_list(record.organization.get(1..).unwrap_or_default()),
        ),
        (
            "title".into(),
            record.title.clone().map_or(Value::Null, Value::String),
        ),
        (
            "role".into(),
            record.role.clone().map_or(Value::Null, Value::String),
        ),
        (
            "categories".into(),
            if record.categories.is_empty() {
                Value::Null
            } else {
                Value::Array(
                    record
                        .categories
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                )
            },
        ),
        (
            "members".into(),
            if record.members.is_empty() {
                Value::Null
            } else {
                Value::Array(record.members.iter().cloned().map(Value::String).collect())
            },
        ),
        (
            "avatar".into(),
            record
                .avatar
                .as_ref()
                .map_or(Value::Null, |avatar| Value::String(avatar_value(avatar))),
        ),
        (
            "uid".into(),
            record.uid.clone().map_or(Value::Null, Value::String),
        ),
        (
            "vcard".into(),
            if record.extensions.is_empty() {
                Value::Null
            } else {
                Value::Array(
                    record
                        .extensions
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                )
            },
        ),
    ];
    keys.retain(|(_, value)| !value.is_null());
    keys
}

fn vcf_type_list(types: &[String], pref: Option<u8>) -> Option<String> {
    let mut list: Vec<String> = types
        .iter()
        .map(|value| value.to_ascii_uppercase())
        .collect();
    if pref == Some(1) {
        list.push("PREF".to_string());
    }
    (!list.is_empty()).then(|| list.join(","))
}

/// Upstream's `indexIfKeysExist`: a key already present gets the lowest free
/// index, inside its brackets or before its dot.
fn vcf_unique_key(
    taken: &[(String, Value)],
    key: &str,
    types: Option<&str>,
    subkey: Option<&str>,
) -> String {
    let render = |index: Option<u32>| -> String {
        let bracket = match (index, types) {
            (None, None) => String::new(),
            (None, Some(types)) => format!("[{types}]"),
            (Some(index), types) => format!("[{index}:{}]", types.unwrap_or("")),
        };
        match subkey {
            Some(subkey) => format!("{key}{bracket}.{subkey}"),
            None => format!("{key}{bracket}"),
        }
    };
    let exists = |candidate: &str| {
        taken.iter().any(|(existing, _)| {
            existing == candidate
                || subkey.is_some()
                    && existing.rsplit_once('.').is_some_and(|(head, _)| {
                        candidate
                            .rsplit_once('.')
                            .is_some_and(|(other, _)| head == other)
                    })
        })
    };
    let mut candidate = render(None);
    let mut index = 1;
    while exists(&candidate) {
        candidate = render(Some(index));
        index += 1;
    }
    candidate
}

#[allow(clippy::too_many_lines)]
fn vcf_keys(record: &ContactRecord, losses: &mut Vec<ContactLoss>) -> Vec<(String, Value)> {
    let mut keys: Vec<(String, Value)> = Vec::new();
    let raw = |text: &str| Value::String(escape_text(text));
    let join = |values: &[String]| {
        values
            .iter()
            .map(|value| escape_text(value))
            .collect::<Vec<_>>()
            .join(",")
    };
    if let Some(parts) = &record.name_parts {
        for (subkey, values) in [
            ("PREFIX", &parts.prefixes),
            ("GN", &parts.given),
            ("MN", &parts.additional),
            ("FN", &parts.family),
            ("SUFFIX", &parts.suffixes),
        ] {
            if !values.is_empty() {
                keys.push((format!("N.{subkey}"), Value::String(join(values))));
            }
        }
    }
    if let Some(name) = &record.name {
        keys.push(("FN".into(), raw(name)));
    }
    let push_typed = |keys: &mut Vec<(String, Value)>,
                      property: &str,
                      entry: &ContactValue,
                      losses: &mut Vec<ContactLoss>| {
        let types = vcf_type_list(&entry.types, entry.pref);
        if entry.pref.is_some_and(|pref| pref != 1) {
            losses.push(ContactLoss::new(
                property,
                "a preference other than 1 has no VCF Contacts key",
            ));
        }
        if entry.label.is_some() {
            losses.push(ContactLoss::new(
                property,
                "custom labels have no VCF Contacts key",
            ));
        }
        if !entry.params.is_empty() {
            losses.push(ContactLoss::new(
                property,
                "parameters other than TYPE have no VCF Contacts key",
            ));
        }
        let key = vcf_unique_key(keys, property, types.as_deref(), None);
        let value = if property == "URL" {
            entry.value.clone()
        } else {
            escape_text(&entry.value)
        };
        keys.push((key, Value::String(value)));
    };
    for entry in &record.emails {
        push_typed(&mut keys, "EMAIL", entry, losses);
    }
    for entry in &record.phones {
        push_typed(&mut keys, "TEL", entry, losses);
    }
    if let Some(date) = &record.birthday {
        keys.push(("BDAY".into(), Value::String(date.value.clone())));
        if date.text {
            losses.push(ContactLoss::new(
                "BDAY",
                "a text birthday is written as a plain value",
            ));
        }
    }
    for entry in &record.urls {
        push_typed(&mut keys, "URL", entry, losses);
    }
    if !record.organization.is_empty() {
        let value = record
            .organization
            .iter()
            .map(|part| escape_text(part))
            .collect::<Vec<_>>()
            .join(";");
        keys.push(("ORG".into(), Value::String(value)));
    }
    if let Some(title) = &record.title {
        keys.push(("TITLE".into(), raw(title)));
    }
    if let Some(role) = &record.role {
        keys.push(("ROLE".into(), raw(role)));
    }
    if let Some(avatar) = &record.avatar {
        if matches!(avatar, ContactAvatar::Attachment(_)) {
            losses.push(ContactLoss::new(
                "PHOTO",
                "VCF Contacts shows only URL and data: URI avatars",
            ));
        }
        keys.push(("PHOTO".into(), Value::String(avatar_value(avatar))));
    }
    for address in &record.addresses {
        if address.pref.is_some_and(|pref| pref != 1)
            || address.label.is_some()
            || !address.params.is_empty()
        {
            losses.push(ContactLoss::new(
                "ADR",
                "labels, preferences other than 1, and parameters have no VCF Contacts key",
            ));
        }
        let types = vcf_type_list(&address.types, address.pref);
        let first = vcf_unique_key(&keys, "ADR", types.as_deref(), Some("STREET"));
        let prefix = first
            .rsplit_once('.')
            .map_or(first.clone(), |(head, _)| head.to_string());
        for (subkey, value) in ADR_SUBKEYS.iter().zip(address.components()) {
            if !value.is_empty() {
                keys.push((
                    format!("{prefix}.{subkey}"),
                    Value::String(escape_text(value)),
                ));
            }
        }
    }
    if !record.nicknames.is_empty() {
        keys.push(("NICKNAME".into(), Value::String(join(&record.nicknames))));
    }
    if let Some(kind) = &record.kind {
        keys.push(("KIND".into(), Value::String(kind.clone())));
    }
    if let Some(date) = &record.anniversary {
        keys.push(("ANNIVERSARY".into(), Value::String(date.value.clone())));
    }
    if !record.categories.is_empty() {
        keys.push(("CATEGORIES".into(), Value::String(join(&record.categories))));
    }
    for member in &record.members {
        let key = vcf_unique_key(&keys, "MEMBER", None, None);
        keys.push((key, Value::String(member.clone())));
    }
    for extension in &record.extensions {
        let parsed = Document::parse(format!("{extension}\r\n"));
        let Some(line) = parsed
            .lines()
            .first()
            .filter(|_| parsed.diagnostics().is_empty())
        else {
            losses.push(ContactLoss::new(
                extension.as_str(),
                "not a vCard content line",
            ));
            continue;
        };
        if line.group.is_some() {
            losses.push(ContactLoss::new(
                &line.name,
                "the vCard group has no VCF Contacts key",
            ));
        }
        if line.params.iter().any(|param| param.name != "TYPE") {
            losses.push(ContactLoss::new(
                &line.name,
                "parameters other than TYPE have no VCF Contacts key",
            ));
        }
        let types: Vec<String> = line
            .params
            .iter()
            .filter(|param| param.name == "TYPE")
            .flat_map(|param| param.values.clone())
            .collect();
        let types = (!types.is_empty()).then(|| types.join(","));
        let key = vcf_unique_key(&keys, &line.name, types.as_deref(), None);
        keys.push((key, Value::String(line.value.clone())));
    }
    if let Some(uid) = &record.uid {
        keys.push(("UID".into(), Value::String(uid.clone())));
    }
    keys.push(("VERSION".into(), Value::String("4.0".into())));
    keys
}

/// Render `record` as note frontmatter keys (in writing order) and the body
/// of a new note, in `format`, with what the format could not carry.
#[must_use]
pub fn contact_to_note(
    record: &ContactRecord,
    config: &ContactsConfig,
    format: ContactNoteFormat,
) -> (Vec<(String, Value)>, String, Vec<ContactLoss>) {
    let mut losses = Vec::new();
    let mut keys = match format {
        ContactNoteFormat::Native => native_keys(record),
        ContactNoteFormat::VcfContacts => vcf_keys(record, &mut losses),
    };
    for field in &config.default_fields {
        if !keys.iter().any(|(key, _)| key == field) {
            keys.push((field.clone(), Value::String(String::new())));
        }
    }
    let note = record.note.as_deref().map_or_default(str::trim_end);
    let body = match format {
        ContactNoteFormat::Native => {
            if let Some(tag) = config.tag_name() {
                keys.push((
                    "tags".into(),
                    Value::Array(vec![Value::String(tag.to_string())]),
                ));
            }
            if note.is_empty() {
                format!("## {}\n", config.notes_heading)
            } else {
                format!("## {}\n\n{note}\n", config.notes_heading)
            }
        }
        ContactNoteFormat::VcfContacts => {
            let hashtags: Vec<String> = config
                .tag_name()
                .map(str::to_string)
                .into_iter()
                .chain(record.categories.iter().cloned())
                .map(|tag| format!("#{}", tag.split_whitespace().collect::<Vec<_>>().join("-")))
                .collect();
            let mut body = format!("#### {}\n", config.notes_heading);
            if !note.is_empty() {
                body.push_str(note);
                body.push('\n');
            }
            if !hashtags.is_empty() {
                body.push('\n');
                body.push_str(&hashtags.join(" "));
                body.push('\n');
            }
            body
        }
    };
    (keys, body, losses)
}

fn heading_level(line: &str) -> Option<(usize, &str)> {
    let hashes = line
        .chars()
        .take_while(|character| *character == '#')
        .count();
    (1..=6)
        .contains(&hashes)
        .then(|| &line[hashes..])
        .filter(|rest| rest.starts_with(' ') || rest.is_empty())
        .map(|rest| (hashes, rest.trim()))
}

/// The byte range of the text under the notes heading, without trailing
/// hashtag-only lines, and the heading's level.
fn notes_section(body: &str, heading: &str) -> Option<(std::ops::Range<usize>, usize)> {
    let mut offset = 0;
    let mut start = None;
    let mut level = 0;
    let mut end = body.len();
    let mut in_fence = false;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_end();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
        }
        if !in_fence {
            if let Some((hashes, text)) = heading_level(trimmed) {
                if start.is_some() && hashes <= level {
                    end = offset;
                    break;
                }
                if start.is_none() && text.eq_ignore_ascii_case(heading.trim()) {
                    start = Some(offset + line.len());
                    level = hashes;
                }
            }
        }
        offset += line.len();
    }
    let start = start?;
    let section = &body[start..end];
    let mut kept = section.len();
    for line in section
        .split_inclusive('\n')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let trimmed = line.trim();
        let hashtags_only = !trimmed.is_empty()
            && trimmed
                .split_whitespace()
                .all(|word| word.len() > 1 && word.starts_with('#'));
        if trimmed.is_empty() || hashtags_only {
            kept -= line.len();
        } else {
            break;
        }
    }
    Some((start..start + kept, level))
}

/// Replace the text under the notes heading with `note`, keeping everything
/// else; a missing section is appended when `note` is not empty.
#[must_use]
pub fn replace_notes_section(body: &str, heading: &str, level: usize, note: &str) -> String {
    let note = note.trim();
    match notes_section(body, heading) {
        Some((range, _)) => {
            let current = body[range.clone()].trim();
            if current == note {
                return body.to_string();
            }
            let mut out = String::with_capacity(body.len() + note.len());
            out.push_str(&body[..range.start]);
            let leading_blank = body[range.clone()].starts_with('\n');
            if !note.is_empty() {
                if leading_blank {
                    out.push('\n');
                }
                out.push_str(note);
                out.push('\n');
            }
            out.push_str(&body[range.end..]);
            out
        }
        None if note.is_empty() => body.to_string(),
        None => {
            let mut out = body.trim_end().to_string();
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&"#".repeat(level.clamp(1, 6)));
            out.push(' ');
            out.push_str(heading);
            out.push_str("\n\n");
            out.push_str(note);
            out.push('\n');
            out
        }
    }
}

/// The note text under the configured notes heading.
#[must_use]
pub fn notes_text(body: &str, heading: &str) -> Option<String> {
    let (range, _) = notes_section(body, heading)?;
    let text = body[range].trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn entry_from_native(
    key: &str,
    value: &Value,
    issues: &mut Vec<ContactNoteIssue>,
) -> Option<ContactValue> {
    match value {
        Value::String(text) if !text.trim().is_empty() => Some(ContactValue::plain(text.trim())),
        Value::Number(number) => {
            issues.push(ContactNoteIssue::warning(
                "number-value",
                Some(key),
                format!(
                    "`{key}` value {number} is a number; quote it to keep leading zeros and `+`"
                ),
            ));
            Some(ContactValue::plain(number.to_string()))
        }
        Value::Object(object) => {
            let value = object.get("value").and_then(one)?;
            let types = object.get("type").map_or_default(strings);
            let pref = object
                .get("pref")
                .and_then(|pref| {
                    pref.as_u64()
                        .or_else(|| pref.as_str().and_then(|text| text.parse().ok()))
                })
                .and_then(|pref| u8::try_from(pref).ok());
            Some(ContactValue {
                value,
                types: types
                    .into_iter()
                    .map(|value| value.to_ascii_lowercase())
                    .collect(),
                pref,
                label: object.get("label").and_then(one),
                params: params_from(object.get("params")),
            })
        }
        Value::Null | Value::String(_) => None,
        other => {
            issues.push(ContactNoteIssue::error(
                "unexpected-value",
                Some(key),
                format!("`{key}` holds {other}, not text or an object with `value`"),
            ));
            None
        }
    }
}

fn params_from(value: Option<&Value>) -> BTreeMap<String, Vec<String>> {
    value.and_then(Value::as_object).map_or_default(|object| {
        object
            .iter()
            .map(|(name, values)| (name.to_ascii_uppercase(), strings(values)))
            .collect()
    })
}

fn entries_from_native(
    key: &str,
    value: &Value,
    issues: &mut Vec<ContactNoteIssue>,
) -> Vec<ContactValue> {
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| entry_from_native(key, item, issues))
            .collect(),
        other => entry_from_native(key, other, issues).into_iter().collect(),
    }
}

fn address_from_native(value: &Value) -> Option<ContactAddress> {
    let object = value.as_object()?;
    let text = |key: &str| object.get(key).and_then(one).unwrap_or_default();
    let address = ContactAddress {
        po_box: text("po_box"),
        extended: text("extended"),
        street: text("street"),
        locality: text("locality"),
        region: text("region"),
        postal_code: text("postal_code"),
        country: text("country"),
        types: object
            .get("type")
            .map_or_default(strings)
            .into_iter()
            .map(|value| value.to_ascii_lowercase())
            .collect(),
        pref: object
            .get("pref")
            .and_then(Value::as_u64)
            .and_then(|pref| u8::try_from(pref).ok()),
        label: object.get("label").and_then(one),
        params: params_from(object.get("params")),
    };
    (!address.is_empty()).then_some(address)
}

fn date_from(value: &Value) -> Option<ContactDate> {
    match value {
        Value::Object(object) => object.get("text").and_then(one).map(|text| ContactDate {
            value: text,
            text: true,
        }),
        other => one(other).map(|value| ContactDate {
            value: normalize_date(&value),
            text: false,
        }),
    }
}

fn normalize_date(value: &str) -> String {
    if value.contains(['T', 't']) {
        return value.to_string();
    }
    PartialDate::parse(value).map_or_else(|| value.to_string(), iso_date)
}

fn avatar_from(value: &str) -> Option<ContactAvatar> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value.starts_with("data:") {
        return ContactAvatar::from_data_uri(value)
            .or_else(|| Some(ContactAvatar::Uri(value.to_string())));
    }
    if let Some(inner) = value
        .strip_prefix("![[")
        .or_else(|| value.strip_prefix("[["))
    {
        let target = inner.trim_end_matches("]]");
        let target = target.split('|').next().unwrap_or(target);
        return Some(ContactAvatar::Attachment(target.to_string()));
    }
    if value.contains("://") {
        return Some(ContactAvatar::Uri(value.to_string()));
    }
    Some(ContactAvatar::Attachment(value.to_string()))
}

fn native_record(
    frontmatter: &[(String, Value)],
    issues: &mut Vec<ContactNoteIssue>,
) -> ContactRecord {
    let get = |key: &str| {
        frontmatter
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };
    let list = |key: &str| get(key).map_or_default(strings);
    let mut record = ContactRecord {
        uid: get("uid").and_then(one),
        kind: get("kind")
            .and_then(one)
            .map(|kind| kind.to_ascii_lowercase()),
        name: get("name").and_then(one),
        nicknames: list("nickname"),
        title: get("title").and_then(one),
        role: get("role").and_then(one),
        categories: list("categories"),
        members: list("members"),
        extensions: list("vcard"),
        ..ContactRecord::default()
    };
    let parts = NameParts {
        family: list("family_name"),
        given: list("given_name"),
        additional: list("additional_names"),
        prefixes: list("name_prefix"),
        suffixes: list("name_suffix"),
    };
    if !parts.is_empty() {
        record.name_parts = Some(parts);
    }
    for (key, target) in [
        ("email", &mut record.emails),
        ("phone", &mut record.phones),
        ("url", &mut record.urls),
    ] {
        if let Some(value) = get(key) {
            *target = entries_from_native(key, value, issues);
        }
    }
    // The person schema's further addresses.
    if let Some(value) = get(PERSON_EMAILS_KEY) {
        for entry in entries_from_native(PERSON_EMAILS_KEY, value, issues) {
            if !record.emails.iter().any(|email| email.value == entry.value) {
                record.emails.push(entry);
            }
        }
    }
    if let Some(value) = get("address") {
        record.addresses = match value {
            Value::Array(items) => items.iter().filter_map(address_from_native).collect(),
            Value::String(text) if !text.trim().is_empty() => vec![ContactAddress {
                street: text.trim().to_string(),
                ..ContactAddress::default()
            }],
            other => address_from_native(other).into_iter().collect(),
        };
    }
    record.birthday = get("birthday").and_then(date_from);
    record.anniversary = get("anniversary").and_then(date_from);
    if let Some(organization) = get("organization").and_then(one) {
        record.organization.push(organization);
        record.organization.extend(list("department"));
    }
    record.avatar = get("avatar")
        .and_then(one)
        .and_then(|value| avatar_from(&value));
    record
}

#[allow(clippy::too_many_lines)]
fn vcf_record(
    frontmatter: &[(String, Value)],
    issues: &mut Vec<ContactNoteIssue>,
) -> ContactRecord {
    let mut record = ContactRecord::default();
    let mut parsed: Vec<(VcfKey, &str, String)> = Vec::new();
    for (key, value) in frontmatter {
        match parse_vcf_key(key) {
            Ok(Some(parsed_key)) => {
                let Some(text) = one(value) else { continue };
                if value.is_number() {
                    issues.push(ContactNoteIssue::warning(
                        "number-value",
                        Some(key),
                        format!("`{key}` is a number; quote it to keep leading zeros and `+`"),
                    ));
                }
                parsed.push((parsed_key, key.as_str(), text));
            }
            Ok(None) => {}
            Err(message) => {
                issues.push(ContactNoteIssue::error("malformed-key", Some(key), message));
            }
        }
    }
    let types_of = |key: &VcfKey| -> (Vec<String>, Option<u8>) {
        let mut types = Vec::new();
        let mut pref = None;
        for value in key.types.as_deref().unwrap_or("").split(',') {
            let value = value.trim().to_ascii_lowercase();
            if value == "pref" {
                pref = Some(1);
            } else if !value.is_empty() {
                types.push(value);
            }
        }
        (types, pref)
    };
    let mut parts = NameParts::default();
    let mut addresses: Vec<(String, ContactAddress)> = Vec::new();
    for (key, raw_key, text) in &parsed {
        let unescaped = || unescape_text(text);
        let split = |text: &str| -> Vec<String> {
            split_unescaped(text, ',')
                .into_iter()
                .map(|part| unescape_text(part).trim().to_string())
                .filter(|part| !part.is_empty())
                .collect()
        };
        match (key.key.as_str(), key.subkey.as_deref()) {
            ("N", Some(subkey)) => match N_SUBKEYS.iter().position(|name| name == &subkey) {
                Some(0) => parts.family = split(text),
                Some(1) => parts.given = split(text),
                Some(2) => parts.additional = split(text),
                Some(3) => parts.prefixes = split(text),
                Some(4) => parts.suffixes = split(text),
                _ => issues.push(ContactNoteIssue::warning(
                    "unknown-subkey",
                    Some(raw_key),
                    format!("`{raw_key}` is not a part of N"),
                )),
            },
            ("ADR", Some(subkey)) => {
                let group = raw_key
                    .rsplit_once('.')
                    .map_or(String::new(), |(head, _)| head.to_string());
                let position = addresses
                    .iter()
                    .position(|(existing, _)| *existing == group);
                let position = position.unwrap_or_else(|| {
                    let (types, pref) = types_of(key);
                    addresses.push((
                        group.clone(),
                        ContactAddress {
                            types,
                            pref,
                            ..ContactAddress::default()
                        },
                    ));
                    addresses.len() - 1
                });
                match ADR_SUBKEYS.iter().position(|name| name == &subkey) {
                    Some(index) => {
                        if let Some(slot) = addresses[position].1.component_mut(index) {
                            *slot = unescaped();
                        }
                    }
                    None => issues.push(ContactNoteIssue::warning(
                        "unknown-subkey",
                        Some(raw_key),
                        format!("`{raw_key}` is not a part of ADR"),
                    )),
                }
            }
            ("FN", None) => record.name = Some(unescaped()),
            ("UID", None) => record.uid = Some(text.clone()),
            ("KIND", None) => record.kind = Some(text.to_ascii_lowercase()),
            ("VERSION", None) => {}
            ("NICKNAME", None) => record.nicknames.extend(split(text)),
            ("EMAIL" | "TEL" | "URL", None) => {
                let (types, pref) = types_of(key);
                let entry = ContactValue {
                    value: if key.key == "URL" {
                        text.clone()
                    } else {
                        unescaped()
                    },
                    types,
                    pref,
                    ..ContactValue::default()
                };
                match key.key.as_str() {
                    "EMAIL" => record.emails.push(entry),
                    "TEL" => record.phones.push(entry),
                    _ => record.urls.push(entry),
                }
            }
            ("BDAY", None) => {
                record.birthday = Some(ContactDate {
                    value: normalize_date(text),
                    text: false,
                });
            }
            ("ANNIVERSARY", None) => {
                record.anniversary = Some(ContactDate {
                    value: normalize_date(text),
                    text: false,
                });
            }
            ("ORG", None) => {
                record.organization = split_unescaped(text, ';')
                    .into_iter()
                    .map(unescape_text)
                    .collect();
                while record.organization.last().is_some_and(String::is_empty) {
                    record.organization.pop();
                }
            }
            ("TITLE", None) => record.title = Some(unescaped()),
            ("ROLE", None) => record.role = Some(unescaped()),
            ("CATEGORIES", None) => record.categories.extend(split(text)),
            ("MEMBER", None) => record.members.push(text.clone()),
            ("PHOTO", None) => record.avatar = avatar_from(text),
            ("NOTE", None) => record.note = Some(unescaped()),
            (property, None) => {
                let mut line = property.to_string();
                if let Some(types) = &key.types {
                    line.push_str(";TYPE=");
                    line.push_str(types);
                }
                line.push(':');
                line.push_str(text);
                record.extensions.push(line);
            }
            (_, Some(_)) => issues.push(ContactNoteIssue::warning(
                "unknown-subkey",
                Some(raw_key),
                format!("`{raw_key}` has a sub-key, which only N and ADR take"),
            )),
        }
    }
    if !parts.is_empty() {
        record.name_parts = Some(parts);
    }
    record.addresses = addresses
        .into_iter()
        .map(|(_, address)| address)
        .filter(|address| !address.is_empty())
        .collect();
    record
}

/// Read a contact from a note's ordered frontmatter and body.
#[must_use]
pub fn contact_from_note(
    frontmatter: &[(String, Value)],
    body: &str,
    config: &ContactsConfig,
) -> ContactNote {
    let mut issues = Vec::new();
    let format = contact_note_format(frontmatter).unwrap_or(config.format);
    let mut record = match format {
        ContactNoteFormat::Native => native_record(frontmatter, &mut issues),
        ContactNoteFormat::VcfContacts => vcf_record(frontmatter, &mut issues),
    };
    if format == ContactNoteFormat::VcfContacts
        && frontmatter
            .iter()
            .any(|(key, _)| NATIVE_MARKERS.contains(&key.as_str()))
    {
        issues.push(ContactNoteIssue::warning(
            "mixed-formats",
            None,
            "the note has both VCF Contacts keys and native contact keys; the native keys are ignored",
        ));
    }
    if let Some(note) = notes_text(body, &config.notes_heading) {
        record.note = Some(note);
    }
    ContactNote {
        format,
        record,
        issues,
    }
}

/// What person-note matching compares: a note's email addresses and names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersonKeys {
    /// Lower-cased addresses without `mailto:`.
    pub emails: Vec<String>,
    /// The formatted name, the structured name, and its given and family
    /// names alone, as written.
    pub names: Vec<String>,
}

/// The email addresses and names of a note for matching people: the
/// person schema's `email`, `emails` and `mail`, and the contact record of
/// either key format (`EMAIL[HOME]`, `FN`, `N.GN`, …), whether or not the
/// note counts as a contact.
#[must_use]
pub fn person_keys(frontmatter: &[(String, Value)]) -> PersonKeys {
    let mut issues = Vec::new();
    let mut record = match contact_note_format(frontmatter) {
        Some(ContactNoteFormat::VcfContacts) => vcf_record(frontmatter, &mut issues),
        _ => native_record(frontmatter, &mut issues),
    };
    if let Some((key, value)) = frontmatter.iter().find(|(key, _)| key == "mail") {
        record
            .emails
            .extend(entries_from_native(key, value, &mut issues));
    }
    let mut keys = PersonKeys::default();
    for email in &record.emails {
        let email = email.value.trim();
        let email = email
            .strip_prefix("mailto:")
            .or_else(|| email.strip_prefix("MAILTO:"))
            .unwrap_or(email)
            .to_lowercase();
        if !email.is_empty() && !keys.emails.contains(&email) {
            keys.emails.push(email);
        }
    }
    let parts = record.name_parts.clone().unwrap_or_default();
    let given_family = parts
        .given
        .iter()
        .chain(&parts.family)
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    for name in [
        record.name.unwrap_or_default(),
        parts.joined(),
        given_family,
    ] {
        let name = name.trim();
        if !name.is_empty() && !keys.names.iter().any(|known| known == name) {
            keys.names.push(name.to_string());
        }
    }
    keys
}

/// The frontmatter edits that make `existing` carry `keys` in `format`: set
/// every new key whose value differs, remove the format's contact keys that
/// are no longer present. Other keys are left alone.
#[must_use]
pub fn merge_note_keys(
    existing: &[(String, Value)],
    keys: &[(String, Value)],
    format: ContactNoteFormat,
) -> Vec<(String, Option<Value>)> {
    let owned = |key: &str| match format {
        ContactNoteFormat::Native => NATIVE_CONTACT_KEYS.contains(&key) || key == PERSON_EMAILS_KEY,
        ContactNoteFormat::VcfContacts => matches!(parse_vcf_key(key), Ok(Some(_))),
    };
    let mut changes = Vec::new();
    for (key, _) in existing {
        if owned(key) && !keys.iter().any(|(new, _)| new == key) && key != "tags" {
            changes.push((key.clone(), None));
        }
    }
    for (key, value) in keys {
        if key == "tags" {
            continue;
        }
        let current = existing
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value);
        if current != Some(value) {
            changes.push((key.clone(), Some(value.clone())));
        }
    }
    changes
}

fn valid_email(value: &str) -> bool {
    let value = value.trim().trim_start_matches("mailto:");
    match value.split_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && !domain.is_empty()
                && !value.contains(char::is_whitespace)
                && !domain.starts_with('.')
        }
        None => false,
    }
}

/// Problems with a contact note that do not depend on other notes.
#[must_use]
pub fn validate_contact_note(note: &ContactNote) -> Vec<ContactNoteIssue> {
    let mut issues = note.issues.clone();
    let record = &note.record;
    let email_key = match note.format {
        ContactNoteFormat::Native => "email",
        ContactNoteFormat::VcfContacts => "EMAIL",
    };
    if record.display_name().is_none() {
        issues.push(ContactNoteIssue::error(
            "missing-name",
            None,
            "the contact has no name, organization, or email address",
        ));
    }
    if record
        .uid
        .as_deref()
        .is_none_or(|uid| uid.trim().is_empty())
    {
        issues.push(ContactNoteIssue::warning(
            "missing-uid",
            None,
            "the contact has no UID; exports cannot be matched on re-import",
        ));
    }
    for email in &record.emails {
        if !valid_email(&email.value) {
            issues.push(ContactNoteIssue::error(
                "invalid-email",
                Some(email_key),
                format!("`{}` is not an email address", email.value),
            ));
        }
    }
    for (key, date) in [
        ("birthday", &record.birthday),
        ("anniversary", &record.anniversary),
    ] {
        if let Some(date) = date.as_ref().filter(|date| !date.text) {
            // Date-times are checked by their date part.
            if PartialDate::parse(&date.value).is_none() {
                issues.push(ContactNoteIssue::error(
                    "invalid-date",
                    Some(key),
                    format!("`{}` is not a vCard date", date.value),
                ));
            }
        }
    }
    if let Some(kind) = &record.kind {
        if !matches!(kind.as_str(), "individual" | "org" | "group" | "location")
            && !kind.starts_with("x-")
        {
            issues.push(ContactNoteIssue::warning(
                "unknown-kind",
                Some("kind"),
                format!("`{kind}` is not a vCard KIND"),
            ));
        }
    }
    if !record.members.is_empty() && record.kind.as_deref() != Some("group") {
        issues.push(ContactNoteIssue::warning(
            "members-without-group",
            Some("members"),
            "only group contacts have members",
        ));
    }
    for extension in &record.extensions {
        let parsed = Document::parse(format!("{extension}\r\n"));
        if parsed.lines().len() != 1 || !parsed.diagnostics().is_empty() {
            issues.push(ContactNoteIssue::error(
                "invalid-extension",
                Some("vcard"),
                format!("`{extension}` is not a vCard content line"),
            ));
        }
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contacts::contacts_from_vcf;

    fn keys(yaml: &str) -> Vec<(String, Value)> {
        let mapping: yaml_serde::Mapping = yaml_serde::from_str(yaml).unwrap();
        mapping
            .into_iter()
            .map(|(key, value)| {
                (
                    key.as_str().unwrap().to_string(),
                    serde_json::to_value(value).unwrap(),
                )
            })
            .collect()
    }

    const FIXTURE: &str = include_str!(
        "../../../tests/fixtures/vaults/obsidian-plugins/vcf-contacts/Contacts/Ada Lovelace.md"
    );

    fn split_fixture(source: &str) -> (Vec<(String, Value)>, String) {
        let rest = source.strip_prefix("---\n").unwrap();
        let (yaml, body) = rest.split_once("\n---\n").unwrap();
        (keys(yaml), body.to_string())
    }

    #[test]
    fn parses_vcf_contacts_keys() {
        assert_eq!(
            parse_vcf_key("TEL[1:CELL]").unwrap().unwrap(),
            VcfKey {
                key: "TEL".into(),
                index: Some(1),
                types: Some("CELL".into()),
                subkey: None
            }
        );
        assert_eq!(
            parse_vcf_key("ADR[1:].STREET").unwrap().unwrap(),
            VcfKey {
                key: "ADR".into(),
                index: Some(1),
                types: None,
                subkey: Some("STREET".into())
            }
        );
        assert_eq!(
            parse_vcf_key("N.GN").unwrap().unwrap().subkey.as_deref(),
            Some("GN")
        );
        assert!(parse_vcf_key("EMAIL[HOME").is_err());
        assert_eq!(parse_vcf_key("email").unwrap(), None);
        assert_eq!(parse_vcf_key("TODO").unwrap(), None);
        assert!(parse_vcf_key("X-CUSTOM-FIELD").unwrap().is_some());
    }

    #[test]
    fn reads_the_vcf_contacts_fixture() {
        let (frontmatter, body) = split_fixture(FIXTURE);
        let config = ContactsConfig {
            tag: "Contact".into(),
            notes_heading: "Notes".into(),
            ..ContactsConfig::default()
        };
        assert!(is_contact_note(
            &config,
            "Contacts/Ada Lovelace.md",
            &frontmatter,
            &body
        ));
        assert!(is_contact_note(
            &ContactsConfig {
                folder: "Elsewhere".into(),
                ..config.clone()
            },
            "Contacts/Ada Lovelace.md",
            &frontmatter,
            &body
        ));
        let note = contact_from_note(&frontmatter, &body, &config);
        assert_eq!(note.format, ContactNoteFormat::VcfContacts);
        let record = &note.record;
        assert_eq!(record.name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(record.name_parts.as_ref().unwrap().family, ["Lovelace"]);
        assert_eq!(record.emails.len(), 2);
        assert_eq!(record.emails[1].types, ["work"]);
        assert_eq!(record.emails[1].pref, Some(1));
        assert_eq!(record.phones[0].value, "+44 20 7946 0000");
        assert_eq!(record.birthday.as_ref().unwrap().value, "1815-12-10");
        assert_eq!(record.addresses[0].locality, "London");
        assert_eq!(record.categories, ["Mathematics", "Computing"]);
        assert_eq!(record.extensions, ["X-CUSTOM-FIELD:kept as written"]);
        assert!(matches!(record.avatar, Some(ContactAvatar::Data { .. })));
        assert_eq!(
            record.note.as_deref(),
            Some("Wrote the first published algorithm.\\nSecond line of the vCard NOTE.")
        );
        assert!(
            validate_contact_note(&note).is_empty(),
            "{:?}",
            validate_contact_note(&note)
        );
    }

    #[test]
    fn vcf_contacts_keys_round_trip_and_index_duplicates() {
        let (frontmatter, body) = split_fixture(FIXTURE);
        let config = ContactsConfig::default();
        let record = contact_from_note(&frontmatter, &body, &config).record;
        let (written, new_body, losses) =
            contact_to_note(&record, &config, ContactNoteFormat::VcfContacts);
        assert!(losses.is_empty(), "{losses:?}");
        let names: Vec<&str> = written.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(
            names,
            [
                "N.PREFIX",
                "N.GN",
                "N.FN",
                "FN",
                "EMAIL[HOME]",
                "EMAIL[WORK,PREF]",
                "TEL[CELL]",
                "BDAY",
                "URL[WORK]",
                "ORG",
                "PHOTO",
                "ADR[HOME].STREET",
                "ADR[HOME].LOCALITY",
                "ADR[HOME].COUNTRY",
                "CATEGORIES",
                "X-CUSTOM-FIELD",
                "UID",
                "VERSION",
            ]
        );
        assert!(new_body.starts_with("#### Notes\n"));
        assert!(new_body.ends_with("#contact #Mathematics #Computing\n"));
        let again = contact_from_note(&written, &new_body, &config).record;
        assert_eq!(again, record);
        let twice = ContactRecord {
            phones: vec![
                ContactValue {
                    types: vec!["cell".into()],
                    ..ContactValue::plain("1")
                },
                ContactValue {
                    types: vec!["cell".into()],
                    ..ContactValue::plain("2")
                },
                ContactValue::plain("3"),
                ContactValue::plain("4"),
            ],
            addresses: vec![
                ContactAddress {
                    street: "a".into(),
                    ..ContactAddress::default()
                },
                ContactAddress {
                    street: "b".into(),
                    ..ContactAddress::default()
                },
            ],
            ..ContactRecord::default()
        };
        let (written, _, _) = contact_to_note(&twice, &config, ContactNoteFormat::VcfContacts);
        let names: Vec<&str> = written.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(
            names,
            [
                "TEL[CELL]",
                "TEL[1:CELL]",
                "TEL",
                "TEL[1:]",
                "ADR.STREET",
                "ADR[1:].STREET",
                "VERSION"
            ]
        );
        assert_eq!(
            contact_from_note(&written, "", &config)
                .record
                .addresses
                .len(),
            2
        );
    }

    #[test]
    fn native_keys_round_trip_a_full_card() {
        let text = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:urn:uuid:1\r\nFN:Ada Lovelace\r\nN:Lovelace;Ada;;Countess;\r\nNICKNAME:Ada,Enchantress\r\nEMAIL;TYPE=home:ada@example.com\r\nEMAIL;TYPE=work;PREF=1:countess@example.org\r\nTEL;VALUE=uri;TYPE=cell:tel:+44-20-7946-0000\r\nitem1.URL:https://example.org\r\nitem1.X-ABLabel:Blog\r\nADR;TYPE=home;LABEL=\"12 St James's Square\\nLondon\":;;12 St James's Square;London;;;UK\r\nBDAY:--12-10\r\nANNIVERSARY;VALUE=text:circa 1835\r\nORG:Analytical Engines;Research;Theory\r\nTITLE:Countess\r\nROLE:Mathematician\r\nCATEGORIES:a,b\r\nPHOTO:https://example.org/ada.png\r\nNOTE:Line one\\nLine two\r\nGENDER:F\r\nX-CUSTOM;X-P=1:v\r\nEND:VCARD\r\n";
        let record = contacts_from_vcf(text).cards.remove(0).record;
        let config = ContactsConfig::default();
        let (written, body, losses) = contact_to_note(&record, &config, ContactNoteFormat::Native);
        assert!(losses.is_empty());
        assert_eq!(written.first().map(|(key, _)| key.as_str()), Some("name"));
        assert_eq!(
            written
                .iter()
                .find(|(key, _)| key == "department")
                .unwrap()
                .1,
            serde_json::json!(["Research", "Theory"])
        );
        assert_eq!(
            written.iter().find(|(key, _)| key == "tags").unwrap().1,
            serde_json::json!(["contact"])
        );
        assert_eq!(body, "## Notes\n\nLine one\nLine two\n");
        let yaml = crate::frontmatter_yaml::to_string(
            &written.iter().cloned().collect::<serde_json::Map<_, _>>(),
        )
        .unwrap();
        let back = contact_from_note(&keys(&yaml), &body, &config);
        assert_eq!(back.format, ContactNoteFormat::Native);
        assert_eq!(back.record, record);
        assert!(
            validate_contact_note(&back).is_empty(),
            "{:?}",
            validate_contact_note(&back)
        );
    }

    #[test]
    fn reports_what_vcf_contacts_keys_cannot_carry() {
        let record = ContactRecord {
            name: Some("Kim".into()),
            emails: vec![ContactValue {
                label: Some("Blog".into()),
                pref: Some(3),
                ..ContactValue::plain("kim@example.com")
            }],
            extensions: vec!["item1.X-ABRELATEDNAMES:Lee".into()],
            avatar: Some(ContactAvatar::Attachment("Contacts/Avatars/Kim.png".into())),
            ..ContactRecord::default()
        };
        let (_, _, losses) = contact_to_note(
            &record,
            &ContactsConfig::default(),
            ContactNoteFormat::VcfContacts,
        );
        let properties: Vec<&str> = losses.iter().map(|loss| loss.property.as_str()).collect();
        assert_eq!(properties, ["EMAIL", "EMAIL", "PHOTO", "X-ABRELATEDNAMES"]);
    }

    #[test]
    fn validates_notes() {
        let frontmatter = keys("name: ''\nemail: not-an-address\nphone: 301234\nbirthday: 1815-13-40\nmembers: [urn:uuid:a]\nvcard: ['no colon here']\n");
        let note = contact_from_note(&frontmatter, "", &ContactsConfig::default());
        let codes: Vec<String> = validate_contact_note(&note)
            .into_iter()
            .map(|issue| issue.code)
            .collect();
        assert_eq!(
            codes,
            [
                "number-value",
                "missing-uid",
                "invalid-email",
                "invalid-date",
                "members-without-group",
                "invalid-extension"
            ]
        );
        let malformed = contact_from_note(
            &keys("FN: Kim\nEMAIL[HOME: kim@example.com\nemail: x@y.z\n"),
            "",
            &ContactsConfig::default(),
        );
        let codes: Vec<&str> = malformed
            .issues
            .iter()
            .map(|issue| issue.code.as_str())
            .collect();
        assert_eq!(codes, ["malformed-key", "mixed-formats"]);
    }

    #[test]
    fn replaces_only_the_notes_section() {
        let body = "Intro\n\n## Notes\n\nold text\n\n#contact\n\n## Meetings\n\n- 2026\n";
        let replaced = replace_notes_section(body, "Notes", 2, "new text");
        assert_eq!(
            replaced,
            "Intro\n\n## Notes\n\nnew text\n\n#contact\n\n## Meetings\n\n- 2026\n"
        );
        assert_eq!(
            replace_notes_section(&replaced, "Notes", 2, "new text"),
            replaced
        );
        assert_eq!(
            replace_notes_section("Intro\n", "Notes", 2, "added"),
            "Intro\n\n## Notes\n\nadded\n"
        );
        assert_eq!(notes_text(body, "notes").as_deref(), Some("old text"));
    }

    #[test]
    fn merges_only_contact_keys() {
        let existing = keys("name: Ada\nemail: old@example.com\nphone: '1'\nstatus: friend\n");
        let new = vec![
            ("name".to_string(), Value::String("Ada".into())),
            ("email".to_string(), Value::String("new@example.com".into())),
        ];
        assert_eq!(
            merge_note_keys(&existing, &new, ContactNoteFormat::Native),
            vec![
                ("phone".to_string(), None),
                (
                    "email".to_string(),
                    Some(Value::String("new@example.com".into()))
                )
            ]
        );
    }

    #[test]
    fn person_keys_read_both_formats_and_the_person_schema() {
        let keys = |yaml: &str| {
            let mapping: serde_json::Map<String, Value> = yaml_serde::from_str(yaml).unwrap();
            person_keys(&mapping.into_iter().collect::<Vec<_>>())
        };
        let native = keys(
            "email: [Kim@Example.com, {value: 'mailto:kim@work.example', type: work}]\nemails: [kim@old.example]\nmail: k@mail.example\nname: Kim Lee\nname_prefix: Dr.\ngiven_name: Kim\nfamily_name: Lee\ntitle: CTO\n",
        );
        assert_eq!(
            native.emails,
            [
                "kim@example.com",
                "kim@work.example",
                "kim@old.example",
                "k@mail.example"
            ]
        );
        assert_eq!(
            native.names,
            ["Kim Lee", "Dr. Kim Lee"],
            "job title is no name"
        );
        let vcf = keys(
            "FN: Alex Stone\nN.GN: Alex\nN.FN: Stone\nEMAIL[HOME]: alex@home.example\nEMAIL[1:WORK]: Alex@Work.example\n",
        );
        let mut emails = vcf.emails.clone();
        emails.sort();
        assert_eq!(emails, ["alex@home.example", "alex@work.example"]);
        assert_eq!(vcf.names, ["Alex Stone"]);
        assert_eq!(keys("status: open\n"), PersonKeys::default());
    }

    #[test]
    fn person_notes_are_contact_notes_anywhere() {
        let config = ContactsConfig::default();
        let person = vec![("type".to_string(), Value::String("Person".to_string()))];
        assert!(is_person_note(&person));
        assert!(is_contact_note(&config, "People/Kim.md", &person, ""));
        let listed = vec![("type".to_string(), serde_json::json!(["note", "person"]))];
        assert!(is_contact_note(&config, "Kim.md", &listed, ""));
        let other = vec![("type".to_string(), Value::String("event".to_string()))];
        assert!(!is_contact_note(&config, "People/Kim.md", &other, ""));
        // The person schema's `emails` are further addresses, and an update
        // puts them all under `email`.
        let frontmatter = vec![
            ("type".to_string(), Value::String("person".to_string())),
            (
                "email".to_string(),
                Value::String("a@example.com".to_string()),
            ),
            ("emails".to_string(), serde_json::json!(["b@example.com"])),
        ];
        let note = contact_from_note(&frontmatter, "", &config);
        let emails: Vec<&str> = note
            .record
            .emails
            .iter()
            .map(|email| email.value.as_str())
            .collect();
        assert_eq!(emails, ["a@example.com", "b@example.com"]);
        let (keys, _, _) = contact_to_note(&note.record, &config, ContactNoteFormat::Native);
        let changes = merge_note_keys(&frontmatter, &keys, ContactNoteFormat::Native);
        assert!(
            changes.contains(&("emails".to_string(), None)),
            "{changes:?}"
        );
        assert!(!changes.iter().any(|(key, _)| key == "type"), "{changes:?}");
    }
}
