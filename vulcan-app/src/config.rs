use crate::daemon_config_file::{read_device_section, write_device_section, DeviceSection};
use crate::AppError;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use toml::Value as TomlValue;
use vulcan_core::paths::{secure_create_atomic, secure_replace, secure_write};
use vulcan_core::{
    default_config_template, ensure_vulcan_dir, load_permission_profiles,
    load_permission_profiles_with_overrides, load_vault_config, load_vault_config_with_overrides,
    validate_vulcan_overrides_toml, ConfigDiagnostic, ConfigDiagnosticKind, PermissionProfile,
    VaultConfig, VaultPaths,
};

/// Files touched by a shared config update, including a newly created ignore file.
#[must_use]
pub fn config_set_changed_files(paths: &VaultPaths, had_gitignore: bool) -> Vec<String> {
    let mut changed = vec![".vulcan/config.toml".to_string()];
    if !had_gitignore && paths.gitignore_file().exists() {
        changed.push(".vulcan/.gitignore".to_string());
    }
    changed
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigShowReport {
    pub section: Option<String>,
    pub config: Value,
    pub diagnostics: Vec<ConfigDiagnostic>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_permission_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_permission_profiles: Vec<String>,
    #[serde(skip_serializing)]
    pub rendered_toml: TomlValue,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigGetReport {
    pub key: String,
    pub value: Value,
    pub diagnostics: Vec<ConfigDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigSetReport {
    pub key: String,
    pub value: Value,
    pub config_path: PathBuf,
    pub created_config: bool,
    pub updated: bool,
    pub dry_run: bool,
    pub diagnostics: Vec<ConfigDiagnostic>,
    #[serde(skip_serializing)]
    pub absolute_config_path: PathBuf,
    #[serde(skip_serializing)]
    pub rendered_contents: String,
    #[serde(skip)]
    pub device_section: Option<DeviceSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigValueKind {
    String,
    Integer,
    Float,
    Boolean,
    Array,
    Object,
    Enum,
    Flexible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigTarget {
    Shared,
    Local,
    /// The device's `daemon.toml`: permission profiles go to its
    /// device-global `[permissions]`, other settings to the vault's
    /// `[[vault]]` entry (`docs/specs/declarative-device-config.md`).
    Device,
    /// The device-wide defaults in `daemon.toml` that apply to every vault
    /// on the device; only `[embedding]` has one.
    DeviceWide,
}

impl ConfigTarget {
    #[must_use]
    pub fn path(self, paths: &VaultPaths) -> PathBuf {
        match self {
            Self::Shared => paths.config_file().to_path_buf(),
            Self::Local => paths.local_config_file().to_path_buf(),
            Self::Device | Self::DeviceWide => {
                vulcan_core::config::daemon_config_file().unwrap_or_default()
            }
        }
    }

    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::Shared => ".vulcan/config.toml",
            Self::Local => ".vulcan/config.local.toml",
            Self::Device => "the device's daemon.toml",
            Self::DeviceWide => "the device-wide defaults in daemon.toml",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigTargetSupport {
    SharedOnly,
    LocalOnly,
    SharedAndLocal,
}

impl ConfigTargetSupport {
    #[must_use]
    pub fn allows(self, target: ConfigTarget) -> bool {
        matches!(
            (self, target),
            (Self::SharedOnly, ConfigTarget::Shared)
                | (
                    Self::LocalOnly,
                    ConfigTarget::Local | ConfigTarget::Device | ConfigTarget::DeviceWide
                )
                | (Self::SharedAndLocal, _)
        )
    }

    /// The `--target` values the key accepts; device-local keys may also
    /// be written to the device's `daemon.toml`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::SharedOnly => "shared",
            Self::LocalOnly => "local|device",
            Self::SharedAndLocal => "shared|local|device",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigValueSource {
    Default,
    ObsidianImport,
    SharedOverride,
    /// Set in the device's `daemon.toml` for this vault.
    DeviceOverride,
    /// Set in the device-wide defaults of `daemon.toml`, for every vault.
    DeviceDefault,
    LocalOverride,
    Unset,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigDescriptor {
    pub key: String,
    pub storage_key: String,
    pub section: String,
    pub section_title: String,
    pub section_description: String,
    pub description: String,
    pub kind: ConfigValueKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<String>,
    pub target_support: ConfigTargetSupport,
    pub creatable_when_absent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_display: Option<String>,
    /// The sample value the configuration template shows for a key without
    /// a default: an illustration of the value's form, not what an unset
    /// key does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example_value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example_display: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred_command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigListEntry {
    pub key: String,
    pub storage_key: String,
    pub section: String,
    pub section_title: String,
    pub section_description: String,
    pub description: String,
    pub kind: ConfigValueKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<String>,
    pub target_support: ConfigTargetSupport,
    pub creatable_when_absent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_display: Option<String>,
    /// The sample value the configuration template shows for a key without
    /// a default: an illustration of the value's form, not what an unset
    /// key does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example_value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example_display: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_value: Option<Value>,
    pub value_source: ConfigValueSource,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigListReport {
    pub section: Option<String>,
    pub entries: Vec<ConfigListEntry>,
    pub diagnostics: Vec<ConfigDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigUnsetReport {
    pub key: String,
    pub config_path: PathBuf,
    pub removed: bool,
    pub updated: bool,
    pub dry_run: bool,
    pub diagnostics: Vec<ConfigDiagnostic>,
    #[serde(skip_serializing)]
    pub absolute_config_path: PathBuf,
    #[serde(skip_serializing)]
    pub rendered_contents: String,
    #[serde(skip)]
    pub device_section: Option<DeviceSection>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConfigMutationOperation {
    Set { key: String, value: TomlValue },
    Unset { key: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigBatchReport {
    pub config_path: PathBuf,
    pub created_config: bool,
    pub updated: bool,
    pub dry_run: bool,
    pub diagnostics: Vec<ConfigDiagnostic>,
    #[serde(skip_serializing)]
    pub absolute_config_path: PathBuf,
    #[serde(skip_serializing)]
    pub rendered_contents: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigDocumentSaveReport {
    pub config_path: PathBuf,
    pub created_config: bool,
    pub updated: bool,
    pub diagnostics: Vec<ConfigDiagnostic>,
    #[serde(skip_serializing)]
    pub absolute_config_path: PathBuf,
    #[serde(skip_serializing)]
    pub rendered_contents: String,
}

#[derive(Debug, Clone)]
struct DisplayConfigState {
    json: Value,
    toml: TomlValue,
    diagnostics: Vec<ConfigDiagnostic>,
    permission_profiles: Vec<String>,
}

#[derive(Debug, Clone)]
struct PermissionConfigMetadata {
    active_profile: String,
    available_profiles: Vec<String>,
}

pub fn load_config_file_toml(path: &Path) -> Result<TomlValue, AppError> {
    if !path.exists() {
        return Ok(TomlValue::Table(toml::map::Map::new()));
    }

    let contents = fs::read_to_string(path).map_err(AppError::operation)?;
    if contents.trim().is_empty() {
        return Ok(TomlValue::Table(toml::map::Map::new()));
    }

    let value = contents.parse::<TomlValue>().map_err(|error| {
        AppError::operation(format!("failed to parse {}: {error}", path.display()))
    })?;
    if !value.is_table() {
        return Err(AppError::operation(format!(
            "expected {} to contain a TOML table",
            path.display()
        )));
    }
    Ok(value)
}

#[must_use]
pub fn config_toml_path_exists(config: &TomlValue, path: &[&str]) -> bool {
    let mut current = config;
    for segment in path {
        let Some(next) = current.get(*segment) else {
            return false;
        };
        current = next;
    }
    true
}

pub fn set_config_toml_value(
    config: &mut TomlValue,
    path: &[&str],
    value: TomlValue,
) -> Result<(), AppError> {
    let Some(root) = config.as_table_mut() else {
        return Err(AppError::operation(
            "expected config file to contain a TOML table",
        ));
    };

    set_config_toml_value_in_table(root, path, value)
}

fn set_config_toml_value_in_table(
    table: &mut toml::map::Map<String, TomlValue>,
    path: &[&str],
    value: TomlValue,
) -> Result<(), AppError> {
    let Some((segment, rest)) = path.split_first() else {
        return Err(AppError::operation("config key cannot be empty"));
    };

    if rest.is_empty() {
        table.insert((*segment).to_string(), value);
        return Ok(());
    }

    let entry = table
        .entry((*segment).to_string())
        .or_insert_with(|| TomlValue::Table(toml::map::Map::new()));
    if !entry.is_table() {
        *entry = TomlValue::Table(toml::map::Map::new());
    }
    let Some(child_table) = entry.as_table_mut() else {
        return Err(AppError::operation(format!(
            "expected config key `{}` to contain a table",
            path[..path.len() - rest.len()].join(".")
        )));
    };

    set_config_toml_value_in_table(child_table, rest, value)
}

pub fn remove_config_toml_value(config: &mut TomlValue, path: &[&str]) -> Result<bool, AppError> {
    let Some(root) = config.as_table_mut() else {
        return Err(AppError::operation(
            "expected config file to contain a TOML table",
        ));
    };

    remove_config_toml_value_in_table(root, path)
}

fn remove_config_toml_value_in_table(
    table: &mut toml::map::Map<String, TomlValue>,
    path: &[&str],
) -> Result<bool, AppError> {
    let Some((segment, rest)) = path.split_first() else {
        return Err(AppError::operation("config key cannot be empty"));
    };

    if rest.is_empty() {
        return Ok(table.remove(*segment).is_some());
    }

    let Some(child) = table.get_mut(*segment) else {
        return Ok(false);
    };
    let Some(child_table) = child.as_table_mut() else {
        return Err(AppError::operation(format!(
            "expected config key `{}` to contain a table",
            path[..path.len() - rest.len()].join(".")
        )));
    };
    let removed = remove_config_toml_value_in_table(child_table, rest)?;
    if child_table.is_empty() {
        table.remove(*segment);
    }
    Ok(removed)
}

pub fn build_config_show_report(
    paths: &VaultPaths,
    section: Option<&str>,
    selected_permission_profile: Option<&str>,
) -> Result<ConfigShowReport, AppError> {
    let display_config = load_display_config_state(paths)?;
    let selected_json = select_config_json_section(&display_config.json, section)?;
    let selected_toml = select_config_toml_section(&display_config.toml, section)?;
    let permission_metadata =
        config_permission_metadata(section, selected_permission_profile, &display_config);

    Ok(ConfigShowReport {
        section: section.map(ToOwned::to_owned),
        config: selected_json,
        diagnostics: display_config.diagnostics,
        active_permission_profile: permission_metadata
            .as_ref()
            .map(|metadata| metadata.active_profile.clone()),
        available_permission_profiles: permission_metadata
            .map_or_else(Vec::new, |metadata| metadata.available_profiles),
        rendered_toml: selected_toml,
    })
}

pub fn build_config_show_report_from_overrides(
    paths: &VaultPaths,
    shared_toml: &TomlValue,
    local_toml: &TomlValue,
    section: Option<&str>,
    selected_permission_profile: Option<&str>,
) -> Result<ConfigShowReport, AppError> {
    let display_config = load_display_config_state_from_overrides(paths, shared_toml, local_toml)?;
    let selected_json = select_config_json_section(&display_config.json, section)?;
    let selected_toml = select_config_toml_section(&display_config.toml, section)?;
    let permission_metadata =
        config_permission_metadata(section, selected_permission_profile, &display_config);

    Ok(ConfigShowReport {
        section: section.map(ToOwned::to_owned),
        config: selected_json,
        diagnostics: display_config.diagnostics,
        active_permission_profile: permission_metadata
            .as_ref()
            .map(|metadata| metadata.active_profile.clone()),
        available_permission_profiles: permission_metadata
            .map_or_else(Vec::new, |metadata| metadata.available_profiles),
        rendered_toml: selected_toml,
    })
}

pub fn build_config_get_report(paths: &VaultPaths, key: &str) -> Result<ConfigGetReport, AppError> {
    let display_config = load_display_config_state(paths)?;
    let value = select_config_json_value(&display_config.json, key)?;

    Ok(ConfigGetReport {
        key: key.to_string(),
        value,
        diagnostics: display_config.diagnostics,
    })
}

pub fn plan_config_set_report(
    paths: &VaultPaths,
    key: &str,
    raw_value: &str,
    dry_run: bool,
) -> Result<ConfigSetReport, AppError> {
    let value = parse_config_set_value(raw_value);
    plan_config_set_report_to(paths, key, &value, ConfigTarget::Shared, dry_run)
}

pub fn plan_config_set_report_for_target(
    paths: &VaultPaths,
    key: &str,
    raw_value: &str,
    target: ConfigTarget,
    dry_run: bool,
) -> Result<ConfigSetReport, AppError> {
    let value = parse_config_set_value(raw_value);
    plan_config_set_report_to(paths, key, &value, target, dry_run)
}

pub fn plan_config_set_report_to(
    paths: &VaultPaths,
    key: &str,
    value: &TomlValue,
    target: ConfigTarget,
    dry_run: bool,
) -> Result<ConfigSetReport, AppError> {
    let mutation = plan_config_value_write(paths, key, value.clone(), target, dry_run)?;
    Ok(ConfigSetReport {
        key: key.to_string(),
        value: serde_json::to_value(value).map_err(AppError::operation)?,
        config_path: mutation.config_path,
        created_config: mutation.created_config,
        updated: mutation.updated,
        dry_run,
        diagnostics: mutation.diagnostics,
        absolute_config_path: mutation.absolute_config_path,
        rendered_contents: mutation.rendered_contents,
        device_section: mutation.device_section,
    })
}

pub fn plan_config_unset_report(
    paths: &VaultPaths,
    key: &str,
    target: ConfigTarget,
    dry_run: bool,
) -> Result<ConfigUnsetReport, AppError> {
    let (mutation, removed) = plan_config_value_unset(paths, key, target, dry_run)?;
    Ok(ConfigUnsetReport {
        key: key.to_string(),
        config_path: mutation.config_path,
        removed,
        updated: mutation.updated,
        dry_run,
        diagnostics: mutation.diagnostics,
        absolute_config_path: mutation.absolute_config_path,
        rendered_contents: mutation.rendered_contents,
        device_section: mutation.device_section,
    })
}

pub fn plan_config_batch_report(
    paths: &VaultPaths,
    operations: &[ConfigMutationOperation],
    target: ConfigTarget,
    dry_run: bool,
) -> Result<ConfigBatchReport, AppError> {
    reject_device_target(target)?;
    let absolute_config_path = target.path(paths);
    let created_config = !absolute_config_path.exists();
    let existing_contents = fs::read_to_string(&absolute_config_path).ok();
    let mut config_value = load_config_file_toml(&absolute_config_path)?;

    for operation in operations {
        apply_config_operation_to_value(&mut config_value, operation, target)?;
    }

    let rendered_contents =
        render_config_preserving_format(existing_contents.as_deref(), &config_value)?;
    validate_vulcan_overrides_toml(&rendered_contents).map_err(AppError::operation)?;
    let updated = existing_contents.as_deref() != Some(rendered_contents.as_str());

    Ok(ConfigBatchReport {
        config_path: relativize_config_path(paths, &absolute_config_path),
        created_config,
        updated,
        dry_run,
        diagnostics: normalize_config_diagnostics(paths, &load_vault_config(paths).diagnostics),
        absolute_config_path,
        rendered_contents,
    })
}

pub fn apply_config_set_report(
    paths: &VaultPaths,
    mut report: ConfigSetReport,
) -> Result<ConfigSetReport, AppError> {
    report.diagnostics = apply_config_mutation_plan(
        paths,
        &ConfigMutationPlan {
            config_path: report.config_path.clone(),
            created_config: report.created_config,
            updated: report.updated,
            diagnostics: report.diagnostics.clone(),
            absolute_config_path: report.absolute_config_path.clone(),
            rendered_contents: report.rendered_contents.clone(),
            device_section: report.device_section.clone(),
        },
    )?;
    Ok(report)
}

pub fn apply_config_batch_report(
    paths: &VaultPaths,
    mut report: ConfigBatchReport,
) -> Result<ConfigBatchReport, AppError> {
    report.diagnostics = apply_config_mutation_plan(
        paths,
        &ConfigMutationPlan {
            config_path: report.config_path.clone(),
            created_config: report.created_config,
            updated: report.updated,
            diagnostics: report.diagnostics.clone(),
            absolute_config_path: report.absolute_config_path.clone(),
            rendered_contents: report.rendered_contents.clone(),
            device_section: None,
        },
    )?;
    Ok(report)
}

pub fn apply_config_unset_report(
    paths: &VaultPaths,
    mut report: ConfigUnsetReport,
) -> Result<ConfigUnsetReport, AppError> {
    report.diagnostics = apply_config_mutation_plan(
        paths,
        &ConfigMutationPlan {
            config_path: report.config_path.clone(),
            created_config: false,
            updated: report.updated,
            diagnostics: report.diagnostics.clone(),
            absolute_config_path: report.absolute_config_path.clone(),
            rendered_contents: report.rendered_contents.clone(),
            device_section: report.device_section.clone(),
        },
    )?;
    Ok(report)
}

pub fn plan_config_document_save(
    paths: &VaultPaths,
    rendered_contents: &str,
) -> Result<ConfigDocumentSaveReport, AppError> {
    plan_config_document_save_for_target(paths, rendered_contents, ConfigTarget::Shared)
}

pub fn plan_config_document_save_for_target(
    paths: &VaultPaths,
    rendered_contents: &str,
    target: ConfigTarget,
) -> Result<ConfigDocumentSaveReport, AppError> {
    reject_device_target(target)?;
    validate_vulcan_overrides_toml(rendered_contents).map_err(AppError::operation)?;

    let absolute_config_path = target.path(paths);
    let created_config = !absolute_config_path.exists();
    let existing_contents = fs::read_to_string(&absolute_config_path).ok();
    let updated = existing_contents.as_deref() != Some(rendered_contents);

    Ok(ConfigDocumentSaveReport {
        config_path: relativize_config_path(paths, &absolute_config_path),
        created_config,
        updated,
        diagnostics: normalize_config_diagnostics(paths, &load_vault_config(paths).diagnostics),
        absolute_config_path,
        rendered_contents: rendered_contents.to_string(),
    })
}

pub fn apply_config_document_save(
    paths: &VaultPaths,
    mut report: ConfigDocumentSaveReport,
) -> Result<ConfigDocumentSaveReport, AppError> {
    if report.updated {
        ensure_vulcan_dir(paths).map_err(AppError::operation)?;
        let relative_path = report
            .absolute_config_path
            .strip_prefix(paths.vault_root())
            .map_err(AppError::operation)?;
        secure_write(paths.vault_root(), relative_path, &report.rendered_contents)
            .map_err(AppError::operation)?;
    }
    report.diagnostics = normalize_config_diagnostics(paths, &load_vault_config(paths).diagnostics);
    Ok(report)
}

fn load_display_config_state(paths: &VaultPaths) -> Result<DisplayConfigState, AppError> {
    let loaded = load_vault_config(paths);
    let permission_profiles = load_permission_profiles(paths);
    let json = display_config_json(&loaded.config, &permission_profiles.profiles)?;
    let toml = display_config_toml(&loaded.config, &permission_profiles.profiles)?;

    Ok(DisplayConfigState {
        json,
        toml,
        diagnostics: merge_config_diagnostics(
            paths,
            &loaded.diagnostics,
            &permission_profiles.diagnostics,
        ),
        permission_profiles: permission_profiles.profiles.keys().cloned().collect(),
    })
}

fn load_display_config_state_from_overrides(
    paths: &VaultPaths,
    shared_toml: &TomlValue,
    local_toml: &TomlValue,
) -> Result<DisplayConfigState, AppError> {
    let loaded = load_vault_config_with_overrides(paths, Some(shared_toml), Some(local_toml));
    let permission_profiles =
        load_permission_profiles_with_overrides(paths, Some(shared_toml), Some(local_toml));
    let json = display_config_json(&loaded.config, &permission_profiles.profiles)?;
    let toml = display_config_toml(&loaded.config, &permission_profiles.profiles)?;

    Ok(DisplayConfigState {
        json,
        toml,
        diagnostics: merge_config_diagnostics(
            paths,
            &loaded.diagnostics,
            &permission_profiles.diagnostics,
        ),
        permission_profiles: permission_profiles.profiles.keys().cloned().collect(),
    })
}

fn display_config_json(
    config: &VaultConfig,
    permission_profiles: &BTreeMap<String, PermissionProfile>,
) -> Result<Value, AppError> {
    let mut json = serde_json::to_value(config).map_err(AppError::operation)?;
    let Value::Object(object) = &mut json else {
        return Err(AppError::operation(
            "vault config did not serialize to an object",
        ));
    };
    object.insert(
        "permissions".to_string(),
        serde_json::json!({ "profiles": permission_profiles }),
    );
    Ok(json)
}

fn display_config_toml(
    config: &VaultConfig,
    permission_profiles: &BTreeMap<String, PermissionProfile>,
) -> Result<TomlValue, AppError> {
    let mut toml_config = TomlValue::try_from(config).map_err(AppError::operation)?;
    let TomlValue::Table(table) = &mut toml_config else {
        return Err(AppError::operation(
            "vault config did not serialize to a TOML table",
        ));
    };

    let mut permissions_table = toml::map::Map::new();
    permissions_table.insert(
        "profiles".to_string(),
        TomlValue::try_from(permission_profiles).map_err(AppError::operation)?,
    );
    table.insert(
        "permissions".to_string(),
        TomlValue::Table(permissions_table),
    );
    Ok(toml_config)
}

fn merge_config_diagnostics(
    paths: &VaultPaths,
    left: &[ConfigDiagnostic],
    right: &[ConfigDiagnostic],
) -> Vec<ConfigDiagnostic> {
    let mut merged = normalize_config_diagnostics(paths, left);
    for diagnostic in normalize_config_diagnostics(paths, right) {
        if merged.iter().any(|existing| {
            existing.path == diagnostic.path && existing.message == diagnostic.message
        }) {
            continue;
        }
        merged.push(diagnostic);
    }
    merged
}

fn normalize_config_diagnostics(
    paths: &VaultPaths,
    diagnostics: &[ConfigDiagnostic],
) -> Vec<ConfigDiagnostic> {
    diagnostics
        .iter()
        .map(|diagnostic| ConfigDiagnostic {
            kind: ConfigDiagnosticKind::Message,
            path: relativize_config_path(paths, &diagnostic.path),
            message: diagnostic.message.clone(),
        })
        .collect()
}

fn config_permission_metadata(
    section: Option<&str>,
    selected_permission_profile: Option<&str>,
    display_config: &DisplayConfigState,
) -> Option<PermissionConfigMetadata> {
    let section = section?;
    if section != "permissions" && !section.starts_with("permissions.") {
        return None;
    }

    Some(PermissionConfigMetadata {
        active_profile: selected_permission_profile
            .unwrap_or("unrestricted")
            .to_string(),
        available_profiles: display_config.permission_profiles.clone(),
    })
}

fn select_config_json_section(config: &Value, section: Option<&str>) -> Result<Value, AppError> {
    let Some(section) = section else {
        return Ok(config.clone());
    };

    select_config_json_path(config, section, "section")
}

fn select_config_json_value(config: &Value, key: &str) -> Result<Value, AppError> {
    let value = select_config_json_path(config, key, "key")?;
    if value.is_object() {
        return Err(AppError::operation(format!(
            "config key `{key}` resolves to a section; use `vulcan config show {key}` instead"
        )));
    }
    Ok(value)
}

fn select_config_json_path(config: &Value, path: &str, kind: &str) -> Result<Value, AppError> {
    let mut current = config;
    for part in parse_config_path(path, kind)? {
        current = current
            .get(part)
            .ok_or_else(|| AppError::operation(format!("unknown config {kind} `{path}`")))?;
    }
    Ok(current.clone())
}

fn select_config_toml_section(
    config: &TomlValue,
    section: Option<&str>,
) -> Result<TomlValue, AppError> {
    let Some(section) = section else {
        return Ok(config.clone());
    };

    let mut current = config;
    for part in parse_config_path(section, "section")? {
        current = current
            .get(part)
            .ok_or_else(|| AppError::operation(format!("unknown config section `{section}`")))?;
    }
    Ok(current.clone())
}

fn parse_config_path<'a>(path: &'a str, kind: &str) -> Result<Vec<&'a str>, AppError> {
    if path.is_empty() || path.starts_with('.') || path.ends_with('.') {
        return Err(AppError::operation(format!(
            "invalid config {kind} `{path}`"
        )));
    }
    let parts = path.split('.').collect::<Vec<_>>();
    if parts.iter().any(|part| part.is_empty()) {
        return Err(AppError::operation(format!(
            "invalid config {kind} `{path}`"
        )));
    }
    Ok(parts)
}

fn parse_config_set_value(raw_value: &str) -> TomlValue {
    let parse = |literal: &str| {
        format!("value = {literal}\n")
            .parse::<TomlValue>()
            .ok()
            .and_then(|value| value.get("value").cloned())
    };
    parse(raw_value)
        .or_else(|| parse(&single_line_inline_table(raw_value)?))
        .unwrap_or_else(|| TomlValue::String(raw_value.to_string()))
}

/// TOML 1.0 allows no line breaks or trailing comma in an inline table, but
/// a long one typed in a shell is easier to read across lines. Joins such a
/// literal onto one line; anything else is left to fail as before.
fn single_line_inline_table(raw_value: &str) -> Option<String> {
    let trimmed = raw_value.trim();
    if !(trimmed.starts_with('{') && trimmed.ends_with('}') && trimmed.contains('\n'))
        || trimmed.contains("\"\"\"")
        || trimmed.contains("'''")
    {
        return None;
    }
    let joined = trimmed.lines().map(str::trim).collect::<Vec<_>>().join(" ");
    let body = joined[1..joined.len() - 1].trim_end();
    let body = body.strip_suffix(',').unwrap_or(body);
    Some(format!("{{{body} }}"))
}

#[derive(Debug, Clone)]
struct TemplateDescriptorSeed {
    storage_segments: Vec<String>,
    kind: ConfigValueKind,
    sample_value: Option<TomlValue>,
    enum_values: Vec<String>,
}

#[derive(Debug, Clone)]
struct ConfigDescriptorMatch {
    descriptor: ConfigDescriptor,
    storage_segments: Vec<String>,
}

struct CategoryDescriptor {
    key: &'static str,
    title: &'static str,
    description: &'static str,
}

#[must_use]
pub fn config_descriptor_catalog() -> Vec<ConfigDescriptor> {
    let default_values = default_config_value_map();
    let mut descriptors = BTreeMap::<String, ConfigDescriptor>::new();

    for seed in parse_default_config_template_seeds() {
        if is_sample_dynamic_storage_path(&seed.storage_segments) {
            continue;
        }
        let display_segments = storage_path_to_display_path(&seed.storage_segments);
        let key = display_segments.join(".");
        descriptors.entry(key.clone()).or_insert_with(|| {
            // Only the configuration's own defaults are defaults; the
            // template's sample for an unset key is an example.
            let default_value = default_values.get(&key).cloned();
            let kind = if seed.enum_values.is_empty() {
                default_value
                    .as_ref()
                    .or(seed.sample_value.as_ref())
                    .map_or_else(|| seed.kind.clone(), config_value_kind_from_toml)
            } else {
                ConfigValueKind::Enum
            };
            let example = default_value
                .is_none()
                .then(|| seed.sample_value.clone())
                .flatten();
            let mut descriptor = build_descriptor(
                &key,
                &seed.storage_segments.join("."),
                kind,
                seed.enum_values.clone(),
                config_target_support_for_key(&key),
                true,
                default_value,
            );
            descriptor.example_display = example.as_ref().map(render_toml_summary);
            descriptor.example_value = example.and_then(|value| serde_json::to_value(value).ok());
            descriptor
        });
    }

    for (key, value) in &default_values {
        descriptors.entry(key.clone()).or_insert_with(|| {
            build_descriptor(
                key,
                &display_key_to_storage_key(key),
                config_value_kind_from_toml(value),
                Vec::new(),
                config_target_support_for_key(key),
                true,
                Some(value.clone()),
            )
        });
    }

    for descriptor in dynamic_config_descriptors()
        .into_iter()
        .chain(sites_config_descriptors())
    {
        descriptors.insert(descriptor.key.clone(), descriptor);
    }

    descriptors.into_values().collect()
}

#[allow(clippy::needless_pass_by_value)]
fn build_descriptor(
    key: &str,
    storage_key: &str,
    kind: ConfigValueKind,
    enum_values: Vec<String>,
    target_support: ConfigTargetSupport,
    creatable_when_absent: bool,
    default_value: Option<TomlValue>,
) -> ConfigDescriptor {
    let display_segments = parse_key_segments(key);
    let category = category_descriptor(&display_segments);
    let default_json = default_value
        .as_ref()
        .and_then(|value| serde_json::to_value(value).ok());
    let default_display = default_value.as_ref().map(render_toml_summary);

    ConfigDescriptor {
        key: key.to_string(),
        storage_key: storage_key.to_string(),
        section: category.key.to_string(),
        section_title: category.title.to_string(),
        section_description: category.description.to_string(),
        description: config_path_description(key),
        kind,
        enum_values,
        target_support,
        creatable_when_absent,
        default_value: default_json,
        default_display,
        example_value: None,
        example_display: None,
        examples: config_path_examples(key),
        preferred_command: preferred_command_for_key(key),
    }
}

#[allow(clippy::too_many_lines)]
fn dynamic_config_descriptors() -> Vec<ConfigDescriptor> {
    let mut descriptors = Vec::new();
    let mut push = |key: &str,
                    kind: ConfigValueKind,
                    target_support: ConfigTargetSupport,
                    preferred: Option<&str>,
                    default_value: Option<TomlValue>,
                    enum_values: &[&str]| {
        descriptors.push(build_descriptor(
            key,
            &display_key_to_storage_key(key),
            kind,
            enum_values
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            target_support,
            true,
            default_value,
        ));
        if let Some(preferred) = preferred {
            descriptors
                .last_mut()
                .expect("descriptor should exist")
                .preferred_command = Some(preferred.to_string());
        }
    };

    push(
        "aliases.<name>",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config alias set"),
        None,
        &[],
    );
    push(
        "assets.localize.credentials.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::LocalOnly,
        None,
        None,
        &[],
    );
    push(
        "web.archive.profiles.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan web archive --profile <name>"),
        None,
        &[],
    );
    push(
        "language_check.profiles.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        None,
        None,
        &[],
    );
    push(
        "folder_notes.placement",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedOnly,
        Some("vulcan refactor folder-notes"),
        Some(TomlValue::String("inside".to_string())),
        &["inside", "outside"],
    );
    push(
        "property_types.<name>",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedAndLocal,
        None,
        None,
        &[],
    );
    push(
        "plugins.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan plugin set"),
        None,
        &[],
    );
    push(
        "plugins.<name>.enabled",
        ConfigValueKind::Boolean,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan plugin enable"),
        Some(TomlValue::Boolean(true)),
        &[],
    );
    push(
        "plugins.<name>.path",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan plugin set --path"),
        None,
        &[],
    );
    push(
        "plugins.<name>.events",
        ConfigValueKind::Array,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan plugin set --add-event"),
        Some(TomlValue::Array(Vec::new())),
        &[],
    );
    push(
        "plugins.<name>.sandbox",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan plugin set --sandbox"),
        None,
        &["strict", "fs", "net", "none"],
    );
    push(
        "plugins.<name>.permission_profile",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan plugin set --permission-profile"),
        None,
        &[],
    );
    push(
        "plugins.<name>.description",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan plugin set --description"),
        None,
        &[],
    );
    push(
        "permissions.profiles.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config permissions profile create"),
        None,
        &[],
    );
    for key in [
        "permissions.profiles.<name>.read",
        "permissions.profiles.<name>.write",
        "permissions.profiles.<name>.refactor",
        "permissions.profiles.<name>.network",
    ] {
        push(
            key,
            ConfigValueKind::Flexible,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config permissions profile set"),
            None,
            &[],
        );
    }
    for key in [
        "permissions.profiles.<name>.git",
        "permissions.profiles.<name>.index",
        "permissions.profiles.<name>.execute",
        "permissions.profiles.<name>.shell",
        "permissions.profiles.<name>.browser_cookies",
    ] {
        push(
            key,
            ConfigValueKind::Enum,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config permissions profile set"),
            None,
            &["allow", "deny"],
        );
    }
    push(
        "permissions.profiles.<name>.config",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config permissions profile set"),
        None,
        &["none", "read", "write"],
    );
    for key in [
        "permissions.profiles.<name>.cpu_limit_ms",
        "permissions.profiles.<name>.memory_limit_mb",
        "permissions.profiles.<name>.stack_limit_kb",
    ] {
        push(
            key,
            ConfigValueKind::Integer,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config permissions profile set"),
            None,
            &["unlimited"],
        );
    }
    push(
        "permissions.profiles.<name>.policy_hook",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config permissions profile set"),
        None,
        &[],
    );
    push(
        "permissions.profiles.<name>.sources",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config permissions profile set"),
        None,
        &[],
    );
    push(
        "permissions.profiles.<name>.admin_tools",
        ConfigValueKind::Boolean,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config permissions profile set"),
        None,
        &[],
    );
    push(
        "permissions.profiles.<name>.agent",
        ConfigValueKind::Boolean,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config permissions profile set"),
        None,
        &[],
    );
    push(
        "export.profiles.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedOnly,
        Some("vulcan export profile create"),
        None,
        &[],
    );
    push(
        "export.profiles.<name>.format",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedOnly,
        Some("vulcan export profile set"),
        None,
        &[
            "markdown",
            "json",
            "csv",
            "graph",
            "epub",
            "zip",
            "sqlite",
            "search-index",
        ],
    );
    for key in [
        "export.profiles.<name>.query",
        "export.profiles.<name>.query_json",
        "export.profiles.<name>.path",
        "export.profiles.<name>.title",
        "export.profiles.<name>.author",
    ] {
        push(
            key,
            ConfigValueKind::String,
            ConfigTargetSupport::SharedOnly,
            Some("vulcan export profile set"),
            None,
            &[],
        );
    }
    push(
        "export.profiles.<name>.toc",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedOnly,
        Some("vulcan export profile set"),
        None,
        &["tree", "flat"],
    );
    for key in [
        "export.profiles.<name>.backlinks",
        "export.profiles.<name>.frontmatter",
        "export.profiles.<name>.pretty",
        "export.profiles.<name>.evaluate",
    ] {
        push(
            key,
            ConfigValueKind::Boolean,
            ConfigTargetSupport::SharedOnly,
            Some("vulcan export profile set"),
            None,
            &[],
        );
    }
    push(
        "export.profiles.<name>.dataview_js",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedOnly,
        None,
        None,
        &["off", "static", "on"],
    );
    push(
        "export.profiles.<name>.graph_format",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedOnly,
        Some("vulcan export profile set"),
        None,
        &["json", "dot", "graphml"],
    );
    push(
        "export.profiles.<name>.content_transforms",
        ConfigValueKind::Array,
        ConfigTargetSupport::SharedOnly,
        Some("vulcan export profile rule add"),
        Some(TomlValue::Array(Vec::new())),
        &[],
    );
    push(
        "publish.outline.profiles.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    for key in [
        "publish.outline.profiles.<name>.base_url",
        "publish.outline.profiles.<name>.collection_id",
        "publish.outline.profiles.<name>.collection_title",
        "publish.outline.profiles.<name>.query",
        "publish.outline.profiles.<name>.query_json",
        "publish.outline.profiles.<name>.token_env",
    ] {
        push(
            key,
            ConfigValueKind::String,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    for key in [
        "publish.outline.profiles.<name>.timeout_seconds",
        "publish.outline.profiles.<name>.max_retries",
        "publish.outline.profiles.<name>.page_size",
    ] {
        push(
            key,
            ConfigValueKind::Integer,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    push(
        "publish.outline.profiles.<name>.remove_toc",
        ConfigValueKind::Boolean,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::Boolean(false)),
        &[],
    );
    push(
        "publish.outline.profiles.<name>.shared_bindings",
        ConfigValueKind::Boolean,
        ConfigTargetSupport::SharedOnly,
        Some("vulcan config set"),
        Some(TomlValue::Boolean(false)),
        &[],
    );
    push(
        "publish.outline.profiles.<name>.owner_device",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedOnly,
        Some("vulcan config set"),
        None,
        &[],
    );
    push(
        "publish.outline.profiles.<name>.auto_create_collection",
        ConfigValueKind::Boolean,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan outline collections create"),
        Some(TomlValue::Boolean(false)),
        &[],
    );
    push(
        "publish.outline.profiles.<name>.block_reference_policy",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::String("error".to_string())),
        &["error", "plain-text", "annotated-text", "custom"],
    );
    push(
        "publish.outline.profiles.<name>.excluded_target_policy",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::String("error".to_string())),
        &["error", "plain-text", "annotated-text", "custom"],
    );
    push(
        "publish.outline.profiles.<name>.link_transform",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    push(
        "publish.outline.profiles.<name>.content_transforms",
        ConfigValueKind::Array,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::Array(Vec::new())),
        &[],
    );
    push(
        "integrations.profiles.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    push(
        "integrations.profiles.<name>.connector",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &["webcal", "caldav", "carddav"],
    );
    for key in [
        "integrations.profiles.<name>.url",
        "integrations.profiles.<name>.url_env",
        "integrations.profiles.<name>.username",
        "integrations.profiles.<name>.password_env",
        "integrations.profiles.<name>.token_env",
    ] {
        push(
            key,
            ConfigValueKind::String,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    for key in [
        "integrations.profiles.<name>.timeout_seconds",
        "integrations.profiles.<name>.max_retries",
        "integrations.profiles.<name>.max_redirects",
    ] {
        push(
            key,
            ConfigValueKind::Integer,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    push(
        "integrations.routes.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedOnly,
        Some("vulcan config set"),
        None,
        &[],
    );
    for (key, default) in [
        ("integrations.routes.<name>.profile", None::<&str>),
        ("integrations.routes.<name>.local_root", None),
        ("integrations.routes.<name>.missing_archive", None),
        ("integrations.routes.<name>.stale_attachment_archive", None),
        ("integrations.routes.<name>.schedule", None),
        ("integrations.routes.<name>.owner_device", None),
        ("integrations.routes.<name>.webhook_secret_env", None),
        ("integrations.routes.<name>.task_inbox.folder", None),
    ] {
        push(
            key,
            ConfigValueKind::String,
            ConfigTargetSupport::SharedOnly,
            Some("vulcan config set"),
            default.map(|value| TomlValue::String(value.to_string())),
            &[],
        );
    }
    for (key, default, values) in [
        (
            "integrations.routes.<name>.connector",
            "outline",
            &[
                "outline",
                "silverbullet",
                "gitwiki",
                "hedgedoc",
                "webcal",
                "caldav",
                "carddav",
            ][..],
        ),
        (
            "integrations.routes.<name>.direction",
            "mirror",
            &["pull", "push", "mirror"][..],
        ),
        (
            "integrations.routes.<name>.authority",
            "review",
            &["local", "remote", "review"][..],
        ),
        (
            "integrations.routes.<name>.missing_policy",
            "retain",
            &["retain", "archive"][..],
        ),
        (
            "integrations.routes.<name>.stale_attachment_policy",
            "retain",
            &["retain", "archive"][..],
        ),
        (
            "integrations.routes.<name>.on_dependency_failure",
            "block",
            &["block", "continue"][..],
        ),
        (
            "integrations.routes.<name>.push",
            "off",
            &["auto", "jmap", "off"][..],
        ),
        (
            "integrations.routes.<name>.reminders.mode",
            "none",
            &["none", "alarms", "rules"][..],
        ),
        (
            "integrations.routes.<name>.task_inbox.after",
            "complete",
            &["complete", "delete"][..],
        ),
    ] {
        push(
            key,
            ConfigValueKind::Enum,
            ConfigTargetSupport::SharedOnly,
            Some("vulcan config set"),
            Some(TomlValue::String(default.to_string())),
            values,
        );
    }
    for key in [
        "integrations.routes.<name>.remote_roots",
        "integrations.routes.<name>.excluded_documents",
        "integrations.routes.<name>.depends_on",
        "integrations.routes.<name>.reminders.rules",
        "integrations.routes.<name>.reminders.recipients",
    ] {
        push(
            key,
            ConfigValueKind::Array,
            ConfigTargetSupport::SharedOnly,
            Some("vulcan config set"),
            Some(TomlValue::Array(Vec::new())),
            &[],
        );
    }
    push(
        "integrations.routes.<name>.document_bindings",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedOnly,
        Some("vulcan config set"),
        Some(TomlValue::Table(toml::map::Map::new())),
        &[],
    );
    for (key, default) in [
        ("integrations.routes.<name>.apply_remote_moves", false),
        ("integrations.routes.<name>.enabled", true),
        ("integrations.routes.<name>.shared_bindings", false),
    ] {
        push(
            key,
            ConfigValueKind::Boolean,
            ConfigTargetSupport::SharedOnly,
            Some("vulcan config set"),
            Some(TomlValue::Boolean(default)),
            &[],
        );
    }
    for key in [
        "integrations.routes.<name>.max_depth",
        "integrations.routes.<name>.max_documents",
        "integrations.routes.<name>.max_content_bytes",
        "integrations.routes.<name>.max_attachments",
        "integrations.routes.<name>.max_attachment_bytes",
        "integrations.routes.<name>.max_total_attachment_bytes",
        "integrations.routes.<name>.max_runtime_seconds",
        "integrations.routes.<name>.max_changes",
        "integrations.routes.<name>.max_removals",
        "integrations.routes.<name>.webhook_debounce_seconds",
        "integrations.routes.<name>.max_age_seconds",
        "integrations.routes.<name>.poll_min_seconds",
        "integrations.routes.<name>.poll_max_seconds",
    ] {
        push(
            key,
            ConfigValueKind::Integer,
            ConfigTargetSupport::SharedOnly,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    push(
        "integrations.silverbullet.profiles.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    for key in [
        "integrations.silverbullet.profiles.<name>.space_url",
        "integrations.silverbullet.profiles.<name>.token_env",
        "integrations.silverbullet.profiles.<name>.remote_root",
        "integrations.silverbullet.profiles.<name>.query",
        "integrations.silverbullet.profiles.<name>.permissions",
        "integrations.silverbullet.profiles.<name>.remote_archive",
    ] {
        push(
            key,
            ConfigValueKind::String,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    for key in [
        "integrations.silverbullet.profiles.<name>.timeout_seconds",
        "integrations.silverbullet.profiles.<name>.max_retries",
    ] {
        push(
            key,
            ConfigValueKind::Integer,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    push(
        "integrations.gitwiki.profiles.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    for key in [
        "integrations.gitwiki.profiles.<name>.repository",
        "integrations.gitwiki.profiles.<name>.branch",
        "integrations.gitwiki.profiles.<name>.remote_root",
        "integrations.gitwiki.profiles.<name>.query",
        "integrations.gitwiki.profiles.<name>.permissions",
        "integrations.gitwiki.profiles.<name>.remote_archive",
        "integrations.gitwiki.profiles.<name>.commit_message",
    ] {
        push(
            key,
            ConfigValueKind::String,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    push(
        "integrations.gitwiki.profiles.<name>.push",
        ConfigValueKind::Boolean,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    push(
        "integrations.gitwiki.profiles.<name>.page_names",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::String("verbatim".to_string())),
        &["verbatim", "hyphenated"],
    );
    push(
        "integrations.hedgedoc.profiles.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    for key in [
        "integrations.hedgedoc.profiles.<name>.server_url",
        "integrations.hedgedoc.profiles.<name>.cookie_env",
        "integrations.hedgedoc.profiles.<name>.query",
        "integrations.hedgedoc.profiles.<name>.permissions",
    ] {
        push(
            key,
            ConfigValueKind::String,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    push(
        "integrations.hedgedoc.profiles.<name>.property",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::String("hedgedoc".to_string())),
        &[],
    );
    push(
        "integrations.hedgedoc.profiles.<name>.cookie_store",
        ConfigValueKind::Boolean,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::Boolean(true)),
        &[],
    );
    push(
        "integrations.hedgedoc.profiles.<name>.timeout_seconds",
        ConfigValueKind::Integer,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::Integer(30)),
        &[],
    );
    push(
        "integrations.hedgedoc.profiles.<name>.import_history",
        ConfigValueKind::Boolean,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::Boolean(false)),
        &[],
    );
    push(
        "integrations.hedgedoc.profiles.<name>.import_tags",
        ConfigValueKind::Array,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::Array(Vec::new())),
        &[],
    );
    push(
        "integrations.hedgedoc.profiles.<name>.links",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::String("verbatim".to_string())),
        &["verbatim", "translate"],
    );
    push(
        "integrations.hedgedoc.profiles.<name>.remote_metadata",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::String("body".to_string())),
        &["body", "managed"],
    );
    push(
        "integrations.hedgedoc.profiles.<name>.attachments",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::String("pull".to_string())),
        &["off", "pull", "both"],
    );
    push(
        "integrations.hedgedoc.profiles.<name>.create_unbound",
        ConfigValueKind::Boolean,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::Boolean(false)),
        &[],
    );
    push(
        "integrations.hedgedoc.profiles.<name>.create_permission",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        Some(TomlValue::String("private".to_string())),
        &hedgesync_core::session::PERMISSIONS,
    );
    push(
        "site.profiles.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    for key in [
        "site.profiles.<name>.title",
        "site.profiles.<name>.page_title_template",
        "site.profiles.<name>.base_url",
        "site.profiles.<name>.deploy_path",
        "site.profiles.<name>.output_dir",
        "site.profiles.<name>.home",
        "site.profiles.<name>.language",
        "site.profiles.<name>.theme",
        "site.profiles.<name>.favicon",
        "site.profiles.<name>.logo",
        "site.profiles.<name>.include_query",
        "site.profiles.<name>.include_query_json",
    ] {
        push(
            key,
            ConfigValueKind::String,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    for key in [
        "site.profiles.<name>.search",
        "site.profiles.<name>.graph",
        "site.profiles.<name>.backlinks",
        "site.profiles.<name>.rss",
    ] {
        push(
            key,
            ConfigValueKind::Boolean,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    for key in [
        "site.profiles.<name>.extra_css",
        "site.profiles.<name>.extra_js",
        "site.profiles.<name>.include_paths",
        "site.profiles.<name>.include_folders",
        "site.profiles.<name>.exclude_paths",
        "site.profiles.<name>.exclude_folders",
        "site.profiles.<name>.exclude_tags",
        "site.profiles.<name>.asset_policy.include_folders",
        "site.profiles.<name>.content_transforms",
    ] {
        push(
            key,
            ConfigValueKind::Array,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            Some(TomlValue::Array(Vec::new())),
            &[],
        );
    }
    push(
        "site.profiles.<name>.link_policy",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &["error", "warn", "drop_link", "render_plain_text"],
    );
    push(
        "site.profiles.<name>.asset_policy.mode",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &["copy_referenced", "error_on_missing"],
    );
    push(
        "site.profiles.<name>.dataview_js",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &["off", "static"],
    );
    push(
        "site.profiles.<name>.raw_html",
        ConfigValueKind::Enum,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &["passthrough", "sanitize", "strip"],
    );
    push(
        "notifications.sender",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    push(
        "notifications.people.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    for key in [
        "notifications.people.<name>.email",
        "notifications.people.<name>.time_zone",
        "notifications.people.<name>.quiet_hours",
        "notifications.people.<name>.digest_time",
    ] {
        push(
            key,
            ConfigValueKind::String,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    for key in [
        "notifications.people.<name>.home_assistant",
        "notifications.people.<name>.home_assistant_users",
    ] {
        push(
            key,
            ConfigValueKind::Array,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    for key in [
        "notifications.people.<name>.detail",
        "notifications.people.<name>.routes",
    ] {
        push(
            key,
            ConfigValueKind::Object,
            ConfigTargetSupport::SharedAndLocal,
            Some("vulcan config set"),
            None,
            &[],
        );
    }
    push(
        "notifications.devices.<name>",
        ConfigValueKind::Object,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );
    push(
        "notifications.devices.<name>.stale_after",
        ConfigValueKind::String,
        ConfigTargetSupport::SharedAndLocal,
        Some("vulcan config set"),
        None,
        &[],
    );

    descriptors
}

/// `[sites]` and `[sites.<name>]` (`docs/specs/wiki-shell.md` §2.1).
fn sites_config_descriptors() -> Vec<ConfigDescriptor> {
    let shared = ConfigTargetSupport::SharedOnly;
    let either = ConfigTargetSupport::SharedAndLocal;
    let string = |key: &str, target| {
        (
            key.to_string(),
            ConfigValueKind::String,
            target,
            None,
            vec![],
        )
    };
    let mut entries = vec![
        string("sites.default", either),
        (
            "sites.<name>".to_string(),
            ConfigValueKind::Object,
            shared,
            None,
            vec![],
        ),
        string("sites.<name>.root", shared),
        string("sites.<name>.home", shared),
        string("sites.<name>.title", shared),
        string("sites.<name>.lang", shared),
        string("sites.<name>.permissions", shared),
        (
            "sites.<name>.selection".to_string(),
            ConfigValueKind::Object,
            shared,
            None,
            vec![],
        ),
        (
            "sites.<name>.dataview_js".to_string(),
            ConfigValueKind::Enum,
            shared,
            None,
            vec!["off", "static", "on"],
        ),
        (
            "sites.<name>.outside_links".to_string(),
            ConfigValueKind::Enum,
            shared,
            Some(TomlValue::String("redact".to_string())),
            vec!["redact", "text"],
        ),
        string("sites.<name>.publish.deploy_path", either),
        string("sites.<name>.publish.base_url", either),
        string("sites.<name>.publish.output_dir", either),
    ];
    for key in ["remote_images", "active_attachments"] {
        entries.push((
            format!("sites.<name>.{key}"),
            ConfigValueKind::Boolean,
            shared,
            Some(TomlValue::Boolean(false)),
            vec![],
        ));
    }
    for key in ["css", "properties.show", "properties.hide"] {
        entries.push((
            format!("sites.<name>.{key}"),
            ConfigValueKind::Array,
            shared,
            Some(TomlValue::Array(Vec::new())),
            vec![],
        ));
    }
    entries
        .into_iter()
        .map(|(key, kind, target, default_value, enum_values)| {
            build_descriptor(
                &key,
                &key,
                kind,
                enum_values.into_iter().map(ToOwned::to_owned).collect(),
                target,
                true,
                default_value,
            )
        })
        .collect()
}

fn parse_default_config_template_seeds() -> Vec<TemplateDescriptorSeed> {
    let mut entries = Vec::new();
    let mut seen = BTreeSet::<Vec<String>>::new();
    let mut current_section = Vec::<String>::new();
    let mut in_array_table = false;

    for line in default_config_template().lines() {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('#') {
            continue;
        }
        let content = trimmed.trim_start_matches('#').trim_start();
        if content.is_empty() {
            continue;
        }
        if let Some(section) = content
            .strip_prefix("[[")
            .and_then(|value| value.strip_suffix("]]"))
        {
            current_section = parse_key_segments(section);
            in_array_table = true;
            if seen.insert(current_section.clone()) {
                entries.push(TemplateDescriptorSeed {
                    storage_segments: current_section.clone(),
                    kind: ConfigValueKind::Array,
                    sample_value: Some(TomlValue::Array(Vec::new())),
                    enum_values: Vec::new(),
                });
            }
            continue;
        }
        if let Some(section) = content
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        {
            current_section = parse_key_segments(section);
            in_array_table = false;
            continue;
        }
        if in_array_table {
            continue;
        }
        let Some((raw_key, raw_value)) = content.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        if !is_valid_template_key(key) {
            continue;
        }
        let (value_literal, inline_comment) = split_toml_value_and_comment(raw_value.trim());
        let sample_value = parse_template_sample_value(&value_literal);
        let kind = sample_value
            .as_ref()
            .map_or(ConfigValueKind::String, config_value_kind_from_toml);
        let enum_values = parse_enum_values(inline_comment.as_ref());
        let mut storage_segments = current_section.clone();
        storage_segments.push(key.to_string());
        if seen.insert(storage_segments.clone()) {
            entries.push(TemplateDescriptorSeed {
                storage_segments,
                kind: if enum_values.is_empty() {
                    kind
                } else {
                    ConfigValueKind::Enum
                },
                sample_value,
                enum_values,
            });
        }
    }

    entries
}

fn is_valid_template_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

fn split_toml_value_and_comment(value: &str) -> (String, Option<String>) {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for (index, character) in value.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
                continue;
            }
            match character {
                '\\' => escaped = true,
                '"' => in_double = false,
                _ => {}
            }
            continue;
        }
        if in_single {
            if character == '\'' {
                in_single = false;
            }
            continue;
        }
        match character {
            '"' => in_double = true,
            '\'' => in_single = true,
            '#' => {
                return (
                    value[..index].trim().to_string(),
                    Some(value[index + 1..].trim().to_string()),
                );
            }
            _ => {}
        }
    }

    (value.trim().to_string(), None)
}

fn parse_enum_values(comment: Option<&String>) -> Vec<String> {
    let Some(comment) = comment else {
        return Vec::new();
    };
    if !comment.contains('|') {
        return Vec::new();
    }
    comment
        .split('|')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn parse_template_sample_value(value_literal: &str) -> Option<TomlValue> {
    let wrapped = format!("value = {value_literal}\n");
    wrapped
        .parse::<TomlValue>()
        .ok()
        .and_then(|value| value.get("value").cloned())
}

fn default_config_value_map() -> BTreeMap<String, TomlValue> {
    let mut values = BTreeMap::new();
    let default_toml = TomlValue::try_from(VaultConfig::default())
        .unwrap_or_else(|_| TomlValue::Table(toml::map::Map::new()));
    collect_toml_leaf_values(&default_toml, &mut Vec::new(), &mut values);
    values
        .into_iter()
        .map(|(storage_segments, value)| {
            (
                storage_path_to_display_path(&storage_segments).join("."),
                value,
            )
        })
        .collect()
}

fn collect_toml_leaf_values(
    value: &TomlValue,
    prefix: &mut Vec<String>,
    out: &mut BTreeMap<Vec<String>, TomlValue>,
) {
    match value {
        TomlValue::Table(table) => {
            for (key, child) in table {
                prefix.push(key.clone());
                collect_toml_leaf_values(child, prefix, out);
                prefix.pop();
            }
        }
        _ => {
            if !prefix.is_empty() {
                out.insert(prefix.clone(), value.clone());
            }
        }
    }
}

fn config_value_kind_from_toml(value: &TomlValue) -> ConfigValueKind {
    match value {
        TomlValue::String(_) | TomlValue::Datetime(_) => ConfigValueKind::String,
        TomlValue::Integer(_) => ConfigValueKind::Integer,
        TomlValue::Float(_) => ConfigValueKind::Float,
        TomlValue::Boolean(_) => ConfigValueKind::Boolean,
        TomlValue::Array(_) => ConfigValueKind::Array,
        TomlValue::Table(_) => ConfigValueKind::Object,
    }
}

fn parse_key_segments(path: &str) -> Vec<String> {
    path.split('.').map(ToOwned::to_owned).collect()
}

fn is_placeholder_segment(segment: &str) -> bool {
    segment.starts_with('<') && segment.ends_with('>') && segment.len() > 2
}

fn descriptor_matches_key(
    descriptor: &ConfigDescriptor,
    key: &str,
) -> Option<ConfigDescriptorMatch> {
    let key_segments = parse_key_segments(key);
    let descriptor_segments = parse_key_segments(&descriptor.key);
    if key_segments.len() != descriptor_segments.len() {
        return None;
    }

    let mut placeholders = BTreeMap::<String, String>::new();
    for (expected, actual) in descriptor_segments.iter().zip(&key_segments) {
        if is_placeholder_segment(expected) {
            placeholders.insert(expected.clone(), actual.clone());
        } else if expected != actual {
            return None;
        }
    }

    let storage_segments = parse_key_segments(&descriptor.storage_key)
        .into_iter()
        .map(|segment| placeholders.get(&segment).cloned().unwrap_or(segment))
        .collect::<Vec<_>>();

    Some(ConfigDescriptorMatch {
        descriptor: descriptor.clone(),
        storage_segments,
    })
}

fn resolve_config_descriptor(key: &str) -> Result<ConfigDescriptorMatch, AppError> {
    let catalog = config_descriptor_catalog();

    if let Some(descriptor_match) = catalog
        .iter()
        .filter(|descriptor| !descriptor.key.contains('<'))
        .find_map(|descriptor| descriptor_matches_key(descriptor, key))
    {
        return Ok(descriptor_match);
    }

    catalog
        .iter()
        .filter(|descriptor| descriptor.key.contains('<'))
        .find_map(|descriptor| descriptor_matches_key(descriptor, key))
        .ok_or_else(|| AppError::operation(format!("unknown config key `{key}`")))
}

fn config_target_support_for_key(key: &str) -> ConfigTargetSupport {
    if key == "hub.store"
        || key.starts_with("hub.store.")
        || key == "hub.remote"
        || key.starts_with("hub.remote.")
    {
        // Where a device keeps its hub, and which credentials it sends
        // there, is that device's decision; the shared file is synced.
        return ConfigTargetSupport::LocalOnly;
    }
    if key.starts_with("web.archive.providers") {
        // Archive endpoints, credential variable names, timeouts, and
        // retries are each device's own.
        return ConfigTargetSupport::LocalOnly;
    }
    if key == "assets.localize.allow_private_addresses"
        || key.starts_with("assets.localize.credentials")
    {
        // Which secrets a device sends where, and whether it may reach its
        // own network, is that device's decision.
        return ConfigTargetSupport::LocalOnly;
    }
    if key.starts_with("sites.") && key != "sites.default" && !key.contains(".publish") {
        // A site's definition binds what readers see; a device may set only
        // the default site and the static targets.
        return ConfigTargetSupport::SharedOnly;
    }
    if key == "export"
        || key.starts_with("export.")
        || key == "folder_notes"
        || key.starts_with("folder_notes.")
    {
        ConfigTargetSupport::SharedOnly
    } else {
        ConfigTargetSupport::SharedAndLocal
    }
}

fn is_sample_dynamic_storage_path(segments: &[String]) -> bool {
    matches!(
        segments,
        [first, _, ..] if first == "plugins"
    ) || matches!(
        segments,
        [first, second, _, ..] if first == "permissions" && second == "profiles"
    ) || matches!(
        segments,
        [first, second, _, ..] if first == "export" && second == "profiles"
    ) || matches!(
        segments,
        [first, second, _, ..] if first == "site" && second == "profiles"
    ) || matches!(
        segments,
        [first, second, _, ..]
            if first == "integrations" && (second == "profiles" || second == "routes")
    ) || matches!(
        segments,
        [first, second, third, _, ..]
            if first == "publish" && second == "outline" && third == "profiles"
    )
}

fn storage_path_to_display_path(storage_segments: &[String]) -> Vec<String> {
    match storage_segments {
        [first, second] if first == "links" && second == "resolution" => {
            vec!["link_resolution".to_string()]
        }
        [first, second] if first == "links" && second == "style" => {
            vec!["link_style".to_string()]
        }
        [first, second] if first == "links" && second == "attachment_folder" => {
            vec!["attachment_folder".to_string()]
        }
        _ => storage_segments.to_vec(),
    }
}

fn display_path_to_storage_path(display_segments: &[String]) -> Vec<String> {
    match display_segments {
        [segment] if segment == "link_resolution" => {
            vec!["links".to_string(), "resolution".to_string()]
        }
        [segment] if segment == "link_style" => {
            vec!["links".to_string(), "style".to_string()]
        }
        [segment] if segment == "attachment_folder" => {
            vec!["links".to_string(), "attachment_folder".to_string()]
        }
        _ => display_segments.to_vec(),
    }
}

fn display_key_to_storage_key(key: &str) -> String {
    let segments = display_path_to_storage_path(&parse_key_segments(key));
    segments.join(".")
}

fn editor_category_descriptor() -> CategoryDescriptor {
    CategoryDescriptor {
        key: "editor",
        title: "Editor",
        description: "Defaults for editors connected through `vulcan lsp`.",
    }
}

fn small_category_descriptor(key: &str) -> CategoryDescriptor {
    match key {
        "editor" => editor_category_descriptor(),
        "bot" => bot_category_descriptor(),
        _ => mcp_remote_category_descriptor(),
    }
}

fn mcp_remote_category_descriptor() -> CategoryDescriptor {
    CategoryDescriptor {
        key: "mcp_remote",
        title: "MCP Remote",
        description: "The named MCP remote this vault describes; devices opt in to serve it from daemon.toml.",
    }
}

fn bot_category_descriptor() -> CategoryDescriptor {
    CategoryDescriptor {
        key: "bot",
        title: "Chat Bot",
        description: "Where a chat bot's captures and tasks go in this vault.",
    }
}

#[allow(clippy::too_many_lines)]
fn category_descriptor(display_segments: &[String]) -> CategoryDescriptor {
    match display_segments.first().map(String::as_str) {
        Some("link_resolution" | "link_style" | "attachment_folder" | "strict_line_breaks") => {
            CategoryDescriptor {
                key: "links",
                title: "Links",
                description:
                    "Link formatting, resolution rules, attachment paths, and Markdown compatibility.",
            }
        }
        Some("property_types") => CategoryDescriptor {
            key: "properties",
            title: "Properties",
            description: "Typed frontmatter and property parsing overrides.",
        },
        Some("folder_notes") => CategoryDescriptor {
            key: "folder_notes",
            title: "Folder Notes",
            description:
                "Explicit folder-note placement and filename convention used across Vulcan.",
        },
        Some("assets") => CategoryDescriptor {
            key: "assets",
            title: "Asset Localization",
            description:
                "Where `vulcan assets localize` stores downloaded and decoded images, how it names them, and the limits and credentials its downloads run under.",
        },
        Some("contacts") => CategoryDescriptor {
            key: "contacts",
            title: "Contacts",
            description: "Where contact notes live, their frontmatter format, and how vCard imports write them.",
        },
        Some("navigation") => CategoryDescriptor {
            key: "navigation",
            title: "Generated Navigation",
            description:
                "Waypoint and landmark markers and how generated folder-note tables of contents are built.",
        },
        Some("link_titles") => CategoryDescriptor {
            key: "link_titles",
            title: "Link Titles",
            description:
                "Which web links `vulcan refactor link-titles` gives page titles and how it fetches them.",
        },
        Some("language_check") => CategoryDescriptor {
            key: "language_check",
            title: "Language Check",
            description:
                "The language checker `vulcan lint language` asks, and what of each note it checks.",
        },
        Some("relationships") => CategoryDescriptor {
            key: "relationships",
            title: "Typed Relationships",
            description:
                "The registry of relationship types that `@type` alias annotations and frontmatter properties declare.",
        },
        Some("templates") => CategoryDescriptor {
            key: "templates",
            title: "Templates",
            description: "Template folders, triggers, and Templater-compatible defaults.",
        },
        Some("periodic") => CategoryDescriptor {
            key: "periodic",
            title: "Periodic Notes",
            description: "Daily, weekly, monthly, quarterly, and yearly note generation settings.",
        },
        Some("tasks") => CategoryDescriptor {
            key: "tasks",
            title: "Tasks",
            description: "Task query defaults, statuses, and recurrence behavior.",
        },
        Some("tasknotes") => CategoryDescriptor {
            key: "tasknotes",
            title: "TaskNotes",
            description: "TaskNotes folders, statuses, NLP, pomodoro, and saved views.",
        },
        Some("kanban") => CategoryDescriptor {
            key: "kanban",
            title: "Kanban",
            description: "Kanban board formatting, archiving, and display preferences.",
        },
        Some("dataview") => CategoryDescriptor {
            key: "dataview",
            title: "Dataview",
            description: "Dataview compatibility flags, rendering behavior, and JS limits.",
        },
        Some("numerals") => CategoryDescriptor {
            key: "numerals",
            title: "Numerals",
            description: "Numerals-compatible calculator blocks (```math) and inline calculations, evaluated with the bundled mathjs.",
        },
        Some("metabind") => CategoryDescriptor {
            key: "metabind",
            title: "Meta Bind",
            description: "Meta Bind-compatible INPUT, VIEW, and BUTTON fields bound to note metadata; `vulcan metabind` writes their values.",
        },
        Some("customjs") => CategoryDescriptor {
            key: "customjs",
            title: "CustomJS",
            description: "CustomJS-compatible vault classes for DataviewJS and the Vulcan-only DQL function bridge.",
        },
        Some("js_runtime") => CategoryDescriptor {
            key: "js_runtime",
            title: "JS Runtime",
            description: "Sandbox defaults, runtime memory limits, and script locations.",
        },
        Some("web") => CategoryDescriptor {
            key: "web",
            title: "Web",
            description: "Web search backend selection, API endpoints, co-editing limits, and web archive profiles and providers.",
        },
        Some("sync") => sync_category_descriptor(),
        Some("plugins") => CategoryDescriptor {
            key: "plugins",
            title: "Plugins",
            description: "Registered event-driven plugin settings for the current vault.",
        },
        Some("permissions") => CategoryDescriptor {
            key: "permissions",
            title: "Permissions",
            description: "Static permission profiles used by plugins, MCP, and scripted callers.",
        },
        Some("aliases") => CategoryDescriptor {
            key: "aliases",
            title: "Aliases",
            description: "Custom top-level CLI command aliases expanded before clap parsing.",
        },
        Some("export") => CategoryDescriptor {
            key: "export",
            title: "Export Profiles",
            description: "Named export profiles stored in config and managed by dedicated export commands.",
        },
        Some("publish") => CategoryDescriptor {
            key: "publish",
            title: "Publishing",
            description: "One-way remote publication profiles and reconciliation settings.",
        },
        Some("integrations") => integration_routes_category_descriptor(),
        Some(key @ ("editor" | "bot" | "mcp_remote")) => small_category_descriptor(key),
        Some("data_templates") => CategoryDescriptor {
            key: "data_templates",
            title: "Data Templates",
            description: "Where named data templates live and the limits every data-template render runs under.",
        },
        Some("silverbullet") => CategoryDescriptor {
            key: "silverbullet",
            title: "SilverBullet",
            description: "Vault folders read as SilverBullet 3.0 spaces, with SilverBullet's link resolution and anchors.",
        },
        Some("notifications") => CategoryDescriptor {
            key: "notifications",
            title: "Notifications",
            description: "Who receives which kinds of notification on which channels, and when they stay quiet. Channel credentials live in each sending device's `daemon.toml`; see `vulcan help notify`.",
        },
        Some("mcp") => CategoryDescriptor {
            key: "mcp",
            title: "MCP",
            description: "How Vulcan's MCP server treats this vault's connections.",
        },
        Some("sites") => CategoryDescriptor {
            key: "sites",
            title: "Sites",
            description: "Named reader-facing sites of the vault: the folder and notes each shows, its home and title. The live web app scopes its explorer, search, graph, tags and properties to the current site.",
        },
        Some("site") => CategoryDescriptor {
            key: "site",
            title: "Static Site",
            description: "Static-site publication profiles, filters, route policies, and theme assets.",
        },
        Some(_) | None => CategoryDescriptor {
            key: "general",
            title: "General",
            description: "Top-level vault configuration not covered by a more specific section.",
        },
    }
}

fn sync_category_descriptor() -> CategoryDescriptor {
    CategoryDescriptor {
        key: "sync",
        title: "Synchronization",
        description:
            "How Git sync integrates and publishes the checked-out branch, the device backup, and daemon polling.",
    }
}

fn integration_routes_category_descriptor() -> CategoryDescriptor {
    CategoryDescriptor {
        key: "integrations",
        title: "Integrations",
        description:
            "Named connector profiles and external-content routes: topology, authority, conflict, limit, and scheduling policy.",
    }
}

fn sync_path_description(path: &str) -> Option<&'static str> {
    Some(match path {
        "git.message" => "The auto-commit message template. `{action}` is what wrote (`batch` for batched commits), `{files}` names up to five changed files, `{count}` counts them, `{profile}` is the permission profile the write ran under (`unrestricted` when none was selected), and `{grant}` is the name of the MCP grant it came through (`local` for the CLI, editors, scripts, and other writes without one). A batched commit takes the paths of one set of writers, so `{profile}` and `{grant}` name exactly who wrote it; a file several writers changed lists them all, joined by `, `. Commit messages reach everyone who can read the vault's history (Git access, clones, sync remotes), so use `{grant}` only where those readers may know the grant names.",
        "git.branch" => "The branch automatic commits and Git sync act on. Unset (the default) means whichever branch is checked out. When set, auto-commit and sync wait, with a reason in their status, while `HEAD` is detached, another branch is checked out, or the branch does not exist; Vulcan never switches branches itself. `vulcan git commit` is not affected; `vulcan git snapshot` tags this branch's tip.",
        "sync.branch_pull" => "How sync reconciles the checked-out branch with its upstream: `git` (default) follows each device's `pull.rebase`/`pull.ff` settings; `ff-only`, `merge`, or `rebase` fixes the strategy for every device, and `guarded-rebase` rebases only when the replayed commits are on no other branch, tag, remote-tracking ref, or worktree and include no merges, pausing otherwise. Set it in the shared config so it travels with the repository.",
        "sync.publish_device_backup" => "Also push this device's safety snapshot of uncommitted edits to its private remote branch. Off by default, so uncommitted text never leaves the device.",
        "sync.poll_min_seconds" => "Shortest interval, in seconds, between the daemon's remote checks of an active wiki (default 15, never below 5). Activity resets polling to this interval.",
        "sync.mirrors" => "Git remotes of this clone (`git remote add <name> <url>`) that receive the branch tip the primary remote has after each healthy cycle: fast-forward only, never forced, and never commits the primary lacks. A failing mirror is reported without failing the cycle. Set it in the local config, since remote names belong to each clone.",
        "sync.mirror_device_backup" => "Also push this device's backup ref to every mirror, as the primary remote holds it after the cycle: fast-forward only, never forced. Needs `sync.publish_device_backup`; off by default, so uncommitted text reaches no mirror.",
        "sync.mirror_tags" => "Also create on every mirror the tags the primary remote has, fetched into a private namespace each cycle. A tag the mirror holds at another object is refused, never moved, and tags are never deleted. Local-only tags, such as Git snapshots, and `checkpoint/*` tags are never mirrored. Off by default.",
        "sync.poll_max_seconds" => "Longest interval, in seconds, between the daemon's remote checks of an idle wiki (default 900). Each quiet check doubles the interval up to this ceiling.",
        _ => return None,
    })
}

fn sites_path_description(path: &str) -> Option<&'static str> {
    Some(match path {
        "sites.default" => "The site the live web app opens (`all`, the whole vault, when unset). A device may override it with `site = \"…\"` on the vault's `[[vault]]` entry in `daemon.toml` or in `config.local.toml`.",
        "sites.<name>" => "A named reader-facing site of the vault. Defined in the shared config only; every vault also has the implicit site `all`. Coexists with the static builder's `[site.profiles]` for now.",
        "sites.<name>.root" => "The folder the site shows (vault-relative; empty for the whole vault). The live app's explorer, search, graph, tags and properties list only notes under it.",
        "sites.<name>.home" => "The note the site opens on, relative to the root (`.md` may be left out). Unset or unreadable: `index.md`, `README.md` or `Home.md` in the root, else the root's folder page.",
        "sites.<name>.title" => "The site's title, shown in the site switcher and in outside-the-site banners.",
        "sites.<name>.lang" => "The site's language tag, such as `en`.",
        "sites.<name>.selection" => "Which notes under the root are the site's pages, as a selection plan (`clauses`, `exclusions`, `max_nodes`); unset means all of them. Without `clauses` it starts from every note and removes the exclusions, e.g. `{ exclusions = { query = \"from notes where tags contains draft\" } }`. Evaluated per reader, under their own permission profile.",
        "sites.<name>.permissions" => "The permission profile that caps static builds and anonymous readers of the site. Parsed and checked, but not used by the live app yet: signed-in readers read through their own profile.",
        "sites.<name>.dataview_js" => "DataviewJS in the site's pages: `off`, `static`, or `on`. Parsed and checked, not used yet (static mode).",
        "sites.<name>.properties.show" => "Properties a note's page shows, in this order; empty shows all but `hide`.",
        "sites.<name>.properties.hide" => "Properties a note's page does not show. Display only, not access control: the note's frontmatter, property listings and search still carry them; hide a value from a reader with a permission profile.",
        "sites.<name>.css" => "Extra stylesheets for the site, vault-relative. Parsed and checked, not used yet (static mode).",
        "sites.<name>.outside_links" => "How static output shows links to notes that are not pages: `redact` (drop the title too) or `text`. The live app opens them under `all` instead. Not used yet.",
        "sites.<name>.remote_images" => "Load `http(s)` images in the site's notes. Parsed, not used yet.",
        "sites.<name>.active_attachments" => "Publish SVG and HTML attachments for direct opening instead of only as images. Parsed, not used yet.",
        "sites.<name>.publish.deploy_path" => "Static target: the path the site is deployed under, starting with `/`. A device may override it. Not used yet.",
        "sites.<name>.publish.base_url" => "Static target: the site's public http(s) URL. A device may override it. Not used yet.",
        "sites.<name>.publish.output_dir" => "Static target: where a build writes the site. A device may override it. Not used yet.",
        _ => return None,
    })
}

/// The description of one field of an archive profile, keyed by its last
/// segment.
fn archive_profile_field_description(path: &str) -> String {
    match path.rsplit('.').next().unwrap_or_default() {
        "providers" => "Archive providers tried in order: `wayback` (lookups and captures) and `archive_today` (lookups only).",
        "mode" => "`capture` asks providers for a new snapshot where they can; `lookup` only records snapshots they already have.",
        "record" => "`append` adds an annotation link after the original, `replace` points the link at the snapshot, `frontmatter` lists snapshots in `frontmatter_key`.",
        "link_text" => "Annotation text; `{date}` is the snapshot's date in `date_format`, `{provider}` the provider's name.",
        "exclude_domains" => "Hosts (and their subdomains) whose URLs are never archived.",
        "freshness_days" => "Reuse a snapshot younger than this many days instead of capturing; `--recapture` replaces older annotations. 0 always captures.",
        "max_urls" => "Distinct URLs one run sends to providers; the rest are deferred to the next run.",
        _ => "An archive profile setting; see `web.archive.profiles.<name>`.",
    }
    .to_string()
}

#[allow(clippy::too_many_lines)] // one description per key
fn config_path_description(path: &str) -> String {
    if let Some(description) = sync_path_description(path).or_else(|| sites_path_description(path))
    {
        return description.to_string();
    }
    match path {
        "link_resolution" => "Choose whether path-qualified links are interpreted relative to the current file or the vault root; unmatched links still resolve by note name and alias.".to_string(),
        "link_style" => "Select wikilink or Markdown link formatting for generated links.".to_string(),
        "attachment_folder" => "Override the preferred folder for new attachments.".to_string(),
        "strict_line_breaks" => "Mirror Obsidian's strict line break behavior when rendering Markdown.".to_string(),
        "export.profiles.<name>.evaluate" => "Evaluate Dataview, Tasks, Bases, and note embeds in markdown, json, zip, and sqlite exports, after content transforms, under the selected profile.".to_string(),
        "export.profiles.<name>.dataview_js" => "DataviewJS policy when `evaluate` is set: `off`, `static`, or `on`; defaults to `dataview.render_dataview_js`. `on` needs the vault to be trusted (`vulcan trust`).".to_string(),
        "editor.diagnose_unsupported_syntax" => "Report syntax Vulcan cannot interpret (for example DataviewJS in a build without JavaScript) as editor diagnostics.".to_string(),
        "editor.diagnostic_delay_ms" => "Milliseconds of quiet after an edit before `vulcan lsp` recomputes the buffer's diagnostics.".to_string(),
        "editor.code_lens" => "Show a backlink-count code lens at the top of each note in editors.".to_string(),
        "editor.inlay_hints" => "Show editor inlay hints, such as how far off an open task's due date is.".to_string(),
        "editor.semantic_tokens" => "Provide editor semantic tokens for links, embeds, tags, inline fields, and block ids (unresolved links are marked).".to_string(),
        "editor.live_sessions" => "Start a live session when a note bound to a live remote document (a HedgeDoc note a profile serves) is opened in an editor: others' edits merge into the buffer and yours are sent as you type; saving stays yours. Editors can turn it off with the `liveSessions` initialization option.".to_string(),
        "dataview.render_dataview_js" => "DataviewJS policy for `render`, `note get`, `daily show`, browse previews, editors, MCP `note_get`, and evaluated exports when no explicit `--dataviewjs` is given: `off` leaves a notice, `static` runs blocks in the strict sandbox (deterministic, without wall-clock time, only for static sites and evaluated exports), `on` uses the configured sandbox tier but only in a vault trusted with `vulcan trust` (else `static`). Unset: `on` in trusted vaults, `static` elsewhere. Rendering never writes.".to_string(),
        "metabind.enabled" => "Render Meta Bind `INPUT[...]`, `VIEW[...]`, and `BUTTON[...]` fields and `meta-bind*` blocks with the values they bind to. Rendering never writes; `vulcan metabind set` and `vulcan metabind apply` do.".to_string(),
        "metabind.preferred_date_format" => "The format `datePicker` inputs store, in Moment.js tokens.".to_string(),
        "metabind.enable_js" => "Meta Bind's JavaScript switch, imported from the plugin. `meta-bind-js-view` blocks and JavaScript buttons run only in Obsidian.".to_string(),
        "metabind.view_field_display_null_as_empty" => "Show missing or null values in `text` views as nothing instead of `null`.".to_string(),
        "metabind.ignore_code_block_restrictions" => "Allow block-only input types (such as `select` and `list`) in inline fields.".to_string(),
        "metabind.excluded_folders" => "Folders whose notes show a notice instead of their fields, such as template folders.".to_string(),
        "metabind.input_field_templates" => "Named input declarations (`name`, `declaration`) used as `INPUT[name][...]`.".to_string(),
        "metabind.button_templates" => "Button declarations, as objects with an `id`, that `BUTTON[id]` fields in any note can use.".to_string(),
        "numerals.enabled" => "Render ` ```math ` blocks (and `math-plain`, `math-tex`, `math-highlight`) and inline calculations as the Numerals plugin does. Off by default, since other tools use `math` blocks for LaTeX; `vulcan config import numerals` turns it on.".to_string(),
        "numerals.render_style" => "How a ` ```math ` block shows its lines: `plain`, `tex` (display math), or `highlight` (plain in Vulcan). The `math-plain`, `math-tex`, and `math-highlight` languages choose a style per block.".to_string(),
        "numerals.result_separator" => "Text between a line and its result in plain blocks.".to_string(),
        "numerals.number_format" => "Result number format: `system` (comma thousands, period decimal), `fixed`, `exponential`, `engineering`, `comma-period`, `period-comma`, `space-comma`, or `indian`. A block can override it with `@format`.".to_string(),
        "numerals.currency_precision" => "Decimals of currency results: `currency-standard` (the currency's minor units, such as 2 for USD and 0 for JPY) or `follow-number-format`.".to_string(),
        "numerals.currency_display" => "Show currency results with their `code` (`12.50 USD`) or `symbol` (`$12.50`).".to_string(),
        "numerals.dollar_currency" => "The currency `$` stands for, as an ISO 4217 code.".to_string(),
        "numerals.yen_currency" => "The currency `¥` stands for: `JPY` or `CNY`.".to_string(),
        "numerals.custom_currency_symbol" => "An extra currency symbol, used with `numerals.custom_currency_code`.".to_string(),
        "numerals.custom_currency_code" => "The ISO 4217 code of `numerals.custom_currency_symbol`.".to_string(),
        "numerals.custom_currency_decimal_places" => "Decimals of the custom currency (0 to 20).".to_string(),
        "numerals.force_all_frontmatter" => "Expose every frontmatter property to blocks, not only `$`-prefixed ones and those the note's `numerals` property names.".to_string(),
        "numerals.hide_non_emitters" => "When a block marks lines with `=>`, show only those lines.".to_string(),
        "numerals.hide_emitter_markup" => "Hide the `=>` markers in shown lines.".to_string(),
        "numerals.inline" => "Evaluate inline calculations such as `` `#: 2 + 2` ``.".to_string(),
        "numerals.inline_result_trigger" => "Inline code prefix that shows only the result.".to_string(),
        "numerals.inline_equation_trigger" => "Inline code prefix that shows the expression and its result.".to_string(),
        "numerals.inline_tex_result_trigger" => "Inline code prefix that shows the result as TeX.".to_string(),
        "numerals.inline_tex_equation_trigger" => "Inline code prefix that shows the expression and its result as TeX.".to_string(),
        "numerals.inline_equation_separator" => "Text between the expression and its result for equation triggers.".to_string(),
        "numerals.cross_note_references" => "Allow `[[Note]].property` references to other notes' exposed properties.".to_string(),
        "customjs.js_files" => "Class files to load as `customJS.<ClassName>`, as vault paths; each file holds one class expression, as in the CustomJS plugin.".to_string(),
        "customjs.js_folder" => "Load every vault `.js` file whose path starts with this prefix (a plain prefix, so it is recursive). Files load in file-name order.".to_string(),
        "customjs.startup_scripts" => "Classes whose `invoke()` method `vulcan plugin customjs startup` runs, in order.".to_string(),
        "customjs.invocable_scripts" => "Classes registered as invocable scripts, listed by `vulcan plugin customjs list` and run with `vulcan plugin customjs invoke`.".to_string(),
        "customjs.dql_functions" => "DQL function name to the `Class.method` that implements it, for example `fmt = \"Util.fmt\"`. Vulcan-only; calls run in a separate engine that sees only their arguments, and must return a value synchronously.".to_string(),
        "folder_notes.placement" => "Choose whether a folder note lives inside its folder or beside it in the parent folder.".to_string(),
        "folder_notes.name" => "Set the exact folder-note stem/template; `{{folder_name}}` expands to the folder's basename.".to_string(),
        "language_check.endpoint" => "LanguageTool server to ask, such as `http://localhost:8081` for a self-hosted one. No default: nothing is sent anywhere until this is set.".to_string(),
        "language_check.username" => "Account name for a premium LanguageTool server; sent only together with the API key.".to_string(),
        "language_check.api_key_env" => "Environment variable holding the LanguageTool API key; the key never appears in config or reports.".to_string(),
        "language_check.language" => "Language code such as `en-US`, or `auto` to let the server detect it per request.".to_string(),
        "language_check.mother_tongue" => "The writer's native language, for LanguageTool's false-friend rules.".to_string(),
        "language_check.preferred_variants" => "Variants preferred when the language is detected, such as `en-GB` or `de-AT`.".to_string(),
        "language_check.picky" => "Use LanguageTool's picky level, with more style and typography rules.".to_string(),
        "language_check.enabled_rules" => "LanguageTool rule ids to turn on.".to_string(),
        "language_check.disabled_rules" => "LanguageTool rule ids never reported.".to_string(),
        "language_check.enabled_categories" => "LanguageTool category ids to turn on.".to_string(),
        "language_check.disabled_categories" => "LanguageTool category ids never reported.".to_string(),
        "language_check.dictionary" => "Words never reported as misspelled.".to_string(),
        "language_check.dictionary_files" => "Vault files with more dictionary words, one per line or as `- word` list items.".to_string(),
        "language_check.ignore_paths" => "Globs over vault paths of notes never checked.".to_string(),
        "language_check.ignore_patterns" => "Regular expressions whose matches are never checked.".to_string(),
        "language_check.ignore_syntax" => "Block kinds left unchecked on top of the fixed exclusions: `headings`, `blockquotes`, `tables`, `link_text`, `footnotes`.".to_string(),
        "language_check.language_property" => "Frontmatter property naming a note's language; empty to ignore.".to_string(),
        "language_check.property_adapters" => "Plugin note properties read as per-note options; `languagetool` reads `lt-language`, `lt-picky`, `lt-dictionary`, `lt-disabledRules`, and `lt-disabledCategories`.".to_string(),
        "language_check.max_request_chars" => "Longest request in UTF-16 code units; longer notes are split at paragraph boundaries.".to_string(),
        "language_check.max_note_bytes" => "Notes larger than this many bytes are skipped and reported.".to_string(),
        "language_check.max_requests" => "Most requests one run sends; 0 for no limit.".to_string(),
        "language_check.concurrency" => "Requests in flight at once (1 to 16).".to_string(),
        "language_check.timeout_seconds" => "Seconds one request may take (1 to 600).".to_string(),
        "language_check.retries" => "Further attempts per request after a timeout, connection error, HTTP 429, or server error (at most 5).".to_string(),
        "language_check.max_replacements" => "Replacements kept per diagnostic.".to_string(),
        "language_check.profiles.<name>" => "A named language-check profile for `vulcan lint language --profile <name>`: any of endpoint, username, api_key_env, language, mother_tongue, preferred_variants, picky, the rule and category lists, dictionary, dictionary_files, ignore_paths, ignore_patterns, and ignore_syntax, replacing the base settings.".to_string(),
        "language_check.profiles" => "Named overrides selected with `vulcan lint language --profile <name>`; their lists replace the base lists.".to_string(),
        "link_titles.exclude" => "URLs never fetched or rewritten: a host (covering its subdomains) or, for an entry containing `://`, a URL prefix.".to_string(),
        "link_titles.max_length" => "Cut titles longer than this many characters and end them in `...`; 0 keeps them whole.".to_string(),
        "link_titles.bare_urls" => "Turn bare `https://` URLs in text into titled links.".to_string(),
        "link_titles.autolinks" => "Turn `<https://...>` autolinks into titled links too.".to_string(),
        "link_titles.concurrency" => "Title requests in flight at once (1 to 32).".to_string(),
        "link_titles.timeout_seconds" => "Seconds one title request may take (1 to 300).".to_string(),
        "link_titles.retries" => "Further attempts after a timeout, connection error, HTTP 429, or server error (at most 5).".to_string(),
        "assets.localize.folder" => "Folder for localized images, read like `links.attachment_folder` (`.` is the vault root, `./sub` is below the note's folder) after `{note}` expands to the note's name. Unset: `links.attachment_folder`.".to_string(),
        "assets.localize.name" => "File name without extension: `{hash}` or `{hash:N}` (BLAKE3 of the bytes), `{source}` (the URL's file name), and `{note}`.".to_string(),
        "assets.localize.frontmatter_fields" => "Frontmatter keys whose image URLs are localized; `*` means every key except `source` and `url`, for URLs with an image extension.".to_string(),
        "assets.localize.data_images" => "Decode `data:` images into files as well as downloading remote ones.".to_string(),
        "assets.localize.https_only" => "Refuse plain `http://` image URLs.".to_string(),
        "assets.localize.allowed_domains" => "When non-empty, only these hosts and their subdomains are downloaded from.".to_string(),
        "assets.localize.exclude_urls" => "Regular expressions; matching image URLs stay remote.".to_string(),
        "assets.localize.exclude_paths" => "Folders or notes whose images are never localized.".to_string(),
        "assets.localize.max_bytes" => "The largest download or decoded data image, in bytes.".to_string(),
        "assets.localize.max_redirects" => "Redirects followed per download; each hop is checked against the permission profile.".to_string(),
        "assets.localize.timeout_seconds" => "Connect and read timeout per request.".to_string(),
        "assets.localize.retries" => "Further attempts after a connection failure, HTTP 429, or 5xx.".to_string(),
        "assets.localize.concurrency" => "Downloads in flight at once (1 to 32).".to_string(),
        "assets.localize.allow_private_addresses" => "Allow hosts that resolve to loopback, private, or link-local addresses. Device-local: an untrusted shared config cannot set it.".to_string(),
        "assets.localize.credentials.<name>" => "A credential profile for `vulcan assets localize --credentials <name>`: `domains` it may be sent to, and `headers` or a `cookie`, each `{ env = \"VAR\" }`, or a `browser` source (`{ name = \"firefox\" }`, with an optional `profile` or `path`) whose cookies are read when the run starts and need the permission profile's `browser_cookies`. Device-local; values are read at run time and never stored.".to_string(),
        "contacts.folder" => "Folder that holds contact notes; empty means the whole vault. Imports write new contacts here. Person notes (`type: person`) are contacts wherever they are.".to_string(),
        "contacts.format" => "Frontmatter layout for new and imported contact notes: Vulcan's plain keys (`native`) or the VCF Contacts plugin's bracketed vCard keys (`vcf-contacts`). Reading accepts both.".to_string(),
        "contacts.filename" => "Note stem for new contacts; `{{name}}`, `{{given_name}}`, `{{family_name}}`, `{{organization}}`, and `{{uid}}` expand, and the result is made file-name safe.".to_string(),
        "contacts.template" => "A note whose frontmatter and body new contact notes start from.".to_string(),
        "contacts.avatar_folder" => "Folder that extracted contact photos are written to.".to_string(),
        "contacts.avatars" => "What importing does with a card's inline photo: write it as a file under `avatar_folder` (`extract`), keep the URL or `data:` URI (`keep`), or leave it out (`omit`).".to_string(),
        "contacts.tag" => "Tag that marks contact notes: in `tags` for the native format, a body hashtag for VCF Contacts. Empty for none.".to_string(),
        "contacts.default_fields" => "Keys written empty into new contact notes, in the configured format.".to_string(),
        "contacts.notes_heading" => "Heading of the body section that holds a contact's vCard NOTE.".to_string(),
        "contacts.assign_uids" => "Give imported cards without a UID a stable one derived from the card, so re-imports match.".to_string(),
        "navigation.waypoint_marker" => "Trigger comment that turns a folder note into a waypoint; generated trees stop at child waypoints. Must be `%%`-delimited text.".to_string(),
        "navigation.landmark_marker" => "Trigger comment for a landmark: an index that parent waypoints pass through instead of stopping at.".to_string(),
        "navigation.stop_at" => "Stop descending into a subfolder at its folder note only when that note is a waypoint (`waypoints`), or at any folder note (`folder_notes`).".to_string(),
        "navigation.include_folder_notes" => "List folder notes alongside the other notes of their folder.".to_string(),
        "navigation.include_attachments" => "List non-Markdown files besides notes and bases.".to_string(),
        "navigation.folders_first" => "List subfolders before the notes of a folder.".to_string(),
        "navigation.show_enclosing_note" => "Start the generated tree with the folder of the note that holds it.".to_string(),
        "navigation.link_style" => "Generate `[[wikilinks]]` or relative Markdown links.".to_string(),
        "navigation.label" => "Link text: the file name, the `title` property, or the first alias (falling back to the title, then the file name).".to_string(),
        "navigation.exclude" => "Regular expressions; files and folders whose vault path matches one are left out of generated trees.".to_string(),
        "navigation.indent" => "Indent nested entries with tabs or spaces.".to_string(),
        "navigation.indent_width" => "Spaces per level when `indent = \"spaces\"`.".to_string(),
        "navigation.export" => "What exports, site builds, and publications do with generated regions: publish them as stored (`source`), refuse stale ones (`require_current`), publish them as stored with a warning for each stale one (`warn`), or publish regenerated regions without writing the source (`regenerate`).".to_string(),
        "notifications.sender" => "The device that sends this vault's digests, validation alerts, task reminders and hub notifications (asks, messages, watched posts; it must hold the hub store): a device ID from `vulcan device show` or a `VULCAN_RUNNER` name, checked as a route's `owner_device` is. Unset, no device sends them. Sync notices go from each device for its own clone, route results from the device that ran the route.".to_string(),
        "notifications.people.<name>" => "A person notifications are for, named like their `[hub.humans]` entry when the vault has a hub.".to_string(),
        "notifications.people.<name>.email" => "The address the email channel sends to.".to_string(),
        "notifications.people.<name>.home_assistant" => "The Home Assistant notify services that reach the person's phones, such as `[\"mobile_app_pixel\"]` (without `notify.`); each notification goes to all of them.".to_string(),
        "notifications.people.<name>.home_assistant_users" => "The Home Assistant user IDs whose presses on a notification's buttons count as this person's; a press by any other user, automation or client is ignored.".to_string(),
        "notifications.people.<name>.time_zone" => "The IANA time zone of `quiet_hours` and `digest_time`, such as `Europe/Berlin`; UTC when unset.".to_string(),
        "notifications.people.<name>.quiet_hours" => "A local range such as `23:00-07:00` (it may wrap midnight) in which everything but `alert` goes without sound. Email is unaffected.".to_string(),
        "notifications.people.<name>.digest_time" => "When the daily digest goes out, local time (`HH:MM`); 07:00 when unset.".to_string(),
        "notifications.people.<name>.detail" => "How much each channel carries, by channel: `full` (subject and body), `title` (the subject only) or `minimal` (kind and vault). Defaults to `full` for `email` and `title` for `home_assistant`.".to_string(),
        "notifications.people.<name>.routes" => "Kind → channels, such as `sync = [\"email\"]`. Kinds: `ask`, `message`, `watch`, `reminder`, `digest`, `validation`, `sync`, `route`, `external`; channels: `email`, `home_assistant`. An unrouted kind reaches only the web app.".to_string(),
        "notifications.devices.<name>" => "A device that forwards its sync notices and heartbeats to this vault with a `forward` token (`vulcan vault token create <vault> --forward --device <name>`), by its device name.".to_string(),
        "notifications.devices.<name>.stale_after" => "How long the device may go unheard before it is reported, not counting time this daemon's listener was down: a number with `m`, `h` or `d` such as `7d`, or `off`. 3 days when unset; a stale device is reminded weekly.".to_string(),
        "relationships.types" => "The relationship registry, in order: each entry's `key` is both the `@key` annotation in wikilink aliases and the frontmatter property listing the related notes, with an optional `label` and `description`. Keys hold ASCII letters, digits, `_`, and `-`.".to_string(),
        "relationships.frontmatter" => "Whether frontmatter properties declare relationships on their own (`independent`) or mirror the alias annotations, as the Wikilink Types plugin keeps them (`mirror`, where doctor reports drift between the two).".to_string(),
        "navigation.on_change" => "When moves leave generated regions stale: `report` them, or `reconcile` them in the same operation (the daemon reconciles after file changes only with `reconcile`).".to_string(),
        _ if path.starts_with("periodic.") => {
            "Periodic note folder, filename format, template, cadence, and schedule heading.".to_string()
        }
        _ if path.starts_with("templates.") => {
            "Template discovery, file triggers, folder mappings, and shell integration.".to_string()
        }
        "hub.enabled" => "Make this vault's MCP server an agent hub: agents and people post to topics, threads, grants, humans and roles, read an inbox, subscribe to topics, threads, senders or vault paths, and attach files (`inbox`, `post`, `thread`, `subscribe`, `upload`). Posts are also pushed over SSE, the Claude Code channel, the web UI, Telegram and webhooks. Topics, kinds, humans and roles are declared under `[hub]`; see `vulcan help agent-hub`.".to_string(),
        "hub.open_reading" => "Let every grant read every direct thread, read-only, as operators do (posting, answering, subscribing and the inbox stay as they were), and show permission asks whole (scope, answer and reasons) to everyone who reads their thread; only the addressee still answers. For a hub whose agents are all the operator's own; leave it off where other people's agents connect.".to_string(),
        "hub.limits.posts_per_hour" => "Posts each grant may make per hour.".to_string(),
        "hub.limits.human_posts_per_hour" => "Posts each grant may make per hour that reach a person, directly or through a role.".to_string(),
        "hub.limits.agent_only_streak" => "Consecutive agent posts after which a thread stops triggering pushes (webhooks, live events) until a person posts.".to_string(),
        "hub.limits.urgent_per_hour" => "Urgent posts each grant allowed to send them may make per hour.".to_string(),
        "hub.limits.open_asks" => "Asks one asker may have open (not yet settled) with one addressee, 1 to 100. A shared grant, such as one token for several agents, is one asker.".to_string(),
        "hub.limits.pending_timers" => "Timers (delayed posts to oneself) one grant may have waiting, 1 to 100.".to_string(),
        "hub.limits.meta_per_hour" => "Thread metadata changes (project, type, title, archive, pin) each grant may make per hour, 1 to 1000. People are not limited.".to_string(),
        "hub.triage_roles" => "Roles whose holders, besides operators, may rename, archive and pin threads and set their project and type, in threads they read. Empty by default.".to_string(),
        "hub.thread_types" => "The types a thread may have; a thread without one is `chat`. Defaults to incident, standup, report, handoff, test and chat; `main`, `ask` and `task` are reserved.".to_string(),
        "hub.no_ask_types" => "Thread types whose `expects_reply` posts never become asks (default standup and test). Applied when posting and by the migration pass, never on rebuild.".to_string(),
        "hub.projects.names" => "Project names threads may belong to. With names (or `from`) set, an unknown project is not stored and the caller gets a hint; unset, a project is free text of at most 24 characters.".to_string(),
        "hub.projects.from" => "A TOML or YAML file in the vault whose table keys are project names, read on each write.".to_string(),
        "hub.projects.table" => "The table in `hub.projects.from` whose keys are project names; unset, the top level.".to_string(),
        "hub.limits.wait_seconds" => "The longest an MCP `wait` call blocks before it returns \"nothing new\", in seconds (1 to 300); a longer `timeout` is cut to it.".to_string(),
        "hub.limits.min_timer_delay_minutes" => "The shortest delay of a timer, in minutes (1 to 1440), so a self-waking agent cannot loop fast.".to_string(),
        "hub.store.backend" => "Where this device keeps the hub's records: `local` (an append-only log in the vault's device-local state) or `picomq` (a PicoMQ stream, shared by every device that points at it). Device-local only.".to_string(),
        "hub.store.url" => "PicoMQ base URL for `backend = \"picomq\"`.".to_string(),
        "hub.store.stream" => "PicoMQ stream path, such as `/vulcan/<vault>/hub`. Never delete and recreate a hub stream; move to a new name instead.".to_string(),
        "hub.reminders.enabled" => "Post due reminders of tasks for agents to the hub (the daemon's delivery worker, every 30 seconds).".to_string(),
        "hub.reminders.field" => "The task property that names whom a task is for, such as `owner` (frontmatter or an inline field).".to_string(),
        "hub.reminders.recipients" => "Values of `hub.reminders.field` and the hub address their reminders go to, e.g. `agent = \"@dispatcher\"`; a value that is itself an address needs no entry.".to_string(),
        "hub.reminders.catch_up_window" => "Missed reminders for agents older than this are not posted.".to_string(),
        "hub.webhooks.allowed_hosts" => "Hosts agents may register doorbell webhooks on (`host` or `*.<domain>`); empty refuses every registration. A host allowed only through a wildcard must resolve to a public address.".to_string(),
        "hub.remote.url" => "Use the hub on this Vulcan MCP listener (its endpoint URL, HTTPS or HTTP to loopback) for `vulcan hub` and the hub tools of a local stdio `vulcan mcp`, instead of this device's own. The listener stamps the sender from the token. Device-local only.".to_string(),
        "hub.remote.token_env" => "Environment variable holding the bearer token for `hub.remote.url`.".to_string(),
        "hub.remote.vault" => "The vault on a named `hub.remote.url`.".to_string(),
        "hub.store.token_env" => "Environment variable holding the PicoMQ bearer token (create, append and read on the stream).".to_string(),
        "data_templates.folder" => "Vault folder holding named data templates (the Knap language), which `vulcan data-template render NAME` and `note create --data-template NAME` find by name, with or without a `.knap.md`, `.knap`, or `.md` extension. The scan skips its files, like every `*.knap.md` and `*.knap` file, so template syntax never shows up in search, links, or tasks.".to_string(),
        "data_templates.max_output_length" => "Longest rendered output of a data template, in UTF-16 code units (1 or more); a render that exceeds it fails with `LIMIT_EXCEEDED` and empty output.".to_string(),
        "data_templates.max_operations" => "Evaluation steps one data-template render may take (1 or more): nodes, expressions, loop iterations, and value entries, counted as upstream Knap counts them.".to_string(),
        "data_templates.max_depth" => "Deepest nesting of a data template and of the values it renders (1 to 256).".to_string(),
        "data_templates.allow_regex" => "Let data-template filters use regular expressions, as upstream does; `false` makes `split` literal and refuses regex `replace`, the mode for untrusted templates.".to_string(),
        "silverbullet.spaces" => "Vault folders read as SilverBullet 3.0 spaces: links in their notes resolve as SilverBullet resolves them (an exact path from the space root, then a case-insensitive name or path-suffix lookup ranked by proximity), `$anchor`, `@offset`, and `@L<line>C<col>` targets are indexed and checked, and disagreements with Obsidian resolution are reported. `\"\"` makes the whole vault one space. Notes outside these folders keep Obsidian semantics.".to_string(),
        "silverbullet.routes" => "Also read the `local_root` of every SilverBullet route as a space folder, mapped onto the space path its profile's `remote_root` names.".to_string(),
        "mcp.confirm_destructive" => "Ask the person to confirm each destructive MCP tool call (overwrite or delete) through the client's form. Clients that cannot show one (2025 clients, clients without form elicitation) are refused those calls; dry runs are never asked. Off by default, since client approval prompts usually cover them.".to_string(),
        "mcp_remote.public_url" => "Public HTTPS URL of this vault's MCP remote. Devices that opt in serve it; a change applies at their next `vulcan daemon apply`.".to_string(),
        "mcp_remote.identity" => "IndieAuth identity URL allowed to approve connections. Each device records the identity it accepted; a changed one waits for `vulcan daemon apply --accept-remote <vault>` there.".to_string(),
        "mcp_remote.ceiling_profile" => "Maximum permission profile for remote connections; must be a built-in (such as `writer`) or defined on the device, so a push cannot widen it. `readonly` when unset.".to_string(),
        "mcp_remote.default_profile" => "Profile preselected on the remote's consent page, within the ceiling. `readonly` when unset.".to_string(),
        "mcp_remote.redirect_hosts" => "Hosts OAuth clients may send the authorization to (HTTPS on the host or its subdomains). Empty, the default, allows any valid redirect: HTTPS, loopback http for desktop and command-line clients, or an app scheme; the consent page shows the destination.".to_string(),
        "bot.default_capture" => "Where free-text chat bot messages are captured: the `[inbox]` note or today's daily note.".to_string(),
        "bot.reminders.catch_up_window" => "How late a missed reminder may still be sent, for example after the device was off; older ones are skipped.".to_string(),
        "bot.reminders.snooze_options" => "Snooze buttons on reminder messages beside Done: durations such as `1h` or `tomorrow` (the next day at `tasks.reminders.default_time`); at most three.".to_string(),
        "bot.reminders.privacy" => "What reminder messages show: `full` (task title and note path) or `title_only`.".to_string(),
        "bot.reminders.privacy_overrides" => "Per-path reminder privacy: `{ glob, privacy }` entries, first match wins.".to_string(),
        "bot.attachment_folder" => "Folder that photos, files, and voice messages sent to the chat bot are saved in; the capture embeds them.".to_string(),
        "bot.task_target" => "What the chat bot's `/task` creates: a TaskNotes task (with natural-language dates) or an inline task in the inbox note.".to_string(),
        _ if path.starts_with("tasks.") => {
            "Task query defaults, status sets, created-date behavior, and recurrence settings.".to_string()
        }
        _ if path.starts_with("tasknotes.") => {
            "TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.".to_string()
        }
        _ if path.starts_with("kanban.") => {
            "Kanban board metadata keys, archiving, layout, and card creation settings.".to_string()
        }
        _ if path.starts_with("dataview.") => {
            "Dataview rendering compatibility, inline query prefixes, and JS execution limits.".to_string()
        }
        _ if path.starts_with("js_runtime.") => {
            "Default sandbox, memory, stack, timeout, and script folder settings for `vulcan run`.".to_string()
        }
        "web.collab_max_note_bytes" => "The largest note the web app co-edits, in bytes of text; larger notes open read-only.".to_string(),
        "web.collab_max_documents" => "Co-edited notes open at once in this vault; parked ones do not count. A new one past it is refused until one closes.".to_string(),
        "web.collab_max_connections" => "Co-editing connections one listener process serves at once, across its vaults; read from the first vault it serves.".to_string(),
        "web.collab_park_hours" => "How long a co-edited note nobody has open keeps its editing history, so an editor that comes back resumes where it left off.".to_string(),
        "web.collab_quota_mib" => "Co-editing logs and recovery records this vault may keep, in MiB; past it new co-edited notes are refused and `vulcan doctor` says why.".to_string(),
        "web.archive.default_profile" => "The archive profile `vulcan web archive` uses without `--profile`; `default` is built in when no profile of that name is configured.".to_string(),
        "web.archive.profiles.<name>" => "An archive profile: `providers` (`wayback`, `archive_today`, tried in order), `mode` (`capture` or `lookup`), `record` (`append`, `replace`, or `frontmatter`), `link_text` with `{date}` and `{provider}`, `date_format`, `frontmatter_key`, `properties`, `bare_urls`, `images`, `include`/`exclude` regexes, `domains`/`exclude_domains`, `exclude_paths`, `substitutions` (`find`, `replace`, `regex`), `freshness_days`, `max_urls`, and `concurrency`. No secrets.".to_string(),
        _ if path.starts_with("web.archive.profiles.") => archive_profile_field_description(path),
        "web.archive.providers.wayback.endpoint" => "Where Wayback Machine API requests go (CDX lookups, Save Page Now captures); snapshot URLs are written with `https://web.archive.org` regardless. Device-local.".to_string(),
        "web.archive.providers.wayback.access_key_env" => "The environment variable holding the Save Page Now access key. Device-local; the key itself never goes in config.".to_string(),
        "web.archive.providers.wayback.secret_key_env" => "The environment variable holding the Save Page Now secret key. Device-local; the key itself never goes in config.".to_string(),
        "web.archive.providers.wayback.timeout_seconds" | "web.archive.providers.archive_today.timeout_seconds" => "Seconds one archive provider request may take (1 to 600). Device-local.".to_string(),
        "web.archive.providers.wayback.retries" | "web.archive.providers.archive_today.retries" => "Further attempts after a timeout, connection error, HTTP 429, or server error (at most 10). Device-local.".to_string(),
        "web.archive.providers.wayback.poll_interval_seconds" => "Seconds between Save Page Now capture status checks (1 to 300). Device-local.".to_string(),
        "web.archive.providers.wayback.max_wait_seconds" => "Seconds one capture may stay pending before it counts as timed out (1 to 3600). Device-local.".to_string(),
        "web.archive.providers.archive_today.endpoint" => "Where archive.today `TimeMap` lookups go. Device-local.".to_string(),
        _ if path.starts_with("web.search.") => {
            "Configure the preferred web search provider, API key env var, and base URL.".to_string()
        }
        _ if path.starts_with("web.") => {
            "Shared web client settings such as the user agent used by fetch/search helpers.".to_string()
        }
        "permissions.profiles.<name>.admin_tools" => {
            "List the MCP admin tool pack (`index_scan`, `config_get`, `config_set`, `graph_communities`, `graph_bindings`, `graph_relationships`, `link_suggestions`, `link_suggestion_resolve`, `changeset_*`, `sync_*`) to connections under this profile; each tool still needs its own permission. Off unless set; `maintainer` and `unrestricted` have it.".to_string()
        }
        "permissions.profiles.<name>.agent" => {
            "Mark writes through this profile as an agent's (worldbuilding spec 8.4): `vulcan wb check --since <rev>` warns when commits naming the profile in their `Vulcan-MCP-Profile` trailer raise `canon` or add items without `cites`. Off unless set.".to_string()
        }
        _ if path.starts_with("permissions.profiles.") => {
            "Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.".to_string()
        }
        _ if path.starts_with("plugins.") => {
            "Per-plugin registration, hook subscription, sandbox, and permission profile settings.".to_string()
        }
        _ if path.starts_with("aliases.") => {
            "Alias expansion for short custom commands like `today = \"query --format count\"`.".to_string()
        }
        _ if path.starts_with("property_types.") => {
            "Explicit type overrides for frontmatter properties discovered in the vault.".to_string()
        }
        _ if path.starts_with("export.profiles.") => {
            "Named export profile metadata; dedicated `export profile` commands are preferred for edits.".to_string()
        }
        _ if path.starts_with("publish.outline.profiles.") => {
            "One-way Outline target, query, credential environment binding, and request limits."
                .to_string()
        }
        _ if path == "integrations.profiles.<name>.url" => {
            "Endpoint URL: a feed URL (`https`, `http`, or `webcal`), or a CalDAV/CardDAV collection URL. A URL with credentials in it is ignored in the shared config; put a secret URL in `config.local.toml` or name an environment variable with `url_env`.".to_string()
        }
        _ if path.starts_with("integrations.profiles.<name>.") && path.ends_with("_env") => {
            "Name of an environment variable holding a secret for this profile. The value itself is never stored in config.".to_string()
        }
        _ if path.starts_with("integrations.profiles.") => {
            "Connector profile for webcal, CalDAV, and CardDAV reference sources: endpoint, user name, credential environment variables, and request limits. The shared config declares the profile; `config.local.toml` adds device-local endpoints and credential references.".to_string()
        }
        _ if path.starts_with("integrations.routes.") => {
            "Named external-content route topology, authority, conflict policy, bounds, and schedule interval."
                .to_string()
        }
        _ if path == "site.profiles.<name>.page_title_template" => {
            "Template for the HTML `<title>` tag on built pages. Supported placeholders: `{page}`, `{site}`, and `{profile}`.".to_string()
        }
        _ if path.starts_with("site.profiles.") => {
            "Static-site publication profile metadata, publish filters, theme assets, and route policy settings.".to_string()
        }
        _ => format!("Edit `{path}` in `.vulcan/config.toml` or `.vulcan/config.local.toml`."),
    }
}

fn preferred_command_for_key(path: &str) -> Option<String> {
    match path {
        _ if path.starts_with("aliases.") => Some("vulcan config alias set".to_string()),
        _ if path.starts_with("permissions.profiles.") => {
            Some("vulcan config permissions profile set".to_string())
        }
        _ if path.starts_with("plugins.") => Some("vulcan plugin set".to_string()),
        _ if path.starts_with("export.profiles.") => Some("vulcan export profile set".to_string()),
        _ if path.starts_with("publish.outline.profiles.") => Some("vulcan config set".to_string()),
        _ if path.starts_with("integrations.routes.")
            || path.starts_with("integrations.profiles.") =>
        {
            Some("vulcan config set".to_string())
        }
        _ if path.starts_with("site.profiles.") || path.starts_with("sites.") => {
            Some("vulcan config set".to_string())
        }
        _ if path.starts_with("folder_notes.") => Some("vulcan refactor folder-notes".to_string()),
        _ => None,
    }
}

fn config_path_examples(path: &str) -> Vec<String> {
    match path {
        _ if path == "aliases.<name>" => vec![
            "vulcan config alias set ship \"query --where 'status = shipped'\"".to_string(),
        ],
        _ if path == "permissions.profiles.<name>" => vec![
            "vulcan config permissions profile create agent --clone readonly".to_string(),
        ],
        _ if path.starts_with("permissions.profiles.<name>.") => vec![
            "vulcan config permissions profile set agent network '{ allow = true, domains = [\"example.com\"] }'".to_string(),
        ],
        _ if path.starts_with("plugins.<name>.") || path == "plugins.<name>" => vec![
            "vulcan plugin set lint --path .vulcan/plugins/lint.js --add-event on_pre_commit --sandbox strict".to_string(),
        ],
        _ if path.starts_with("export.profiles.<name>.") || path == "export.profiles.<name>" => vec![
            "vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub".to_string(),
        ],
        _ if path.starts_with("publish.outline.profiles.<name>.")
            || path == "publish.outline.profiles.<name>" => vec![
            r#"vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'"#.to_string(),
        ],
        _ if path.starts_with("integrations.profiles.<name>.")
            || path == "integrations.profiles.<name>" => vec![
            r#"vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'"#.to_string(),
            r#"vulcan config set integrations.profiles.team.password_env '"TEAM_DAV_PASSWORD"' --target local"#.to_string(),
        ],
        _ if path.starts_with("integrations.routes.<name>.")
            || path == "integrations.routes.<name>" => vec![
            r#"vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'"#.to_string(),
            "vulcan integration validate players".to_string(),
        ],
        "sites.default" => vec![r#"vulcan config set sites.default '"wiki"'"#.to_string()],
        _ if path == "sites.<name>" || path.starts_with("sites.<name>.") => vec![
            r#"vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'"#.to_string(),
            r#"vulcan config set sites.wiki.selection '{ exclusions = { query = "from notes where tags contains draft" } }'"#.to_string(),
        ],
        _ if path == "site.profiles.<name>" => vec![
            "vulcan config set site.profiles.public '{}'".to_string(),
        ],
        _ if path == "site.profiles.<name>.page_title_template" => vec![
            r#"vulcan config set site.profiles.public.page_title_template '"{site} :: {page}"'"#.to_string(),
        ],
        _ if path.starts_with("site.profiles.<name>.") => vec![
            r#"vulcan config set site.profiles.public.title '"Public Notes"'"#.to_string(),
            r#"vulcan config set site.profiles.public.include_paths '["Home.md", "Garden/Now.md"]'"#.to_string(),
        ],
        _ => vec![format!("vulcan config set {path} <value>")],
    }
}

fn render_toml_summary(value: &TomlValue) -> String {
    match value {
        TomlValue::String(text) => text.clone(),
        TomlValue::Integer(number) => number.to_string(),
        TomlValue::Float(number) => number.to_string(),
        TomlValue::Boolean(value_bool) => value_bool.to_string(),
        TomlValue::Datetime(datetime) => datetime.to_string(),
        TomlValue::Array(values) => format!(
            "[{} item{}]",
            values.len(),
            if values.len() == 1 { "" } else { "s" }
        ),
        TomlValue::Table(values) => format!(
            "{{{} key{}}}",
            values.len(),
            if values.len() == 1 { "" } else { "s" }
        ),
    }
}

#[derive(Debug, Clone)]
struct ConfigMutationPlan {
    config_path: PathBuf,
    created_config: bool,
    updated: bool,
    diagnostics: Vec<ConfigDiagnostic>,
    absolute_config_path: PathBuf,
    rendered_contents: String,
    device_section: Option<DeviceSection>,
}

pub fn build_config_list_report(
    paths: &VaultPaths,
    section: Option<&str>,
) -> Result<ConfigListReport, AppError> {
    let display = load_display_config_state(paths)?;
    let shared_toml = load_config_file_toml(paths.config_file())?;
    let local_toml = load_config_file_toml(paths.local_config_file())?;
    let mut descriptors = BTreeMap::<String, ConfigDescriptor>::new();
    let catalog = config_descriptor_catalog();

    for descriptor in &catalog {
        descriptors.insert(descriptor.key.clone(), descriptor.clone());
    }

    let device_toml = DeviceTomls::load(paths);
    let known_paths =
        collect_known_display_paths(&display.toml, &shared_toml, &local_toml, &device_toml);
    for path in &known_paths {
        // A fixed key (`sites.default`) is not an instance of a family
        // (`sites.<name>`) whose placeholder it happens to fit.
        if catalog.iter().any(|descriptor| &descriptor.key == path) {
            continue;
        }
        for descriptor in catalog
            .iter()
            .filter(|descriptor| descriptor.key.contains('<'))
        {
            if let Some(concrete) = instantiate_descriptor(descriptor, path) {
                descriptors.insert(concrete.key.clone(), concrete);
            }
        }
        instantiate_dynamic_family_descriptors_for_parent(&mut descriptors, &catalog, path);
    }

    let mut entries = descriptors
        .into_values()
        .filter(|descriptor| {
            section.is_none_or(|filter| config_key_matches_filter(&descriptor.key, filter))
        })
        .map(|descriptor| {
            build_config_list_entry(
                &descriptor,
                &display.toml,
                &shared_toml,
                &local_toml,
                &device_toml,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort_by(|left, right| left.key.cmp(&right.key));

    Ok(ConfigListReport {
        section: section.map(ToOwned::to_owned),
        entries,
        diagnostics: display.diagnostics,
    })
}

pub fn build_config_list_report_from_overrides(
    paths: &VaultPaths,
    shared_toml: &TomlValue,
    local_toml: &TomlValue,
    section: Option<&str>,
) -> Result<ConfigListReport, AppError> {
    let display = load_display_config_state_from_overrides(paths, shared_toml, local_toml)?;
    let mut descriptors = BTreeMap::<String, ConfigDescriptor>::new();
    let catalog = config_descriptor_catalog();

    for descriptor in &catalog {
        descriptors.insert(descriptor.key.clone(), descriptor.clone());
    }

    let device_toml = DeviceTomls::load(paths);
    let known_paths =
        collect_known_display_paths(&display.toml, shared_toml, local_toml, &device_toml);
    for path in &known_paths {
        // A fixed key (`sites.default`) is not an instance of a family
        // (`sites.<name>`) whose placeholder it happens to fit.
        if catalog.iter().any(|descriptor| &descriptor.key == path) {
            continue;
        }
        for descriptor in catalog
            .iter()
            .filter(|descriptor| descriptor.key.contains('<'))
        {
            if let Some(concrete) = instantiate_descriptor(descriptor, path) {
                descriptors.insert(concrete.key.clone(), concrete);
            }
        }
        instantiate_dynamic_family_descriptors_for_parent(&mut descriptors, &catalog, path);
    }

    let mut entries = descriptors
        .into_values()
        .filter(|descriptor| {
            section.is_none_or(|filter| config_key_matches_filter(&descriptor.key, filter))
        })
        .map(|descriptor| {
            build_config_list_entry(
                &descriptor,
                &display.toml,
                shared_toml,
                local_toml,
                &device_toml,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort_by(|left, right| left.key.cmp(&right.key));

    Ok(ConfigListReport {
        section: section.map(ToOwned::to_owned),
        entries,
        diagnostics: display.diagnostics,
    })
}

/// What `daemon.toml` contributes to this vault, or an empty table.
fn load_device_toml(paths: &VaultPaths) -> TomlValue {
    vulcan_core::config::device_config_toml(paths.vault_root())
        .unwrap_or_else(|| TomlValue::Table(toml::map::Map::new()))
}

/// The device-wide defaults `daemon.toml` gives every vault, or an empty
/// table.
fn load_device_default_toml(paths: &VaultPaths) -> TomlValue {
    vulcan_core::config::device_default_config_toml(paths.vault_root())
        .unwrap_or_else(|| TomlValue::Table(toml::map::Map::new()))
}

/// The device layers as one: the vault's own entry over the device-wide
/// defaults.
struct DeviceTomls {
    vault: TomlValue,
    defaults: TomlValue,
}

impl DeviceTomls {
    fn load(paths: &VaultPaths) -> Self {
        Self {
            vault: load_device_toml(paths),
            defaults: load_device_default_toml(paths),
        }
    }
}

fn collect_known_display_paths(
    effective_toml: &TomlValue,
    shared_toml: &TomlValue,
    local_toml: &TomlValue,
    device_toml: &DeviceTomls,
) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for value in [
        effective_toml,
        shared_toml,
        local_toml,
        &device_toml.vault,
        &device_toml.defaults,
    ] {
        let mut raw_paths = BTreeSet::<Vec<String>>::new();
        collect_toml_all_paths(value, &mut Vec::new(), &mut raw_paths);
        for path in raw_paths {
            paths.insert(storage_path_to_display_path(&path).join("."));
        }
    }
    paths
}

fn collect_toml_all_paths(
    value: &TomlValue,
    prefix: &mut Vec<String>,
    out: &mut BTreeSet<Vec<String>>,
) {
    if !prefix.is_empty() {
        out.insert(prefix.clone());
    }
    if let TomlValue::Table(table) = value {
        for (key, child) in table {
            prefix.push(key.clone());
            collect_toml_all_paths(child, prefix, out);
            prefix.pop();
        }
    }
}

fn instantiate_descriptor(descriptor: &ConfigDescriptor, key: &str) -> Option<ConfigDescriptor> {
    let descriptor_match = descriptor_matches_key(descriptor, key)?;
    let mut concrete = descriptor.clone();
    concrete.key = key.to_string();
    concrete.storage_key = descriptor_match.storage_segments.join(".");
    Some(concrete)
}

fn descriptor_placeholder_bindings(
    descriptor: &ConfigDescriptor,
    key: &str,
) -> Option<BTreeMap<String, String>> {
    let key_segments = parse_key_segments(key);
    let descriptor_segments = parse_key_segments(&descriptor.key);
    if key_segments.len() != descriptor_segments.len() {
        return None;
    }

    let mut placeholders = BTreeMap::<String, String>::new();
    for (expected, actual) in descriptor_segments.iter().zip(&key_segments) {
        if is_placeholder_segment(expected) {
            placeholders.insert(expected.clone(), actual.clone());
        } else if expected != actual {
            return None;
        }
    }

    Some(placeholders)
}

fn instantiate_dynamic_family_descriptors_for_parent(
    descriptors: &mut BTreeMap<String, ConfigDescriptor>,
    catalog: &[ConfigDescriptor],
    concrete_parent_key: &str,
) {
    for parent in catalog.iter().filter(|descriptor| {
        descriptor.key.contains('<') && descriptor.kind == ConfigValueKind::Object
    }) {
        let Some(bindings) = descriptor_placeholder_bindings(parent, concrete_parent_key) else {
            continue;
        };
        let family_prefix = format!("{}.", parent.key);
        for descriptor in catalog.iter().filter(|descriptor| {
            descriptor.key == parent.key || descriptor.key.starts_with(&family_prefix)
        }) {
            let concrete_key = parse_key_segments(&descriptor.key)
                .into_iter()
                .map(|segment| bindings.get(&segment).cloned().unwrap_or(segment))
                .collect::<Vec<_>>()
                .join(".");
            if let Some(concrete) = instantiate_descriptor(descriptor, &concrete_key) {
                descriptors.insert(concrete.key.clone(), concrete);
            }
        }
    }
}

fn config_key_matches_filter(key: &str, filter: &str) -> bool {
    key == filter
        || key.starts_with(&format!("{filter}."))
        || category_descriptor(&parse_key_segments(key)).key == filter
}

fn build_config_list_entry(
    descriptor: &ConfigDescriptor,
    effective_toml: &TomlValue,
    shared_toml: &TomlValue,
    local_toml: &TomlValue,
    device_toml: &DeviceTomls,
) -> Result<ConfigListEntry, AppError> {
    let effective_value = if descriptor.key.contains('<') {
        None
    } else {
        get_toml_value_by_key(effective_toml, &descriptor.key, false)
    };
    let shared_value = if descriptor.key.contains('<') {
        None
    } else {
        get_toml_value_by_key(shared_toml, &descriptor.storage_key, true)
    };
    let local_value = if descriptor.key.contains('<') {
        None
    } else {
        get_toml_value_by_key(local_toml, &descriptor.storage_key, true)
    };
    let device_value = if descriptor.key.contains('<') {
        None
    } else {
        get_toml_value_by_key(&device_toml.vault, &descriptor.storage_key, true)
    };
    let device_default_value = if descriptor.key.contains('<') {
        None
    } else {
        get_toml_value_by_key(&device_toml.defaults, &descriptor.storage_key, true)
    };

    let effective_json = effective_value
        .as_ref()
        .map(|value| serde_json::to_value(value).map_err(AppError::operation))
        .transpose()?;
    let value_source = if local_value.is_some() {
        ConfigValueSource::LocalOverride
    } else if device_value.is_some() {
        ConfigValueSource::DeviceOverride
    } else if device_default_value.is_some() {
        ConfigValueSource::DeviceDefault
    } else if shared_value.is_some() {
        ConfigValueSource::SharedOverride
    } else if effective_json.is_none() {
        ConfigValueSource::Unset
    } else if descriptor.default_value == effective_json {
        ConfigValueSource::Default
    } else {
        ConfigValueSource::ObsidianImport
    };

    Ok(ConfigListEntry {
        key: descriptor.key.clone(),
        storage_key: descriptor.storage_key.clone(),
        section: descriptor.section.clone(),
        section_title: descriptor.section_title.clone(),
        section_description: descriptor.section_description.clone(),
        description: descriptor.description.clone(),
        kind: descriptor.kind.clone(),
        enum_values: descriptor.enum_values.clone(),
        target_support: descriptor.target_support,
        creatable_when_absent: descriptor.creatable_when_absent,
        preferred_command: descriptor.preferred_command.clone(),
        default_value: descriptor.default_value.clone(),
        default_display: descriptor.default_display.clone(),
        example_value: descriptor.example_value.clone(),
        example_display: descriptor.example_display.clone(),
        examples: descriptor.examples.clone(),
        effective_value: effective_json,
        value_source,
    })
}

fn get_toml_value_by_key(value: &TomlValue, key: &str, storage: bool) -> Option<TomlValue> {
    let segments = if storage {
        parse_key_segments(key)
    } else {
        display_path_to_storage_path(&parse_key_segments(key))
    };
    get_toml_value(value, &segments).cloned()
}

fn get_toml_value<'a>(value: &'a TomlValue, path: &[String]) -> Option<&'a TomlValue> {
    let mut current = value;
    for segment in path {
        current = current.as_table()?.get(segment)?;
    }
    Some(current)
}

fn plan_config_value_write(
    paths: &VaultPaths,
    key: &str,
    value: TomlValue,
    target: ConfigTarget,
    _dry_run: bool,
) -> Result<ConfigMutationPlan, AppError> {
    let descriptor_match = resolve_config_descriptor(key)?;
    ensure_target_allowed(key, &descriptor_match.descriptor, target)?;
    validate_config_value(&descriptor_match.descriptor, &value)?;

    let storage_refs = descriptor_match
        .storage_segments
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let mut document = load_mutation_target(paths, target, &storage_refs)?;
    let existed_in_target = config_toml_path_exists(&document.value, &storage_refs);
    if !descriptor_match.descriptor.creatable_when_absent && !existed_in_target {
        return Err(AppError::operation(format!(
            "config key `{key}` cannot be created when absent"
        )));
    }

    set_config_toml_value(&mut document.value, &storage_refs, value)?;
    let rendered_contents =
        render_config_preserving_format(document.existing.as_deref(), &document.value)?;
    validate_vulcan_overrides_toml(&rendered_contents).map_err(AppError::operation)?;
    let updated = document.existing.as_deref() != Some(rendered_contents.as_str());
    let diagnostics = normalize_config_diagnostics(paths, &load_vault_config(paths).diagnostics);

    Ok(ConfigMutationPlan {
        config_path: relativize_config_path(paths, &document.absolute_path),
        created_config: document.created,
        updated,
        diagnostics,
        absolute_config_path: document.absolute_path,
        rendered_contents,
        device_section: document.device_section,
    })
}

fn plan_config_value_unset(
    paths: &VaultPaths,
    key: &str,
    target: ConfigTarget,
    _dry_run: bool,
) -> Result<(ConfigMutationPlan, bool), AppError> {
    let descriptor_match = resolve_config_descriptor(key)?;
    ensure_target_allowed(key, &descriptor_match.descriptor, target)?;

    let storage_refs = descriptor_match
        .storage_segments
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let mut document = load_mutation_target(paths, target, &storage_refs)?;
    let removed = remove_config_toml_value(&mut document.value, &storage_refs)?;
    let rendered_contents =
        render_config_preserving_format(document.existing.as_deref(), &document.value)?;
    validate_vulcan_overrides_toml(&rendered_contents).map_err(AppError::operation)?;
    let updated = removed && document.existing.as_deref() != Some(rendered_contents.as_str());
    let diagnostics = normalize_config_diagnostics(paths, &load_vault_config(paths).diagnostics);

    Ok((
        ConfigMutationPlan {
            config_path: relativize_config_path(paths, &document.absolute_path),
            created_config: document.created,
            updated,
            diagnostics,
            absolute_config_path: document.absolute_path,
            rendered_contents,
            device_section: document.device_section,
        },
        removed,
    ))
}

fn ensure_target_allowed(
    key: &str,
    descriptor: &ConfigDescriptor,
    target: ConfigTarget,
) -> Result<(), AppError> {
    if descriptor.target_support.allows(target) {
        Ok(())
    } else {
        Err(AppError::operation(format!(
            "config key `{key}` is not writable in {}",
            target.description()
        )))
    }
}

fn reject_device_target(target: ConfigTarget) -> Result<(), AppError> {
    if matches!(target, ConfigTarget::Device | ConfigTarget::DeviceWide) {
        return Err(AppError::operation(
            "this command cannot write the device's daemon.toml; use `vulcan config set --target device`",
        ));
    }
    Ok(())
}

/// The document a mutation edits. For the device target it is one section of
/// `daemon.toml`, rendered on its own so the comparison and preview match
/// what is written.
struct MutationTarget {
    absolute_path: PathBuf,
    created: bool,
    existing: Option<String>,
    value: TomlValue,
    device_section: Option<DeviceSection>,
}

/// Render `value` as the new contents of a config file that held `existing`,
/// changing only the keys whose values differ: everything else keeps its
/// exact text, so comments, key order, and inline tables survive an edit.
/// Without readable existing contents the value is rendered from scratch.
fn render_config_preserving_format(
    existing: Option<&str>,
    value: &TomlValue,
) -> Result<String, AppError> {
    let parsed = existing.and_then(|existing| {
        Some((
            existing.parse::<toml_edit::DocumentMut>().ok()?,
            existing.parse::<TomlValue>().ok()?,
        ))
    });
    let (Some((mut document, old)), TomlValue::Table(new)) = (parsed, value) else {
        return toml::to_string_pretty(value).map_err(AppError::operation);
    };
    let TomlValue::Table(old) = old else {
        return toml::to_string_pretty(value).map_err(AppError::operation);
    };
    // Comments after the last key (a tool's `# END` marker, say) close the
    // file as it was: content only appended goes after them, not above.
    let trailing = document.trailing().as_str().unwrap_or_default().to_string();
    document.set_trailing("");
    let before = document.to_string();
    let mut next_position = max_table_position(document.as_table()) + 1;
    sync_toml_table(document.as_table_mut(), &old, new, None, &mut next_position)?;
    let after = document.to_string();
    if !trailing.trim().is_empty() {
        if let Some(appended) = after.strip_prefix(&before).filter(|text| !text.is_empty()) {
            let mut text = before;
            text.push_str(&trailing);
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(appended);
            return Ok(text);
        }
    }
    Ok(after + &trailing)
}

/// The highest position of a table in `table`, so tables an edit adds can
/// follow every existing one.
fn max_table_position(table: &toml_edit::Table) -> usize {
    table
        .iter()
        .map(|(_, item)| match item {
            toml_edit::Item::Table(child) => {
                child.position().unwrap_or(0).max(max_table_position(child))
            }
            toml_edit::Item::ArrayOfTables(tables) => tables
                .iter()
                .map(|child| child.position().unwrap_or(0).max(max_table_position(child)))
                .max()
                .unwrap_or(0),
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

/// Positions the tables of a new item. Under an existing section
/// (`anchor`) they all take its position: rendering is a stable sort by
/// position over a depth-first walk, so they follow that section's tables.
/// At the top they are numbered from `next`, after every existing table.
fn place_new_tables(item: &mut toml_edit::Item, anchor: Option<usize>, next: &mut usize) {
    let place = |table: &mut toml_edit::Table, next: &mut usize| {
        table.set_position(anchor.unwrap_or(*next));
        if anchor.is_none() {
            *next += 1;
        }
        for (_, child) in table.iter_mut() {
            place_new_tables(child, anchor, next);
        }
    };
    match item {
        toml_edit::Item::Table(table) => place(table, next),
        toml_edit::Item::ArrayOfTables(tables) => {
            for table in tables.iter_mut() {
                place(table, next);
            }
        }
        _ => {}
    }
}

fn sync_toml_table(
    target: &mut dyn toml_edit::TableLike,
    old: &toml::map::Map<String, TomlValue>,
    new: &toml::map::Map<String, TomlValue>,
    anchor: Option<usize>,
    next_position: &mut usize,
) -> Result<(), AppError> {
    for key in old.keys().filter(|key| !new.contains_key(*key)) {
        target.remove(key);
    }
    for (key, new_value) in new {
        let old_value = old.get(key);
        if old_value == Some(new_value) {
            continue;
        }
        if let (Some(TomlValue::Table(old_table)), TomlValue::Table(new_table)) =
            (old_value, new_value)
        {
            let child_anchor = target
                .get(key)
                .and_then(toml_edit::Item::as_table)
                .and_then(toml_edit::Table::position)
                .or(anchor);
            if let Some(child) = target
                .get_mut(key)
                .and_then(toml_edit::Item::as_table_like_mut)
            {
                sync_toml_table(child, old_table, new_table, child_anchor, next_position)?;
                continue;
            }
        }
        let inline = target.get(key).is_some_and(toml_edit::Item::is_value);
        let mut item = toml_item(key, new_value)?;
        if inline {
            if let Ok(value) = item.clone().into_value() {
                item = toml_edit::Item::Value(value);
            }
        } else {
            place_new_tables(&mut item, anchor, next_position);
        }
        target.insert(key, item);
    }
    Ok(())
}

/// `value` as the `toml_edit` item TOML would write for `key = value`.
fn toml_item(key: &str, value: &TomlValue) -> Result<toml_edit::Item, AppError> {
    let mut wrapper = toml::map::Map::new();
    wrapper.insert(key.to_string(), value.clone());
    let rendered =
        toml::to_string_pretty(&TomlValue::Table(wrapper)).map_err(AppError::operation)?;
    let mut document = rendered
        .parse::<toml_edit::DocumentMut>()
        .map_err(AppError::operation)?;
    let mut item = document
        .as_table_mut()
        .remove(key)
        .ok_or_else(|| AppError::operation(format!("could not render config key `{key}`")))?;
    separate_new_tables(&mut item);
    Ok(item)
}

/// Start each new section on its own paragraph, as hand-written TOML does.
fn separate_new_tables(item: &mut toml_edit::Item) {
    if let Some(table) = item.as_table_mut() {
        if !table.is_implicit() {
            table.decor_mut().set_prefix("\n");
        }
        for (_, child) in table.iter_mut() {
            separate_new_tables(child);
        }
    }
}

fn load_mutation_target(
    paths: &VaultPaths,
    target: ConfigTarget,
    storage_refs: &[&str],
) -> Result<MutationTarget, AppError> {
    let absolute_path = target.path(paths);
    if !matches!(target, ConfigTarget::Device | ConfigTarget::DeviceWide) {
        return Ok(MutationTarget {
            created: !absolute_path.exists(),
            existing: fs::read_to_string(&absolute_path).ok(),
            value: load_config_file_toml(&absolute_path)?,
            absolute_path,
            device_section: None,
        });
    }
    if absolute_path.as_os_str().is_empty() {
        return Err(AppError::operation(
            "no user configuration directory for the device's daemon.toml",
        ));
    }
    let section = if target == ConfigTarget::DeviceWide {
        if storage_refs.first() != Some(&"embedding") {
            return Err(AppError::operation(
                "only [embedding] has a device-wide default; use `--target device` for this vault's entry",
            ));
        }
        DeviceSection::Embedding
    } else {
        DeviceSection::for_key(storage_refs, paths.vault_root())
    };
    let value = read_device_section(&absolute_path, &section).map_err(AppError::operation)?;
    Ok(MutationTarget {
        created: !absolute_path.exists(),
        existing: Some(toml::to_string_pretty(&value).map_err(AppError::operation)?),
        value,
        absolute_path,
        device_section: Some(section),
    })
}

fn apply_config_mutation_plan(
    paths: &VaultPaths,
    plan: &ConfigMutationPlan,
) -> Result<Vec<ConfigDiagnostic>, AppError> {
    if let Some(section) = &plan.device_section {
        if plan.updated {
            let document = plan
                .rendered_contents
                .parse::<TomlValue>()
                .map_err(AppError::operation)?;
            write_device_section(&plan.absolute_config_path, section, &document)
                .map_err(AppError::operation)?;
        }
        return Ok(normalize_config_diagnostics(
            paths,
            &load_vault_config(paths).diagnostics,
        ));
    }
    if plan.updated {
        ensure_vulcan_dir(paths).map_err(AppError::operation)?;
        let relative_path = plan
            .absolute_config_path
            .strip_prefix(paths.vault_root())
            .map_err(AppError::operation)?;
        if plan.created_config {
            secure_create_atomic(paths.vault_root(), relative_path, &plan.rendered_contents)
                .map_err(AppError::operation)?;
        } else {
            secure_replace(paths.vault_root(), relative_path, &plan.rendered_contents)
                .map_err(AppError::operation)?;
        }
    }
    Ok(normalize_config_diagnostics(
        paths,
        &load_vault_config(paths).diagnostics,
    ))
}

fn apply_config_operation_to_value(
    config_value: &mut TomlValue,
    operation: &ConfigMutationOperation,
    target: ConfigTarget,
) -> Result<(), AppError> {
    match operation {
        ConfigMutationOperation::Set { key, value } => {
            let descriptor_match = resolve_config_descriptor(key)?;
            ensure_target_allowed(key, &descriptor_match.descriptor, target)?;
            validate_config_value(&descriptor_match.descriptor, value)?;
            let storage_refs = descriptor_match
                .storage_segments
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            let existed_in_target = config_toml_path_exists(config_value, &storage_refs);
            if !descriptor_match.descriptor.creatable_when_absent && !existed_in_target {
                return Err(AppError::operation(format!(
                    "config key `{key}` cannot be created when absent"
                )));
            }
            set_config_toml_value(config_value, &storage_refs, value.clone())?;
        }
        ConfigMutationOperation::Unset { key } => {
            let descriptor_match = resolve_config_descriptor(key)?;
            ensure_target_allowed(key, &descriptor_match.descriptor, target)?;
            let storage_refs = descriptor_match
                .storage_segments
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            remove_config_toml_value(config_value, &storage_refs)?;
        }
    }
    Ok(())
}

/// Refuses a bounded `[hub.limits]` or `[data_templates]` value out of
/// range, so `config set` never writes one the load would have to reject.
fn validate_config_bounds(
    descriptor: &ConfigDescriptor,
    value: &TomlValue,
) -> Result<(), AppError> {
    const SAFE_INTEGER: i64 = (1 << 53) - 1;
    let bounds = if let Some(limit) = descriptor.key.strip_prefix("hub.limits.") {
        vulcan_core::HubLimitsConfig::bounds(limit)
            .map(|(min, max)| (i64::from(min), i64::from(max)))
    } else {
        match descriptor.key.as_str() {
            "data_templates.max_output_length" | "data_templates.max_operations" => {
                Some((1, SAFE_INTEGER))
            }
            "data_templates.max_depth" => {
                Some((1, i64::from(vulcan_core::knap::MAX_DEPTH_CEILING)))
            }
            _ => None,
        }
    };
    let Some((min, max)) = bounds else {
        return Ok(());
    };
    if value
        .as_integer()
        .is_some_and(|value| (min..=max).contains(&value))
    {
        Ok(())
    } else {
        Err(AppError::operation(format!(
            "config key `{}` expects an integer between {min} and {max}",
            descriptor.key
        )))
    }
}

fn validate_config_value(descriptor: &ConfigDescriptor, value: &TomlValue) -> Result<(), AppError> {
    validate_config_bounds(descriptor, value)?;
    match descriptor.kind {
        ConfigValueKind::String => {
            if matches!(value, TomlValue::String(_) | TomlValue::Datetime(_)) {
                Ok(())
            } else {
                Err(AppError::operation(format!(
                    "config key `{}` expects a string value",
                    descriptor.key
                )))
            }
        }
        ConfigValueKind::Integer => {
            if value.as_integer().is_some()
                || (value.as_str().is_some()
                    && descriptor
                        .enum_values
                        .iter()
                        .any(|candidate| candidate == value.as_str().unwrap_or_default()))
            {
                Ok(())
            } else {
                Err(AppError::operation(format!(
                    "config key `{}` expects an integer{}",
                    descriptor.key,
                    if descriptor.enum_values.is_empty() {
                        String::new()
                    } else {
                        format!(" or one of {}", descriptor.enum_values.join(", "))
                    }
                )))
            }
        }
        ConfigValueKind::Float => {
            if value.as_float().is_some() || value.as_integer().is_some() {
                Ok(())
            } else {
                Err(AppError::operation(format!(
                    "config key `{}` expects a numeric value",
                    descriptor.key
                )))
            }
        }
        ConfigValueKind::Boolean => {
            if value.as_bool().is_some() {
                Ok(())
            } else {
                Err(AppError::operation(format!(
                    "config key `{}` expects a boolean value",
                    descriptor.key
                )))
            }
        }
        ConfigValueKind::Array => {
            if value.as_array().is_some() {
                Ok(())
            } else {
                Err(AppError::operation(format!(
                    "config key `{}` expects a TOML array literal",
                    descriptor.key
                )))
            }
        }
        ConfigValueKind::Object => {
            if value.as_table().is_some() {
                Ok(())
            } else {
                Err(AppError::operation(format!(
                    "config key `{}` expects a TOML inline table or table value",
                    descriptor.key
                )))
            }
        }
        ConfigValueKind::Enum => {
            let Some(text) = value.as_str() else {
                return Err(AppError::operation(format!(
                    "config key `{}` expects one of {}",
                    descriptor.key,
                    descriptor.enum_values.join(", ")
                )));
            };
            if descriptor
                .enum_values
                .iter()
                .any(|candidate| candidate == text)
            {
                Ok(())
            } else {
                Err(AppError::operation(format!(
                    "config key `{}` expects one of {}",
                    descriptor.key,
                    descriptor.enum_values.join(", ")
                )))
            }
        }
        ConfigValueKind::Flexible => Ok(()),
    }
}

fn relativize_config_path(paths: &VaultPaths, path: &Path) -> PathBuf {
    let relative_or_original = path
        .strip_prefix(paths.vault_root())
        .map_or_else(|_| path.to_path_buf(), Path::to_path_buf);
    PathBuf::from(relative_or_original.to_string_lossy().replace('\\', "/"))
}

/// A move of device-local settings out of the vault's `config.local.toml`
/// into the device's `daemon.toml`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigMoveReport {
    /// Moved keys, as dotted paths.
    pub keys: Vec<String>,
    pub from: PathBuf,
    pub to: PathBuf,
    /// Whether `config.local.toml` is deleted because nothing is left in it.
    pub removes_local_file: bool,
    pub dry_run: bool,
    pub diagnostics: Vec<ConfigDiagnostic>,
    #[serde(skip)]
    device_section: Option<DeviceSection>,
    #[serde(skip)]
    device_document: TomlValue,
    #[serde(skip)]
    local_rendered: Option<String>,
}

/// Plans moving one permission profile from `config.local.toml` to the
/// device-global `[permissions]` in `daemon.toml`, where it becomes valid as
/// a device ceiling for every vault. An identical definition already there
/// is fine; a different one is refused.
pub fn plan_permission_profile_move(
    paths: &VaultPaths,
    name: &str,
    dry_run: bool,
) -> Result<ConfigMoveReport, AppError> {
    let mut local = load_config_file_toml(paths.local_config_file())?;
    let key = ["permissions", "profiles", name];
    let definition = get_toml_path(&local, &key).cloned().ok_or_else(|| {
        AppError::operation(format!(
            "{} does not define permission profile `{name}`",
            relativize_config_path(paths, paths.local_config_file()).display()
        ))
    })?;
    let daemon_path = device_config_path()?;
    let section = DeviceSection::Permissions;
    let mut device = read_device_section(&daemon_path, &section).map_err(AppError::operation)?;
    if let Some(existing) = get_toml_path(&device, &key) {
        if existing != &definition {
            return Err(AppError::operation(format!(
                "{} already defines permission profile `{name}` differently; compare both and remove one",
                daemon_path.display()
            )));
        }
    }
    set_config_toml_value(&mut device, &key, definition)?;
    remove_config_toml_value(&mut local, &key)?;
    finish_move_plan(
        paths,
        vec![key.join(".")],
        section,
        device,
        &local,
        daemon_path,
        dry_run,
    )
}

/// Plans moving everything in `config.local.toml` into this vault's
/// `[[vault]]` entry in `daemon.toml`, after which the local file is
/// deleted. Keys both already set differently are refused.
pub fn plan_local_config_move(
    paths: &VaultPaths,
    dry_run: bool,
) -> Result<ConfigMoveReport, AppError> {
    let local = load_config_file_toml(paths.local_config_file())?;
    let Some(local_table) = local.as_table().filter(|table| !table.is_empty()) else {
        return Err(AppError::operation(format!(
            "{} is empty or missing; nothing to move",
            relativize_config_path(paths, paths.local_config_file()).display()
        )));
    };
    let daemon_path = device_config_path()?;
    let section = DeviceSection::Vault(paths.vault_root().to_path_buf());
    let mut device = read_device_section(&daemon_path, &section).map_err(AppError::operation)?;
    let mut keys = Vec::new();
    let mut conflicts = Vec::new();
    merge_moved_table(
        device.as_table_mut().expect("device section is a table"),
        local_table,
        "",
        &mut keys,
        &mut conflicts,
    );
    if !conflicts.is_empty() {
        return Err(AppError::operation(format!(
            "{} already sets {} differently; compare and keep each setting in one place",
            daemon_path.display(),
            conflicts.join(", ")
        )));
    }
    let empty = TomlValue::Table(toml::map::Map::new());
    finish_move_plan(paths, keys, section, device, &empty, daemon_path, dry_run)
}

pub fn apply_config_move(
    paths: &VaultPaths,
    mut report: ConfigMoveReport,
) -> Result<ConfigMoveReport, AppError> {
    let section = report
        .device_section
        .as_ref()
        .ok_or_else(|| AppError::operation("move plan has no device section"))?;
    // Device first: if the second step fails, the setting exists in both
    // places with the same value, which is not a conflict.
    write_device_section(&report.to, section, &report.device_document)
        .map_err(AppError::operation)?;
    match &report.local_rendered {
        Some(rendered) => {
            let relative = paths
                .local_config_file()
                .strip_prefix(paths.vault_root())
                .map_err(AppError::operation)?;
            secure_replace(paths.vault_root(), relative, rendered).map_err(AppError::operation)?;
        }
        None => match fs::remove_file(paths.local_config_file()) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(AppError::operation(error)),
        },
    }
    report.diagnostics = normalize_config_diagnostics(paths, &load_vault_config(paths).diagnostics);
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn finish_move_plan(
    paths: &VaultPaths,
    keys: Vec<String>,
    section: DeviceSection,
    device_document: TomlValue,
    local: &TomlValue,
    daemon_path: PathBuf,
    dry_run: bool,
) -> Result<ConfigMoveReport, AppError> {
    let device_rendered = toml::to_string_pretty(&device_document).map_err(AppError::operation)?;
    validate_vulcan_overrides_toml(&device_rendered).map_err(AppError::operation)?;
    let local_rendered = if local.as_table().is_some_and(toml::map::Map::is_empty) {
        None
    } else {
        Some(toml::to_string_pretty(local).map_err(AppError::operation)?)
    };
    Ok(ConfigMoveReport {
        keys,
        from: relativize_config_path(paths, paths.local_config_file()),
        to: daemon_path,
        removes_local_file: local_rendered.is_none(),
        dry_run,
        diagnostics: normalize_config_diagnostics(paths, &load_vault_config(paths).diagnostics),
        device_section: Some(section),
        device_document,
        local_rendered,
    })
}

fn device_config_path() -> Result<PathBuf, AppError> {
    vulcan_core::config::daemon_config_file().ok_or_else(|| {
        AppError::operation("no user configuration directory for the device's daemon.toml")
    })
}

fn get_toml_path<'a>(value: &'a TomlValue, path: &[&str]) -> Option<&'a TomlValue> {
    path.iter()
        .try_fold(value, |current, segment| current.get(*segment))
}

fn merge_moved_table(
    target: &mut toml::map::Map<String, TomlValue>,
    source: &toml::map::Map<String, TomlValue>,
    prefix: &str,
    keys: &mut Vec<String>,
    conflicts: &mut Vec<String>,
) {
    for (key, value) in source {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if let TomlValue::Table(source) = value {
            if !target.contains_key(key) {
                target.insert(key.clone(), TomlValue::Table(toml::map::Map::new()));
            }
            if let Some(TomlValue::Table(existing)) = target.get_mut(key) {
                merge_moved_table(existing, source, &path, keys, conflicts);
                continue;
            }
        }
        match (target.get_mut(key), value) {
            (Some(existing), value) if existing != value => conflicts.push(path),
            (Some(_), _) => keys.push(path),
            (None, value) => {
                target.insert(key.clone(), value.clone());
                keys.push(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn config_edits_keep_comments_order_and_inline_tables() {
        let existing = "# Vault settings\nprompts = \"P\"\ndropped = true\n\n# Served only by opted-in devices\n[mcp_remote]\ntool_packs = [\"a\", \"b\"]\n\n[tasknotes.task_creation_defaults]\ndefault_reminders = [ { id = \"at-time\", type = \"relative\" } ]\nkeep = 1\n";
        let mut value = existing.parse::<super::TomlValue>().unwrap();
        super::set_config_toml_value(
            &mut value,
            &["bot", "default_capture"],
            super::TomlValue::from("daily"),
        )
        .unwrap();
        super::set_config_toml_value(
            &mut value,
            &["tasknotes", "task_creation_defaults", "keep"],
            super::TomlValue::from(2),
        )
        .unwrap();
        super::set_config_toml_value(
            &mut value,
            &["web", "search", "backend"],
            super::TomlValue::from("kagi"),
        )
        .unwrap();
        super::remove_config_toml_value(&mut value, &["dropped"]).unwrap();
        let rendered = super::render_config_preserving_format(Some(existing), &value).unwrap();
        assert_eq!(
            rendered.parse::<super::TomlValue>().unwrap(),
            value,
            "{rendered}"
        );
        for kept in [
            "# Vault settings",
            "# Served only by opted-in devices\n[mcp_remote]\ntool_packs = [\"a\", \"b\"]",
            "default_reminders = [ { id = \"at-time\", type = \"relative\" } ]",
            "keep = 2",
        ] {
            assert!(
                rendered.contains(kept),
                "{kept:?} missing from:\n{rendered}"
            );
        }
        assert!(!rendered.contains("dropped"), "{rendered}");
        assert!(rendered.contains("\n\n[bot]\n"), "{rendered}");
        assert!(
            rendered.find("[mcp_remote]") < rendered.find("[bot]"),
            "{rendered}"
        );

        // A closing comment stays above appended sections, and below changed
        // ones.
        let existing = "[web]\nmode = \"a\"\n# BEGIN managed\n[mcp]\nx = 1\n# END managed\n";
        let mut value = existing.parse::<super::TomlValue>().unwrap();
        super::set_config_toml_value(
            &mut value,
            &["permissions", "profiles", "pinned", "read"],
            super::TomlValue::from("all"),
        )
        .unwrap();
        let rendered = super::render_config_preserving_format(Some(existing), &value).unwrap();
        assert!(
            rendered.starts_with(existing),
            "the managed block is kept as it was:\n{rendered}"
        );
        assert!(
            rendered.contains("[permissions.profiles.pinned]"),
            "{rendered}"
        );
        super::set_config_toml_value(&mut value, &["mcp", "x"], super::TomlValue::from(2)).unwrap();
        let rendered = super::render_config_preserving_format(Some(existing), &value).unwrap();
        assert!(rendered.ends_with("# END managed\n"), "{rendered}");
        // A new section under an existing one stays with it.
        let mut value = existing.parse::<super::TomlValue>().unwrap();
        super::set_config_toml_value(
            &mut value,
            &["web", "search", "backend"],
            super::TomlValue::from("kagi"),
        )
        .unwrap();
        let rendered = super::render_config_preserving_format(Some(existing), &value).unwrap();
        assert!(
            rendered.find("[web.search]") < rendered.find("# BEGIN managed"),
            "{rendered}"
        );

        // Without readable contents the value is rendered from scratch.
        assert_eq!(
            super::render_config_preserving_format(Some("not = [toml"), &value).unwrap(),
            toml::to_string_pretty(&value).unwrap()
        );
    }
    use super::{
        apply_config_document_save, apply_config_set_report, build_config_get_report,
        build_config_list_report, build_config_list_report_from_overrides,
        build_config_show_report, build_config_show_report_from_overrides,
        config_descriptor_catalog, config_set_changed_files, config_toml_path_exists,
        default_config_value_map, load_config_file_toml, plan_config_document_save,
        plan_config_set_report, remove_config_toml_value, set_config_toml_value, ConfigValueKind,
    };
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::tempdir;
    use toml::Value as TomlValue;
    use vulcan_core::{initialize_vulcan_dir, VaultPaths};

    fn test_paths() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempdir().expect("temp dir");
        let vault_root = dir.path().join("vault");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        let paths = VaultPaths::new(&vault_root);
        initialize_vulcan_dir(&paths).expect("vulcan dir should be initialized");
        (dir, paths)
    }

    #[test]
    fn config_set_changed_files_includes_only_new_ignore_file() {
        let temporary = tempdir().expect("temporary vault");
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir_all(paths.vulcan_dir()).expect("config directory");
        assert_eq!(
            config_set_changed_files(&paths, false),
            vec![".vulcan/config.toml"]
        );
        fs::write(paths.gitignore_file(), "cache.db\n").expect("ignore file");
        assert_eq!(
            config_set_changed_files(&paths, false),
            vec![".vulcan/config.toml", ".vulcan/.gitignore"]
        );
        assert_eq!(
            config_set_changed_files(&paths, true),
            vec![".vulcan/config.toml"]
        );
    }

    #[test]
    fn inline_tables_may_span_lines() {
        let value = super::parse_config_set_value(
            "{ read = \"all\",\n  write = \"none\",\n  cpu_limit_ms = 5000,\n}",
        );
        let table = value.as_table().expect("a table");
        assert_eq!(table["read"].as_str(), Some("all"));
        assert_eq!(table["cpu_limit_ms"].as_integer(), Some(5000));
        assert_eq!(
            super::parse_config_set_value("plain text"),
            TomlValue::String("plain text".to_string())
        );
    }

    #[test]
    fn load_config_file_toml_defaults_missing_files_to_empty_table() {
        let dir = tempdir().expect("temp dir");
        let path = dir.path().join("config.toml");

        let value = load_config_file_toml(&path).expect("missing config should load");
        assert!(value.is_table());
        assert_eq!(value.as_table().expect("table").len(), 0);
    }

    #[test]
    fn set_config_toml_value_creates_nested_tables() {
        let mut value = TomlValue::Table(toml::map::Map::new());

        set_config_toml_value(
            &mut value,
            &["plugins", "lint", "enabled"],
            TomlValue::Boolean(true),
        )
        .expect("config value should be set");

        assert!(config_toml_path_exists(
            &value,
            &["plugins", "lint", "enabled"]
        ));
        assert_eq!(
            value
                .get("plugins")
                .and_then(|plugins| plugins.get("lint"))
                .and_then(|lint| lint.get("enabled"))
                .and_then(TomlValue::as_bool),
            Some(true)
        );
    }

    #[test]
    fn remove_config_toml_value_prunes_empty_tables() {
        let mut value = TomlValue::Table(toml::map::Map::new());
        set_config_toml_value(
            &mut value,
            &["export", "profiles", "team", "title"],
            TomlValue::String("Team".to_string()),
        )
        .expect("config value should be set");

        let removed =
            remove_config_toml_value(&mut value, &["export", "profiles", "team", "title"])
                .expect("config value should be removed");

        assert!(removed);
        assert!(!config_toml_path_exists(
            &value,
            &["export", "profiles", "team", "title"]
        ));
        assert!(!config_toml_path_exists(&value, &["export"]));
    }

    #[test]
    fn load_config_file_toml_parses_existing_files() {
        let dir = tempdir().expect("temp dir");
        let path = dir.path().join("config.toml");
        fs::write(&path, "[plugins.lint]\nenabled = true\n")
            .expect("config file should be written");

        let value = load_config_file_toml(&path).expect("config should parse");
        assert_eq!(
            value
                .get("plugins")
                .and_then(|plugins| plugins.get("lint"))
                .and_then(|lint| lint.get("enabled"))
                .and_then(TomlValue::as_bool),
            Some(true)
        );
    }

    #[test]
    fn build_config_show_report_includes_permission_profile_metadata() {
        let (_dir, paths) = test_paths();
        fs::write(
            paths.config_file(),
            r#"[permissions.profiles.projects_only]
read = { allow = ["folder:Projects/**"] }
"#,
        )
        .expect("config should be written");

        let report = build_config_show_report(&paths, Some("permissions"), Some("projects_only"))
            .expect("permissions section should load");
        let available = report
            .available_permission_profiles
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();

        assert_eq!(report.section.as_deref(), Some("permissions"));
        assert_eq!(
            report.active_permission_profile.as_deref(),
            Some("projects_only")
        );
        assert!(available.contains(&"projects_only"));
        assert!(available.contains(&"readonly"));
        assert!(available.contains(&"unrestricted"));
        assert!(report.config["profiles"]["projects_only"].is_object());
        assert!(report
            .rendered_toml
            .get("profiles")
            .and_then(|profiles| profiles.get("projects_only"))
            .is_some());
    }

    #[test]
    fn build_config_get_report_rejects_section_keys() {
        let (_dir, paths) = test_paths();

        let error =
            build_config_get_report(&paths, "periodic.daily").expect_err("sections should fail");

        assert!(error
            .message()
            .contains("use `vulcan config show periodic.daily` instead"));
    }

    #[test]
    fn config_set_refuses_hub_limits_out_of_their_bounds() {
        let (_dir, paths) = test_paths();

        for (key, value) in [
            ("hub.limits.open_asks", "0"),
            ("hub.limits.pending_timers", "101"),
            ("hub.limits.min_timer_delay_minutes", "1441"),
            ("hub.limits.open_asks", "\"many\""),
            ("hub.limits.meta_per_hour", "0"),
            ("hub.limits.meta_per_hour", "1001"),
            ("hub.limits.wait_seconds", "0"),
            ("hub.limits.wait_seconds", "301"),
        ] {
            let error = plan_config_set_report(&paths, key, value, true)
                .expect_err("an out-of-range limit should be refused");
            assert!(
                error.message().contains("expects an integer between 1 and"),
                "{key} = {value}: {}",
                error.message()
            );
        }
        let planned = plan_config_set_report(&paths, "hub.limits.open_asks", "100", true)
            .expect("the upper bound itself is allowed");
        assert_eq!(planned.value, serde_json::json!(100));
        // Unbounded limits keep accepting any integer.
        plan_config_set_report(&paths, "hub.limits.posts_per_hour", "1000", true)
            .expect("posts_per_hour has no bound");
    }

    #[test]
    fn config_set_refuses_data_template_limits_out_of_their_bounds() {
        let (_dir, paths) = test_paths();

        for (key, value) in [
            ("data_templates.max_output_length", "0"),
            ("data_templates.max_operations", "-1"),
            ("data_templates.max_depth", "257"),
            ("data_templates.max_depth", "0"),
        ] {
            let error = plan_config_set_report(&paths, key, value, true)
                .expect_err("an out-of-range limit should be refused");
            assert!(
                error.message().contains("expects an integer between 1 and"),
                "{key} = {value}: {}",
                error.message()
            );
        }
        let planned = plan_config_set_report(&paths, "data_templates.max_depth", "256", true)
            .expect("the ceiling itself is allowed");
        assert_eq!(planned.value, serde_json::json!(256));
        plan_config_set_report(&paths, "data_templates.folder", "\"Templates/Data\"", true)
            .expect("the folder is a string key");
        plan_config_set_report(&paths, "data_templates.allow_regex", "false", true)
            .expect("allow_regex is a boolean key");
    }

    #[test]
    fn plan_and_apply_config_set_report_persists_legacy_aliases() {
        let (_dir, paths) = test_paths();

        let planned = plan_config_set_report(&paths, "link_style", "markdown", false)
            .expect("legacy alias should plan");

        assert_eq!(planned.key, "link_style");
        assert_eq!(planned.value, serde_json::json!("markdown"));
        assert_eq!(planned.config_path, PathBuf::from(".vulcan/config.toml"));
        assert!(planned.created_config);
        assert!(planned.updated);
        assert!(planned.rendered_contents.contains("[links]"));
        assert!(planned.rendered_contents.contains("style = \"markdown\""));

        let applied =
            apply_config_set_report(&paths, planned).expect("planned config should be written");
        let stored = fs::read_to_string(paths.config_file()).expect("config should be readable");
        let loaded =
            build_config_get_report(&paths, "link_style").expect("written config should reload");

        assert_eq!(stored, applied.rendered_contents);
        assert_eq!(loaded.value, serde_json::json!("markdown"));
    }

    #[test]
    fn plan_and_apply_config_document_save_persists_rendered_contents() {
        let (_dir, paths) = test_paths();
        let rendered = "[links]\nstyle = \"markdown\"\n";

        let planned =
            plan_config_document_save(&paths, rendered).expect("document save should plan");
        assert!(planned.created_config);
        assert!(planned.updated);

        let applied =
            apply_config_document_save(&paths, planned).expect("document save should apply");

        assert!(applied.updated);
        assert_eq!(
            fs::read_to_string(paths.config_file()).expect("config should be written"),
            rendered
        );
    }

    #[cfg(unix)]
    #[test]
    fn apply_config_set_rejects_symlink_without_modifying_target() {
        use std::os::unix::fs::symlink;

        let (_dir, paths) = test_paths();
        let outside = tempdir().expect("outside temp dir");
        let outside_config = outside.path().join("config.toml");
        let outside_contents = "[links]\nstyle = \"wikilink\"\n";
        fs::write(&outside_config, outside_contents).expect("outside config");
        symlink(&outside_config, paths.config_file()).expect("config symlink");

        let planned = plan_config_set_report(&paths, "link_style", "markdown", false)
            .expect("config set should plan");
        let error = apply_config_set_report(&paths, planned)
            .expect_err("symlinked config should be rejected");

        assert!(!error.to_string().is_empty());
        assert_eq!(
            fs::read_to_string(outside_config).expect("outside config should remain readable"),
            outside_contents
        );
    }

    #[test]
    fn apply_config_set_does_not_clobber_a_file_created_after_planning() {
        let (_dir, paths) = test_paths();
        let planned = plan_config_set_report(&paths, "link_style", "markdown", false)
            .expect("config set should plan");
        assert!(planned.created_config);
        let concurrent_contents = "[links]\nstyle = \"wikilink\"\n";
        fs::write(paths.config_file(), concurrent_contents).expect("concurrent config create");

        apply_config_set_report(&paths, planned).expect_err("late create must not be overwritten");
        assert_eq!(
            fs::read_to_string(paths.config_file()).expect("concurrent config preserved"),
            concurrent_contents
        );
    }

    #[test]
    fn plan_config_document_save_rejects_invalid_toml() {
        let (_dir, paths) = test_paths();
        let error = plan_config_document_save(&paths, "links = [")
            .expect_err("invalid config should be rejected");
        assert!(error.to_string().contains("parse"));
    }

    #[test]
    fn config_descriptor_keys_are_unique_and_list_every_connector() {
        let catalog = config_descriptor_catalog();
        let mut seen = BTreeSet::new();
        for descriptor in &catalog {
            assert!(
                seen.insert(descriptor.key.clone()),
                "config key `{}` is described twice",
                descriptor.key
            );
        }
        let connector = catalog
            .iter()
            .find(|descriptor| descriptor.key == "integrations.routes.<name>.connector")
            .expect("connector descriptor");
        for connector_name in [
            "outline",
            "silverbullet",
            "gitwiki",
            "webcal",
            "caldav",
            "carddav",
        ] {
            assert!(
                connector
                    .enum_values
                    .iter()
                    .any(|value| value == connector_name),
                "{connector_name}: {:?}",
                connector.enum_values
            );
        }
    }

    #[test]
    fn config_descriptor_catalog_covers_default_keys_and_dynamic_families() {
        let catalog = config_descriptor_catalog();
        let catalog_keys = catalog
            .iter()
            .map(|descriptor| descriptor.key.clone())
            .collect::<BTreeSet<_>>();

        for key in default_config_value_map().keys() {
            assert!(
                catalog_keys.contains(key),
                "descriptor catalog should include default config key `{key}`"
            );
        }

        for key in [
            "aliases.<name>",
            "plugins.<name>",
            "plugins.<name>.sandbox",
            "permissions.profiles.<name>",
            "permissions.profiles.<name>.network",
            "export.profiles.<name>",
            "export.profiles.<name>.format",
            "publish.outline.profiles.<name>",
            "publish.outline.profiles.<name>.token_env",
            "integrations.profiles.<name>",
            "integrations.profiles.<name>.url_env",
            "integrations.routes.<name>",
            "integrations.routes.<name>.authority",
            "integrations.routes.<name>.document_bindings",
            "site.profiles.<name>",
            "site.profiles.<name>.page_title_template",
            "site.profiles.<name>.link_policy",
        ] {
            assert!(
                catalog_keys.contains(key),
                "descriptor catalog should include dynamic config family `{key}`"
            );
        }

        for bogus_key in [
            "web.search.# api_key_env",
            "web.search.# backend",
            "kanban.{ metadata_key",
        ] {
            assert!(
                !catalog_keys.contains(bogus_key),
                "descriptor catalog should not include example-only key `{bogus_key}`"
            );
        }

        let metadata_keys_descriptor = catalog
            .iter()
            .find(|descriptor| descriptor.key == "kanban.metadata_keys")
            .expect("kanban metadata_keys descriptor should exist");
        assert_eq!(metadata_keys_descriptor.kind, ConfigValueKind::Array);
        assert_eq!(
            metadata_keys_descriptor.default_display.as_deref(),
            Some("[0 items]")
        );

        let placement = catalog
            .iter()
            .find(|descriptor| descriptor.key == "folder_notes.placement")
            .expect("folder-note placement descriptor should exist");
        assert_eq!(placement.section, "folder_notes");
        assert_eq!(placement.kind, ConfigValueKind::Enum);
        assert_eq!(placement.enum_values, ["inside", "outside"]);
        assert_eq!(
            placement.preferred_command.as_deref(),
            Some("vulcan refactor folder-notes")
        );

        assert!(
            !catalog
                .iter()
                .any(|descriptor| descriptor.key.starts_with("sync.merge_")
                    || descriptor.key.starts_with("sync.tree_validation")
                    || descriptor.key == "sync.worktree"),
            "removed whole-worktree sync keys must not be offered"
        );
        for descriptor in &catalog {
            assert!(
                !descriptor.description.trim().is_empty(),
                "descriptor `{}` should have help text",
                descriptor.key
            );
            assert!(
                !descriptor.examples.is_empty(),
                "descriptor `{}` should include at least one example",
                descriptor.key
            );
        }
    }

    #[test]
    fn build_config_list_report_carries_descriptor_metadata() {
        let (_dir, paths) = test_paths();

        let report = build_config_list_report(&paths, Some("plugins"))
            .expect("config list report should build");
        let placeholder = report
            .entries
            .iter()
            .find(|entry| entry.key == "plugins.<name>.sandbox")
            .expect("plugin sandbox descriptor should exist");

        assert_eq!(placeholder.section, "plugins");
        assert_eq!(placeholder.section_title, "Plugins");
        assert!(!placeholder.section_description.is_empty());
        assert_eq!(placeholder.default_display, None);
        assert!(!placeholder.examples.is_empty());
        assert_eq!(
            placeholder.preferred_command.as_deref(),
            Some("vulcan plugin set --sandbox")
        );
    }

    #[test]
    fn template_samples_are_examples_not_defaults() {
        let catalog = config_descriptor_catalog();
        let descriptor = |key: &str| {
            catalog
                .iter()
                .find(|descriptor| descriptor.key == key)
                .unwrap_or_else(|| panic!("{key} should be described"))
        };
        // Unset by default: the template's `#task` only shows the form.
        let filter = descriptor("tasks.global_filter");
        assert_eq!(filter.default_value, None);
        assert_eq!(filter.default_display, None);
        assert_eq!(filter.example_display.as_deref(), Some("#task"));
        assert_eq!(filter.kind, ConfigValueKind::String);
        // A real default stays a default, with no example beside it.
        let source = descriptor("tasks.default_source");
        assert_eq!(source.default_display.as_deref(), Some("all"));
        assert_eq!(source.example_display, None);
    }

    #[test]
    fn override_reports_reflect_in_memory_site_profile_edits() {
        let (_dir, paths) = test_paths();
        let shared_toml = r#"
[site.profiles.public]
title = "Public Notes"
output_dir = ".vulcan/site/public"
search = true
"#
        .parse::<TomlValue>()
        .expect("shared override should parse");
        let local_toml = r#"
[site.profiles.public]
graph = true
link_policy = "warn"
"#
        .parse::<TomlValue>()
        .expect("local override should parse");

        let list = build_config_list_report_from_overrides(
            &paths,
            &shared_toml,
            &local_toml,
            Some("site"),
        )
        .expect("override list report should build");

        assert!(list
            .entries
            .iter()
            .any(|entry| entry.key == "site.profiles.public"));
        assert!(list
            .entries
            .iter()
            .any(|entry| entry.key == "site.profiles.public.title"));
        assert!(list
            .entries
            .iter()
            .any(|entry| entry.key == "site.profiles.public.graph"));
        assert!(list
            .entries
            .iter()
            .any(|entry| entry.key == "site.profiles.public.link_policy"));
    }

    #[test]
    fn override_reports_reflect_in_memory_permission_profile_edits() {
        let (_dir, paths) = test_paths();
        let shared_toml = r#"
[permissions.profiles.agent]
git = "allow"
"#
        .parse::<TomlValue>()
        .expect("shared override should parse");
        let local_toml = r#"
[permissions.profiles.agent]
write = "all"
"#
        .parse::<TomlValue>()
        .expect("local override should parse");

        let show = build_config_show_report_from_overrides(
            &paths,
            &shared_toml,
            &local_toml,
            Some("permissions"),
            Some("agent"),
        )
        .expect("override show report should build");
        let list = build_config_list_report_from_overrides(
            &paths,
            &shared_toml,
            &local_toml,
            Some("permissions"),
        )
        .expect("override list report should build");

        assert_eq!(show.active_permission_profile.as_deref(), Some("agent"));
        assert!(show
            .rendered_toml
            .as_table()
            .and_then(|table| table.get("profiles"))
            .and_then(TomlValue::as_table)
            .and_then(|profiles| profiles.get("agent"))
            .is_some());
        assert!(list
            .entries
            .iter()
            .any(|entry| entry.key == "permissions.profiles.agent"));
        assert!(list
            .entries
            .iter()
            .any(|entry| entry.key == "permissions.profiles.agent.git"));
        assert!(list
            .entries
            .iter()
            .any(|entry| entry.key == "permissions.profiles.agent.write"));
    }
}
