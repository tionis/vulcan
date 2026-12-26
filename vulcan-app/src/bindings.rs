//! Workflows over frontmatter bindings (`vulcan.bindings`, roadmap 15.2):
//! list, validate (including items a reference source no longer has), add
//! and remove, with locked YAML-preserving edits.

use serde::Serialize;
use vulcan_core::bindings::{
    load_vault_bindings, validate_vault_bindings, with_binding_added, with_binding_removed,
    BindingDiagnostic, BindingIssue, BindingRelation, BindingSeverity, ExternalBinding,
    NoteBindings,
};
use vulcan_core::config::{IntegrationConnectorConfig, VaultConfig};
use vulcan_core::permissions::PermissionFilter;
use vulcan_core::refactor::RefactorReport;
use vulcan_core::VaultPaths;

use crate::AppError;

#[derive(Debug, Clone, Serialize)]
pub struct BindingsValidation {
    pub valid: bool,
    pub note_count: usize,
    pub binding_count: usize,
    pub diagnostics: Vec<BindingDiagnostic>,
}

/// The readable notes' bindings, optionally only those on `route` or in
/// `note` (a vault-relative path).
pub fn list_bindings(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
    route: Option<&str>,
    note: Option<&str>,
) -> Result<Vec<NoteBindings>, AppError> {
    let mut notes = load_vault_bindings(paths, filter).map_err(AppError::operation)?;
    if let Some(note) = note {
        notes.retain(|bindings| bindings.path == note);
    }
    if let Some(route) = route {
        for bindings in &mut notes {
            bindings.bindings.retain(|binding| binding.route == route);
        }
        notes.retain(|bindings| !bindings.bindings.is_empty());
    }
    Ok(notes)
}

/// Every problem with the readable notes' bindings: malformed entries,
/// unknown routes, relations a route cannot take, exclusive claims by
/// several notes, and references to calendar or contact items that a
/// refreshed source no longer has.
pub fn validate_bindings(
    paths: &VaultPaths,
    config: &VaultConfig,
    filter: Option<&PermissionFilter>,
) -> Result<BindingsValidation, AppError> {
    let notes = load_vault_bindings(paths, filter).map_err(AppError::operation)?;
    let mut diagnostics: Vec<BindingDiagnostic> = notes
        .iter()
        .flat_map(|note| note.diagnostics.iter().cloned())
        .collect();
    diagnostics.extend(validate_vault_bindings(config, &notes));
    diagnostics.extend(vanished_item_diagnostics(paths, config, &notes));
    Ok(BindingsValidation {
        valid: diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != BindingSeverity::Error),
        note_count: notes.len(),
        binding_count: notes.iter().map(|note| note.bindings.len()).sum(),
        diagnostics,
    })
}

/// `stale-binding` warnings for the references in `notes` to calendar or
/// contact items their source's replica no longer has.
pub(crate) fn vanished_item_diagnostics(
    paths: &VaultPaths,
    config: &VaultConfig,
    notes: &[NoteBindings],
) -> Vec<BindingDiagnostic> {
    let mut diagnostics = Vec::new();
    for note in notes {
        for (position, binding) in note.bindings.iter().enumerate() {
            if let Some(message) = vanished_item(paths, config, binding) {
                diagnostics.push(BindingDiagnostic {
                    severity: BindingSeverity::Warning,
                    code: BindingIssue::StaleBinding,
                    path: note.path.clone(),
                    index: Some(note.authored_index(position)),
                    message,
                });
            }
        }
    }
    diagnostics
}

/// A diagnostic when `binding` refers to a calendar or contact item its
/// source's replica does not have. Nothing when there is no replica yet.
fn vanished_item(
    paths: &VaultPaths,
    config: &VaultConfig,
    binding: &ExternalBinding,
) -> Option<String> {
    let route = config.integrations.routes.get(&binding.route)?;
    if !route.connector.is_reference_source() {
        return None;
    }
    let contacts = route.connector == IntegrationConnectorConfig::Carddav;
    match crate::pim::query::item_exists(paths, &binding.route, contacts, &binding.remote_id) {
        Some(false) => Some(format!(
            "`{}` is no longer in source `{}` (as of its last refresh)",
            binding.remote_id, binding.route
        )),
        _ => None,
    }
}

/// One note's bindings: its `vulcan.bindings` entries with their problems,
/// and the HedgeSync bindings it carries, resolved, with the routes that
/// track them.
#[derive(Debug, Clone, Serialize)]
pub struct NoteBindingsView {
    pub path: String,
    pub bindings: Vec<ExternalBinding>,
    pub diagnostics: Vec<BindingDiagnostic>,
    pub hedgedoc: Vec<crate::hedgedoc::bindings::HedgeDocBindingView>,
}

/// The bindings of the readable note `note` (a path, file name, or alias).
///
/// # Errors
///
/// When the note does not resolve under `filter` or the index cannot be
/// read.
pub fn show_bindings(
    paths: &VaultPaths,
    config: &VaultConfig,
    filter: Option<&PermissionFilter>,
    note: &str,
) -> Result<NoteBindingsView, AppError> {
    let path = vulcan_core::graph::resolve_note_reference_with_filter(paths, note, filter)
        .map_err(AppError::operation)?
        .path;
    let index = vulcan_core::properties::load_note_index_with_filter(paths, filter)
        .map_err(AppError::operation)?;
    let record = index
        .values()
        .find(|record| record.document_path == path)
        .ok_or_else(|| {
            AppError::operation(format!("`{path}` is not indexed; run `vulcan scan`"))
        })?;
    let parsed = vulcan_core::bindings::parse_note_bindings(&path, &record.frontmatter);
    let mut diagnostics = parsed.diagnostics.clone();
    diagnostics.extend(validate_vault_bindings(
        config,
        std::slice::from_ref(&parsed),
    ));
    Ok(NoteBindingsView {
        hedgedoc: crate::hedgedoc::bindings::note_hedgedoc_bindings(
            paths,
            config,
            &record.frontmatter,
        ),
        path,
        bindings: parsed.bindings,
        diagnostics,
    })
}

/// Adds `binding` to `note`'s frontmatter. The route must exist and accept
/// the relation; a reference to a calendar or contact source must name an
/// item its replica has.
pub fn add_binding(
    paths: &VaultPaths,
    config: &VaultConfig,
    note: &str,
    binding: &ExternalBinding,
    dry_run: bool,
    permission_profile: Option<&str>,
) -> Result<RefactorReport, AppError> {
    let probe = vulcan_core::bindings::parse_note_bindings(
        note,
        &serde_json::json!({ "vulcan": { "bindings": [binding.to_json()] } }),
    );
    if let Some(diagnostic) = probe.diagnostics.first() {
        return Err(AppError::operation(diagnostic.message.clone()));
    }
    if let Some(diagnostic) = validate_vault_bindings(config, &[probe])
        .into_iter()
        .find(|diagnostic| diagnostic.severity == BindingSeverity::Error)
    {
        return Err(AppError::operation(diagnostic.message));
    }
    if let Some(message) = vanished_item(paths, config, binding) {
        return Err(AppError::operation(message));
    }
    if binding.relation.is_exclusive() {
        // Validation above guarantees the route exists.
        let connector = config.integrations.routes[&binding.route].connector;
        let key = connector.remote_id_key(&binding.remote_id);
        let claimed = load_vault_bindings(paths, None)
            .map_err(AppError::operation)?
            .into_iter()
            .find(|other| {
                other.path != note
                    && other.bindings.iter().any(|existing| {
                        existing.relation.is_exclusive()
                            && existing.route == binding.route
                            && connector.remote_id_key(&existing.remote_id) == key
                    })
            });
        if let Some(other) = claimed {
            return Err(AppError::operation(format!(
                "`{}` on route `{}` already belongs to {}",
                binding.remote_id, binding.route, other.path
            )));
        }
    }
    let binding = binding.clone();
    crate::refactor::update_note_property(
        paths,
        note,
        "vulcan",
        &move |frontmatter| with_binding_added(frontmatter, &binding),
        dry_run,
        permission_profile,
    )
}

/// Removes `note`'s bindings to `remote_id` on `route` (only the one for
/// `recurrence_id`, when given).
pub fn remove_binding(
    paths: &VaultPaths,
    note: &str,
    route: &str,
    remote_id: &str,
    recurrence_id: Option<&str>,
    dry_run: bool,
    permission_profile: Option<&str>,
) -> Result<RefactorReport, AppError> {
    crate::refactor::update_note_property(
        paths,
        note,
        "vulcan",
        &|frontmatter| with_binding_removed(frontmatter, route, remote_id, recurrence_id),
        dry_run,
        permission_profile,
    )
}

/// A `reference` binding to a calendar or contact item.
#[must_use]
pub fn reference_binding(
    route: &str,
    uid: &str,
    contacts: bool,
    recurrence_id: Option<&str>,
) -> ExternalBinding {
    ExternalBinding {
        route: route.to_string(),
        remote_id: uid.to_string(),
        remote_type: Some(if contacts { "contact" } else { "event" }.to_string()),
        relation: BindingRelation::Reference,
        recurrence_id: recurrence_id.map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::pim::replica::{replica_path, Replica, Resource};
    use vulcan_core::{scan_vault, ScanMode};

    fn vault() -> (tempfile::TempDir, VaultPaths, VaultConfig) {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        fs::write(
            paths.config_file(),
            "[integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("Standup.md"),
            "---\ntitle: Standup\n---\nNotes.\n",
        )
        .unwrap();
        Replica::open(&replica_path(&paths, "team"))
            .unwrap()
            .replace_all(
                &[Resource {
                    href: "feed".into(),
                    etag: None,
                    body: b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:standup\r\nDTSTART:20261201T090000Z\r\nSUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n".to_vec(),
                }],
                &[],
            )
            .unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let config = vulcan_core::load_vault_config(&paths).config;
        (dir, paths, config)
    }

    #[test]
    fn bindings_are_added_listed_validated_and_removed() {
        let (dir, paths, config) = vault();
        let binding = reference_binding("team", "standup", false, None);

        let preview = add_binding(&paths, &config, "Standup.md", &binding, true, None).unwrap();
        assert!(preview.dry_run);
        assert!(!fs::read_to_string(dir.path().join("Standup.md"))
            .unwrap()
            .contains("bindings"));

        add_binding(&paths, &config, "Standup.md", &binding, false, None).unwrap();
        let text = fs::read_to_string(dir.path().join("Standup.md")).unwrap();
        assert!(text.starts_with("---\ntitle: Standup\nvulcan:\n"), "{text}");
        assert!(text.contains("remote_id: standup"), "{text}");
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let listed = list_bindings(&paths, None, Some("team"), None).unwrap();
        assert_eq!(listed[0].path, "Standup.md");
        assert!(validate_bindings(&paths, &config, None).unwrap().valid);

        let missing = reference_binding("team", "gone", false, None);
        assert!(
            add_binding(&paths, &config, "Standup.md", &missing, false, None)
                .unwrap_err()
                .to_string()
                .contains("no longer in source")
        );
        let wrong = ExternalBinding {
            relation: BindingRelation::Import,
            ..binding.clone()
        };
        assert!(add_binding(&paths, &config, "Standup.md", &wrong, false, None).is_err());

        // The event vanishes from the source: validation warns, not errors.
        Replica::open(&replica_path(&paths, "team"))
            .unwrap()
            .replace_all(
                &[Resource {
                    href: "feed".into(),
                    etag: None,
                    body: b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nEND:VCALENDAR\r\n".to_vec(),
                }],
                &[],
            )
            .unwrap();
        let report = validate_bindings(&paths, &config, None).unwrap();
        assert!(report.valid);
        assert!(report.diagnostics[0]
            .message
            .contains("no longer in source"));

        remove_binding(&paths, "Standup.md", "team", "standup", None, false, None).unwrap();
        let text = fs::read_to_string(dir.path().join("Standup.md")).unwrap();
        assert_eq!(text, "---\ntitle: Standup\n---\nNotes.\n");
    }

    #[test]
    fn an_exclusive_claim_is_found_under_the_connectors_id_comparison() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        fs::write(
            paths.config_file(),
            "[integrations.routes.wiki]\nconnector = \"outline\"\nprofile = \"wiki\"\n",
        )
        .unwrap();
        fs::write(dir.path().join("A.md"), "A.\n").unwrap();
        fs::write(dir.path().join("B.md"), "B.\n").unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let config = vulcan_core::load_vault_config(&paths).config;
        let binding = |remote_id: &str| ExternalBinding {
            route: "wiki".into(),
            remote_id: remote_id.into(),
            remote_type: None,
            relation: BindingRelation::Publication,
            recurrence_id: None,
        };
        let uuid = "0193f7a2-5b6c-7d8e-9f00-aabbccddeeff";
        add_binding(&paths, &config, "A.md", &binding(uuid), false, None).unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let error = add_binding(
            &paths,
            &config,
            "B.md",
            &binding(&uuid.to_uppercase()),
            false,
            None,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("already belongs to A.md"),
            "{error}"
        );
    }
}
