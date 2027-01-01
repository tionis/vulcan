//! Contact notes and vCard interchange: `vulcan contact import-vcf`,
//! `export-vcf`, `validate`, and `query` (`docs/guide/contacts.md`).
//!
//! Contact notes are ordinary notes, found through the cache and read from
//! disk so that frontmatter order (which the VCF Contacts key format relies
//! on) is the note's own. Imports are planned in full before anything is
//! written, and refuse to write while a card would lose information unless
//! the caller accepts the loss.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use vulcan_core::contacts::{
    contact_file_stem, contact_from_note, contact_to_note, contact_to_vcard, contacts_from_vcf,
    derived_uid, is_contact_note, link_display_text, merge_note_keys, replace_notes_section,
    validate_contact_note, ContactAvatar, ContactAvatarPolicy, ContactLoss, ContactNoteFormat,
    ContactNoteIssue, ContactRecord, ContactsConfig,
};
use vulcan_core::ordinary_write::OrdinaryWriteChange;
use vulcan_core::paths::{normalize_relative_input_path, RelativePathOptions};
use vulcan_core::{PermissionFilter, PermissionGuard, ProfilePermissionGuard, VaultPaths};

use crate::export::execute_export_query;
use crate::note_writes::{apply_planned_note_write, PlannedNoteWrite};
use crate::templates::{find_frontmatter_block, format_frontmatter_block, YamlMapping};
use crate::AppError;

/// A contact note read from the vault.
#[derive(Debug, Clone, Serialize)]
pub struct ContactNoteEntry {
    pub path: String,
    pub format: ContactNoteFormat,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub record: ContactRecord,
    #[serde(skip)]
    pub issues: Vec<ContactNoteIssue>,
    #[serde(skip)]
    source: String,
    #[serde(skip)]
    frontmatter: Vec<(String, Value)>,
}

/// Split a note into its ordered frontmatter and body. A note without
/// frontmatter, or with frontmatter that is not a mapping, has no keys.
fn split_note(source: &str) -> (Vec<(String, Value)>, String) {
    let Some((start, end, body_start)) = find_frontmatter_block(source) else {
        return (Vec::new(), source.to_string());
    };
    let keys = yaml_serde::from_str::<YamlMapping>(&source[start..end]).map_or_default(|mapping| {
        mapping
            .into_iter()
            .filter_map(|(key, value)| {
                let key = key.as_str()?.to_string();
                let value = serde_json::to_value(value).ok()?;
                Some((key, value))
            })
            .collect()
    });
    (keys, source[body_start..].to_string())
}

/// Whether the cached properties suggest a contact, so that only those notes
/// are read from disk.
fn maybe_contact(config: &ContactsConfig, path: &str, properties: &Value) -> bool {
    if config.contains(path) {
        return true;
    }
    let Some(object) = properties.as_object() else {
        return false;
    };
    let keys: Vec<(String, Value)> = object
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    is_contact_note(config, path, &keys, "")
}

/// Every readable contact note, optionally only those in `selected`, sorted
/// by path.
pub fn load_contact_notes(
    paths: &VaultPaths,
    config: &ContactsConfig,
    filter: Option<&PermissionFilter>,
    selected: Option<&BTreeSet<String>>,
) -> Result<Vec<ContactNoteEntry>, AppError> {
    let index = vulcan_core::properties::load_note_index_with_filter(paths, filter)
        .map_err(AppError::operation)?;
    let mut candidates: Vec<&str> = index
        .values()
        .filter(|note| note.file_ext == "md")
        .filter(|note| selected.is_none_or(|selected| selected.contains(&note.document_path)))
        .filter(|note| maybe_contact(config, &note.document_path, &note.properties))
        .map(|note| note.document_path.as_str())
        .collect();
    candidates.sort_unstable();
    let mut contacts = Vec::new();
    for path in candidates {
        let Ok(source) = fs::read_to_string(paths.vault_root().join(path)) else {
            continue;
        };
        let (frontmatter, body) = split_note(&source);
        if !is_contact_note(config, path, &frontmatter, &body) {
            continue;
        }
        let note = contact_from_note(&frontmatter, &body, config);
        let issues = validate_contact_note(&note);
        contacts.push(ContactNoteEntry {
            path: path.to_string(),
            format: note.format,
            name: note.record.display_name(),
            record: note.record,
            issues,
            source,
            frontmatter,
        });
    }
    Ok(contacts)
}

fn note_stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name)
}

fn selection(
    paths: &VaultPaths,
    query: Option<&str>,
    query_json: Option<&str>,
    filter: Option<&PermissionFilter>,
) -> Result<Option<BTreeSet<String>>, AppError> {
    if query.is_none() && query_json.is_none() {
        return Ok(None);
    }
    let report = execute_export_query(paths, query, query_json, filter)?;
    Ok(Some(
        report
            .notes
            .into_iter()
            .map(|note| note.document_path)
            .collect(),
    ))
}

fn guard_for(
    paths: &VaultPaths,
    permission_profile: Option<&str>,
) -> Result<ProfilePermissionGuard, AppError> {
    let selection = vulcan_core::resolve_permission_profile(paths, permission_profile)
        .map_err(AppError::operation)?;
    Ok(ProfilePermissionGuard::new(paths, selection))
}

/// Which contacts a read selects: all, or those a note query matches.
#[derive(Debug, Clone, Default)]
pub struct ContactSelection {
    pub query: Option<String>,
    pub query_json: Option<String>,
    pub permission_profile: Option<String>,
}

/// `vulcan contact query`.
#[derive(Debug, Clone, Serialize)]
pub struct ContactQueryReport {
    pub contacts: Vec<ContactNoteEntry>,
}

pub fn query_contacts(
    paths: &VaultPaths,
    config: &ContactsConfig,
    request: &ContactSelection,
) -> Result<ContactQueryReport, AppError> {
    let guard = guard_for(paths, request.permission_profile.as_deref())?;
    let filter = guard.read_filter();
    let selected = selection(
        paths,
        request.query.as_deref(),
        request.query_json.as_deref(),
        Some(&filter),
    )?;
    Ok(ContactQueryReport {
        contacts: load_contact_notes(paths, config, Some(&filter), selected.as_ref())?,
    })
}

/// One note's validation findings.
#[derive(Debug, Clone, Serialize)]
pub struct ContactValidationNote {
    pub path: String,
    pub format: ContactNoteFormat,
    pub issues: Vec<ContactNoteIssue>,
}

/// `vulcan contact validate`.
#[derive(Debug, Clone, Serialize)]
pub struct ContactValidationReport {
    pub contacts: usize,
    pub errors: usize,
    pub warnings: usize,
    /// Notes with findings, sorted by path.
    pub notes: Vec<ContactValidationNote>,
}

/// Resolve an avatar reference to a vault-relative path: as the note gives
/// it, relative to the note's folder, or, for a link in the note's
/// frontmatter such as the shortest-form `[[photo.png]]` a move writes, as
/// the index resolved it. `Err` when it would leave the vault.
fn resolve_avatar(paths: &VaultPaths, note_path: &str, target: &str) -> Result<Option<String>, ()> {
    let target = target.split(['#', '|']).next().unwrap_or(target).trim();
    if let Some(resolved) = indexed_link_target(paths, note_path, target) {
        return Ok(Some(resolved));
    }
    let options = RelativePathOptions {
        expected_extension: None,
        append_extension_if_missing: false,
    };
    let as_given = normalize_relative_input_path(target, options).map_err(|_| ())?;
    if paths.vault_root().join(&as_given).is_file() {
        return Ok(Some(as_given));
    }
    let folder = note_path.rsplit_once('/').map_or("", |(folder, _)| folder);
    if !folder.is_empty() {
        if let Ok(relative) = normalize_relative_input_path(&format!("{folder}/{target}"), options)
        {
            if paths.vault_root().join(&relative).is_file() {
                return Ok(Some(relative));
            }
        }
    }
    Ok(None)
}

/// Where the index resolved the note's link to `target`, if it has one.
fn indexed_link_target(paths: &VaultPaths, note_path: &str, target: &str) -> Option<String> {
    vulcan_core::query_links(paths, note_path)
        .ok()?
        .links
        .into_iter()
        .find(|link| link.target_path_candidate.as_deref() == Some(target))
        .and_then(|link| link.resolved_target_path)
}

pub fn validate_contacts(
    paths: &VaultPaths,
    config: &ContactsConfig,
    request: &ContactSelection,
) -> Result<ContactValidationReport, AppError> {
    let guard = guard_for(paths, request.permission_profile.as_deref())?;
    let filter = guard.read_filter();
    let selected = selection(
        paths,
        request.query.as_deref(),
        request.query_json.as_deref(),
        Some(&filter),
    )?;
    // Duplicates are judged against every readable contact, not only the
    // selected ones.
    let all = load_contact_notes(paths, config, Some(&filter), None)?;
    let mut by_uid: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for contact in &all {
        if let Some(uid) = contact
            .record
            .uid
            .as_deref()
            .filter(|uid| !uid.trim().is_empty())
        {
            by_uid.entry(uid.trim()).or_default().push(&contact.path);
        }
    }
    let mut report = ContactValidationReport {
        contacts: 0,
        errors: 0,
        warnings: 0,
        notes: Vec::new(),
    };
    for contact in &all {
        if selected
            .as_ref()
            .is_some_and(|selected| !selected.contains(&contact.path))
        {
            continue;
        }
        report.contacts += 1;
        let mut issues = contact.issues.clone();
        if let Some(uid) = contact.record.uid.as_deref() {
            let others: Vec<&str> = by_uid
                .get(uid.trim())
                .into_iter()
                .flatten()
                .copied()
                .filter(|path| *path != contact.path)
                .collect();
            if !others.is_empty() {
                issues.push(issue(
                    "duplicate-uid",
                    "error",
                    Some("uid"),
                    format!("UID `{uid}` is also used by {}", others.join(", ")),
                ));
            }
        }
        if let Some(ContactAvatar::Attachment(target)) = &contact.record.avatar {
            match resolve_avatar(paths, &contact.path, target) {
                Ok(Some(path)) if guard.check_read_path(&path).is_err() => issues.push(issue(
                    "unreadable-avatar",
                    "warning",
                    Some("avatar"),
                    format!("avatar `{path}` is outside this permission profile"),
                )),
                Ok(Some(_)) => {}
                Ok(None) => issues.push(issue(
                    "missing-avatar",
                    "error",
                    Some("avatar"),
                    format!("avatar `{target}` does not exist"),
                )),
                Err(()) => issues.push(issue(
                    "avatar-outside-vault",
                    "error",
                    Some("avatar"),
                    format!("avatar `{target}` is outside the vault"),
                )),
            }
        }
        if issues.is_empty() {
            continue;
        }
        report.errors += issues
            .iter()
            .filter(|issue| issue.severity == "error")
            .count();
        report.warnings += issues
            .iter()
            .filter(|issue| issue.severity == "warning")
            .count();
        report.notes.push(ContactValidationNote {
            path: contact.path.clone(),
            format: contact.format,
            issues,
        });
    }
    Ok(report)
}

fn issue(
    code: &str,
    severity: &'static str,
    key: Option<&str>,
    message: String,
) -> ContactNoteIssue {
    ContactNoteIssue::new(code, severity, key, message)
}

/// What exporting does with avatars that are vault attachments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactExportAvatars {
    /// Embed the attachment's bytes as a `data:` URI.
    #[default]
    Embed,
    /// Leave every photo out.
    Omit,
}

#[derive(Debug, Clone, Default)]
pub struct ContactExportRequest {
    pub selection: ContactSelection,
    pub avatars: ContactExportAvatars,
}

/// One exported contact.
#[derive(Debug, Clone, Serialize)]
pub struct ContactExportItem {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub losses: Vec<ContactLoss>,
}

/// `vulcan contact export-vcf`.
#[derive(Debug, Clone, Serialize)]
pub struct ContactExportReport {
    pub contacts: Vec<ContactExportItem>,
    /// The vCard 4.0 text.
    pub vcf: String,
}

pub fn export_contacts(
    paths: &VaultPaths,
    config: &ContactsConfig,
    request: &ContactExportRequest,
) -> Result<ContactExportReport, AppError> {
    let guard = guard_for(paths, request.selection.permission_profile.as_deref())?;
    let filter = guard.read_filter();
    let selected = selection(
        paths,
        request.selection.query.as_deref(),
        request.selection.query_json.as_deref(),
        Some(&filter),
    )?;
    let contacts = load_contact_notes(paths, config, Some(&filter), selected.as_ref())?;
    let mut vcf = String::new();
    let mut items = Vec::new();
    for contact in contacts {
        let mut record = contact.record.clone();
        let mut losses = Vec::new();
        match (&record.avatar, request.avatars) {
            (Some(_), ContactExportAvatars::Omit) => record.avatar = None,
            (Some(ContactAvatar::Attachment(target)), ContactExportAvatars::Embed) => {
                record.avatar = match resolve_avatar(paths, &contact.path, target) {
                    Ok(Some(path)) if guard.check_read_path(&path).is_ok() => {
                        match fs::read(paths.vault_root().join(&path)) {
                            Ok(bytes) => Some(ContactAvatar::Data {
                                media_type: ContactAvatar::media_type_for(&path).to_string(),
                                bytes,
                            }),
                            Err(error) => {
                                losses.push(loss(
                                    "PHOTO",
                                    format!("avatar `{path}` could not be read: {error}"),
                                ));
                                None
                            }
                        }
                    }
                    Ok(Some(path)) => {
                        losses.push(loss(
                            "PHOTO",
                            format!("avatar `{path}` is outside this permission profile"),
                        ));
                        None
                    }
                    Ok(None) => {
                        losses.push(loss("PHOTO", format!("avatar `{target}` does not exist")));
                        None
                    }
                    Err(()) => {
                        losses.push(loss(
                            "PHOTO",
                            format!("avatar `{target}` is outside the vault"),
                        ));
                        None
                    }
                };
            }
            _ => {}
        }
        let (card, card_losses) = contact_to_vcard(&record, note_stem(&contact.path));
        losses.extend(card_losses);
        vcf.push_str(&card);
        items.push(ContactExportItem {
            path: contact.path,
            uid: record.uid,
            losses,
        });
    }
    Ok(ContactExportReport {
        contacts: items,
        vcf,
    })
}

fn loss(property: &str, message: String) -> ContactLoss {
    ContactLoss::new(property, message)
}

/// What happens when a new contact's file name is already taken.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactConflictPolicy {
    /// Use the next free name: `Ada Lovelace 2.md`.
    #[default]
    Suffix,
    /// Leave the card out.
    Skip,
    /// Refuse the whole import.
    Fail,
}

/// One `.vcf` input.
#[derive(Debug, Clone)]
pub struct ContactImportSource {
    /// How reports name it, such as its file path.
    pub label: String,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct ContactImportRequest {
    pub sources: Vec<ContactImportSource>,
    /// The note format for new notes; existing notes keep theirs.
    pub format: Option<ContactNoteFormat>,
    pub avatars: Option<ContactAvatarPolicy>,
    pub on_conflict: ContactConflictPolicy,
    /// Leave notes whose UID matches a card alone instead of updating them.
    pub no_update: bool,
    /// Write even though some cards lose information.
    pub accept_loss: bool,
    pub dry_run: bool,
    pub permission_profile: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactImportAction {
    Create,
    Update,
    Unchanged,
    Skip,
}

/// One card and what the import does with it.
#[derive(Debug, Clone, Serialize)]
pub struct ContactImportItem {
    pub source: String,
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    pub action: ContactImportAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `email` or `name` when the card found its note without a UID, the
    /// way person notes are matched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_by: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub losses: Vec<ContactLoss>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// A problem with an input that is not tied to one card.
#[derive(Debug, Clone, Serialize)]
pub struct ContactImportDiagnostic {
    pub source: String,
    pub line: usize,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ContactImportSummary {
    pub cards: usize,
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub skipped: usize,
    /// Cards that lose information.
    pub lossy: usize,
}

/// `vulcan contact import-vcf`.
#[derive(Debug, Clone, Serialize)]
pub struct ContactImportReport {
    pub dry_run: bool,
    /// The format of new notes.
    pub format: ContactNoteFormat,
    pub summary: ContactImportSummary,
    pub cards: Vec<ContactImportItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<ContactImportDiagnostic>,
    /// Notes and avatars written (or that would be), for the commit.
    pub written: Vec<String>,
}

fn join_path(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

fn exists(paths: &VaultPaths, path: &str) -> bool {
    paths.vault_root().join(path).exists()
}

/// The first `stem`, `stem 2`, `stem 3`, … in `folder` with `extension`
/// that is neither on disk nor already planned.
fn free_path(
    paths: &VaultPaths,
    planned: &BTreeSet<String>,
    folder: &str,
    stem: &str,
    extension: &str,
) -> String {
    let mut counter = 1;
    loop {
        let name = if counter == 1 {
            format!("{stem}.{extension}")
        } else {
            format!("{stem} {counter}.{extension}")
        };
        let path = join_path(folder, &name);
        let taken_on_disk = paths.vault_root().join(&path).exists();
        let taken = planned
            .iter()
            .any(|other| other.eq_ignore_ascii_case(&path));
        if !taken_on_disk && !taken {
            return path;
        }
        counter += 1;
    }
}

fn yaml_mapping(keys: &[(String, Value)]) -> YamlMapping {
    let mut mapping = YamlMapping::new();
    for (key, value) in keys {
        if let Ok(value) = yaml_serde::to_value(value) {
            mapping.insert(yaml_serde::Value::String(key.clone()), value);
        }
    }
    mapping
}

/// The text of a new contact note, starting from the configured template.
fn new_note_text(
    paths: &VaultPaths,
    config: &ContactsConfig,
    record: &ContactRecord,
    keys: &[(String, Value)],
    body: &str,
    level: usize,
    person: bool,
) -> Result<String, AppError> {
    let mut frontmatter = YamlMapping::new();
    let mut body = body.to_string();
    if let Some(template) = config.template.as_deref() {
        let template = normalize_relative_input_path(
            template,
            RelativePathOptions {
                expected_extension: Some("md"),
                append_extension_if_missing: true,
            },
        )
        .map_err(|error| AppError::operation(format!("contact template `{template}`: {error}")))?;
        let text = fs::read_to_string(paths.vault_root().join(&template)).map_err(|error| {
            AppError::operation(format!(
                "contact template `{template}` cannot be read: {error}"
            ))
        })?;
        let name = record.display_name().unwrap_or_default();
        let uid = record.uid.clone().unwrap_or_default();
        let text = text.replace("{{name}}", &name).replace("{{uid}}", &uid);
        let (template_keys, template_body) = split_note(&text);
        frontmatter = yaml_mapping(&template_keys);
        body = if template_body.trim().is_empty() {
            body
        } else {
            // The template's own notes section takes the note, or one is added.
            replace_notes_section(
                &template_body,
                &config.notes_heading,
                level,
                record.note.as_deref().unwrap_or(""),
            )
        };
    }
    // A person in native keys is a note of the person schema.
    let type_key = yaml_serde::Value::String("type".to_string());
    if person && !frontmatter.contains_key(&type_key) {
        frontmatter.insert(type_key, yaml_serde::Value::String("person".to_string()));
    }
    for (key, value) in yaml_mapping(keys) {
        frontmatter.insert(key, value);
    }
    let block = format_frontmatter_block(&frontmatter).map_err(AppError::operation)?;
    let mut text = block;
    text.push_str(&body);
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

/// The text of an existing contact note carrying `record`, changing only its
/// contact keys and notes section.
fn updated_note_text(
    config: &ContactsConfig,
    existing: &ContactNoteEntry,
    record: &ContactRecord,
    keys: &[(String, Value)],
) -> Result<String, AppError> {
    let changes: Vec<(String, Option<yaml_serde::Value>)> =
        merge_note_keys(&existing.frontmatter, keys, existing.format)
            .into_iter()
            .map(|(key, value)| {
                (
                    key,
                    value.and_then(|value| yaml_serde::to_value(value).ok()),
                )
            })
            .collect();
    let patched =
        vulcan_core::refactor::patch_frontmatter_source(&existing.source, &existing.path, &changes)
            .map_err(AppError::operation)?;
    let Some(note) = record.note.as_deref() else {
        return Ok(patched);
    };
    let body_start = find_frontmatter_block(&patched).map_or(0, |(_, _, body)| body);
    let level = match existing.format {
        ContactNoteFormat::Native => 2,
        ContactNoteFormat::VcfContacts => 4,
    };
    let body = replace_notes_section(&patched[body_start..], &config.notes_heading, level, note);
    Ok(format!("{}{body}", &patched[..body_start]))
}

/// An avatar file to write, with its bytes.
struct AvatarWrite {
    path: String,
    bytes: Vec<u8>,
}

/// Plan and, unless `dry_run`, apply an import of every card in the sources.
#[allow(clippy::too_many_lines)]
pub fn import_contacts(
    paths: &VaultPaths,
    config: &ContactsConfig,
    request: &ContactImportRequest,
) -> Result<ContactImportReport, AppError> {
    let guard = guard_for(paths, request.permission_profile.as_deref())?;
    let filter = guard.read_filter();
    let format = request.format.unwrap_or(config.format);
    let avatars = request.avatars.unwrap_or(config.avatars);
    let existing = load_contact_notes(paths, config, Some(&filter), None)?;
    let index = vulcan_core::properties::load_note_index_with_filter(paths, Some(&filter))
        .map_err(AppError::operation)?;
    let by_path: BTreeMap<&str, usize> = existing
        .iter()
        .enumerate()
        .map(|(index, contact)| (contact.path.as_str(), index))
        .collect();
    let mut by_uid: BTreeMap<String, usize> = BTreeMap::new();
    for (index, contact) in existing.iter().enumerate() {
        if let Some(uid) = contact.record.uid.as_deref() {
            by_uid.entry(uid.trim().to_string()).or_insert(index);
        }
    }
    let folder = config.folder_prefix().to_string();
    let avatar_folder = config.avatar_folder.trim_matches('/').to_string();
    let mut report = ContactImportReport {
        dry_run: request.dry_run,
        format,
        summary: ContactImportSummary::default(),
        cards: Vec::new(),
        diagnostics: Vec::new(),
        written: Vec::new(),
    };
    let mut planned: BTreeSet<String> = BTreeSet::new();
    let mut seen_uids: BTreeSet<String> = BTreeSet::new();
    let mut changes: Vec<OrdinaryWriteChange> = Vec::new();
    let mut avatar_writes: Vec<AvatarWrite> = Vec::new();
    for source in &request.sources {
        let parsed = contacts_from_vcf(&source.text);
        report
            .diagnostics
            .extend(
                parsed
                    .diagnostics
                    .iter()
                    .map(|diagnostic| ContactImportDiagnostic {
                        source: source.label.clone(),
                        line: diagnostic.line,
                        message: diagnostic.message.clone(),
                    }),
            );
        for card in parsed.cards {
            let mut record = card.record;
            let card_uid = record
                .uid
                .as_deref()
                .is_some_and(|uid| !uid.trim().is_empty());
            if record
                .uid
                .as_deref()
                .is_none_or(|uid| uid.trim().is_empty())
                && config.assign_uids
            {
                record.uid = Some(derived_uid(&card.fingerprint));
            }
            let mut item = ContactImportItem {
                source: source.label.clone(),
                line: card.line,
                name: record.display_name(),
                uid: record.uid.clone(),
                action: ContactImportAction::Skip,
                path: None,
                matched_by: None,
                avatar: None,
                reason: None,
                losses: card.losses,
                warnings: card.warnings,
            };
            report.summary.cards += 1;
            if let Some(uid) = record.uid.as_deref() {
                if !seen_uids.insert(uid.trim().to_string()) {
                    item.reason = Some(format!("UID `{uid}` appears earlier in this import"));
                    report.summary.skipped += 1;
                    report.cards.push(item);
                    continue;
                }
            }
            let mut target = record
                .uid
                .as_deref()
                .and_then(|uid| by_uid.get(uid.trim()))
                .map(|index| &existing[*index]);
            if target.is_none() {
                // No note has the UID: match person and contact notes the way
                // person notes are matched, by email, then by name. A note
                // with a UID of its own is another contact when the card
                // brings one too; a UID-less card keeps the note's UID.
                let emails: Vec<String> = record
                    .emails
                    .iter()
                    .map(|email| email.value.clone())
                    .collect();
                let name = record.display_name();
                let candidates: Vec<(&ContactNoteEntry, &'static str)> =
                    crate::pim::meeting::person_notes(&index, &emails, name.as_deref())
                        .into_iter()
                        .filter_map(|found| {
                            by_path
                                .get(found.path.as_str())
                                .map(|index| (&existing[*index], found.matched_by))
                        })
                        .filter(|(contact, _)| {
                            !card_uid
                                || contact
                                    .record
                                    .uid
                                    .as_deref()
                                    .is_none_or(|uid| uid.trim().is_empty())
                        })
                        .collect();
                match candidates.as_slice() {
                    [] => {}
                    [(contact, matched_by)] => {
                        if !card_uid {
                            if let Some(uid) = contact
                                .record
                                .uid
                                .as_ref()
                                .filter(|uid| !uid.trim().is_empty())
                            {
                                record.uid = Some(uid.clone());
                                item.uid = Some(uid.clone());
                            }
                        }
                        item.matched_by = Some(matched_by);
                        target = Some(contact);
                    }
                    several => {
                        let paths: Vec<&str> = several
                            .iter()
                            .map(|(contact, _)| contact.path.as_str())
                            .collect();
                        item.reason = Some(format!(
                            "matches several notes by {}: {}; give one of them the card's UID or an email address to choose",
                            several[0].1,
                            paths.join(", ")
                        ));
                        report.summary.skipped += 1;
                        report.cards.push(item);
                        continue;
                    }
                }
            }
            if let Some(contact) = target.filter(|contact| planned.contains(&contact.path)) {
                item.path = Some(contact.path.clone());
                item.reason = Some(format!(
                    "an earlier card in this import already goes to `{}`",
                    contact.path
                ));
                report.summary.skipped += 1;
                report.cards.push(item);
                continue;
            }
            if target.is_some() && request.no_update {
                item.path = target.map(|contact| contact.path.clone());
                item.reason = Some(if item.matched_by.is_some() {
                    "a matching note exists and updates are off".to_string()
                } else {
                    "a note with this UID exists and updates are off".to_string()
                });
                report.summary.skipped += 1;
                report.cards.push(item);
                continue;
            }
            let path = if let Some(contact) = target {
                contact.path.clone()
            } else {
                let Some(stem) = contact_file_stem(config, &record).or_else(|| {
                    record
                        .uid
                        .as_deref()
                        .map(|uid| uid.trim_start_matches("urn:uuid:").to_string())
                        .map(|uid| vulcan_core::contacts::sanitize_file_stem(&uid))
                        .filter(|stem| !stem.is_empty())
                }) else {
                    item.reason = Some("the card has no name, organization, email address, or UID to name a note after".to_string());
                    report.summary.skipped += 1;
                    report.cards.push(item);
                    continue;
                };
                let preferred = join_path(&folder, &format!("{stem}.md"));
                let taken = exists(paths, &preferred)
                    || planned
                        .iter()
                        .any(|other| other.eq_ignore_ascii_case(&preferred));
                match (taken, request.on_conflict) {
                    (false, _) => preferred,
                    (true, ContactConflictPolicy::Suffix) => {
                        free_path(paths, &planned, &folder, &stem, "md")
                    }
                    (true, ContactConflictPolicy::Skip) => {
                        item.path = Some(preferred.clone());
                        item.reason =
                            Some(format!("`{preferred}` exists and belongs to another note"));
                        report.summary.skipped += 1;
                        report.cards.push(item);
                        continue;
                    }
                    (true, ContactConflictPolicy::Fail) => {
                        return Err(AppError::operation_with_code(
                            "contact_path_conflict",
                            format!(
                                "`{preferred}` exists and belongs to another note (card at {}:{}); choose --on-conflict suffix or skip",
                                source.label, card.line
                            ),
                        ));
                    }
                }
            };
            // Avatars.
            match (&record.avatar, avatars) {
                (Some(_), ContactAvatarPolicy::Omit) => {
                    record.avatar = target.and_then(|contact| contact.record.avatar.clone());
                }
                (Some(ContactAvatar::Data { media_type, bytes }), ContactAvatarPolicy::Extract) => {
                    let extension = ContactAvatar::extension_for(media_type);
                    let stem = note_stem(&path).to_string();
                    let preferred = join_path(&avatar_folder, &format!("{stem}.{extension}"));
                    let same = |candidate: &str| {
                        fs::read(paths.vault_root().join(candidate))
                            .is_ok_and(|current| current == *bytes)
                            || avatar_writes
                                .iter()
                                .any(|write| write.path == candidate && write.bytes == *bytes)
                    };
                    let avatar_path = if same(&preferred) {
                        preferred
                    } else if !exists(paths, &preferred) && !planned.contains(&preferred) {
                        planned.insert(preferred.clone());
                        avatar_writes.push(AvatarWrite {
                            path: preferred.clone(),
                            bytes: bytes.clone(),
                        });
                        preferred
                    } else {
                        let free = free_path(paths, &planned, &avatar_folder, &stem, extension);
                        planned.insert(free.clone());
                        avatar_writes.push(AvatarWrite {
                            path: free.clone(),
                            bytes: bytes.clone(),
                        });
                        free
                    };
                    item.avatar = Some(avatar_path.clone());
                    record.avatar = Some(ContactAvatar::Attachment(avatar_path));
                }
                (None, _) => {
                    record.avatar = target.and_then(|contact| contact.record.avatar.clone());
                }
                _ => {}
            }
            // An organization the note links (`[[Acme]]`) is exported as its
            // text; the same text coming back keeps the link.
            if let Some(contact) = target {
                for (incoming, current) in record
                    .organization
                    .iter_mut()
                    .zip(&contact.record.organization)
                {
                    if *incoming != *current && *incoming == link_display_text(current) {
                        incoming.clone_from(current);
                    }
                }
            }
            let note_format = target.map_or(format, |contact| contact.format);
            let (keys, body, format_losses) = contact_to_note(&record, config, note_format);
            item.losses.extend(format_losses);
            let level = match note_format {
                ContactNoteFormat::Native => 2,
                ContactNoteFormat::VcfContacts => 4,
            };
            let (before, after) = match target {
                // A note that already says the same is left as written, even
                // when its keys are spelled differently.
                Some(contact) if contact.record == record => {
                    (Some(contact.source.clone()), contact.source.clone())
                }
                Some(contact) => (
                    Some(contact.source.clone()),
                    updated_note_text(config, contact, &record, &keys)?,
                ),
                None => (
                    None,
                    new_note_text(
                        paths,
                        config,
                        &record,
                        &keys,
                        &body,
                        level,
                        note_format == ContactNoteFormat::Native && record.is_individual(),
                    )?,
                ),
            };
            item.action = match &before {
                Some(before) if *before == after => ContactImportAction::Unchanged,
                Some(_) => ContactImportAction::Update,
                None => ContactImportAction::Create,
            };
            match item.action {
                ContactImportAction::Create => report.summary.created += 1,
                ContactImportAction::Update => report.summary.updated += 1,
                ContactImportAction::Unchanged => report.summary.unchanged += 1,
                ContactImportAction::Skip => report.summary.skipped += 1,
            }
            if !item.losses.is_empty() {
                report.summary.lossy += 1;
            }
            planned.insert(path.clone());
            item.path = Some(path.clone());
            if item.action != ContactImportAction::Unchanged {
                changes.push(OrdinaryWriteChange {
                    path,
                    before,
                    after: Some(after),
                });
            }
            report.cards.push(item);
        }
    }
    // Avatars only count when a note that links them is written.
    let linked: BTreeSet<&str> = report
        .cards
        .iter()
        .filter(|item| {
            matches!(
                item.action,
                ContactImportAction::Create | ContactImportAction::Update
            )
        })
        .filter_map(|item| item.avatar.as_deref())
        .collect();
    avatar_writes.retain(|write| linked.contains(write.path.as_str()));
    report.written = changes
        .iter()
        .map(|change| change.path.clone())
        .chain(avatar_writes.iter().map(|write| write.path.clone()))
        .collect();
    report.written.sort();
    if request.dry_run || report.written.is_empty() {
        return Ok(report);
    }
    if report.summary.lossy > 0 && !request.accept_loss {
        return Err(AppError::operation_with_code(
            "contact_import_lossy",
            format!(
                "{} card(s) would lose information; review them with --dry-run and pass --accept-loss to import anyway",
                report.summary.lossy
            ),
        ));
    }
    for path in &report.written {
        guard.check_write_path(path).map_err(AppError::operation)?;
    }
    write_avatars(paths, &avatar_writes)?;
    apply_planned_note_write(
        paths,
        &PlannedNoteWrite::new(&changes, request.permission_profile.as_deref()).rewrite_journal(),
    )?;
    Ok(report)
}

/// Create the planned avatar files under the vault write lock, before the
/// notes that link them. A file that appeared since planning is accepted
/// only when it holds the same bytes; anything else is refused rather than
/// overwritten.
fn write_avatars(paths: &VaultPaths, writes: &[AvatarWrite]) -> Result<(), AppError> {
    if writes.is_empty() {
        return Ok(());
    }
    let _lock = vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
    for write in writes {
        let path = Path::new(&write.path);
        match vulcan_core::paths::secure_create_atomic(paths.vault_root(), path, &write.bytes) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let stored = vulcan_core::paths::secure_read(paths.vault_root(), path)
                    .map_err(AppError::operation)?;
                if stored != write.bytes {
                    return Err(AppError::operation_with_code(
                        "contact_avatar_conflict",
                        format!(
                            "`{}` appeared with different content during the import",
                            write.path
                        ),
                    ));
                }
            }
            Err(error) => {
                return Err(AppError::operation(format!(
                    "failed to write `{}`: {error}",
                    write.path
                )))
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vulcan_core::{scan_vault, ScanMode};

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        fs::create_dir_all(temp.path().join(".vulcan")).expect("vulcan dir");
        (temp, paths)
    }

    fn import(
        paths: &VaultPaths,
        config: &ContactsConfig,
        text: &str,
        dry_run: bool,
    ) -> ContactImportReport {
        let report = import_contacts(
            paths,
            config,
            &ContactImportRequest {
                sources: vec![ContactImportSource {
                    label: "in.vcf".into(),
                    text: text.into(),
                }],
                dry_run,
                accept_loss: true,
                ..ContactImportRequest::default()
            },
        )
        .expect("import");
        scan_vault(paths, ScanMode::Incremental).expect("scan");
        report
    }

    const CARDS: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Lovelace;Ada;;;\r\nFN:Ada Lovelace\r\nEMAIL;TYPE=home:ada@example.com\r\nPHOTO;ENCODING=b;TYPE=PNG:iVBORw0KGgo=\r\nNOTE:Wrote the first algorithm.\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nKIND:org\r\nFN:Analytical Engines\r\nUID:urn:uuid:org-1\r\nEND:VCARD\r\n";

    #[test]
    fn imports_plans_then_writes_and_reimports_idempotently() {
        let (temp, paths) = vault();
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let config = ContactsConfig::default();
        let plan = import(&paths, &config, CARDS, true);
        assert_eq!(plan.summary.created, 2);
        assert!(!temp.path().join("Contacts").exists());
        assert_eq!(
            plan.written,
            [
                "Contacts/Analytical Engines.md",
                "Contacts/Ada Lovelace.md",
                "Contacts/Avatars/Ada Lovelace.png"
            ]
            .iter()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
        );
        let applied = import(&paths, &config, CARDS, false);
        assert_eq!(applied.summary.created, 2);
        let ada = fs::read_to_string(temp.path().join("Contacts/Ada Lovelace.md")).expect("note");
        assert!(
            ada.contains("avatar: \"[[Contacts/Avatars/Ada Lovelace.png]]\""),
            "{ada}"
        );
        assert!(ada.contains("uid: urn:uuid:"), "{ada}");
        assert!(
            ada.ends_with("## Notes\n\nWrote the first algorithm.\n"),
            "{ada}"
        );
        assert!(temp
            .path()
            .join("Contacts/Avatars/Ada Lovelace.png")
            .is_file());
        let again = import(&paths, &config, CARDS, false);
        assert_eq!(again.summary.unchanged, 2, "{:?}", again.cards);
        assert!(again.written.is_empty());

        let query = query_contacts(&paths, &config, &ContactSelection::default()).expect("query");
        assert_eq!(query.contacts.len(), 2);
        let validation =
            validate_contacts(&paths, &config, &ContactSelection::default()).expect("validate");
        assert_eq!(validation.errors, 0, "{:?}", validation.notes);

        let export =
            export_contacts(&paths, &config, &ContactExportRequest::default()).expect("export");
        assert!(export
            .vcf
            .contains("PHOTO:data:image/png;base64,iVBORw0KGgo=\r\n"));
        // The export imports back onto the same notes without changes.
        let round = import(&paths, &config, &export.vcf, false);
        assert_eq!(round.summary.unchanged, 2, "{:?}", round.cards);
    }

    #[test]
    fn linked_organizations_export_as_text_and_import_back_as_links() {
        let (temp, paths) = vault();
        fs::create_dir_all(temp.path().join("Contacts")).expect("folder");
        let note = "---\nname: Ada Lovelace\nuid: urn:uuid:ada\norganization: \"[[Clients/Analytical Engines|Engines Ltd]]\"\ndepartment: Research\n---\n";
        fs::write(temp.path().join("Contacts/Ada Lovelace.md"), note).expect("contact");
        fs::write(
            temp.path().join("Contacts/Engines.md"),
            "---\nname: Engines\nkind: org\nuid: urn:uuid:org\norganization: \"[[Engines]]\"\n---\n",
        )
        .expect("organization");
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let config = ContactsConfig::default();

        let export =
            export_contacts(&paths, &config, &ContactExportRequest::default()).expect("export");
        assert!(
            export.vcf.contains("ORG:Engines Ltd;Research\r\n"),
            "{}",
            export.vcf
        );
        assert!(export.vcf.contains("FN:Engines\r\n"), "{}", export.vcf);
        assert!(export.vcf.contains("ORG:Engines\r\n"), "{}", export.vcf);
        assert!(!export.vcf.contains("[["), "{}", export.vcf);

        // The text coming back onto the same notes keeps their links.
        let round = import(&paths, &config, &export.vcf, false);
        assert_eq!(round.summary.unchanged, 2, "{:?}", round.cards);
        assert_eq!(
            fs::read_to_string(temp.path().join("Contacts/Ada Lovelace.md")).unwrap(),
            note
        );
        // A changed organization replaces the link with the new text.
        let moved = export
            .vcf
            .replace("ORG:Engines Ltd;Research", "ORG:Babbage & Co;Research");
        import(&paths, &config, &moved, false);
        let ada = fs::read_to_string(temp.path().join("Contacts/Ada Lovelace.md")).unwrap();
        assert!(ada.contains("organization: Babbage & Co"), "{ada}");
    }

    /// More cards than an ordinary write batch holds (32) import as one
    /// journaled change.
    #[test]
    fn imports_more_cards_than_one_ordinary_batch_holds() {
        let (temp, paths) = vault();
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let cards = (0..40).fold(String::new(), |mut cards, index| {
            use std::fmt::Write as _;
            let _ = write!(
                cards,
                "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Person {index:02}\r\nUID:urn:uuid:p-{index}\r\nEND:VCARD\r\n"
            );
            cards
        });
        let report = import(&paths, &ContactsConfig::default(), &cards, false);
        assert_eq!(report.summary.created, 40);
        assert!(temp.path().join("Contacts/Person 39.md").is_file());
    }

    #[test]
    fn avatar_writes_never_overwrite_a_file_that_appeared_meanwhile() {
        let (temp, paths) = vault();
        let write = |bytes: &[u8]| AvatarWrite {
            path: "Contacts/Avatars/A.png".to_string(),
            bytes: bytes.to_vec(),
        };
        write_avatars(&paths, &[write(b"one")]).expect("created");
        write_avatars(&paths, &[write(b"one")]).expect("same bytes are accepted");
        let error = write_avatars(&paths, &[write(b"two")]).expect_err("different bytes");
        assert!(error.to_string().contains("appeared"), "{error}");
        assert_eq!(
            fs::read(temp.path().join("Contacts/Avatars/A.png")).expect("read"),
            b"one"
        );
    }

    #[test]
    fn updates_keep_other_content_and_conflicts_follow_the_policy() {
        let (temp, paths) = vault();
        fs::create_dir_all(temp.path().join("Contacts")).expect("dir");
        fs::write(
            temp.path().join("Contacts/Ada Lovelace.md"),
            "---\nstatus: friend\nname: Ada Lovelace\nemail: old@example.com\nuid: urn:uuid:ada\n---\nIntro\n\n## Notes\n\nOld note\n\n## Meetings\n\n- 2026\n",
        )
        .expect("note");
        fs::write(
            temp.path().join("Contacts/Grace Hopper.md"),
            "Someone else's note\n",
        )
        .expect("note");
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let config = ContactsConfig::default();
        let cards = "BEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:ada\nFN:Ada Lovelace\nEMAIL:ada@example.com\nNOTE:New note\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:grace\nFN:Grace Hopper\nEND:VCARD\n";
        let report = import(&paths, &config, cards, false);
        assert_eq!(report.summary.updated, 1);
        assert_eq!(report.summary.created, 1);
        let ada = fs::read_to_string(temp.path().join("Contacts/Ada Lovelace.md")).expect("note");
        assert_eq!(
            ada,
            "---\nstatus: friend\nname: Ada Lovelace\nemail: ada@example.com\nuid: urn:uuid:ada\n---\nIntro\n\n## Notes\n\nNew note\n\n## Meetings\n\n- 2026\n"
        );
        assert!(temp.path().join("Contacts/Grace Hopper 2.md").is_file());
        assert_eq!(
            fs::read_to_string(temp.path().join("Contacts/Grace Hopper.md")).expect("note"),
            "Someone else's note\n"
        );

        let failing = import_contacts(
            &paths,
            &config,
            &ContactImportRequest {
                sources: vec![ContactImportSource {
                    label: "in.vcf".into(),
                    text:
                        "BEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:other\nFN:Grace Hopper\nEND:VCARD\n"
                            .into(),
                }],
                on_conflict: ContactConflictPolicy::Fail,
                ..ContactImportRequest::default()
            },
        );
        assert!(failing.is_err());
    }

    #[test]
    fn refuses_lossy_writes_unless_accepted_and_skips_duplicate_uids() {
        let (temp, paths) = vault();
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let config = ContactsConfig {
            format: ContactNoteFormat::VcfContacts,
            ..ContactsConfig::default()
        };
        let cards = "BEGIN:VCARD\nVERSION:4.0\nUID:u1\nFN:Kim\nitem1.EMAIL:kim@example.com\nitem1.X-ABLabel:Blog\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nUID:u1\nFN:Kim again\nEND:VCARD\n";
        let request = ContactImportRequest {
            sources: vec![ContactImportSource {
                label: "in.vcf".into(),
                text: cards.into(),
            }],
            ..ContactImportRequest::default()
        };
        let error = import_contacts(&paths, &config, &request).expect_err("lossy import refused");
        assert!(error.to_string().contains("--accept-loss"));
        assert!(!temp.path().join("Contacts").exists());
        let report = import_contacts(
            &paths,
            &config,
            &ContactImportRequest {
                accept_loss: true,
                ..request
            },
        )
        .expect("import");
        assert_eq!(report.summary.lossy, 1);
        assert_eq!(report.summary.skipped, 1);
        let kim = fs::read_to_string(temp.path().join("Contacts/Kim.md")).expect("note");
        assert!(kim.contains("EMAIL: kim@example.com\n"), "{kim}");
        assert!(kim.contains("VERSION: \"4.0\"\n"), "{kim}");
        assert!(kim.contains("#### Notes\n"), "{kim}");
    }

    #[test]
    fn validates_duplicates_and_avatars() {
        let (temp, paths) = vault();
        fs::create_dir_all(temp.path().join("Contacts")).expect("dir");
        fs::write(
            temp.path().join("Contacts/A.md"),
            "---\nname: A\nuid: same\navatar: \"[[Contacts/missing.png]]\"\n---\n",
        )
        .expect("note");
        fs::write(
            temp.path().join("Contacts/B.md"),
            "---\nname: B\nuid: same\navatar: ../../etc/passwd\n---\n",
        )
        .expect("note");
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let report = validate_contacts(
            &paths,
            &ContactsConfig::default(),
            &ContactSelection::default(),
        )
        .expect("validate");
        let codes: Vec<(&str, &str)> = report
            .notes
            .iter()
            .flat_map(|note| {
                note.issues
                    .iter()
                    .map(move |issue| (note.path.as_str(), issue.code.as_str()))
            })
            .collect();
        assert_eq!(
            codes,
            [
                ("Contacts/A.md", "duplicate-uid"),
                ("Contacts/A.md", "missing-avatar"),
                ("Contacts/B.md", "duplicate-uid"),
                ("Contacts/B.md", "avatar-outside-vault"),
            ]
        );
    }

    /// A shortest-form link such as the one a move writes resolves through
    /// the index, for validation and export alike.
    #[test]
    fn shortest_form_avatar_links_resolve_through_the_index() {
        let (temp, paths) = vault();
        fs::create_dir_all(temp.path().join("Contacts/Avatars")).expect("dir");
        fs::write(temp.path().join("Contacts/Avatars/a.png"), b"\x89PNG").expect("avatar");
        fs::write(
            temp.path().join("Contacts/A.md"),
            "---\nname: A\nuid: a\navatar: \"[[a.png]]\"\n---\n",
        )
        .expect("note");
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let config = ContactsConfig::default();
        let report =
            validate_contacts(&paths, &config, &ContactSelection::default()).expect("validate");
        assert_eq!(
            (report.contacts, report.errors),
            (1, 0),
            "{:?}",
            report.notes
        );
        let export =
            export_contacts(&paths, &config, &ContactExportRequest::default()).expect("export");
        assert!(
            export
                .vcf
                .contains("PHOTO:data:image/png;base64,iVBORw==\r\n"),
            "{export:?}"
        );
    }

    fn summary(report: &ContactImportReport) -> Vec<(ContactImportAction, Option<&str>)> {
        report
            .cards
            .iter()
            .map(|item| (item.action, item.path.as_deref()))
            .collect()
    }

    #[test]
    fn cards_without_a_matching_uid_find_person_notes_by_email_then_name() {
        let (temp, paths) = vault();
        let config = ContactsConfig::default();
        fs::create_dir_all(temp.path().join("People")).unwrap();
        // A person note outside the contacts folder, matched by address.
        fs::write(
            temp.path().join("People/Kim.md"),
            "---\ntype: person\nemail: KIM@example.com\nstatus: friend\n---\nMet at the conference.\n",
        )
        .unwrap();
        // A VCF Contacts note, matched by its `FN`.
        fs::create_dir_all(temp.path().join("Contacts")).unwrap();
        fs::write(
            temp.path().join("Contacts/Sam Roe.md"),
            "---\nFN: Sam Roe\nTEL[CELL]: \"+1 555 0100\"\nVERSION: \"4.0\"\n---\n#### Notes\n\n#Contact\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let cards = "BEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:kim\nFN:Kim Lee\nEMAIL:kim@example.com\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nFN:Sam Roe\nEMAIL:sam@example.com\nTEL;TYPE=cell:+1 555 0100\nEND:VCARD\n";
        let report = import(&paths, &config, cards, false);
        assert_eq!(
            summary(&report),
            [
                (ContactImportAction::Update, Some("People/Kim.md")),
                (ContactImportAction::Update, Some("Contacts/Sam Roe.md")),
            ]
        );
        assert_eq!(report.cards[0].matched_by, Some("email"));
        assert_eq!(report.cards[1].matched_by, Some("name"));
        let kim = fs::read_to_string(temp.path().join("People/Kim.md")).unwrap();
        assert!(kim.starts_with("---\ntype: person\n"), "{kim}");
        assert!(kim.contains("status: friend"), "{kim}");
        assert!(kim.contains("uid: urn:uuid:kim"), "{kim}");
        assert!(kim.contains("name: Kim Lee"), "{kim}");
        assert!(kim.contains("Met at the conference."), "{kim}");
        // The VCF Contacts note keeps its format and gains the address.
        let sam = fs::read_to_string(temp.path().join("Contacts/Sam Roe.md")).unwrap();
        assert!(sam.contains("EMAIL: sam@example.com"), "{sam}");
        assert!(sam.contains("TEL[CELL]"), "{sam}");
        // The UID-less card got a derived UID, now in the note, so the same
        // file imports again as unchanged, matched by UID.
        let again = import(&paths, &config, cards, false);
        assert_eq!(again.summary.unchanged, 2, "{:?}", again.cards);
        assert!(again.cards.iter().all(|item| item.matched_by.is_none()));
        // The card edited on the phone derives another UID, yet still goes to
        // the same note by address, which keeps its UID.
        let edited = "BEGIN:VCARD\nVERSION:4.0\nFN:Sam Roe\nEMAIL:sam@example.com\nTEL;TYPE=cell:+1 555 0100\nTITLE:Engineer\nEND:VCARD\n";
        let report = import(&paths, &config, edited, false);
        assert_eq!(
            summary(&report),
            [(ContactImportAction::Update, Some("Contacts/Sam Roe.md"))]
        );
        let sam_uid = again.cards[1].uid.clone();
        assert_eq!(report.cards[0].uid, sam_uid);
        assert!(!temp.path().join("Contacts/Sam Roe 2.md").exists());
    }

    #[test]
    fn ambiguous_and_foreign_matches_are_not_chosen() {
        let (temp, paths) = vault();
        let config = ContactsConfig::default();
        fs::create_dir_all(temp.path().join("Contacts")).unwrap();
        for name in ["Alex A", "Alex B"] {
            fs::write(
                temp.path().join(format!("Contacts/{name}.md")),
                "---\nname: Alex\nemail: alex@example.com\ntags: [contact]\n---\n",
            )
            .unwrap();
        }
        // Another contact with a UID of its own is never taken over by a
        // card that brings a different UID, even by address.
        fs::write(
            temp.path().join("Contacts/Robin.md"),
            "---\nname: Robin\nemail: robin@example.com\nuid: urn:uuid:robin-1\n---\n",
        )
        .unwrap();
        // A plain note named like the card is not a person note.
        fs::write(temp.path().join("Jo.md"), "Jo's trip notes.\n").unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let cards = "BEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:alex\nFN:Alex\nEMAIL:alex@example.com\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:robin-2\nFN:Robin\nEMAIL:robin@example.com\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:jo\nFN:Jo\nEND:VCARD\n";
        let report = import(&paths, &config, cards, true);
        assert_eq!(report.cards[0].action, ContactImportAction::Skip);
        let reason = report.cards[0].reason.as_deref().unwrap();
        assert!(
            reason.contains("several notes by email: Contacts/Alex A.md, Contacts/Alex B.md"),
            "{reason}"
        );
        assert_eq!(
            summary(&report)[1..],
            [
                (ContactImportAction::Create, Some("Contacts/Robin 2.md")),
                (ContactImportAction::Create, Some("Contacts/Jo.md")),
            ]
        );
    }

    #[test]
    fn renamed_notes_keep_their_card_and_vanished_cards_leave_notes_alone() {
        let (temp, paths) = vault();
        let config = ContactsConfig::default();
        let cards = "BEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:ada\nFN:Ada Lovelace\nEMAIL:ada@example.com\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:grace\nFN:Grace Hopper\nEND:VCARD\n";
        scan_vault(&paths, ScanMode::Full).unwrap();
        import(&paths, &config, cards, false);
        let ada = fs::read_to_string(temp.path().join("Contacts/Ada Lovelace.md")).unwrap();
        assert!(ada.starts_with("---\ntype: person\n"), "{ada}");
        // Renamed inside the folder, and moved out of it: the UID finds both,
        // the person schema's `type` keeps the moved one a contact.
        fs::create_dir_all(temp.path().join("People")).unwrap();
        fs::rename(
            temp.path().join("Contacts/Ada Lovelace.md"),
            temp.path().join("People/Countess.md"),
        )
        .unwrap();
        fs::rename(
            temp.path().join("Contacts/Grace Hopper.md"),
            temp.path().join("Contacts/Amazing Grace.md"),
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let moved = "BEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:ada\nFN:Ada Lovelace\nEMAIL:ada@example.com\nTEL:+44 20 7946 0000\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:grace\nFN:Grace Hopper\nEND:VCARD\n";
        let report = import(&paths, &config, moved, false);
        assert_eq!(
            summary(&report),
            [
                (ContactImportAction::Update, Some("People/Countess.md")),
                (
                    ContactImportAction::Unchanged,
                    Some("Contacts/Amazing Grace.md")
                ),
            ]
        );
        // A later file without Grace leaves her note as it is: a vCard file
        // is an export, not a collection whose membership Vulcan mirrors.
        let before = fs::read_to_string(temp.path().join("Contacts/Amazing Grace.md")).unwrap();
        let report = import(
            &paths,
            &config,
            &moved[..moved
                .find("BEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:grace")
                .unwrap()],
            false,
        );
        assert_eq!(report.summary.cards, 1);
        assert_eq!(
            fs::read_to_string(temp.path().join("Contacts/Amazing Grace.md")).unwrap(),
            before
        );
    }

    #[test]
    fn imported_people_validate_against_the_person_type_and_round_trip() {
        let (temp, paths) = vault();
        let config = ContactsConfig::default();
        fs::write(temp.path().join("mdbase.yaml"), "spec_version: '0.3.0'\n").unwrap();
        crate::pim::types::install_starter_types(&paths, None, false).unwrap();
        fs::create_dir_all(temp.path().join("People")).unwrap();
        fs::write(
            temp.path().join("People/Kim.md"),
            "---\ntype: person\nemail: kim@example.com\nemails: [kim@old.example]\nbirthday: --03-14\n---\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let cards = "BEGIN:VCARD\nVERSION:3.0\nN:Lovelace;Ada;;Countess;\nFN:Ada Lovelace\nEMAIL;TYPE=home:ada@example.com\nEMAIL;TYPE=work,pref:countess@example.org\nTEL;TYPE=cell:+44 20 7946 0000\nADR;TYPE=home:;;12 St James's Square;London;;;UK\nBDAY:1815-12-10\nORG:Analytical Engines;Research\nTITLE:Countess\nURL:https://example.org\nX-CUSTOM:kept\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nKIND:org\nFN:Analytical Engines\nUID:urn:uuid:org-1\nEND:VCARD\n";
        import(&paths, &config, cards, false);
        let org = fs::read_to_string(temp.path().join("Contacts/Analytical Engines.md")).unwrap();
        assert!(!org.contains("type: person"), "{org}");
        let validation = crate::mdbase::build_mdbase_validate_report(&paths, None, None).unwrap();
        let people: Vec<&str> = validation
            .records
            .iter()
            .filter(|record| record.types.iter().any(|name| name == "person"))
            .map(|record| record.path.as_str())
            .collect();
        assert_eq!(
            people,
            ["Contacts/Countess Ada Lovelace.md", "People/Kim.md"]
        );
        assert!(validation.valid, "{validation:#?}");

        // Person notes export as cards and the export imports back unchanged.
        let export = export_contacts(
            &paths,
            &config,
            &ContactExportRequest {
                selection: ContactSelection::default(),
                avatars: ContactExportAvatars::default(),
            },
        )
        .unwrap();
        assert!(
            export.vcf.contains("EMAIL:kim@old.example"),
            "{}",
            export.vcf
        );
        assert_eq!(export.contacts.len(), 3);
        // Kim had no UID: the first import of the export finds the note by
        // address, gives it the card's UID and puts both addresses under
        // `email`; from then on the round trip is unchanged.
        let first = import(&paths, &config, &export.vcf, false);
        let kim = first
            .cards
            .iter()
            .find(|item| item.path.as_deref() == Some("People/Kim.md"))
            .unwrap();
        assert_eq!(
            (kim.action, kim.matched_by),
            (ContactImportAction::Update, Some("email"))
        );
        assert_eq!(first.summary.unchanged, 2, "{:?}", first.cards);
        let text = fs::read_to_string(temp.path().join("People/Kim.md")).unwrap();
        assert!(!text.contains("emails:"), "{text}");
        assert!(text.contains("kim@old.example"), "{text}");
        let export = export_contacts(
            &paths,
            &config,
            &ContactExportRequest {
                selection: ContactSelection::default(),
                avatars: ContactExportAvatars::default(),
            },
        )
        .unwrap();
        let again = import(&paths, &config, &export.vcf, false);
        assert_eq!(again.summary.unchanged, 3, "{:?}", again.cards);
        let validation = crate::mdbase::build_mdbase_validate_report(&paths, None, None).unwrap();
        assert!(validation.valid, "{validation:#?}");
    }
}
