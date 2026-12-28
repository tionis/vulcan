//! vCard 3.0/4.0 to [`ContactRecord`] and back to vCard 4.0.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::Serialize;

use super::record::{
    link_display_text, ContactAddress, ContactAvatar, ContactDate, ContactLoss, ContactRecord,
    ContactValue, NameParts,
};
use crate::pim::contentline::{
    escape_text, split_unescaped, unescape_text, ContentLine, Diagnostic, Document,
};
use crate::pim::ical::components;
use crate::pim::vcard::PartialDate;

/// One card read from a `.vcf` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParsedCard {
    /// 1-based line of its `BEGIN:VCARD`.
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub record: ContactRecord,
    /// What the record could not carry.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub losses: Vec<ContactLoss>,
    /// Problems with the card that lose nothing, such as a missing `FN`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// The card's content lines, unfolded and in order, for a derived UID.
    #[serde(skip)]
    pub fingerprint: String,
}

/// Every card of a `.vcf` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VcfParse {
    pub cards: Vec<ParsedCard>,
    /// Lines that could not be read, and text outside any card.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Diagnostic>,
}

/// Read every `VCARD` in `text`. Never fails: malformed lines become
/// diagnostics, and a card with problems is still read as far as it goes.
#[must_use]
pub fn contacts_from_vcf(text: &str) -> VcfParse {
    let document = Document::parse(text);
    let (roots, mut diagnostics) = components(&document);
    diagnostics.extend(document.diagnostics().iter().cloned());
    let mut cards = Vec::new();
    for root in &roots {
        let line = document.lines()[root.begin].line;
        if root.name != "VCARD" {
            diagnostics.push(Diagnostic {
                line,
                message: format!("top-level `{}` is not a VCARD", root.name),
            });
            continue;
        }
        if root.end.is_none() {
            diagnostics.push(Diagnostic {
                line,
                message: "`BEGIN:VCARD` is never closed".to_string(),
            });
        }
        let lines: Vec<&ContentLine> = root
            .property_lines(&document)
            .map(|(_, line)| line)
            .collect();
        cards.push(read_card(line, &lines));
    }
    if roots.is_empty() && !text.trim().is_empty() {
        diagnostics.push(Diagnostic {
            line: 1,
            message: "no `BEGIN:VCARD` found".to_string(),
        });
    }
    diagnostics.sort_by_key(|diagnostic| diagnostic.line);
    diagnostics.dedup();
    VcfParse { cards, diagnostics }
}

/// A stable `urn:uuid:` for a card without a `UID`, derived from its content
/// so that importing the same card twice gives the same identity.
#[must_use]
pub fn derived_uid(fingerprint: &str) -> String {
    let hash = blake3::hash(fingerprint.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&hash.as_bytes()[..16]);
    // RFC 9562 version 8 (custom), RFC 4122 variant.
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// A property's value decoded from any transfer encoding, or why it cannot be.
fn decoded_value(line: &ContentLine) -> Result<String, String> {
    let encoding = line
        .param_value("ENCODING")
        .map(str::to_ascii_uppercase)
        .or_else(|| {
            line.has_param_value("TYPE", "QUOTED-PRINTABLE")
                .then(|| "QUOTED-PRINTABLE".to_string())
        });
    let charset = line
        .param_value("CHARSET")
        .map_or_else(|| "UTF-8".to_string(), str::to_ascii_uppercase);
    let bytes = match encoding.as_deref() {
        Some("QUOTED-PRINTABLE") => decode_quoted_printable(&line.value)
            .ok_or_else(|| "malformed QUOTED-PRINTABLE value".to_string())?,
        None | Some("8BIT" | "7BIT") => line.value.clone().into_bytes(),
        Some(other) => return Err(format!("unsupported ENCODING `{other}` on a text value")),
    };
    match charset.as_str() {
        "UTF-8" | "UTF8" | "US-ASCII" | "ASCII" => {
            String::from_utf8(bytes).map_err(|_| "value is not valid UTF-8".to_string())
        }
        "ISO-8859-1" | "LATIN1" => Ok(bytes.iter().map(|&byte| char::from(byte)).collect()),
        _ if bytes.is_ascii() => Ok(String::from_utf8(bytes).unwrap_or_default()),
        other => Err(format!("unsupported CHARSET `{other}`")),
    }
}

fn decode_quoted_printable(value: &str) -> Option<Vec<u8>> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'=' {
            let hex = bytes.get(index + 1..index + 3)?;
            let text = std::str::from_utf8(hex).ok()?;
            output.push(u8::from_str_radix(text, 16).ok()?);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    Some(output)
}

/// The unfolded text of a line, escapes and parameters as written.
fn logical(line: &ContentLine) -> String {
    let mut line = line.clone();
    line.span = 0..0;
    line.render("\n")
        .replace("\n ", "")
        .trim_end_matches('\n')
        .to_string()
}

const CONSUMED_PARAMS: [&str; 4] = ["TYPE", "PREF", "ENCODING", "CHARSET"];

fn typed_parts(line: &ContentLine) -> (Vec<String>, Option<u8>, BTreeMap<String, Vec<String>>) {
    let mut types = Vec::new();
    let mut pref = line
        .param_value("PREF")
        .and_then(|value| value.trim().parse::<u8>().ok())
        .filter(|value| (1..=100).contains(value));
    for param in line.params.iter().filter(|param| param.name == "TYPE") {
        for value in param.values.iter().flat_map(|value| value.split(',')) {
            let value = value.trim().to_ascii_lowercase();
            match value.as_str() {
                "" | "quoted-printable" | "base64" | "b" | "8bit" => {}
                "pref" => pref = pref.or(Some(1)),
                _ if !types.contains(&value) => types.push(value),
                _ => {}
            }
        }
    }
    let params = line
        .params
        .iter()
        .filter(|param| !CONSUMED_PARAMS.contains(&param.name.as_str()))
        .map(|param| (param.name.clone(), param.values.clone()))
        .collect();
    (types, pref, params)
}

fn list(value: &str) -> Vec<String> {
    split_unescaped(value, ',')
        .into_iter()
        .map(|part| unescape_text(part).trim().to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

fn components_of(value: &str) -> Vec<String> {
    split_unescaped(value, ';')
        .into_iter()
        .map(|part| unescape_text(part).trim().to_string())
        .collect()
}

fn date_of(line: &ContentLine, value: &str, losses: &mut Vec<ContactLoss>) -> Option<ContactDate> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if line.has_param_value("VALUE", "text") {
        return Some(ContactDate {
            value: unescape_text(value),
            text: true,
        });
    }
    for param in &line.params {
        if !matches!(
            param.name.as_str(),
            "VALUE" | "X-APPLE-OMIT-YEAR" | "CHARSET"
        ) {
            losses.push(ContactLoss::new(
                &line.name,
                format!("parameter `{}` is not kept", param.name),
            ));
        }
    }
    let has_time = value.contains(['T', 't']);
    match PartialDate::parse(value) {
        Some(mut date) if !has_time => {
            let omitted = line
                .param_value("X-APPLE-OMIT-YEAR")
                .and_then(|year| year.trim().parse::<i16>().ok());
            if omitted.is_some() && omitted == date.year {
                date.year = None;
            }
            Some(ContactDate {
                value: iso_date(date),
                text: false,
            })
        }
        _ => Some(ContactDate {
            value: value.to_string(),
            text: false,
        }),
    }
}

/// A partial date in RFC 6350's extended form: `1815-12-10`, `--12-10`,
/// `1815-12`, `---10`, `1815`.
pub(crate) fn iso_date(date: PartialDate) -> String {
    match (date.year, date.month, date.day) {
        (Some(year), Some(month), Some(day)) => format!("{year:04}-{month:02}-{day:02}"),
        (Some(year), Some(month), None) => format!("{year:04}-{month:02}"),
        (Some(year), None, _) => format!("{year:04}"),
        (None, Some(month), Some(day)) => format!("--{month:02}-{day:02}"),
        (None, Some(month), None) => format!("--{month:02}"),
        (None, None, Some(day)) => format!("---{day:02}"),
        (None, None, None) => String::new(),
    }
}

fn avatar_of(line: &ContentLine, losses: &mut Vec<ContactLoss>) -> Option<ContactAvatar> {
    let value = line.value.trim();
    let encoding = line.param_value("ENCODING").map(str::to_ascii_uppercase);
    if matches!(encoding.as_deref(), Some("B" | "BASE64")) {
        let media_type = line
            .params
            .iter()
            .filter(|param| param.name == "TYPE")
            .flat_map(|param| param.values.iter())
            .map(|value| value.to_ascii_lowercase())
            .find(|value| value != "base64" && value != "b")
            .map_or_else(
                || "application/octet-stream".to_string(),
                |value| {
                    if value.contains('/') {
                        value
                    } else {
                        format!("image/{value}")
                    }
                },
            );
        return if let Some(bytes) = super::record::base64_decode(value) {
            Some(ContactAvatar::Data {
                media_type: if media_type == "image/jpg" {
                    "image/jpeg".to_string()
                } else {
                    media_type
                },
                bytes,
            })
        } else {
            losses.push(ContactLoss::new(
                "PHOTO",
                "inline photo is not valid base64",
            ));
            None
        };
    }
    for param in &line.params {
        if !matches!(param.name.as_str(), "VALUE" | "MEDIATYPE" | "TYPE") {
            losses.push(ContactLoss::new(
                "PHOTO",
                format!("parameter `{}` is not kept", param.name),
            ));
        }
    }
    if value.starts_with("data:") {
        ContactAvatar::from_data_uri(value).or_else(|| {
            losses.push(ContactLoss::new(
                "PHOTO",
                "`data:` URI is not base64 image data",
            ));
            None
        })
    } else if value.is_empty() {
        None
    } else {
        Some(ContactAvatar::Uri(unescape_text(value)))
    }
}

#[allow(clippy::too_many_lines)]
fn read_card(line_number: usize, lines: &[&ContentLine]) -> ParsedCard {
    let mut record = ContactRecord::default();
    let mut losses = Vec::new();
    let mut warnings = Vec::new();
    let mut version = None;
    // Apple ties a custom label to a property through a shared group.
    let labels: BTreeMap<String, String> = lines
        .iter()
        .filter(|line| line.name == "X-ABLABEL")
        .filter_map(|line| {
            let group = line.group.clone()?;
            let label = unescape_text(&line.value);
            let label = label
                .strip_prefix("_$!<")
                .and_then(|rest| rest.strip_suffix(">!$_"))
                .unwrap_or(&label)
                .to_string();
            Some((group.to_ascii_lowercase(), label))
        })
        .collect();
    let mut used_groups = BTreeSet::new();
    let mut label_of = |line: &ContentLine| -> Option<String> {
        let group = line.group.as_ref()?.to_ascii_lowercase();
        let label = labels.get(&group).cloned();
        if label.is_some() {
            used_groups.insert(group);
        }
        label
    };
    let mut extensions: Vec<(usize, String)> = Vec::new();
    let mut fingerprint = String::new();
    for (position, &line) in lines.iter().enumerate() {
        fingerprint.push_str(&logical(line));
        fingerprint.push('\n');
        let value = match decoded_value(line) {
            Ok(value) => value,
            Err(message) => {
                if matches!(line.name.as_str(), "PHOTO" | "LOGO" | "SOUND" | "KEY") {
                    line.value.clone()
                } else {
                    losses.push(ContactLoss::new(
                        &line.name,
                        format!("{message}; kept undecoded among the extensions"),
                    ));
                    extensions.push((position, logical(line)));
                    continue;
                }
            }
        };
        // A grouped property other than a labelled value keeps its group only
        // as an extension.
        let grouped_without_label = line.group.is_some()
            && !matches!(
                line.name.as_str(),
                "EMAIL" | "TEL" | "URL" | "ADR" | "X-ABLABEL"
            );
        if grouped_without_label {
            extensions.push((position, logical(line)));
            continue;
        }
        match line.name.as_str() {
            "VERSION" => version = Some(value.trim().to_string()),
            "UID" if record.uid.is_none() => record.uid = Some(value.trim().to_string()),
            "KIND" | "X-ADDRESSBOOKSERVER-KIND" if record.kind.is_none() => {
                record.kind = Some(value.trim().to_ascii_lowercase());
            }
            "FN" if record.name.is_none() => record.name = Some(unescape_text(&value)),
            "N" if record.name_parts.is_none() => {
                let parts = components_of(&value);
                let field = |index: usize| -> Vec<String> {
                    parts.get(index).map_or_default(|part| {
                        split_unescaped(part, ',')
                            .into_iter()
                            .map(|item| item.trim().to_string())
                            .filter(|item| !item.is_empty())
                            .collect()
                    })
                };
                let name = NameParts {
                    family: field(0),
                    given: field(1),
                    additional: field(2),
                    prefixes: field(3),
                    suffixes: field(4),
                };
                if parts.len() > 5 {
                    losses.push(ContactLoss::new(
                        "N",
                        "components after the fifth are not kept",
                    ));
                }
                if !name.is_empty() {
                    record.name_parts = Some(name);
                }
            }
            "NICKNAME" => record.nicknames.extend(list(&value)),
            "EMAIL" | "TEL" | "URL" => {
                let (types, pref, params) = typed_parts(line);
                let entry = ContactValue {
                    value: unescape_text(value.trim()),
                    types,
                    pref,
                    label: label_of(line),
                    params,
                };
                if line.group.is_some() && entry.label.is_none() {
                    extensions.push((position, logical(line)));
                    continue;
                }
                if entry.value.is_empty() {
                    continue;
                }
                match line.name.as_str() {
                    "EMAIL" => record.emails.push(entry),
                    "TEL" => record.phones.push(entry),
                    _ => record.urls.push(entry),
                }
            }
            "ADR" => {
                let (types, pref, params) = typed_parts(line);
                let mut address = ContactAddress {
                    types,
                    pref,
                    label: label_of(line),
                    params,
                    ..ContactAddress::default()
                };
                if line.group.is_some() && address.label.is_none() {
                    extensions.push((position, logical(line)));
                    continue;
                }
                let parts = components_of(&value);
                for (index, part) in parts.iter().enumerate() {
                    if let Some(slot) = address.component_mut(index) {
                        slot.clone_from(part);
                    }
                }
                if parts.len() > 7 {
                    losses.push(ContactLoss::new(
                        "ADR",
                        "components after the seventh are not kept",
                    ));
                }
                if !address.is_empty() {
                    record.addresses.push(address);
                }
            }
            "BDAY" if record.birthday.is_none() => {
                record.birthday = date_of(line, &value, &mut losses);
            }
            "ANNIVERSARY" | "X-ANNIVERSARY" if record.anniversary.is_none() => {
                record.anniversary = date_of(line, &value, &mut losses);
            }
            "ORG" if record.organization.is_empty() => {
                record.organization = components_of(&value);
                while record.organization.last().is_some_and(String::is_empty) {
                    record.organization.pop();
                }
            }
            "TITLE" if record.title.is_none() => record.title = Some(unescape_text(&value)),
            "ROLE" if record.role.is_none() => record.role = Some(unescape_text(&value)),
            "CATEGORIES" => {
                for category in list(&value) {
                    if !record.categories.contains(&category) {
                        record.categories.push(category);
                    }
                }
            }
            "MEMBER" | "X-ADDRESSBOOKSERVER-MEMBER" => {
                record.members.push(value.trim().to_string());
            }
            "PHOTO" if record.avatar.is_none() => record.avatar = avatar_of(line, &mut losses),
            "NOTE" if record.note.is_none() => record.note = Some(unescape_text(&value)),
            // Labels were read above; Vulcan writes its own producer identifier.
            "X-ABLABEL" | "PRODID" => {}
            _ => extensions.push((position, logical(line))),
        }
    }
    // Labels whose property was kept elsewhere stay as extensions.
    for (position, line) in lines.iter().enumerate() {
        if line.name == "X-ABLABEL" {
            let used = line
                .group
                .as_ref()
                .is_some_and(|group| used_groups.contains(&group.to_ascii_lowercase()));
            if !used {
                extensions.push((position, logical(line)));
            }
        }
    }
    extensions.sort_by_key(|(position, _)| *position);
    record.extensions = extensions.into_iter().map(|(_, line)| line).collect();
    if record
        .name
        .as_deref()
        .is_none_or(|name| name.trim().is_empty())
    {
        warnings.push("card has no FN".to_string());
    }
    ParsedCard {
        line: line_number,
        version,
        record,
        losses,
        warnings,
        fingerprint,
    }
}

fn typed_line(
    name: &str,
    value: String,
    entry_types: &[String],
    pref: Option<u8>,
    params: &BTreeMap<String, Vec<String>>,
) -> ContentLine {
    let mut line = ContentLine::new(name, value);
    if !entry_types.is_empty() {
        line.set_param("TYPE", entry_types.to_vec());
    }
    if let Some(pref) = pref {
        line.set_param("PREF", vec![pref.to_string()]);
    }
    for (param, values) in params {
        line.set_param(param, values.clone());
    }
    line
}

fn join_list(values: &[String]) -> String {
    values
        .iter()
        .map(|value| escape_text(value))
        .collect::<Vec<_>>()
        .join(",")
}

/// Render `record` as one vCard 4.0, folded with CRLF line breaks. `FN` is
/// required: without one the display name or `fallback_name` is used. An
/// avatar still pointing at an attachment cannot be written and is reported.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn contact_to_vcard(record: &ContactRecord, fallback_name: &str) -> (String, Vec<ContactLoss>) {
    const BREAK: &str = "\r\n";
    let mut losses = Vec::new();
    let mut out = String::from("BEGIN:VCARD\r\nVERSION:4.0\r\n");
    let mut push = |line: ContentLine| out.push_str(&line.render(BREAK));
    if let Some(uid) = record.uid.as_ref().filter(|uid| !uid.trim().is_empty()) {
        push(ContentLine::new("UID", uid.trim()));
    }
    if let Some(kind) = record.kind.as_ref().filter(|kind| !kind.trim().is_empty()) {
        push(ContentLine::new("KIND", kind.trim().to_ascii_lowercase()));
    }
    let name = record
        .display_name()
        .unwrap_or_else(|| fallback_name.to_string());
    push(ContentLine::new("FN", escape_text(&name)));
    if let Some(parts) = record.name_parts.as_ref().filter(|parts| !parts.is_empty()) {
        let value = [
            &parts.family,
            &parts.given,
            &parts.additional,
            &parts.prefixes,
            &parts.suffixes,
        ]
        .iter()
        .map(|part| join_list(part))
        .collect::<Vec<_>>()
        .join(";");
        push(ContentLine::new("N", value));
    }
    if !record.nicknames.is_empty() {
        push(ContentLine::new("NICKNAME", join_list(&record.nicknames)));
    }
    let mut group = 0;
    let mut labelled =
        |line: ContentLine, label: Option<&String>, push: &mut dyn FnMut(ContentLine)| {
            if let Some(label) = label {
                group += 1;
                let mut line = line;
                line.group = Some(format!("item{group}"));
                push(line);
                let mut label_line = ContentLine::new("X-ABLABEL", escape_text(label));
                label_line.group = Some(format!("item{group}"));
                push(label_line);
            } else {
                push(line);
            }
        };
    for (name, entries) in [
        ("EMAIL", &record.emails),
        ("TEL", &record.phones),
        ("URL", &record.urls),
    ] {
        for entry in entries {
            let value = if name == "URL" {
                entry.value.clone()
            } else {
                escape_text(&entry.value)
            };
            let line = typed_line(name, value, &entry.types, entry.pref, &entry.params);
            labelled(line, entry.label.as_ref(), &mut push);
        }
    }
    for address in &record.addresses {
        let value = address
            .components()
            .iter()
            .map(|part| escape_text(part))
            .collect::<Vec<_>>()
            .join(";");
        let line = typed_line("ADR", value, &address.types, address.pref, &address.params);
        labelled(line, address.label.as_ref(), &mut push);
    }
    for (name, date) in [
        ("BDAY", &record.birthday),
        ("ANNIVERSARY", &record.anniversary),
    ] {
        if let Some(date) = date {
            let mut line = ContentLine::new(
                name,
                if date.text {
                    escape_text(&date.value)
                } else {
                    date.value.clone()
                },
            );
            if date.text {
                line.set_param("VALUE", vec!["text".to_string()]);
            }
            push(line);
        }
    }
    if !record.organization.is_empty() {
        // A link (`[[Acme]]`) goes out as the text a reader sees.
        let value = record
            .organization
            .iter()
            .map(|part| escape_text(&link_display_text(part)))
            .collect::<Vec<_>>()
            .join(";");
        push(ContentLine::new("ORG", value));
    }
    if let Some(title) = &record.title {
        push(ContentLine::new("TITLE", escape_text(title)));
    }
    if let Some(role) = &record.role {
        push(ContentLine::new("ROLE", escape_text(role)));
    }
    if !record.categories.is_empty() {
        push(ContentLine::new(
            "CATEGORIES",
            join_list(&record.categories),
        ));
    }
    for member in &record.members {
        push(ContentLine::new("MEMBER", member.clone()));
    }
    match &record.avatar {
        Some(ContactAvatar::Uri(uri)) => push(ContentLine::new("PHOTO", uri.clone())),
        Some(ContactAvatar::Data { media_type, bytes }) => {
            push(ContentLine::new(
                "PHOTO",
                ContactAvatar::data_uri(media_type, bytes),
            ));
        }
        Some(ContactAvatar::Attachment(path)) => losses.push(ContactLoss::new(
            "PHOTO",
            format!("avatar `{path}` was not embedded"),
        )),
        None => {}
    }
    if let Some(note) = record.note.as_ref().filter(|note| !note.trim().is_empty()) {
        push(ContentLine::new("NOTE", escape_text(note.trim_end())));
    }
    for extension in &record.extensions {
        let parsed = Document::parse(format!("{extension}\r\n"));
        match parsed.lines().first() {
            Some(line) if parsed.diagnostics().is_empty() => push(line.clone()),
            _ => losses.push(ContactLoss::new(
                extension.split([':', ';']).next().unwrap_or(extension),
                format!("`{extension}` is not a vCard content line"),
            )),
        }
    }
    out.push_str("END:VCARD\r\n");
    (out, losses)
}

/// Several cards as one `.vcf` document.
#[must_use]
pub fn contacts_to_vcf<'a>(
    records: impl IntoIterator<Item = (&'a ContactRecord, &'a str)>,
) -> (String, Vec<ContactLoss>) {
    let mut text = String::new();
    let mut losses = Vec::new();
    for (record, fallback) in records {
        let (card, card_losses) = contact_to_vcard(record, fallback);
        text.push_str(&card);
        losses.extend(card_losses);
    }
    (text, losses)
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPLE: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Apple Inc.//iPhone OS 17.0//EN\r\nN:Lovelace;Ada;Augusta;Countess;\r\nFN:Ada Lovelace\r\nORG:Analytical Engines Ltd;Research;\r\nitem1.EMAIL;type=INTERNET;type=pref:ada@example.com\r\nitem1.X-ABLabel:_$!<Other>!$_\r\nTEL;type=CELL;type=VOICE:+44 20 7946 0000\r\nitem2.ADR;type=HOME:;;12 St James's Square;London;;SW1Y 4JH;United Kingdom\r\nitem2.X-ABLabel:Town house\r\nBDAY;X-APPLE-OMIT-YEAR=1604:1604-12-10\r\nNOTE:First line\\nSecond\\, with comma\r\nPHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQ\r\nX-SOCIALPROFILE;type=twitter:https://x.com/ada\r\nitem3.X-ABRELATEDNAMES:Byron\r\nitem3.X-ABLabel:_$!<Father>!$_\r\nEND:VCARD\r\n";

    #[test]
    fn reads_apple_vcard3_with_labels_and_inline_photo() {
        let parsed = contacts_from_vcf(APPLE);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let card = &parsed.cards[0];
        assert_eq!(card.version.as_deref(), Some("3.0"));
        assert!(card.losses.is_empty(), "{:?}", card.losses);
        let record = &card.record;
        assert_eq!(record.name.as_deref(), Some("Ada Lovelace"));
        let parts = record.name_parts.as_ref().unwrap();
        assert_eq!(parts.family, ["Lovelace"]);
        assert_eq!(parts.prefixes, ["Countess"]);
        assert_eq!(record.organization, ["Analytical Engines Ltd", "Research"]);
        assert_eq!(record.emails[0].types, ["internet"]);
        assert_eq!(record.emails[0].pref, Some(1));
        assert_eq!(record.emails[0].label.as_deref(), Some("Other"));
        assert_eq!(record.phones[0].types, ["cell", "voice"]);
        assert_eq!(record.addresses[0].label.as_deref(), Some("Town house"));
        assert_eq!(record.addresses[0].postal_code, "SW1Y 4JH");
        assert_eq!(record.birthday.as_ref().unwrap().value, "--12-10");
        assert_eq!(
            record.note.as_deref(),
            Some("First line\nSecond, with comma")
        );
        assert!(matches!(
            record.avatar,
            Some(ContactAvatar::Data { ref media_type, .. }) if media_type == "image/jpeg"
        ));
        assert_eq!(
            record.extensions,
            [
                "X-SOCIALPROFILE;TYPE=twitter:https://x.com/ada",
                "item3.X-ABRELATEDNAMES:Byron",
                "item3.X-ABLABEL:_$!<Father>!$_",
            ]
        );
    }

    #[test]
    fn writes_vcard4_and_reads_it_back_unchanged() {
        let record = contacts_from_vcf(APPLE).cards.remove(0).record;
        let (text, losses) = contact_to_vcard(&record, "fallback");
        assert!(losses.is_empty(), "{losses:?}");
        assert!(text.starts_with("BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Ada Lovelace\r\n"));
        assert!(text.contains(
            "item1.EMAIL;TYPE=internet;PREF=1:ada@example.com\r\nitem1.X-ABLABEL:Other\r\n"
        ));
        assert!(text.contains("BDAY:--12-10\r\n"));
        assert!(text.contains("NOTE:First line\\nSecond\\, with comma\r\n"));
        assert!(text.contains("PHOTO:data:image/jpeg;base64,/9j/4AAQ\r\n"));
        assert!(text.lines().all(|line| line.len() <= 75));
        let again = contacts_from_vcf(&text).cards.remove(0);
        assert!(again.losses.is_empty(), "{:?}", again.losses);
        assert_eq!(again.record, record);
        assert_eq!(contact_to_vcard(&again.record, "fallback").0, text);
    }

    #[test]
    fn reads_several_cards_groups_and_unsupported_encodings() {
        let text = "BEGIN:VCARD\nVERSION:4.0\nKIND:group\nFN:Board\nMEMBER:urn:uuid:a\nMEMBER:urn:uuid:b\nEND:VCARD\nBEGIN:VCARD\nVERSION:2.1\nN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:M=C3=BCller;J=C3=BCrgen\nFN;ENCODING=QUOTED-PRINTABLE;CHARSET=SHIFT_JIS:=82=A0\nTEL;HOME;VOICE:030 1234\nEND:VCARD\nBEGIN:VCARD\nFN:Broken\nBDAY:not a date\nthis line is malformed\n";
        let parsed = contacts_from_vcf(text);
        assert_eq!(parsed.cards.len(), 3);
        let group = &parsed.cards[0].record;
        assert_eq!(group.kind.as_deref(), Some("group"));
        assert_eq!(group.members, ["urn:uuid:a", "urn:uuid:b"]);
        let legacy = &parsed.cards[1];
        assert_eq!(
            legacy.record.name_parts.as_ref().unwrap().family,
            ["Müller"]
        );
        assert_eq!(legacy.record.phones[0].types, ["home", "voice"]);
        assert_eq!(legacy.losses.len(), 1);
        assert!(legacy.losses[0].message.contains("SHIFT_JIS"));
        assert_eq!(legacy.warnings, ["card has no FN"]);
        assert_eq!(legacy.record.extensions.len(), 1);
        let broken = &parsed.cards[2];
        assert_eq!(broken.record.birthday.as_ref().unwrap().value, "not a date");
        assert!(parsed
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("never closed")));
        assert!(parsed.diagnostics.len() >= 2);
    }

    #[test]
    fn keeps_dates_times_text_and_unicode() {
        let text = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Zoë Ünal 🌍\r\nBDAY:19531015T231000Z\r\nANNIVERSARY;VALUE=text:circa 1800\r\nX-CUSTOM;X-PARAM=\"a,b\":value\\, with comma\r\nEND:VCARD\r\n";
        let card = contacts_from_vcf(text).cards.remove(0);
        assert_eq!(card.record.name.as_deref(), Some("Zoë Ünal 🌍"));
        assert_eq!(
            card.record.birthday.as_ref().unwrap().value,
            "19531015T231000Z"
        );
        assert!(card.record.anniversary.as_ref().unwrap().text);
        let (out, _) = contact_to_vcard(&card.record, "");
        assert!(out.contains("BDAY:19531015T231000Z\r\n"));
        assert!(out.contains("ANNIVERSARY;VALUE=text:circa 1800\r\n"));
        assert!(out.contains("X-CUSTOM;X-PARAM=\"a,b\":value\\, with comma\r\n"));
    }

    #[test]
    fn folds_long_lines_without_splitting_characters() {
        let record = ContactRecord {
            name: Some("Ünïcödé ".repeat(20) + "end"),
            ..ContactRecord::default()
        };
        let (out, _) = contact_to_vcard(&record, "");
        assert!(out.lines().all(|line| line.len() <= 75));
        let back = contacts_from_vcf(&out).cards.remove(0).record;
        assert_eq!(back.name, record.name);
    }

    #[test]
    fn unfolds_input_and_keeps_repeated_singular_properties() {
        let text = "BEGIN:VCARD\nVERSION:4.0\nFN:Ada\n  Lovelace\nFN;LANGUAGE=fr:Ada la comtesse\nNOTE:one\nNOTE:two\nTZ:Europe/London\nX-LONG;X-QUOTE=\"say ^'hi^'\":a value folded \n\tacross lines\nEND:VCARD\n";
        let card = contacts_from_vcf(text).cards.remove(0);
        assert!(card.losses.is_empty(), "{:?}", card.losses);
        assert_eq!(card.record.name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(card.record.note.as_deref(), Some("one"));
        assert_eq!(
            card.record.extensions,
            [
                "FN;LANGUAGE=fr:Ada la comtesse",
                "NOTE:two",
                "TZ:Europe/London",
                // Rendered from the decoded parameter, which needs no quotes.
                "X-LONG;X-QUOTE=say ^'hi^':a value folded across lines",
            ]
        );
        let (out, losses) = contact_to_vcard(&card.record, "");
        assert!(losses.is_empty());
        let again = contacts_from_vcf(&out).cards.remove(0);
        assert_eq!(again.record, card.record);
    }

    #[test]
    fn derives_stable_version8_uids() {
        let uid = derived_uid("FN:Ada\n");
        assert_eq!(uid, derived_uid("FN:Ada\n"));
        assert_ne!(uid, derived_uid("FN:Bob\n"));
        assert_eq!(uid.len(), "urn:uuid:".len() + 36);
        assert_eq!(&uid[23..24], "8");
    }
}
