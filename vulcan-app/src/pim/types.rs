//! Starter mdbase types for vault-owned calendar data: `event` (single, or
//! a simple RRULE without overrides) and `person`, with plain keys.

use serde::Serialize;
use vulcan_core::mdbase::load_mdbase_collection;
use vulcan_core::VaultPaths;

use crate::notes::{apply_note_create, NoteCreateRequest};
use crate::AppError;

/// `(type name, type file)`.
pub const STARTER_TYPES: [(&str, &str); 2] = [
    ("event", include_str!("types/event.md")),
    ("person", include_str!("types/person.md")),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TypeInstallReport {
    pub dry_run: bool,
    pub types_folder: String,
    /// Type files written (or that would be).
    pub installed: Vec<String>,
    /// Type files that already exist and are left as they are.
    pub kept: Vec<String>,
}

/// Installs the starter types into the vault's mdbase types folder. Files
/// that exist are kept, so edited types are never overwritten.
pub fn install_starter_types(
    paths: &VaultPaths,
    permission_profile: Option<&str>,
    dry_run: bool,
) -> Result<TypeInstallReport, AppError> {
    let collection = load_mdbase_collection(paths.vault_root())
        .map_err(AppError::operation)?
        .ok_or_else(|| {
            AppError::operation(
                "the vault is not an mdbase collection: create `mdbase.yaml` (for example `spec_version: \"0.3.0\"`) first",
            )
        })?;
    let folder = collection
        .config
        .settings
        .types_folder
        .trim_matches('/')
        .to_string();
    let mut report = TypeInstallReport {
        dry_run,
        types_folder: folder.clone(),
        installed: Vec::new(),
        kept: Vec::new(),
    };
    for (name, text) in STARTER_TYPES {
        let path = if folder.is_empty() {
            format!("{name}.md")
        } else {
            format!("{folder}/{name}.md")
        };
        if paths.vault_root().join(&path).exists() {
            report.kept.push(path);
            continue;
        }
        if !dry_run {
            let (frontmatter, body) = split(text)?;
            apply_note_create(
                paths,
                &NoteCreateRequest {
                    path: path.clone(),
                    template: None,
                    frontmatter: Some(frontmatter),
                    body,
                },
                permission_profile,
                vulcan_core::Verbosity::Quiet,
            )?;
        }
        report.installed.push(path);
    }
    Ok(report)
}

fn split(text: &str) -> Result<(yaml_serde::Mapping, String), AppError> {
    let rest = text
        .strip_prefix("---\n")
        .ok_or_else(|| AppError::operation("a starter type has no frontmatter"))?;
    let (yaml, body) = rest
        .split_once("\n---\n")
        .ok_or_else(|| AppError::operation("a starter type's frontmatter is not closed"))?;
    let mapping = yaml_serde::from_str(yaml).map_err(AppError::operation)?;
    Ok((mapping, body.trim_start_matches('\n').to_string()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn starter_types_parse_and_install_once() {
        for (_, text) in STARTER_TYPES {
            let (frontmatter, body) = split(text).unwrap();
            assert!(frontmatter.contains_key("schema"));
            assert!(!body.is_empty());
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        assert!(install_starter_types(&paths, None, false).is_err());

        fs::write(dir.path().join("mdbase.yaml"), "spec_version: '0.3.0'\n").unwrap();
        let preview = install_starter_types(&paths, None, true).unwrap();
        assert_eq!(preview.installed, ["_types/event.md", "_types/person.md"]);
        assert!(!dir.path().join("_types").exists());

        fs::create_dir_all(dir.path().join("_types")).unwrap();
        fs::write(dir.path().join("_types/person.md"), "mine\n").unwrap();
        let report = install_starter_types(&paths, None, false).unwrap();
        assert_eq!(report.installed, ["_types/event.md"]);
        assert_eq!(report.kept, ["_types/person.md"]);
        assert_eq!(
            fs::read_to_string(dir.path().join("_types/person.md")).unwrap(),
            "mine\n"
        );

        let collection = load_mdbase_collection(dir.path()).unwrap().unwrap();
        assert!(
            collection.diagnostics.is_empty(),
            "{:?}",
            collection.diagnostics
        );
    }
}
