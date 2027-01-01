//! Data-template workflows (`docs/design/knap.md` §6): finding a template,
//! rendering it over data under the vault's `[data_templates]` limits, and
//! checking it. Note creation from a rendered template goes through
//! [`crate::notes::apply_note_create_with_options`].

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use vulcan_core::data_templates::{self, DataTemplateReport, DATA_TEMPLATE_EXTENSIONS};
use vulcan_core::knap::Value;
use vulcan_core::paths::{
    normalize_relative_input_path, secure_read_to_string, RelativePathOptions,
};
use vulcan_core::{
    load_vault_config, resolve_permission_profile, PermissionGuard, ProfilePermissionGuard,
    VaultConfig, VaultPaths,
};

use crate::AppError;

/// A data template read from disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedDataTemplate {
    /// Vault-relative path, or the filesystem path of a template outside the
    /// vault.
    pub path: String,
    pub source: String,
}

/// A render or check report with the template it read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DataTemplateCommandReport {
    pub template: String,
    #[serde(flatten)]
    pub report: DataTemplateReport,
}

/// Finds and reads the data template `reference` names:
///
/// 1. an absolute filesystem path (inside the vault it counts as the vault
///    path; outside, only without a permission profile);
/// 2. a vault-relative path;
/// 3. a name in the `[data_templates] folder`, as given or with `.knap.md`,
///    `.knap`, or `.md` appended.
///
/// # Errors
///
/// When nothing matches, the permission profile denies the read, or the file
/// cannot be read.
pub fn load_data_template(
    paths: &VaultPaths,
    config: &VaultConfig,
    reference: &str,
    permission_profile: Option<&str>,
) -> Result<LoadedDataTemplate, AppError> {
    let guard = permission_profile
        .map(|profile| {
            resolve_permission_profile(paths, Some(profile))
                .map(|selection| ProfilePermissionGuard::new(paths, selection))
                .map_err(AppError::operation)
        })
        .transpose()?;
    let absolute = Path::new(reference);
    if absolute.is_absolute() {
        if let Some(relative) = vault_relative(paths, absolute) {
            return read_vault_template(paths, guard.as_ref(), &relative);
        }
        if guard.is_some() {
            return Err(AppError::operation(format!(
                "data template {reference} is outside the vault, which a permission profile does not allow"
            )));
        }
        let source = fs::read_to_string(absolute).map_err(|error| {
            AppError::operation(format!("cannot read data template {reference}: {error}"))
        })?;
        return Ok(LoadedDataTemplate {
            path: reference.to_owned(),
            source,
        });
    }
    for candidate in candidates(config, reference) {
        if paths.vault_root().join(&candidate).is_file() {
            return read_vault_template(paths, guard.as_ref(), &candidate);
        }
    }
    Err(AppError::operation_with_code(
        "data_template_not_found",
        format!("data template not found: {reference}"),
    ))
}

/// Renders the loaded template over `data` (a JSON object or null).
///
/// # Errors
///
/// When `data` is neither an object nor null.
pub fn render_data_template(
    config: &VaultConfig,
    template: &LoadedDataTemplate,
    data: &Value,
) -> Result<DataTemplateCommandReport, AppError> {
    let report = data_templates::render(&config.data_templates, &template.source, data)
        .map_err(AppError::operation)?;
    Ok(DataTemplateCommandReport {
        template: template.path.clone(),
        report,
    })
}

/// Parses the loaded template and validates its filters.
#[must_use]
pub fn check_data_template(
    config: &VaultConfig,
    template: &LoadedDataTemplate,
) -> DataTemplateCommandReport {
    DataTemplateCommandReport {
        template: template.path.clone(),
        report: data_templates::check(&config.data_templates, &template.source),
    }
}

/// Loads the vault configuration and the template, then renders it over
/// JSON `data_text` (empty text means no variables).
///
/// # Errors
///
/// As [`load_data_template`], or when the data is not a JSON object.
pub fn render_data_template_command(
    paths: &VaultPaths,
    reference: &str,
    data_text: &str,
    permission_profile: Option<&str>,
) -> Result<DataTemplateCommandReport, AppError> {
    let config = load_vault_config(paths).config;
    let template = load_data_template(paths, &config, reference, permission_profile)?;
    let data = data_templates::parse_data(data_text).map_err(AppError::operation)?;
    render_data_template(&config, &template, &data)
}

/// Loads the vault configuration and the template, then checks it.
///
/// # Errors
///
/// As [`load_data_template`].
pub fn check_data_template_command(
    paths: &VaultPaths,
    reference: &str,
    permission_profile: Option<&str>,
) -> Result<DataTemplateCommandReport, AppError> {
    let config = load_vault_config(paths).config;
    let template = load_data_template(paths, &config, reference, permission_profile)?;
    Ok(check_data_template(&config, &template))
}

fn candidates(config: &VaultConfig, reference: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    let Ok(relative) = normalize_relative_input_path(
        reference,
        RelativePathOptions {
            expected_extension: None,
            append_extension_if_missing: false,
        },
    ) else {
        return candidates;
    };
    candidates.push(relative.clone());
    if let Some(folder) = config.data_templates.folder_path() {
        let named = format!("{folder}/{relative}");
        candidates.push(named.clone());
        for extension in DATA_TEMPLATE_EXTENSIONS.iter().chain(&[".md"]) {
            candidates.push(format!("{named}{extension}"));
        }
    }
    candidates
}

fn read_vault_template(
    paths: &VaultPaths,
    guard: Option<&ProfilePermissionGuard>,
    relative: &str,
) -> Result<LoadedDataTemplate, AppError> {
    if let Some(guard) = guard {
        guard
            .check_read_path(relative)
            .map_err(AppError::operation)?;
    }
    let source =
        secure_read_to_string(paths.vault_root(), Path::new(relative)).map_err(|error| {
            AppError::operation(format!("cannot read data template {relative}: {error}"))
        })?;
    Ok(LoadedDataTemplate {
        path: relative.to_owned(),
        source,
    })
}

fn vault_relative(paths: &VaultPaths, absolute: &Path) -> Option<String> {
    let root =
        fs::canonicalize(paths.vault_root()).unwrap_or_else(|_| PathBuf::from(paths.vault_root()));
    let target = fs::canonicalize(absolute).unwrap_or_else(|_| absolute.to_path_buf());
    let relative = target.strip_prefix(&root).ok()?;
    let relative = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    (!relative.is_empty()).then_some(relative)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use vulcan_core::knap::ErrorCode;

    fn vault(config: &str) -> (TempDir, VaultPaths) {
        let dir = TempDir::new().expect("temp dir");
        let paths = VaultPaths::new(dir.path());
        fs::create_dir_all(dir.path().join(".vulcan")).expect("vulcan dir");
        fs::write(paths.config_file(), config).expect("config");
        (dir, paths)
    }

    #[test]
    fn resolves_vault_paths_then_folder_names() {
        let (dir, paths) = vault("[data_templates]\nfolder = \"Templates/Data\"\n");
        fs::create_dir_all(dir.path().join("Templates/Data")).expect("folder");
        fs::write(
            dir.path().join("Templates/Data/book.knap.md"),
            "# {{ title }}",
        )
        .expect("book");
        fs::write(dir.path().join("Loose.knap"), "[{{ x }}]").expect("loose");
        let config = load_vault_config(&paths).config;

        let named = load_data_template(&paths, &config, "book", None).expect("named");
        assert_eq!(named.path, "Templates/Data/book.knap.md");
        let by_path = load_data_template(&paths, &config, "Loose.knap", None).expect("path");
        assert_eq!(by_path.path, "Loose.knap");
        let absolute = dir.path().join("Loose.knap");
        let by_absolute =
            load_data_template(&paths, &config, absolute.to_str().expect("utf-8"), None)
                .expect("absolute");
        assert_eq!(by_absolute.path, "Loose.knap");
        let missing = load_data_template(&paths, &config, "nope", None).expect_err("missing");
        assert_eq!(missing.code(), Some("data_template_not_found"));
        assert!(load_data_template(&paths, &config, "../escape", None).is_err());
    }

    #[test]
    fn templates_outside_the_vault_need_no_permission_profile() {
        let (_dir, paths) = vault("[permissions.profiles.narrow]\nread = \"all\"\n");
        let outside = TempDir::new().expect("outside");
        let file = outside.path().join("t.knap");
        fs::write(&file, "{{ x }}").expect("template");
        let config = load_vault_config(&paths).config;
        let reference = file.to_str().expect("utf-8");

        let loaded = load_data_template(&paths, &config, reference, None).expect("no profile");
        assert_eq!(loaded.source, "{{ x }}");
        let error =
            load_data_template(&paths, &config, reference, Some("narrow")).expect_err("profile");
        assert!(
            error.message().contains("outside the vault"),
            "{}",
            error.message()
        );
    }

    #[test]
    fn permission_profiles_gate_template_reads() {
        let (dir, paths) =
            vault("[permissions.profiles.narrow]\nread = { allow = [\"folder:Public/**\"] }\n");
        fs::create_dir_all(dir.path().join("Private")).expect("private");
        fs::write(dir.path().join("Private/t.knap.md"), "secret").expect("template");
        let config = load_vault_config(&paths).config;
        assert!(load_data_template(&paths, &config, "Private/t.knap.md", Some("narrow")).is_err());
        assert!(load_data_template(&paths, &config, "Private/t.knap.md", None).is_ok());
    }

    #[test]
    fn render_and_check_commands_report_in_the_shared_shape() {
        let (dir, paths) = vault("");
        fs::write(dir.path().join("t.knap.md"), "# {{ title }}").expect("template");
        fs::write(dir.path().join("bad.knap.md"), "{% for x in y %}").expect("bad");

        let rendered =
            render_data_template_command(&paths, "t.knap.md", r#"{"title": "Hi"}"#, None)
                .expect("render");
        assert_eq!(rendered.report.output, "# Hi");
        let json = serde_json::to_value(&rendered).expect("json");
        assert_eq!(json["template"], "t.knap.md");
        assert_eq!(json["language"], "knap");
        assert_eq!(json["output"], "# Hi");
        assert_eq!(json["errors"], serde_json::json!([]));
        assert_eq!(json["warnings"], serde_json::json!([]));

        let checked = check_data_template_command(&paths, "bad.knap.md", None).expect("check");
        assert_eq!(checked.report.errors[0].code, ErrorCode::ParseError);
        assert!(render_data_template_command(&paths, "t.knap.md", "[1]", None).is_err());
        assert!(render_data_template_command(&paths, "t.knap.md", "{", None).is_err());
    }
}
