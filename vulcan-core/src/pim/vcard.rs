//! Typed projection of vCard 3.0 (RFC 2426) and 4.0 (RFC 6350) cards over the
//! lossless content lines.
//!
//! Both dialects are read. Differences that matter for indexing are normalized
//! here: `TYPE=PREF` (3.0) and `PREF=1` (4.0) both mark a preferred value, Apple's
//! grouped labels (`item1.EMAIL` + `item1.X-ABLabel`) become labels, and partial
//! birthdays without a year are kept as such. `PHOTO` is never decoded.

use std::collections::BTreeMap;

use serde::Serialize;

use super::contentline::{split_unescaped, unescape_text, ContentLine, Diagnostic, Document};
use super::ical::components;

/// A value with its types, preference and label, such as an email address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TypedValue {
    pub value: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// Preference from 1 (most preferred) to 100; `TYPE=PREF` counts as 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preference: Option<u8>,
    /// A custom label, from `X-ABLabel` in the same group or a `LABEL` parameter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The vCard group, which ties grouped properties together for edits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Index of the property's content line.
    #[serde(skip)]
    pub index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct StructuredName {
    pub family: Vec<String>,
    pub given: Vec<String>,
    pub additional: Vec<String>,
    pub prefixes: Vec<String>,
    pub suffixes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Address {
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
    pub label: Option<String>,
    #[serde(skip)]
    pub index: usize,
}

/// A date that may lack its year (`--0415`) or its day, as vCard allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PartialDate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub month: Option<i8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<i8>,
}

impl PartialDate {
    /// Parse the date forms of RFC 6350 §4.3.1 and RFC 2426 (`19850415`,
    /// `1985-04-15`, `--0415`, `--04-15`, `1985-04`, `---15`), ignoring any time part.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let date = value.trim().split(['T', 't']).next()?;
        let number = |text: &str| -> Option<i16> {
            (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| text.parse().ok())
                .flatten()
        };
        let small = |text: &str| number(text).and_then(|value| i8::try_from(value).ok());
        let parsed = if let Some(rest) = date.strip_prefix("---") {
            Self {
                year: None,
                month: None,
                day: Some(small(rest)?),
            }
        } else if let Some(rest) = date.strip_prefix("--") {
            let rest = rest.replace('-', "");
            match rest.len() {
                4 => Self {
                    year: None,
                    month: Some(small(&rest[..2])?),
                    day: Some(small(&rest[2..])?),
                },
                2 => Self {
                    year: None,
                    month: Some(small(&rest)?),
                    day: None,
                },
                _ => return None,
            }
        } else {
            let compact = date.replace('-', "");
            match compact.len() {
                8 => Self {
                    year: Some(number(&compact[..4])?),
                    month: Some(small(&compact[4..6])?),
                    day: Some(small(&compact[6..])?),
                },
                6 if date.contains('-') => Self {
                    year: Some(number(&compact[..4])?),
                    month: Some(small(&compact[4..])?),
                    day: None,
                },
                4 => Self {
                    year: Some(number(&compact)?),
                    month: None,
                    day: None,
                },
                _ => return None,
            }
        };
        let month_ok = parsed.month.is_none_or(|month| (1..=12).contains(&month));
        let day_ok = parsed.day.is_none_or(|day| (1..=31).contains(&day));
        (month_ok && day_ok).then_some(parsed)
    }
}

/// One `VCARD`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Contact {
    #[serde(skip)]
    pub begin: usize,
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// `individual`, `group`, `org` or `location` (`KIND`, or Apple's
    /// `X-ADDRESSBOOKSERVER-KIND`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formatted_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<StructuredName>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nicknames: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub emails: Vec<TypedValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub phones: Vec<TypedValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<Address>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<TypedValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub birthday: Option<PartialDate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anniversary: Option<PartialDate>,
    /// `ORG` components: the organization, then its units.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub organization: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Members of a group card (`MEMBER`, or Apple's `X-ADDRESSBOOKSERVER-MEMBER`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_photo: bool,
}

impl Contact {
    /// A display name: `FN`, else the structured name, else the organization,
    /// else the first email address.
    #[must_use]
    pub fn display_name(&self) -> Option<String> {
        if let Some(name) = self
            .formatted_name
            .as_ref()
            .filter(|name| !name.trim().is_empty())
        {
            return Some(name.trim().to_string());
        }
        if let Some(name) = &self.name {
            let joined: Vec<&str> = name
                .prefixes
                .iter()
                .chain(&name.given)
                .chain(&name.additional)
                .chain(&name.family)
                .chain(&name.suffixes)
                .map(String::as_str)
                .filter(|part| !part.is_empty())
                .collect();
            if !joined.is_empty() {
                return Some(joined.join(" "));
            }
        }
        self.organization
            .first()
            .filter(|organization| !organization.is_empty())
            .cloned()
            .or_else(|| self.emails.first().map(|email| email.value.clone()))
    }
}

/// Every card in a document (a `.vcf` may hold several).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AddressBook {
    pub contacts: Vec<Contact>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Diagnostic>,
}

/// Project a parsed vCard document.
#[must_use]
pub fn project(document: &Document) -> AddressBook {
    let (roots, mut diagnostics) = components(document);
    diagnostics.extend(document.diagnostics().iter().cloned());
    let mut contacts = Vec::new();
    for root in &roots {
        if root.name != "VCARD" {
            diagnostics.push(Diagnostic {
                line: document.lines()[root.begin].line,
                message: format!("top-level `{}` is not a VCARD", root.name),
            });
            continue;
        }
        let lines: Vec<(usize, &ContentLine)> = root.property_lines(document).collect();
        contacts.push(project_contact(
            root.begin,
            document.lines()[root.begin].line,
            &lines,
            &mut diagnostics,
        ));
    }
    if roots.is_empty() && !document.lines().is_empty() {
        diagnostics.push(Diagnostic {
            line: document.lines()[0].line,
            message: "no `BEGIN:VCARD` found".to_string(),
        });
    }
    diagnostics.sort_by_key(|diagnostic| diagnostic.line);
    AddressBook {
        contacts,
        diagnostics,
    }
}

fn project_contact(
    begin: usize,
    line_number: usize,
    lines: &[(usize, &ContentLine)],
    diagnostics: &mut Vec<Diagnostic>,
) -> Contact {
    let labels: BTreeMap<&str, String> = lines
        .iter()
        .filter(|(_, line)| line.name == "X-ABLABEL")
        .filter_map(|(_, line)| {
            line.group
                .as_deref()
                .map(|group| (group, apple_label(&unescape_text(&line.value))))
        })
        .collect();
    let mut contact = Contact::empty(begin, line_number);
    for &(index, line) in lines {
        if line
            .param_value("ENCODING")
            .is_some_and(|encoding| encoding.eq_ignore_ascii_case("QUOTED-PRINTABLE"))
        {
            diagnostics.push(Diagnostic {
                line: line.line,
                message: format!("`{}` uses unsupported QUOTED-PRINTABLE encoding", line.name),
            });
        }
        let text = || unescape_text(&line.value);
        match line.name.as_str() {
            "VERSION" => contact.version = Some(line.value.trim().to_string()),
            "UID" => contact.uid = Some(line.value.trim().to_string()),
            "KIND" | "X-ADDRESSBOOKSERVER-KIND" => {
                contact.kind = Some(line.value.trim().to_ascii_lowercase());
            }
            "FN" => contact.formatted_name = Some(text()),
            "N" => contact.name = Some(structured_name(&line.value)),
            "NICKNAME" => contact.nicknames.extend(list(&line.value)),
            "EMAIL" => contact.emails.push(typed_value(index, line, &labels)),
            "TEL" => contact.phones.push(typed_value(index, line, &labels)),
            "URL" => contact.urls.push(typed_value(index, line, &labels)),
            "ADR" => contact.addresses.push(address(index, line, &labels)),
            "BDAY" | "ANNIVERSARY" | "X-ANNIVERSARY" => {
                let is_text = line
                    .param_value("VALUE")
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("TEXT"));
                let parsed = if is_text {
                    None
                } else {
                    PartialDate::parse(&line.value)
                };
                match (parsed, line.name.as_str()) {
                    (Some(date), "BDAY") => contact.birthday = Some(date),
                    (Some(date), _) => contact.anniversary = Some(date),
                    (None, _) if is_text => {}
                    (None, _) => diagnostics.push(Diagnostic {
                        line: line.line,
                        message: format!("invalid {} `{}`", line.name, line.value.trim()),
                    }),
                }
            }
            "ORG" => {
                contact.organization = split_unescaped(&line.value, ';')
                    .into_iter()
                    .map(unescape_text)
                    .collect();
                while contact.organization.last().is_some_and(String::is_empty) {
                    contact.organization.pop();
                }
            }
            "TITLE" => contact.title = Some(text()),
            "NOTE" => contact.note = Some(text()),
            "CATEGORIES" => contact.categories.extend(list(&line.value)),
            "MEMBER" | "X-ADDRESSBOOKSERVER-MEMBER" => {
                contact.members.push(line.value.trim().to_string());
            }
            "PHOTO" => contact.has_photo = true,
            _ => {}
        }
    }
    if contact.formatted_name.is_none() {
        diagnostics.push(Diagnostic {
            line: line_number,
            message: "VCARD has no FN".to_string(),
        });
    }
    contact
}

impl Contact {
    fn empty(begin: usize, line: usize) -> Self {
        Self {
            begin,
            line,
            version: None,
            uid: None,
            kind: None,
            formatted_name: None,
            name: None,
            nicknames: Vec::new(),
            emails: Vec::new(),
            phones: Vec::new(),
            addresses: Vec::new(),
            urls: Vec::new(),
            birthday: None,
            anniversary: None,
            organization: Vec::new(),
            title: None,
            note: None,
            categories: Vec::new(),
            members: Vec::new(),
            has_photo: false,
        }
    }
}

/// Apple writes built-in labels as `_$!<Mobile>!$_`.
fn apple_label(label: &str) -> String {
    label
        .strip_prefix("_$!<")
        .and_then(|rest| rest.strip_suffix(">!$_"))
        .unwrap_or(label)
        .to_string()
}

fn list(value: &str) -> Vec<String> {
    split_unescaped(value, ',')
        .into_iter()
        .map(|part| unescape_text(part).trim().to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

fn components_of(value: &str, separator: char) -> Vec<String> {
    split_unescaped(value, separator)
        .into_iter()
        .map(|part| unescape_text(part).trim().to_string())
        .collect()
}

fn structured_name(value: &str) -> StructuredName {
    let parts: Vec<&str> = split_unescaped(value, ';');
    let field = |index: usize| -> Vec<String> {
        parts.get(index).map_or_else(Vec::new, |part| {
            components_of(part, ',')
                .into_iter()
                .filter(|value| !value.is_empty())
                .collect()
        })
    };
    StructuredName {
        family: field(0),
        given: field(1),
        additional: field(2),
        prefixes: field(3),
        suffixes: field(4),
    }
}

/// TYPE values, upper-cased and split on commas, without `PREF`.
fn types(line: &ContentLine) -> Vec<String> {
    let mut types: Vec<String> = line
        .params
        .iter()
        .filter(|param| param.name == "TYPE")
        .flat_map(|param| param.values.iter())
        .flat_map(|value| value.split(','))
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty() && value != "pref")
        .collect();
    types.dedup();
    types
}

fn preference(line: &ContentLine) -> Option<u8> {
    if let Some(value) = line.param_value("PREF") {
        return value.trim().parse().ok();
    }
    line.has_param_value("TYPE", "pref").then_some(1)
}

fn label_for(line: &ContentLine, labels: &BTreeMap<&str, String>) -> Option<String> {
    line.param_value("LABEL").map(str::to_string).or_else(|| {
        line.group
            .as_deref()
            .and_then(|group| labels.get(group).cloned())
    })
}

fn typed_value(index: usize, line: &ContentLine, labels: &BTreeMap<&str, String>) -> TypedValue {
    let mut value = unescape_text(line.value.trim());
    if line.name == "TEL" {
        if let Some(number) = value.strip_prefix("tel:") {
            value = number.to_string();
        }
    }
    if line.name == "EMAIL" {
        if let Some(address) = value.strip_prefix("mailto:") {
            value = address.to_string();
        }
    }
    TypedValue {
        value,
        types: types(line),
        preference: preference(line),
        label: label_for(line, labels),
        group: line.group.clone(),
        index,
    }
}

fn address(index: usize, line: &ContentLine, labels: &BTreeMap<&str, String>) -> Address {
    let parts = components_of(&line.value, ';');
    let part = |position: usize| parts.get(position).cloned().unwrap_or_default();
    Address {
        po_box: part(0),
        extended: part(1),
        street: part(2),
        locality: part(3),
        region: part(4),
        postal_code: part(5),
        country: part(6),
        types: types(line),
        label: label_for(line, labels),
        index,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPLE_3: &str = "BEGIN:VCARD\r
VERSION:3.0\r
PRODID:-//Apple Inc.//iPhone OS 18.0//EN\r
N:Doe;Jane;Q.;Dr.;PhD\r
FN:Jane Doe\r
ORG:Example Corp;Research;\r
TITLE:Lead\\, Platform\r
item1.EMAIL;type=INTERNET;type=pref:jane@example.com\r
item1.X-ABLabel:_$!<Other>!$_\r
EMAIL;type=INTERNET;type=HOME:jane@home.example\r
TEL;type=CELL;type=VOICE;type=pref:+49 170 1234567\r
item2.ADR;type=HOME:;;Main St 1;Munich;BY;80331;Germany\r
item2.X-ABLabel:Summer house\r
BDAY:1985-04-15\r
PHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRgABAQAAAQABAAD\r
NOTE:Met at FOSDEM\\nlikes Rust\r
CATEGORIES:friends,work\r
UID:jane-uid\r
END:VCARD\r
";

    const VCARD_4: &str = "BEGIN:VCARD\r
VERSION:4.0\r
FN:Max Mustermann\r
EMAIL;TYPE=work;PREF=2:max@work.example\r
EMAIL;PREF=1:max@example.com\r
TEL;VALUE=uri;TYPE=\"voice,home\":tel:+49-89-123\r
BDAY:--0704\r
ANNIVERSARY:20100612\r
END:VCARD\r
BEGIN:VCARD\r
VERSION:4.0\r
KIND:group\r
FN:Family\r
MEMBER:urn:uuid:jane-uid\r
MEMBER:urn:uuid:max-uid\r
END:VCARD\r
";

    #[test]
    fn projects_apple_vcard3() {
        let book = project(&Document::parse(APPLE_3));
        assert!(book.diagnostics.is_empty(), "{:?}", book.diagnostics);
        let jane = &book.contacts[0];
        assert_eq!(jane.version.as_deref(), Some("3.0"));
        let name = jane.name.as_ref().unwrap();
        assert_eq!(name.family, ["Doe"]);
        assert_eq!(name.prefixes, ["Dr."]);
        assert_eq!(jane.organization, ["Example Corp", "Research"]);
        assert_eq!(jane.title.as_deref(), Some("Lead, Platform"));
        assert_eq!(jane.emails[0].label.as_deref(), Some("Other"));
        assert_eq!(jane.emails[0].preference, Some(1));
        assert_eq!(jane.emails[0].group.as_deref(), Some("item1"));
        assert_eq!(jane.emails[0].types, ["internet"]);
        assert_eq!(jane.emails[1].preference, None);
        assert_eq!(jane.phones[0].types, ["cell", "voice"]);
        let address = &jane.addresses[0];
        assert_eq!(address.street, "Main St 1");
        assert_eq!(address.country, "Germany");
        assert_eq!(address.label.as_deref(), Some("Summer house"));
        assert_eq!(
            jane.birthday,
            Some(PartialDate {
                year: Some(1985),
                month: Some(4),
                day: Some(15)
            })
        );
        assert!(jane.has_photo);
        assert_eq!(jane.note.as_deref(), Some("Met at FOSDEM\nlikes Rust"));
        assert_eq!(jane.categories, ["friends", "work"]);
        assert_eq!(jane.display_name().as_deref(), Some("Jane Doe"));
    }

    #[test]
    fn projects_vcard4_preferences_partial_dates_and_groups() {
        let book = project(&Document::parse(VCARD_4));
        assert!(book.diagnostics.is_empty(), "{:?}", book.diagnostics);
        let max = &book.contacts[0];
        assert_eq!(max.emails[0].preference, Some(2));
        assert_eq!(max.emails[1].preference, Some(1));
        assert_eq!(max.phones[0].value, "+49-89-123");
        assert_eq!(max.phones[0].types, ["voice", "home"]);
        assert_eq!(
            max.birthday,
            Some(PartialDate {
                year: None,
                month: Some(7),
                day: Some(4)
            })
        );
        assert_eq!(max.anniversary.unwrap().year, Some(2010));
        let family = &book.contacts[1];
        assert_eq!(family.kind.as_deref(), Some("group"));
        assert_eq!(family.members.len(), 2);
    }

    #[test]
    fn partial_dates() {
        let parse = |text| PartialDate::parse(text);
        assert_eq!(parse("19850415").unwrap().day, Some(15));
        assert_eq!(parse("1985-04-15T120000Z").unwrap().month, Some(4));
        assert_eq!(parse("--04-15").unwrap().year, None);
        assert_eq!(parse("---15").unwrap().day, Some(15));
        assert_eq!(parse("1985-04").unwrap().day, None);
        assert_eq!(parse("1985").unwrap().month, None);
        assert!(parse("1985-13-01").is_none());
        assert!(parse("--0432").is_none());
        assert!(parse("April").is_none());
    }

    #[test]
    fn reports_missing_fn_and_unsupported_encoding() {
        let book = project(&Document::parse(
            "BEGIN:VCARD\r\nVERSION:2.1\r\nN:Doe;John\r\nNOTE;ENCODING=QUOTED-PRINTABLE:caf=C3=A9\r\nBDAY:someday\r\nEND:VCARD\r\n",
        ));
        let messages: Vec<_> = book
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        assert!(messages.iter().any(|m| m.contains("QUOTED-PRINTABLE")));
        assert!(messages.iter().any(|m| m.contains("no FN")));
        assert!(messages.iter().any(|m| m.contains("invalid BDAY")));
        assert_eq!(book.contacts[0].display_name().as_deref(), Some("John Doe"));
    }
}
