#![allow(clippy::wildcard_imports)]

use super::*;
use crate::mdbase::{
    bundled_mdbase_schema, migrate_tasknotes_v02_type, validate_mdbase_schema_value,
    MDBASE_CANONICAL_SCHEMA_BASE,
};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::io::Write;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigImportMapping {
    pub source: String,
    pub target: String,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct ConfigImportReport {
    pub plugin: String,
    pub source_path: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_paths: Vec<PathBuf>,
    pub config_path: PathBuf,
    pub target_file: PathBuf,
    pub created_config: bool,
    pub updated: bool,
    #[serde(skip)]
    pub config_updated: bool,
    #[serde(skip)]
    pub previous_contents: Option<String>,
    #[serde(skip)]
    pub rendered_contents: Option<String>,
    pub dry_run: bool,
    pub mappings: Vec<ConfigImportMapping>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrated_files: Vec<ImportMigratedFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<ImportSkippedSetting>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<ImportConflict>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportMigratedFileAction {
    Copy,
    ValidateOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportMigratedFile {
    pub source: PathBuf,
    pub target: PathBuf,
    pub action: ImportMigratedFileAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportSkippedSetting {
    pub source: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportConflict {
    pub key: String,
    pub sources: Vec<String>,
    pub kept_value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportTarget {
    Shared,
    Local,
}

impl ImportTarget {
    fn config_path(self, paths: &VaultPaths) -> PathBuf {
        match self {
            Self::Shared => paths.config_file().to_path_buf(),
            Self::Local => paths.local_config_file().to_path_buf(),
        }
    }
}

pub trait PluginImporter {
    fn name(&self) -> &'static str;

    fn display_name(&self) -> &'static str;

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf>;

    fn detect(&self, paths: &VaultPaths) -> bool {
        self.source_paths(paths).iter().any(|path| path.exists())
    }

    fn import(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        self.import_with_mode(paths, target, false)
    }

    fn dry_run(&self, paths: &VaultPaths) -> Result<ConfigImportReport, ConfigImportError> {
        self.import_with_mode(paths, ImportTarget::Shared, true)
    }

    fn dry_run_to(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        self.import_with_mode(paths, target, true)
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError>;
}

#[derive(Debug)]
pub enum ConfigImportError {
    Io(std::io::Error),
    Json(serde_json::Error),
    MissingSource(PathBuf),
    TomlDeserialize(toml::de::Error),
    TomlSerialize(toml::ser::Error),
    InvalidConfig(String),
}

impl Display for ConfigImportError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Json(error) => write!(formatter, "{error}"),
            Self::MissingSource(path) => {
                write!(formatter, "missing plugin config at {}", path.display())
            }
            Self::TomlDeserialize(error) => write!(formatter, "{error}"),
            Self::TomlSerialize(error) => write!(formatter, "{error}"),
            Self::InvalidConfig(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ConfigImportError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::TomlDeserialize(error) => Some(error),
            Self::TomlSerialize(error) => Some(error),
            Self::MissingSource(_) | Self::InvalidConfig(_) => None,
        }
    }
}

impl From<std::io::Error> for ConfigImportError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for ConfigImportError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<toml::de::Error> for ConfigImportError {
    fn from(error: toml::de::Error) -> Self {
        Self::TomlDeserialize(error)
    }
}

impl From<toml::ser::Error> for ConfigImportError {
    fn from(error: toml::ser::Error) -> Self {
        Self::TomlSerialize(error)
    }
}

#[derive(Debug, Clone)]
struct ImportSetting {
    source: String,
    target: String,
    path: Vec<String>,
    value: Value,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CoreImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct CustomJsImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct DataviewImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct FolderNotesImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct KanbanImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct MetaBindImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct NumeralsImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct PeriodicNotesImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct QuickAddImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct TaskNotesImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct TasksImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct TemplaterImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct VcfContactsImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct WaypointImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct LocalImagesPlusImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct AutoLinkTitleImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct LanguageToolImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct WikilinkTypesImporter;

#[derive(Debug, Clone, Copy, Default)]
pub struct WaybackArchiverImporter;

#[must_use]
pub fn all_importers() -> Vec<Box<dyn PluginImporter>> {
    vec![
        Box::new(CoreImporter),
        Box::new(CustomJsImporter),
        Box::new(DataviewImporter),
        Box::new(FolderNotesImporter),
        Box::new(KanbanImporter),
        Box::new(LocalImagesPlusImporter),
        Box::new(MetaBindImporter),
        Box::new(NumeralsImporter),
        Box::new(PeriodicNotesImporter),
        Box::new(QuickAddImporter),
        Box::new(TaskNotesImporter),
        Box::new(TasksImporter),
        Box::new(TemplaterImporter),
        Box::new(VcfContactsImporter),
        Box::new(WaypointImporter),
        Box::new(AutoLinkTitleImporter),
        Box::new(LanguageToolImporter),
        Box::new(WikilinkTypesImporter),
        Box::new(WaybackArchiverImporter),
    ]
}

pub fn import_wayback_archiver_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    WaybackArchiverImporter.import(paths, ImportTarget::Shared)
}

pub fn import_languagetool_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    LanguageToolImporter.import(paths, ImportTarget::Shared)
}

pub fn import_auto_link_title_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    AutoLinkTitleImporter.import(paths, ImportTarget::Shared)
}

pub fn import_vcf_contacts_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    VcfContactsImporter.import(paths, ImportTarget::Shared)
}

pub fn import_wikilink_types_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    WikilinkTypesImporter.import(paths, ImportTarget::Shared)
}

pub fn import_waypoint_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    WaypointImporter.import(paths, ImportTarget::Shared)
}

pub fn import_tasks_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    TasksImporter.import(paths, ImportTarget::Shared)
}

pub fn import_folder_notes_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    FolderNotesImporter.import(paths, ImportTarget::Shared)
}

pub fn import_tasknotes_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    TaskNotesImporter.import(paths, ImportTarget::Shared)
}

pub fn import_quickadd_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    QuickAddImporter.import(paths, ImportTarget::Shared)
}

pub fn import_templater_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    TemplaterImporter.import(paths, ImportTarget::Shared)
}

pub fn import_kanban_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    KanbanImporter.import(paths, ImportTarget::Shared)
}

pub fn import_periodic_notes_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    PeriodicNotesImporter.import(paths, ImportTarget::Shared)
}

pub fn import_core_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    CoreImporter.import(paths, ImportTarget::Shared)
}

pub fn import_dataview_plugin_config(
    paths: &VaultPaths,
) -> Result<ConfigImportReport, ConfigImportError> {
    DataviewImporter.import(paths, ImportTarget::Shared)
}

fn importer_source_path(paths: &VaultPaths, relative: &str) -> PathBuf {
    paths.vault_root().join(relative)
}

fn source_root(source: &str) -> &str {
    source.split(['.', '[', ' ']).next().unwrap_or(source)
}

fn source_path_exists(raw: &Value, source: &str) -> bool {
    source.split(" + ").any(|candidate| {
        let mut value = raw;
        for segment in candidate.split('.') {
            let (key, selector) = segment
                .split_once('[')
                .map_or((segment, None), |(key, selector)| {
                    (key, Some(selector.trim_end_matches(']')))
                });
            let Some(next) = value.get(key) else {
                return false;
            };
            if let Some((selector_key, selector_value)) =
                selector.and_then(|selector| selector.split_once('='))
            {
                if !next.as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item.get(selector_key)
                            .and_then(Value::as_str)
                            .is_some_and(|value| value.eq_ignore_ascii_case(selector_value))
                    })
                }) {
                    return false;
                }
            }
            value = next;
        }
        true
    })
}

fn retain_present_mappings(raw: &Value, mappings: &mut Vec<ConfigImportMapping>) {
    mappings.retain(|mapping| source_path_exists(raw, &mapping.source));
}

fn tolerant_plugin_config<T>(
    raw: &Value,
    mapping_sources: &[ConfigImportMapping],
) -> Result<(T, Value, Vec<ImportSkippedSetting>), ConfigImportError>
where
    T: serde::de::DeserializeOwned + Default,
{
    let roots = mapping_sources
        .iter()
        .flat_map(|mapping| mapping.source.split(" + ").map(source_root))
        .collect::<BTreeSet<_>>();
    tolerant_plugin_config_for_roots(raw, roots)
}

fn tolerant_plugin_config_for_roots<'a, T>(
    raw: &Value,
    roots: impl IntoIterator<Item = &'a str>,
) -> Result<(T, Value, Vec<ImportSkippedSetting>), ConfigImportError>
where
    T: serde::de::DeserializeOwned + Default,
{
    let Some(source) = raw.as_object() else {
        return Err(ConfigImportError::InvalidConfig(
            "expected plugin settings to contain a JSON object".to_string(),
        ));
    };
    let mut accepted = serde_json::Map::new();
    let mut skipped = Vec::new();

    for root in roots {
        let Some(value) = source.get(root) else {
            continue;
        };
        let candidate = Value::Object(serde_json::Map::from_iter([(
            root.to_string(),
            value.clone(),
        )]));
        match serde_json::from_value::<T>(candidate) {
            Ok(_) => {
                accepted.insert(root.to_string(), value.clone());
            }
            Err(error) => skipped.push(ImportSkippedSetting {
                source: root.to_string(),
                reason: format!("unsupported value: {error}"),
            }),
        }
    }

    let accepted = Value::Object(accepted);
    let config = serde_json::from_value::<T>(accepted.clone())?;
    Ok((config, accepted, skipped))
}

fn canonicalize_alias(raw: &mut Value, canonical: &str, aliases: &[&str]) {
    let Some(settings) = raw.as_object_mut() else {
        return;
    };
    if settings.contains_key(canonical) {
        return;
    }
    if let Some(value) = aliases
        .iter()
        .find_map(|alias| settings.get(*alias).cloned())
    {
        settings.insert(canonical.to_string(), value);
    }
}

fn import_settings_from_mappings(mappings: Vec<ConfigImportMapping>) -> Vec<ImportSetting> {
    mappings
        .into_iter()
        .map(|mapping| ImportSetting {
            source: mapping.source,
            target: mapping.target.clone(),
            path: mapping
                .target
                .split('.')
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>(),
            value: mapping.value,
        })
        .collect()
}

fn import_settings_to_mappings(settings: &[ImportSetting]) -> Vec<ConfigImportMapping> {
    settings
        .iter()
        .map(|setting| ConfigImportMapping {
            source: setting.source.clone(),
            target: setting.target.clone(),
            value: setting.value.clone(),
        })
        .collect()
}

fn import_setting<T: Serialize>(
    settings: &mut Vec<ImportSetting>,
    source: &str,
    path: &[&str],
    value: &T,
) -> Result<(), ConfigImportError> {
    import_setting_path(
        settings,
        source,
        path.iter().map(|segment| (*segment).to_string()).collect(),
        value,
    )
}

fn import_setting_path<T: Serialize>(
    settings: &mut Vec<ImportSetting>,
    source: &str,
    path: Vec<String>,
    value: &T,
) -> Result<(), ConfigImportError> {
    settings.push(ImportSetting {
        source: source.to_string(),
        target: path.join("."),
        path,
        value: serde_json::to_value(value)?,
    });
    Ok(())
}

fn apply_import_settings(
    paths: &VaultPaths,
    plugin: &str,
    source_path: PathBuf,
    source_paths: Vec<PathBuf>,
    settings: &[ImportSetting],
    target: ImportTarget,
    dry_run: bool,
) -> Result<ConfigImportReport, ConfigImportError> {
    if !dry_run {
        ensure_vulcan_dir(paths)?;
    }

    let target_file = target.config_path(paths);
    let created_config = !target_file.exists();
    let existing_contents = fs::read_to_string(&target_file).ok();
    let mut config_value = load_config_value(&target_file)?;
    merge_import_into_toml(&mut config_value, settings)?;
    let rendered = toml::to_string_pretty(&config_value)?;
    let updated = existing_contents.as_deref() != Some(rendered.as_str());
    if updated && !dry_run {
        crate::paths::write_file_atomic(&target_file, &rendered)?;
    }

    Ok(ConfigImportReport {
        plugin: plugin.to_string(),
        source_path,
        source_paths,
        config_path: target_file.clone(),
        target_file,
        created_config,
        updated,
        config_updated: updated,
        previous_contents: existing_contents,
        rendered_contents: Some(rendered),
        dry_run,
        mappings: import_settings_to_mappings(settings),
        migrated_files: Vec::new(),
        skipped: Vec::new(),
        conflicts: Vec::new(),
    })
}

fn merge_import_into_toml(
    config_value: &mut toml::Value,
    settings: &[ImportSetting],
) -> Result<(), ConfigImportError> {
    let Some(root_table) = config_value.as_table_mut() else {
        return Err(ConfigImportError::InvalidConfig(
            "expected .vulcan config to contain a TOML table".to_string(),
        ));
    };

    for setting in settings {
        merge_import_setting(root_table, &setting.path, &setting.value)?;
    }
    Ok(())
}

fn merge_import_setting(
    table: &mut toml::map::Map<String, toml::Value>,
    path: &[String],
    value: &Value,
) -> Result<(), ConfigImportError> {
    let Some((segment, rest)) = path.split_first() else {
        return Err(ConfigImportError::InvalidConfig(
            "import setting path cannot be empty".to_string(),
        ));
    };

    if rest.is_empty() {
        match json_to_toml_value(value)? {
            Some(value) => {
                table.insert(segment.clone(), value);
            }
            None => {
                table.remove(segment);
            }
        }
        return Ok(());
    }

    let entry = table
        .entry(segment.clone())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    if !entry.is_table() {
        *entry = toml::Value::Table(toml::map::Map::new());
    }
    let Some(child_table) = entry.as_table_mut() else {
        return Err(ConfigImportError::InvalidConfig(format!(
            "expected [{}] to be a TOML table",
            path[..path.len() - rest.len()].join(".")
        )));
    };

    merge_import_setting(child_table, rest, value)
}

fn json_to_toml_value(value: &Value) -> Result<Option<toml::Value>, ConfigImportError> {
    match value {
        Value::Null => Ok(None),
        Value::Bool(value) => Ok(Some(toml::Value::Boolean(*value))),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                Ok(Some(toml::Value::Integer(value)))
            } else if let Some(value) = number.as_u64() {
                let integer = i64::try_from(value).map_err(|_| {
                    ConfigImportError::InvalidConfig(
                        "numeric config import value does not fit in signed 64-bit TOML integer"
                            .to_string(),
                    )
                })?;
                Ok(Some(toml::Value::Integer(integer)))
            } else if let Some(value) = number.as_f64() {
                Ok(Some(toml::Value::Float(value)))
            } else {
                Err(ConfigImportError::InvalidConfig(
                    "unsupported numeric config import value".to_string(),
                ))
            }
        }
        Value::String(text) => Ok(Some(toml::Value::String(text.clone()))),
        Value::Array(values) => {
            let mut items = Vec::new();
            for value in values {
                if let Some(value) = json_to_toml_value(value)? {
                    items.push(value);
                }
            }
            Ok(Some(toml::Value::Array(items)))
        }
        Value::Object(entries) => {
            let mut table = toml::map::Map::new();
            for (key, value) in entries {
                if let Some(value) = json_to_toml_value(value)? {
                    table.insert(key.clone(), value);
                }
            }
            Ok(Some(toml::Value::Table(table)))
        }
    }
}

pub fn annotate_import_conflicts(reports: &mut [ConfigImportReport]) {
    let mut previous_sources = BTreeMap::<String, Vec<String>>::new();

    for report in reports {
        report.conflicts.clear();
        for mapping in &report.mappings {
            if let Some(sources) = previous_sources.get_mut(&mapping.target) {
                if !sources.iter().any(|source| source == &report.plugin) {
                    sources.push(report.plugin.clone());
                }
                report.conflicts.push(ImportConflict {
                    key: mapping.target.clone(),
                    sources: sources.clone(),
                    kept_value: mapping.value.clone(),
                });
            } else {
                previous_sources.insert(mapping.target.clone(), vec![report.plugin.clone()]);
            }
        }
    }
}

impl PluginImporter for TasksImporter {
    fn name(&self) -> &'static str {
        "tasks"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian Tasks plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/obsidian-tasks-plugin/data.json",
        )]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }

        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let schema_mappings =
            tasks_config_import_mappings(&imported_tasks_config(ObsidianTasksConfig::default()))?;
        let (obsidian, accepted, skipped) =
            tolerant_plugin_config::<ObsidianTasksConfig>(&raw, &schema_mappings)?;
        let imported_tasks = imported_tasks_config(obsidian);
        let mut mappings = tasks_config_import_mappings(&imported_tasks)?;
        retain_present_mappings(&accepted, &mut mappings);
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

impl PluginImporter for TemplaterImporter {
    fn name(&self) -> &'static str {
        "templater"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian Templater plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/templater-obsidian/data.json",
        )]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }

        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let schema_mappings = templater_config_import_mappings(&imported_templater_config(
            ObsidianTemplaterConfig::default(),
        ))?;
        let (obsidian, accepted, skipped) =
            tolerant_plugin_config::<ObsidianTemplaterConfig>(&raw, &schema_mappings)?;
        let imported_templates = imported_templater_config(obsidian);
        let mut mappings = templater_config_import_mappings(&imported_templates)?;
        retain_present_mappings(&accepted, &mut mappings);
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

impl PluginImporter for QuickAddImporter {
    fn name(&self) -> &'static str {
        "quickadd"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian QuickAdd plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/quickadd/data.json",
        )]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }

        let source = fs::read_to_string(&source_path)?;
        let mut raw = serde_json::from_str::<Value>(&source)?;
        canonicalize_alias(&mut raw, "templateFolderPaths", &["templateFolderPath"]);
        let schema_mappings = quickadd_config_import_mappings(&imported_quickadd_config(
            ObsidianQuickAddConfig::default(),
        ))?;
        let (obsidian, accepted, mut skipped) =
            tolerant_plugin_config::<ObsidianQuickAddConfig>(&raw, &schema_mappings)?;
        if let Some(paths) = raw.get("templateFolderPaths").and_then(Value::as_array) {
            if paths.len() > 1 {
                skipped.push(ImportSkippedSetting {
                    source: "templateFolderPaths[1..]".to_string(),
                    reason: "Vulcan currently has one QuickAdd template folder; imported the first configured path"
                        .to_string(),
                });
            }
        }
        let imported_quickadd = imported_quickadd_config(obsidian);
        let mut mappings = quickadd_config_import_mappings(&imported_quickadd)?;
        retain_present_mappings(&accepted, &mut mappings);
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        report.skipped.extend(quickadd_skipped_settings(&raw));
        Ok(report)
    }
}

impl PluginImporter for KanbanImporter {
    fn name(&self) -> &'static str {
        "kanban"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian Kanban plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/obsidian-kanban/data.json",
        )]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }

        let mut raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        canonicalize_alias(&mut raw, "append-archive-date", &["prepend-archive-date"]);
        let schema_mappings = kanban_config_import_mappings(&imported_kanban_config(
            ObsidianKanbanConfig::default(),
        ))?;
        let (obsidian, accepted, skipped) =
            tolerant_plugin_config::<ObsidianKanbanConfig>(&raw, &schema_mappings)?;
        let imported_kanban = imported_kanban_config(obsidian);
        let mut mappings = kanban_config_import_mappings(&imported_kanban)?;
        retain_present_mappings(&accepted, &mut mappings);
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

impl PluginImporter for PeriodicNotesImporter {
    fn name(&self) -> &'static str {
        "periodic-notes"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian Daily Notes and Periodic Notes"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![
            importer_source_path(paths, ".obsidian/daily-notes.json"),
            importer_source_path(paths, ".obsidian/plugins/periodic-notes/data.json"),
        ]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_paths = self
            .source_paths(paths)
            .into_iter()
            .filter(|path| path.exists())
            .collect::<Vec<_>>();
        if source_paths.is_empty() {
            return Err(ConfigImportError::MissingSource(importer_source_path(
                paths,
                ".obsidian/plugins/periodic-notes/data.json",
            )));
        }

        let mut mappings = Vec::new();
        let mut skipped = Vec::new();
        let daily_path = importer_source_path(paths, ".obsidian/daily-notes.json");
        if daily_path.exists() {
            let raw = serde_json::from_str::<Value>(&fs::read_to_string(&daily_path)?)?;
            let (daily, _, daily_skipped) = tolerant_plugin_config_for_roots::<
                ObsidianDailyNotesConfig,
            >(&raw, ["folder", "format", "template"])?;
            skipped.extend(daily_skipped.into_iter().map(|item| ImportSkippedSetting {
                source: format!("daily-notes.{}", item.source),
                reason: item.reason,
            }));
            mappings.extend(periodic_daily_notes_import_mappings(&daily)?);
        }

        let periodic_path =
            importer_source_path(paths, ".obsidian/plugins/periodic-notes/data.json");
        if periodic_path.exists() {
            let raw = serde_json::from_str::<Value>(&fs::read_to_string(&periodic_path)?)?;
            let (periodic, _, periodic_skipped) =
                tolerant_plugin_config_for_roots::<ObsidianPeriodicNotesConfig>(
                    &raw,
                    [
                        "daily",
                        "weekly",
                        "monthly",
                        "quarterly",
                        "yearly",
                        "calendarSets",
                        "activeCalendarSet",
                        "weekStart",
                    ],
                )?;
            skipped.extend(periodic_skipped);
            if let Some(active) = periodic.active_calendar_set.as_deref() {
                if !periodic
                    .calendar_sets
                    .iter()
                    .any(|calendar| calendar.id.as_deref() == Some(active))
                {
                    skipped.push(ImportSkippedSetting {
                        source: "activeCalendarSet".to_string(),
                        reason: format!(
                            "calendar set `{active}` was not found; imported the first calendar set"
                        ),
                    });
                }
            }
            mappings.extend(periodic_plugin_import_mappings(&periodic)?);
        }

        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_paths[0].clone(),
            source_paths,
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

impl PluginImporter for TaskNotesImporter {
    fn name(&self) -> &'static str {
        "tasknotes"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian TaskNotes plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/tasknotes/data.json",
        )]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }

        let source = fs::read_to_string(&source_path)?;
        let raw = serde_json::from_str::<Value>(&source)?;
        let schema_mappings = tasknotes_config_import_mappings(&imported_tasknotes_config(
            ObsidianTaskNotesConfig::default(),
        ))?;
        let (obsidian, accepted, mut skipped) =
            tolerant_plugin_config::<ObsidianTaskNotesConfig>(&raw, &schema_mappings)?;
        let imported_tasknotes = imported_tasknotes_config(obsidian);
        let mut mappings = tasknotes_config_import_mappings(&imported_tasknotes)?;
        retain_present_mappings(&accepted, &mut mappings);
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        let migration = tasknotes_migrate_view_files(paths, &raw, dry_run)?;
        let mdbase_migration = tasknotes_migrate_mdbase_assets(paths, &raw, dry_run)?;
        report.source_paths.extend(migration.source_paths);
        report.source_paths.extend(mdbase_migration.source_paths);
        report.source_paths.sort();
        report.source_paths.dedup();
        report.migrated_files = migration.migrated_files;
        report
            .migrated_files
            .extend(mdbase_migration.migrated_files);
        report.skipped.append(&mut skipped);
        report.skipped.extend(tasknotes_skipped_settings(&raw));
        report.skipped.extend(migration.skipped);
        report.skipped.extend(mdbase_migration.skipped);
        if report
            .migrated_files
            .iter()
            .any(|file| matches!(file.action, ImportMigratedFileAction::Copy))
        {
            report.updated = true;
        }
        Ok(report)
    }
}

impl PluginImporter for CoreImporter {
    fn name(&self) -> &'static str {
        "core"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian core settings"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![
            importer_source_path(paths, ".obsidian/app.json"),
            importer_source_path(paths, ".obsidian/templates.json"),
            importer_source_path(paths, ".obsidian/types.json"),
        ]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_root = paths.vault_root().join(".obsidian");
        let source_paths = self
            .source_paths(paths)
            .into_iter()
            .filter(|path| path.exists())
            .collect::<Vec<_>>();
        if source_paths.is_empty() {
            return Err(ConfigImportError::MissingSource(source_root));
        }

        let (settings, skipped) = core_import_settings(paths)?;
        let mut report = apply_import_settings(
            paths,
            self.name(),
            paths.vault_root().join(".obsidian"),
            source_paths,
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

impl PluginImporter for DataviewImporter {
    fn name(&self) -> &'static str {
        "dataview"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian Dataview plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/dataview/data.json",
        )]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }

        let mut raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        canonicalize_alias(&mut raw, "displayResultCount", &["showResultCount"]);
        canonicalize_alias(&mut raw, "primaryColumnName", &["tableIdColumnName"]);
        canonicalize_alias(&mut raw, "groupColumnName", &["tableGroupColumnName"]);
        let schema_mappings = dataview_config_import_mappings(&imported_dataview_config(
            ObsidianDataviewConfig::default(),
        ))?;
        let (obsidian, accepted, skipped) =
            tolerant_plugin_config::<ObsidianDataviewConfig>(&raw, &schema_mappings)?;
        let imported_dataview = imported_dataview_config(obsidian);
        let mut mappings = dataview_config_import_mappings(&imported_dataview)?;
        retain_present_mappings(&accepted, &mut mappings);
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

impl PluginImporter for CustomJsImporter {
    fn name(&self) -> &'static str {
        "customjs"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian CustomJS plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/customjs/data.json",
        )]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }

        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let schema_mappings = customjs_config_import_mappings(&ObsidianCustomJsConfig {
            js_files: Some(String::new()),
            js_folder: Some(String::new()),
            startup_script_names: Some(Vec::new()),
            registered_invocable_script_names: Some(Vec::new()),
        })?;
        let (obsidian, accepted, mut skipped) =
            tolerant_plugin_config::<ObsidianCustomJsConfig>(&raw, &schema_mappings)?;
        let mut mappings = customjs_config_import_mappings(&obsidian)?;
        retain_present_mappings(&accepted, &mut mappings);
        if raw.get("rerunStartupScriptsOnFileChange").is_some() {
            skipped.push(ImportSkippedSetting {
                source: "rerunStartupScriptsOnFileChange".to_string(),
                reason: "Vulcan runs startup scripts only on `vulcan plugin customjs startup`"
                    .to_string(),
            });
        }
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

/// `CustomJS` stores `jsFiles` as one comma-separated string; Vulcan keeps a
/// list of the `.js` entries, trimmed and sorted as `CustomJS` loads them.
fn customjs_config_import_mappings(
    obsidian: &ObsidianCustomJsConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let mut mappings = Vec::new();
    if let Some(files) = &obsidian.js_files {
        let mut files = files
            .split(',')
            .map(str::trim)
            // CustomJS compares extensions case-sensitively.
            .filter(|file| {
                #[allow(clippy::case_sensitive_file_extension_comparisons)]
                let is_js = file.ends_with(".js");
                !file.is_empty() && is_js
            })
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>();
        files.sort();
        push_config_import_mapping(&mut mappings, "jsFiles", "customjs.js_files", &files)?;
    }
    if let Some(folder) = &obsidian.js_folder {
        push_config_import_mapping(&mut mappings, "jsFolder", "customjs.js_folder", folder)?;
    }
    if let Some(names) = &obsidian.startup_script_names {
        push_config_import_mapping(
            &mut mappings,
            "startupScriptNames",
            "customjs.startup_scripts",
            names,
        )?;
    }
    if let Some(names) = &obsidian.registered_invocable_script_names {
        push_config_import_mapping(
            &mut mappings,
            "registeredInvocableScriptNames",
            "customjs.invocable_scripts",
            names,
        )?;
    }
    Ok(mappings)
}

/// Meta Bind settings about Obsidian's UI, sync, or developer tooling.
const METABIND_EDITOR_ONLY_SETTINGS: &[&str] = &[
    "devMode",
    "syncInterval",
    "minSyncInterval",
    "maxSyncInterval",
    "firstWeekday",
    "enableEditorRightClickMenu",
    "disableCodeBlockRestrictions",
    "enableSyntaxHighlighting",
];

impl PluginImporter for MetaBindImporter {
    fn name(&self) -> &'static str {
        "metabind"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian Meta Bind plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/obsidian-meta-bind-plugin/data.json",
        )]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let schema_mappings = metabind_config_import_mappings(&ObsidianMetaBindConfig {
            preferred_date_format: Some(String::new()),
            enable_js: Some(false),
            view_field_display_null_as_empty: Some(false),
            ignore_code_block_restrictions: Some(false),
            excluded_folders: Some(Vec::new()),
            input_field_templates: Some(Vec::new()),
            button_templates: Some(Vec::new()),
        })?;
        let (obsidian, accepted, mut skipped) =
            tolerant_plugin_config::<ObsidianMetaBindConfig>(&raw, &schema_mappings)?;
        let mut mappings = metabind_config_import_mappings(&obsidian)?;
        retain_present_mappings(&accepted, &mut mappings);
        for key in METABIND_EDITOR_ONLY_SETTINGS {
            if raw.get(*key).is_some() {
                skipped.push(ImportSkippedSetting {
                    source: (*key).to_string(),
                    reason: "an Obsidian UI or sync setting with no Vulcan equivalent".to_string(),
                });
            }
        }
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

fn metabind_config_import_mappings(
    obsidian: &ObsidianMetaBindConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let mut mappings = Vec::new();
    if let Some(value) = &obsidian.preferred_date_format {
        push_config_import_mapping(
            &mut mappings,
            "preferredDateFormat",
            "metabind.preferred_date_format",
            value,
        )?;
    }
    if let Some(value) = obsidian.enable_js {
        push_config_import_mapping(&mut mappings, "enableJs", "metabind.enable_js", &value)?;
    }
    if let Some(value) = obsidian.view_field_display_null_as_empty {
        push_config_import_mapping(
            &mut mappings,
            "viewFieldDisplayNullAsEmpty",
            "metabind.view_field_display_null_as_empty",
            &value,
        )?;
    }
    if let Some(value) = obsidian.ignore_code_block_restrictions {
        push_config_import_mapping(
            &mut mappings,
            "ignoreCodeBlockRestrictions",
            "metabind.ignore_code_block_restrictions",
            &value,
        )?;
    }
    if let Some(value) = &obsidian.excluded_folders {
        push_config_import_mapping(
            &mut mappings,
            "excludedFolders",
            "metabind.excluded_folders",
            value,
        )?;
    }
    if let Some(value) = &obsidian.input_field_templates {
        push_config_import_mapping(
            &mut mappings,
            "inputFieldTemplates",
            "metabind.input_field_templates",
            value,
        )?;
    }
    if let Some(value) = &obsidian.button_templates {
        push_config_import_mapping(
            &mut mappings,
            "buttonTemplates",
            "metabind.button_templates",
            value,
        )?;
    }
    Ok(mappings)
}

/// Numerals settings that only shape Obsidian's editor and its CSS layout.
const NUMERALS_EDITOR_ONLY_SETTINGS: &[&str] = &[
    "layoutStyle",
    "alternateRowColor",
    "provideSuggestions",
    "suggestionsIncludeMathjsSymbols",
    "enableGreekAutoComplete",
    "provideInlineSuggestions",
];

impl PluginImporter for NumeralsImporter {
    fn name(&self) -> &'static str {
        "numerals"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian Numerals plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/numerals/data.json",
        )]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }

        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let schema_mappings = numerals_config_import_mappings(&numerals_schema())?;
        let (obsidian, accepted, mut skipped) =
            tolerant_plugin_config::<ObsidianNumeralsConfig>(&raw, &schema_mappings)?;
        let mut mappings = numerals_config_import_mappings(&obsidian)?;
        retain_present_mappings(&accepted, &mut mappings);
        // The plugin is installed, so its blocks should render.
        push_config_import_mapping(
            &mut mappings,
            "(plugin installed)",
            "numerals.enabled",
            &true,
        )?;
        for key in NUMERALS_EDITOR_ONLY_SETTINGS {
            if raw.get(*key).is_some() {
                skipped.push(ImportSkippedSetting {
                    source: (*key).to_string(),
                    reason: "an Obsidian editor or layout setting with no Vulcan equivalent"
                        .to_string(),
                });
            }
        }
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

/// Every Numerals setting Vulcan imports, with placeholder values, so the
/// tolerant reader knows which keys map.
fn numerals_schema() -> ObsidianNumeralsConfig {
    let currency = Some(ObsidianNumeralsCurrency::default());
    ObsidianNumeralsConfig {
        result_separator: Some(String::new()),
        default_render_style: Some("Plain".to_string()),
        hide_lines_without_markup_when_emitting: Some(true),
        hide_emitter_markup_in_input: Some(true),
        dollar_symbol_currency: currency.clone(),
        yen_symbol_currency: currency.clone(),
        number_format: Some("System".to_string()),
        currency_precision_mode: Some("currency-standard".to_string()),
        currency_display_mode: Some("code".to_string()),
        custom_currency_decimal_places: Some(2),
        force_process_all_frontmatter: Some(false),
        custom_currency_symbol: Some(currency),
        enable_inline_numerals: Some(true),
        inline_result_trigger: Some(String::new()),
        inline_equation_trigger: Some(String::new()),
        inline_tex_result_trigger: Some(String::new()),
        inline_tex_equation_trigger: Some(String::new()),
        inline_equation_separator: Some(String::new()),
        enable_cross_note_references: Some(true),
    }
}

/// Numerals stores enum names (`Format_PeriodThousands_CommaDecimal`);
/// Vulcan's config uses the plugin's block-directive names.
fn numerals_number_format(name: &str) -> Option<&'static str> {
    Some(match name {
        "System" => "system",
        "Fixed" => "fixed",
        "Exponential" => "exponential",
        "Engineering" => "engineering",
        "Format_CommaThousands_PeriodDecimal" => "comma-period",
        "Format_PeriodThousands_CommaDecimal" => "period-comma",
        "Format_SpaceThousands_CommaDecimal" => "space-comma",
        "Format_Indian" => "indian",
        _ => return None,
    })
}

#[allow(clippy::too_many_lines)] // one mapping per plugin setting
fn numerals_config_import_mappings(
    obsidian: &ObsidianNumeralsConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let mut mappings = Vec::new();
    let mut push = |source: &str, target: &str, value: Value| {
        push_config_import_mapping(&mut mappings, source, target, &value)
    };
    if let Some(value) = &obsidian.result_separator {
        push(
            "resultSeparator",
            "numerals.result_separator",
            serde_json::json!(value),
        )?;
    }
    if let Some(style) = obsidian.default_render_style.as_deref() {
        let style = match style {
            "TeX" => "tex",
            "SyntaxHighlight" => "highlight",
            _ => "plain",
        };
        push(
            "defaultRenderStyle",
            "numerals.render_style",
            serde_json::json!(style),
        )?;
    }
    if let Some(value) = obsidian.hide_lines_without_markup_when_emitting {
        push(
            "hideLinesWithoutMarkupWhenEmitting",
            "numerals.hide_non_emitters",
            serde_json::json!(value),
        )?;
    }
    if let Some(value) = obsidian.hide_emitter_markup_in_input {
        push(
            "hideEmitterMarkupInInput",
            "numerals.hide_emitter_markup",
            serde_json::json!(value),
        )?;
    }
    if let Some(currency) = &obsidian.dollar_symbol_currency {
        push(
            "dollarSymbolCurrency",
            "numerals.dollar_currency",
            serde_json::json!(currency.currency),
        )?;
    }
    if let Some(currency) = &obsidian.yen_symbol_currency {
        push(
            "yenSymbolCurrency",
            "numerals.yen_currency",
            serde_json::json!(currency.currency),
        )?;
    }
    if let Some(format) = obsidian
        .number_format
        .as_deref()
        .and_then(numerals_number_format)
    {
        push(
            "numberFormat",
            "numerals.number_format",
            serde_json::json!(format),
        )?;
    }
    if let Some(mode) = obsidian.currency_precision_mode.as_deref() {
        let mode = if mode == "follow-number-format" {
            "follow-number-format"
        } else {
            "currency-standard"
        };
        push(
            "currencyPrecisionMode",
            "numerals.currency_precision",
            serde_json::json!(mode),
        )?;
    }
    if let Some(mode) = obsidian.currency_display_mode.as_deref() {
        let mode = if mode == "symbol" { "symbol" } else { "code" };
        push(
            "currencyDisplayMode",
            "numerals.currency_display",
            serde_json::json!(mode),
        )?;
    }
    if let Some(places) = obsidian.custom_currency_decimal_places {
        push(
            "customCurrencyDecimalPlaces",
            "numerals.custom_currency_decimal_places",
            serde_json::json!(places.min(20)),
        )?;
    }
    if let Some(value) = obsidian.force_process_all_frontmatter {
        push(
            "forceProcessAllFrontmatter",
            "numerals.force_all_frontmatter",
            serde_json::json!(value),
        )?;
    }
    if let Some(custom) = &obsidian.custom_currency_symbol {
        let custom = custom.clone().unwrap_or_default();
        push(
            "customCurrencySymbol",
            "numerals.custom_currency_symbol",
            serde_json::json!(custom.symbol),
        )?;
        push(
            "customCurrencySymbol",
            "numerals.custom_currency_code",
            serde_json::json!(custom.currency),
        )?;
    }
    if let Some(value) = obsidian.enable_inline_numerals {
        push(
            "enableInlineNumerals",
            "numerals.inline",
            serde_json::json!(value),
        )?;
    }
    for (source, target, value) in [
        (
            "inlineResultTrigger",
            "numerals.inline_result_trigger",
            &obsidian.inline_result_trigger,
        ),
        (
            "inlineEquationTrigger",
            "numerals.inline_equation_trigger",
            &obsidian.inline_equation_trigger,
        ),
        (
            "inlineTexResultTrigger",
            "numerals.inline_tex_result_trigger",
            &obsidian.inline_tex_result_trigger,
        ),
        (
            "inlineTexEquationTrigger",
            "numerals.inline_tex_equation_trigger",
            &obsidian.inline_tex_equation_trigger,
        ),
        (
            "inlineEquationSeparator",
            "numerals.inline_equation_separator",
            &obsidian.inline_equation_separator,
        ),
    ] {
        if let Some(value) = value {
            push(source, target, serde_json::json!(value))?;
        }
    }
    if let Some(value) = obsidian.enable_cross_note_references {
        push(
            "enableCrossNoteReferences",
            "numerals.cross_note_references",
            serde_json::json!(value),
        )?;
    }
    Ok(mappings)
}

impl PluginImporter for FolderNotesImporter {
    fn name(&self) -> &'static str {
        "folder-notes"
    }

    fn display_name(&self) -> &'static str {
        "Obsidian Folder Notes plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/folder-notes/data.json",
        )]
    }

    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        if target == ImportTarget::Local {
            return Err(ConfigImportError::InvalidConfig(
                "Folder Notes conventions are repository-level and must be imported into shared config"
                    .to_string(),
            ));
        }
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let mut skipped = Vec::new();
        let name = match raw.get("folderNoteName") {
            Some(Value::String(name)) => Some(name.clone()),
            Some(_) => {
                skipped.push(ImportSkippedSetting {
                    source: "folderNoteName".to_string(),
                    reason: "unsupported value: expected a string".to_string(),
                });
                None
            }
            None => None,
        };
        let placement = match raw.get("storageLocation") {
            Some(Value::String(value)) if value == "insideFolder" => {
                Some(FolderNotePlacement::Inside)
            }
            Some(Value::String(value)) if value == "parentFolder" => {
                Some(FolderNotePlacement::Outside)
            }
            Some(value) => {
                skipped.push(ImportSkippedSetting {
                    source: "storageLocation".to_string(),
                    reason: format!(
                        "unsupported value: expected `insideFolder` or `parentFolder`, got {value}"
                    ),
                });
                None
            }
            None => None,
        };
        let config = FolderNotesConfig {
            placement: placement.unwrap_or(FolderNotePlacement::Inside),
            name: name
                .clone()
                .unwrap_or_else(|| crate::folder_notes::FOLDER_NAME_TOKEN.to_string()),
        };
        config
            .validate()
            .map_err(ConfigImportError::InvalidConfig)?;
        let mut mappings = Vec::new();
        if let Some(placement) = placement {
            mappings.push(ConfigImportMapping {
                source: "storageLocation".to_string(),
                target: "folder_notes.placement".to_string(),
                value: serde_json::to_value(placement)?,
            });
        }
        if let Some(name) = name {
            mappings.push(ConfigImportMapping {
                source: "folderNoteName".to_string(),
                target: "folder_notes.name".to_string(),
                value: Value::String(name),
            });
        }
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

#[allow(clippy::too_many_lines)]
fn core_import_settings(
    paths: &VaultPaths,
) -> Result<(Vec<ImportSetting>, Vec<ImportSkippedSetting>), ConfigImportError> {
    let app_path = importer_source_path(paths, ".obsidian/app.json");
    let templates_path = importer_source_path(paths, ".obsidian/templates.json");
    let types_path = importer_source_path(paths, ".obsidian/types.json");
    let mut settings = Vec::new();
    let mut skipped = Vec::new();

    if app_path.exists() {
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&app_path)?)?;
        let (app, _, app_skipped) = tolerant_plugin_config_for_roots::<ObsidianAppConfig>(
            &raw,
            [
                "useMarkdownLinks",
                "newLinkFormat",
                "attachmentFolderPath",
                "strictLineBreaks",
            ],
        )?;
        skipped.extend(app_skipped.into_iter().map(|item| ImportSkippedSetting {
            source: format!("app.json.{}", item.source),
            reason: item.reason,
        }));
        if let Some(use_markdown_links) = app.use_markdown_links {
            let link_style = if use_markdown_links {
                LinkStylePreference::Markdown
            } else {
                LinkStylePreference::Wikilink
            };
            import_setting(
                &mut settings,
                "app.json.useMarkdownLinks",
                &["links", "style"],
                &link_style,
            )?;
        }
        if let Some(new_link_format) = app.new_link_format {
            import_setting(
                &mut settings,
                "app.json.newLinkFormat",
                &["links", "resolution"],
                &new_link_format,
            )?;
        }
        if let Some(attachment_folder_path) = app.attachment_folder_path {
            let normalized = normalize_attachment_folder(&attachment_folder_path);
            import_setting(
                &mut settings,
                "app.json.attachmentFolderPath",
                &["links", "attachment_folder"],
                &normalized,
            )?;
        }
        if let Some(strict_line_breaks) = app.strict_line_breaks {
            import_setting(
                &mut settings,
                "app.json.strictLineBreaks",
                &["strict_line_breaks"],
                &strict_line_breaks,
            )?;
        }
    }

    if templates_path.exists() {
        let mut raw = serde_json::from_str::<Value>(&fs::read_to_string(&templates_path)?)?;
        canonicalize_alias(
            &mut raw,
            "folder",
            &["templateFolder", "folderPath", "templateFolderPath"],
        );
        let (templates, _, templates_skipped) = tolerant_plugin_config_for_roots::<
            ObsidianTemplatesConfig,
        >(
            &raw, ["dateFormat", "timeFormat", "folder"]
        )?;
        skipped.extend(
            templates_skipped
                .into_iter()
                .map(|item| ImportSkippedSetting {
                    source: format!("templates.json.{}", item.source),
                    reason: item.reason,
                }),
        );
        if let Some(date_format) = templates.date_format {
            import_setting(
                &mut settings,
                "templates.json.dateFormat",
                &["templates", "date_format"],
                &date_format,
            )?;
        }
        if let Some(time_format) = templates.time_format {
            import_setting(
                &mut settings,
                "templates.json.timeFormat",
                &["templates", "time_format"],
                &time_format,
            )?;
        }
        if let Some(folder) = templates.folder {
            let normalized = normalize_template_path(Some(folder));
            import_setting(
                &mut settings,
                "templates.json.folder",
                &["templates", "obsidian_folder"],
                &normalized,
            )?;
        }
    }

    if types_path.exists() {
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&types_path)?)?;
        let Some(types) = raw.as_object() else {
            return Err(ConfigImportError::InvalidConfig(
                "expected types.json to contain a JSON object".to_string(),
            ));
        };
        for (property, value) in types {
            let value_type = value
                .as_str()
                .or_else(|| value.get("type").and_then(Value::as_str));
            if let Some(value_type) = value_type {
                import_setting_path(
                    &mut settings,
                    "types.json",
                    vec!["property_types".to_string(), property.clone()],
                    &value_type,
                )?;
            } else {
                skipped.push(ImportSkippedSetting {
                    source: format!("types.json.{property}"),
                    reason: "unsupported value: expected a type string or an object with a string `type`"
                        .to_string(),
                });
            }
        }
    }

    Ok((settings, skipped))
}

fn imported_tasks_config(obsidian: ObsidianTasksConfig) -> TasksConfig {
    let mut config = VaultConfig::default();
    apply_obsidian_tasks_defaults(&mut config, obsidian);
    config.tasks
}

fn imported_templater_config(obsidian: ObsidianTemplaterConfig) -> TemplatesConfig {
    let mut config = VaultConfig::default();
    apply_obsidian_templater_defaults(&mut config, obsidian);
    config.templates
}

fn imported_quickadd_config(obsidian: ObsidianQuickAddConfig) -> QuickAddConfig {
    let mut config = VaultConfig::default();
    apply_obsidian_quickadd_defaults(&mut config, obsidian);
    config.quickadd
}

fn imported_dataview_config(obsidian: ObsidianDataviewConfig) -> DataviewConfig {
    let mut config = VaultConfig::default();
    apply_obsidian_dataview_defaults(&mut config, obsidian);
    config.dataview
}

fn imported_tasknotes_config(obsidian: ObsidianTaskNotesConfig) -> TaskNotesConfig {
    let mut config = VaultConfig::default();
    apply_obsidian_tasknotes_defaults(&mut config, obsidian);
    config.tasknotes
}

fn imported_kanban_config(obsidian: ObsidianKanbanConfig) -> KanbanConfig {
    let mut config = VaultConfig::default();
    apply_obsidian_kanban_defaults(&mut config, obsidian);
    config.kanban
}

fn tasks_config_import_mappings(
    config: &TasksConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let status_source = "statusSettings.coreStatuses + statusSettings.customStatuses";
    Ok(vec![
        ConfigImportMapping {
            source: status_source.to_string(),
            target: "tasks.statuses.todo".to_string(),
            value: serde_json::to_value(&config.statuses.todo)?,
        },
        ConfigImportMapping {
            source: status_source.to_string(),
            target: "tasks.statuses.completed".to_string(),
            value: serde_json::to_value(&config.statuses.completed)?,
        },
        ConfigImportMapping {
            source: status_source.to_string(),
            target: "tasks.statuses.in_progress".to_string(),
            value: serde_json::to_value(&config.statuses.in_progress)?,
        },
        ConfigImportMapping {
            source: status_source.to_string(),
            target: "tasks.statuses.cancelled".to_string(),
            value: serde_json::to_value(&config.statuses.cancelled)?,
        },
        ConfigImportMapping {
            source: status_source.to_string(),
            target: "tasks.statuses.non_task".to_string(),
            value: serde_json::to_value(&config.statuses.non_task)?,
        },
        ConfigImportMapping {
            source: status_source.to_string(),
            target: "tasks.statuses.definitions".to_string(),
            value: serde_json::to_value(&config.statuses.definitions)?,
        },
        ConfigImportMapping {
            source: "globalFilter".to_string(),
            target: "tasks.global_filter".to_string(),
            value: serde_json::to_value(&config.global_filter)?,
        },
        ConfigImportMapping {
            source: "globalQuery".to_string(),
            target: "tasks.global_query".to_string(),
            value: serde_json::to_value(&config.global_query)?,
        },
        ConfigImportMapping {
            source: "removeGlobalFilter".to_string(),
            target: "tasks.remove_global_filter".to_string(),
            value: Value::Bool(config.remove_global_filter),
        },
        ConfigImportMapping {
            source: "setCreatedDate".to_string(),
            target: "tasks.set_created_date".to_string(),
            value: Value::Bool(config.set_created_date),
        },
        ConfigImportMapping {
            source: "recurrenceOnCompletion + recurrenceOnNextLine".to_string(),
            target: "tasks.recurrence_on_completion".to_string(),
            value: serde_json::to_value(&config.recurrence_on_completion)?,
        },
    ])
}

fn push_config_import_mapping<T: Serialize>(
    mappings: &mut Vec<ConfigImportMapping>,
    source: &str,
    target: &str,
    value: &T,
) -> Result<(), ConfigImportError> {
    mappings.push(ConfigImportMapping {
        source: source.to_string(),
        target: target.to_string(),
        value: serde_json::to_value(value)?,
    });
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn templater_config_import_mappings(
    config: &TemplatesConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let mut mappings = Vec::new();
    push_config_import_mapping(
        &mut mappings,
        "templates_folder",
        "templates.templater_folder",
        &config.templater_folder,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "command_timeout",
        "templates.command_timeout",
        &config.command_timeout,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "templates_pairs",
        "templates.templates_pairs",
        &config.templates_pairs,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "trigger_on_file_creation",
        "templates.trigger_on_file_creation",
        &config.trigger_on_file_creation,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "trigger_on_file_creation_mode",
        "templates.trigger_on_file_creation_mode",
        &config.trigger_on_file_creation_mode,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "auto_jump_to_cursor",
        "templates.auto_jump_to_cursor",
        &config.auto_jump_to_cursor,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "enable_system_commands",
        "templates.enable_system_commands",
        &config.enable_system_commands,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "shell_path",
        "templates.shell_path",
        &config.shell_path,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "user_scripts_folder",
        "templates.user_scripts_folder",
        &config.user_scripts_folder,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "enable_folder_templates",
        "templates.enable_folder_templates",
        &config.enable_folder_templates,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "folder_templates",
        "templates.folder_templates",
        &config.folder_templates,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "enable_file_templates",
        "templates.enable_file_templates",
        &config.enable_file_templates,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "file_templates",
        "templates.file_templates",
        &config.file_templates,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "ignore_folders_on_creation",
        "templates.ignore_folders_on_creation",
        &config.ignore_folders_on_creation,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "syntax_highlighting",
        "templates.syntax_highlighting",
        &config.syntax_highlighting,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "syntax_highlighting_mobile",
        "templates.syntax_highlighting_mobile",
        &config.syntax_highlighting_mobile,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "enabled_templates_hotkeys",
        "templates.enabled_templates_hotkeys",
        &config.enabled_templates_hotkeys,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "startup_templates",
        "templates.startup_templates",
        &config.startup_templates,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "intellisense_render",
        "templates.intellisense_render",
        &config.intellisense_render,
    )?;
    Ok(mappings)
}

fn quickadd_config_import_mappings(
    config: &QuickAddConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let mut mappings = Vec::new();
    push_config_import_mapping(
        &mut mappings,
        "templateFolderPaths",
        "quickadd.template_folder",
        &config.template_folder,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "globalVariables",
        "quickadd.global_variables",
        &config.global_variables,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "choices[type=Capture]",
        "quickadd.capture_choices",
        &config.capture_choices,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "choices[type=Template]",
        "quickadd.template_choices",
        &config.template_choices,
    )?;
    push_config_import_mapping(&mut mappings, "ai", "quickadd.ai", &config.ai)?;
    Ok(mappings)
}

fn dataview_config_import_mappings(
    config: &DataviewConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let mut mappings = Vec::new();
    push_config_import_mapping(
        &mut mappings,
        "inlineQueryPrefix",
        "dataview.inline_query_prefix",
        &config.inline_query_prefix,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "inlineJsQueryPrefix",
        "dataview.inline_js_query_prefix",
        &config.inline_js_query_prefix,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "enableDataviewJs",
        "dataview.enable_dataview_js",
        &config.enable_dataview_js,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "enableInlineDataviewJs",
        "dataview.enable_inline_dataview_js",
        &config.enable_inline_dataview_js,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCompletionTracking",
        "dataview.task_completion_tracking",
        &config.task_completion_tracking,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCompletionUseEmojiShorthand",
        "dataview.task_completion_use_emoji_shorthand",
        &config.task_completion_use_emoji_shorthand,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCompletionText",
        "dataview.task_completion_text",
        &config.task_completion_text,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "recursiveSubTaskCompletion",
        "dataview.recursive_subtask_completion",
        &config.recursive_subtask_completion,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "displayResultCount",
        "dataview.display_result_count",
        &config.display_result_count,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "defaultDateFormat",
        "dataview.default_date_format",
        &config.default_date_format,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "defaultDateTimeFormat",
        "dataview.default_datetime_format",
        &config.default_datetime_format,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "timezone",
        "dataview.timezone",
        &config.timezone,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "maxRecursiveRenderDepth",
        "dataview.max_recursive_render_depth",
        &config.max_recursive_render_depth,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "primaryColumnName",
        "dataview.primary_column_name",
        &config.primary_column_name,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "groupColumnName",
        "dataview.group_column_name",
        &config.group_column_name,
    )?;
    Ok(mappings)
}

fn quickadd_skipped_settings(raw: &Value) -> Vec<ImportSkippedSetting> {
    let Some(settings) = raw.as_object() else {
        return Vec::new();
    };

    let mut skipped = Vec::new();
    if let Some(choices) = settings.get("choices").and_then(Value::as_array) {
        for (index, choice) in choices.iter().enumerate() {
            let choice_type = choice.get("type").and_then(Value::as_str).unwrap_or("");
            let choice_name = choice
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .or_else(|| choice.get("id").and_then(Value::as_str))
                .unwrap_or("unnamed-choice");
            let source = format!("choices[{index}] ({choice_name})");
            if choice_type.eq_ignore_ascii_case("Macro") {
                skipped.push(ImportSkippedSetting {
                    source,
                    reason: "QuickAdd Macro choices are not imported; migrate them to `vulcan run --script` or shell automation".to_string(),
                });
            } else if choice_type.eq_ignore_ascii_case("Multi") {
                skipped.push(ImportSkippedSetting {
                    source,
                    reason: "QuickAdd Multi choices are not imported; migrate them to a `vulcan run --script` orchestration flow".to_string(),
                });
            } else if !choice_type.is_empty()
                && !choice_type.eq_ignore_ascii_case("Capture")
                && !choice_type.eq_ignore_ascii_case("Template")
            {
                skipped.push(ImportSkippedSetting {
                    source,
                    reason: format!("QuickAdd choice type `{choice_type}` is not supported"),
                });
            }
        }
    }

    if let Some(providers) = settings
        .get("ai")
        .and_then(Value::as_object)
        .and_then(|ai| ai.get("providers"))
        .and_then(Value::as_array)
    {
        for (index, provider) in providers.iter().enumerate() {
            let api_key = provider.get("apiKey").and_then(Value::as_str).unwrap_or("");
            if api_key.trim().is_empty() {
                continue;
            }
            let provider_name = provider
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .unwrap_or("provider");
            let env_name = quickadd_provider_api_key_env(
                provider_name,
                provider.get("apiKeyRef").and_then(Value::as_str),
                Some(api_key),
            )
            .unwrap_or_else(|| "PROVIDER_API_KEY".to_string());
            skipped.push(ImportSkippedSetting {
                source: format!("ai.providers[{index}].apiKey"),
                reason: format!(
                    "stored API keys are not imported; set `{env_name}` in the environment instead"
                ),
            });
        }
    }

    skipped
}

#[allow(clippy::too_many_lines)]
fn tasknotes_config_import_mappings(
    config: &TaskNotesConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let mut mappings = Vec::new();
    push_config_import_mapping(
        &mut mappings,
        "tasksFolder",
        "tasknotes.tasks_folder",
        &config.tasks_folder,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "archiveFolder",
        "tasknotes.archive_folder",
        &config.archive_folder,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskTag",
        "tasknotes.task_tag",
        &config.task_tag,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskIdentificationMethod",
        "tasknotes.identification_method",
        &config.identification_method,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskFilenameFormat",
        "tasknotes.filename_format",
        &config.filename_format,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskPropertyName",
        "tasknotes.task_property_name",
        &config.task_property_name,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskPropertyValue",
        "tasknotes.task_property_value",
        &config.task_property_value,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "excludedFolders",
        "tasknotes.excluded_folders",
        &config.excluded_folders,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "defaultTaskStatus",
        "tasknotes.default_status",
        &config.default_status,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "defaultTaskPriority",
        "tasknotes.default_priority",
        &config.default_priority,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.title",
        "tasknotes.field_mapping.title",
        &config.field_mapping.title,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.status",
        "tasknotes.field_mapping.status",
        &config.field_mapping.status,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.priority",
        "tasknotes.field_mapping.priority",
        &config.field_mapping.priority,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.due",
        "tasknotes.field_mapping.due",
        &config.field_mapping.due,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.scheduled",
        "tasknotes.field_mapping.scheduled",
        &config.field_mapping.scheduled,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.contexts",
        "tasknotes.field_mapping.contexts",
        &config.field_mapping.contexts,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.projects",
        "tasknotes.field_mapping.projects",
        &config.field_mapping.projects,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.timeEstimate",
        "tasknotes.field_mapping.time_estimate",
        &config.field_mapping.time_estimate,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.completedDate",
        "tasknotes.field_mapping.completed_date",
        &config.field_mapping.completed_date,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.dateCreated",
        "tasknotes.field_mapping.date_created",
        &config.field_mapping.date_created,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.dateModified",
        "tasknotes.field_mapping.date_modified",
        &config.field_mapping.date_modified,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.recurrence",
        "tasknotes.field_mapping.recurrence",
        &config.field_mapping.recurrence,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.recurrenceAnchor",
        "tasknotes.field_mapping.recurrence_anchor",
        &config.field_mapping.recurrence_anchor,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.archiveTag",
        "tasknotes.field_mapping.archive_tag",
        &config.field_mapping.archive_tag,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.timeEntries",
        "tasknotes.field_mapping.time_entries",
        &config.field_mapping.time_entries,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.completeInstances",
        "tasknotes.field_mapping.complete_instances",
        &config.field_mapping.complete_instances,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.skippedInstances",
        "tasknotes.field_mapping.skipped_instances",
        &config.field_mapping.skipped_instances,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.recurrenceParent",
        "tasknotes.field_mapping.recurrence_parent",
        &config.field_mapping.recurrence_parent,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.occurrenceDate",
        "tasknotes.field_mapping.occurrence_date",
        &config.field_mapping.occurrence_date,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.recurrenceOriginalDate",
        "tasknotes.field_mapping.recurrence_original_date",
        &config.field_mapping.recurrence_original_date,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.blockedBy",
        "tasknotes.field_mapping.blocked_by",
        &config.field_mapping.blocked_by,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.pomodoros",
        "tasknotes.field_mapping.pomodoros",
        &config.field_mapping.pomodoros,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "fieldMapping.reminders",
        "tasknotes.field_mapping.reminders",
        &config.field_mapping.reminders,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "customStatuses",
        "tasknotes.statuses",
        &config.statuses,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "customPriorities",
        "tasknotes.priorities",
        &config.priorities,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "userFields",
        "tasknotes.user_fields",
        &config.user_fields,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "enableNaturalLanguageInput",
        "tasknotes.enable_natural_language_input",
        &config.enable_natural_language_input,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "nlpDefaultToScheduled",
        "tasknotes.nlp_default_to_scheduled",
        &config.nlp_default_to_scheduled,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "nlpLanguage",
        "tasknotes.nlp_language",
        &config.nlp_language,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "nlpTriggers.triggers",
        "tasknotes.nlp_triggers",
        &config.nlp_triggers,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "pomodoroWorkDuration",
        "tasknotes.pomodoro.work_duration",
        &config.pomodoro.work_duration,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "pomodoroShortBreakDuration",
        "tasknotes.pomodoro.short_break",
        &config.pomodoro.short_break,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "pomodoroLongBreakDuration",
        "tasknotes.pomodoro.long_break",
        &config.pomodoro.long_break,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "pomodoroLongBreakInterval",
        "tasknotes.pomodoro.long_break_interval",
        &config.pomodoro.long_break_interval,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "pomodoroStorageLocation",
        "tasknotes.pomodoro.storage_location",
        &config.pomodoro.storage_location,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCreationDefaults.defaultContexts",
        "tasknotes.task_creation_defaults.default_contexts",
        &config.task_creation_defaults.default_contexts,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCreationDefaults.defaultTags",
        "tasknotes.task_creation_defaults.default_tags",
        &config.task_creation_defaults.default_tags,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCreationDefaults.defaultProjects",
        "tasknotes.task_creation_defaults.default_projects",
        &config.task_creation_defaults.default_projects,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCreationDefaults.defaultTimeEstimate",
        "tasknotes.task_creation_defaults.default_time_estimate",
        &config.task_creation_defaults.default_time_estimate,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCreationDefaults.defaultDueDate",
        "tasknotes.task_creation_defaults.default_due_date",
        &config.task_creation_defaults.default_due_date,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCreationDefaults.defaultScheduledDate",
        "tasknotes.task_creation_defaults.default_scheduled_date",
        &config.task_creation_defaults.default_scheduled_date,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCreationDefaults.defaultRecurrence",
        "tasknotes.task_creation_defaults.default_recurrence",
        &config.task_creation_defaults.default_recurrence,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "taskCreationDefaults.defaultReminders",
        "tasknotes.task_creation_defaults.default_reminders",
        &config.task_creation_defaults.default_reminders,
    )?;
    Ok(mappings)
}

#[derive(Debug, Default)]
pub(super) struct TaskNotesViewMigrationResult {
    pub(super) source_paths: Vec<PathBuf>,
    pub(super) migrated_files: Vec<ImportMigratedFile>,
    pub(super) skipped: Vec<ImportSkippedSetting>,
}

#[derive(Debug, Default)]
pub(super) struct TaskNotesMdbaseMigrationResult {
    source_paths: Vec<PathBuf>,
    pub(super) migrated_files: Vec<ImportMigratedFile>,
    skipped: Vec<ImportSkippedSetting>,
}

struct PlannedTaskNotesMdbaseWrite {
    path: PathBuf,
    before: String,
    after: String,
}

#[allow(clippy::too_many_lines)]
pub(super) fn tasknotes_migrate_mdbase_assets(
    paths: &VaultPaths,
    raw: &Value,
    dry_run: bool,
) -> Result<TaskNotesMdbaseMigrationResult, ConfigImportError> {
    let mut result = TaskNotesMdbaseMigrationResult::default();
    let config_path = paths.vault_root().join("mdbase.yaml");
    if !config_path.is_file() {
        if raw.get("enableMdbaseSpec").and_then(Value::as_bool) == Some(true) {
            result.skipped.push(ImportSkippedSetting {
                source: "enableMdbaseSpec".to_string(),
                reason:
                    "TaskNotes mdbase generation is enabled, but mdbase.yaml has not been generated"
                        .to_string(),
            });
        }
        return Ok(result);
    }

    let config_source = fs::read_to_string(&config_path)?;
    let config_yaml: yaml_serde::Value = yaml_serde::from_str(&config_source)
        .map_err(|error| ConfigImportError::InvalidConfig(error.to_string()))?;
    let config: Value = serde_json::to_value(config_yaml)
        .map_err(|error| ConfigImportError::InvalidConfig(error.to_string()))?;
    let spec_version = config
        .get("spec_version")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !spec_version.starts_with("0.2") && spec_version != "0.3.0" {
        result.skipped.push(ImportSkippedSetting {
            source: "enableMdbaseSpec".to_string(),
            reason: format!(
                "mdbase.yaml declares unsupported spec version `{spec_version}`; no collection assets were changed"
            ),
        });
        return Ok(result);
    }
    let types_folder = config
        .pointer("/settings/types_folder")
        .and_then(Value::as_str)
        .unwrap_or("_types");
    let types_folder = normalize_relative_input_path(
        types_folder,
        RelativePathOptions {
            expected_extension: None,
            append_extension_if_missing: false,
        },
    )
    .map_err(|error| ConfigImportError::InvalidConfig(error.to_string()))?;
    let type_path = paths.vault_root().join(&types_folder).join("task.md");
    if !type_path.is_file() {
        result.skipped.push(ImportSkippedSetting {
            source: "enableMdbaseSpec".to_string(),
            reason: format!(
                "TaskNotes type file `{types_folder}/task.md` was not found; no collection assets were changed"
            ),
        });
        return Ok(result);
    }

    let type_source = fs::read_to_string(&type_path)?;
    let Some(type_migration) = migrate_tasknotes_v02_type(&type_source)
        .map_err(|error| ConfigImportError::InvalidConfig(error.to_string()))?
    else {
        return Ok(result);
    };
    let migrated_config = if spec_version == "0.3.0" {
        config_source.clone()
    } else {
        replace_top_level_yaml_scalar(&config_source, "spec_version", "\"0.3.0\"")?
    };
    validate_mdbase_migration_document("config.schema.json", &migrated_config, false)?;
    validate_mdbase_migration_document(
        "type-file.schema.json",
        &type_migration.rendered_source,
        true,
    )?;

    let plugin_path = paths
        .vault_root()
        .join(".obsidian/plugins/tasknotes/data.json");
    let plugin_source = fs::read_to_string(&plugin_path)?;
    let migrated_plugin = if raw.get("enableMdbaseSpec").and_then(Value::as_bool) == Some(true) {
        disable_tasknotes_mdbase_generator(&plugin_source)?
    } else {
        plugin_source.clone()
    };

    let mut writes = Vec::new();
    push_mdbase_migration_write(
        &mut writes,
        config_path.clone(),
        config_source,
        migrated_config,
    );
    push_mdbase_migration_write(
        &mut writes,
        type_path.clone(),
        type_source,
        type_migration.rendered_source,
    );
    push_mdbase_migration_write(
        &mut writes,
        plugin_path.clone(),
        plugin_source,
        migrated_plugin,
    );
    if !dry_run {
        apply_tasknotes_mdbase_writes(&writes)?;
    }

    result
        .source_paths
        .extend([config_path, type_path, plugin_path]);
    result.migrated_files = writes
        .into_iter()
        .map(|write| ImportMigratedFile {
            source: write.path.clone(),
            target: write.path,
            action: ImportMigratedFileAction::Copy,
        })
        .collect();
    Ok(result)
}

fn push_mdbase_migration_write(
    writes: &mut Vec<PlannedTaskNotesMdbaseWrite>,
    path: PathBuf,
    before: String,
    after: String,
) {
    if before != after {
        writes.push(PlannedTaskNotesMdbaseWrite {
            path,
            before,
            after,
        });
    }
}

fn validate_mdbase_migration_document(
    schema_name: &str,
    source: &str,
    frontmatter: bool,
) -> Result<(), ConfigImportError> {
    let yaml = if frontmatter {
        source
            .strip_prefix("---\n")
            .and_then(|source| source.split_once("\n---"))
            .map(|(yaml, _)| yaml)
            .ok_or_else(|| {
                ConfigImportError::InvalidConfig(
                    "migrated TaskNotes type has invalid frontmatter delimiters".to_string(),
                )
            })?
    } else {
        source
    };
    let value: yaml_serde::Value = yaml_serde::from_str(yaml)
        .map_err(|error| ConfigImportError::InvalidConfig(error.to_string()))?;
    let value = serde_json::to_value(value)
        .map_err(|error| ConfigImportError::InvalidConfig(error.to_string()))?;
    let schema = bundled_mdbase_schema(&format!("{MDBASE_CANONICAL_SCHEMA_BASE}{schema_name}"))
        .expect("bundled mdbase migration schema");
    let schema: Value = serde_json::from_str(schema.json)?;
    let diagnostics = validate_mdbase_schema_value(&schema, &value)
        .map_err(|error| ConfigImportError::InvalidConfig(error.to_string()))?;
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(ConfigImportError::InvalidConfig(format!(
            "migrated TaskNotes asset failed {schema_name}: {}",
            diagnostics
                .iter()
                .map(|diagnostic| format!("{}: {}", diagnostic.code, diagnostic.message))
                .collect::<Vec<_>>()
                .join("; ")
        )))
    }
}

fn replace_top_level_yaml_scalar(
    source: &str,
    key: &str,
    replacement: &str,
) -> Result<String, ConfigImportError> {
    let mut replaced = false;
    let mut output = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        if !replaced && line.starts_with(&format!("{key}:")) {
            output.push_str(key);
            output.push_str(": ");
            output.push_str(replacement);
            output.push('\n');
            replaced = true;
        } else {
            output.push_str(line);
        }
    }
    if replaced {
        Ok(output)
    } else {
        Err(ConfigImportError::InvalidConfig(format!(
            "could not locate top-level `{key}` in mdbase.yaml"
        )))
    }
}

fn disable_tasknotes_mdbase_generator(source: &str) -> Result<String, ConfigImportError> {
    let expression = regex::Regex::new(r#"("enableMdbaseSpec"\s*:\s*)true"#)
        .expect("static regex should compile");
    if expression.find_iter(source).count() != 1 {
        return Err(ConfigImportError::InvalidConfig(
            "could not uniquely disable TaskNotes enableMdbaseSpec setting".to_string(),
        ));
    }
    Ok(expression.replace(source, "${1}false").into_owned())
}

fn apply_tasknotes_mdbase_writes(
    writes: &[PlannedTaskNotesMdbaseWrite],
) -> Result<(), ConfigImportError> {
    let mut staged = Vec::new();
    for write in writes {
        let parent = write.path.parent().ok_or_else(|| {
            ConfigImportError::InvalidConfig(format!(
                "migration target has no parent: {}",
                write.path.display()
            ))
        })?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(write.after.as_bytes())?;
        temporary.as_file().sync_all()?;
        staged.push(temporary);
    }
    for (applied, (write, temporary)) in writes.iter().zip(staged).enumerate() {
        if let Err(error) = temporary.persist(&write.path) {
            for rollback in writes[..applied].iter().rev() {
                let _ = crate::paths::write_file_atomic(&rollback.path, &rollback.before);
            }
            return Err(ConfigImportError::Io(error.error));
        }
    }
    Ok(())
}

fn tasknotes_view_target_path(command: &str) -> Option<&'static str> {
    match command {
        "open-calendar-view" => Some("TaskNotes/Views/mini-calendar-default.base"),
        "open-kanban-view" => Some("TaskNotes/Views/kanban-default.base"),
        "open-tasks-view" => Some("TaskNotes/Views/tasks-default.base"),
        "open-advanced-calendar-view" => Some("TaskNotes/Views/calendar-default.base"),
        "open-agenda-view" => Some("TaskNotes/Views/agenda-default.base"),
        "relationships" | "project-subtasks" => Some("TaskNotes/Views/relationships.base"),
        _ => None,
    }
}

fn tasknotes_command_file_mappings(raw: &Value) -> Vec<(String, String)> {
    let mut mappings = BTreeMap::from([
        (
            "open-calendar-view".to_string(),
            "TaskNotes/Views/mini-calendar-default.base".to_string(),
        ),
        (
            "open-kanban-view".to_string(),
            "TaskNotes/Views/kanban-default.base".to_string(),
        ),
        (
            "open-tasks-view".to_string(),
            "TaskNotes/Views/tasks-default.base".to_string(),
        ),
        (
            "open-advanced-calendar-view".to_string(),
            "TaskNotes/Views/calendar-default.base".to_string(),
        ),
        (
            "open-agenda-view".to_string(),
            "TaskNotes/Views/agenda-default.base".to_string(),
        ),
        (
            "relationships".to_string(),
            "TaskNotes/Views/relationships.base".to_string(),
        ),
    ]);

    if let Some(command_mapping) = raw.get("commandFileMapping").and_then(Value::as_object) {
        for (command, path) in command_mapping {
            if let Some(path) = path.as_str() {
                mappings.insert(command.clone(), path.to_string());
            }
        }
        if !command_mapping.contains_key("relationships") {
            if let Some(path) = command_mapping
                .get("project-subtasks")
                .and_then(Value::as_str)
            {
                mappings.insert("project-subtasks".to_string(), path.to_string());
            }
        }
    }

    mappings.into_iter().collect()
}

fn normalize_tasknotes_import_path(path: &str) -> Result<String, ConfigImportError> {
    normalize_relative_input_path(
        path.trim(),
        RelativePathOptions {
            expected_extension: Some("base"),
            append_extension_if_missing: true,
        },
    )
    .map_err(|error| ConfigImportError::InvalidConfig(error.to_string()))
}

fn normalize_tasknotes_import_source_type(source_type: &str) -> String {
    source_type
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_lowercase())
        .collect()
}

fn supports_tasknotes_import_view_type(view_type: &str) -> bool {
    matches!(
        normalize_tasknotes_import_source_type(view_type).as_str(),
        "table" | "tasknotestasklist" | "tasknoteskanban"
    )
}

fn tasknotes_base_contents_for_vulcan(source: &str, source_type: &str) -> String {
    if normalize_tasknotes_import_source_type(source_type) == "tasknotes" {
        source.to_string()
    } else {
        format!("source: tasknotes\n\n{source}")
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn tasknotes_migrate_view_files(
    paths: &VaultPaths,
    raw: &Value,
    dry_run: bool,
) -> Result<TaskNotesViewMigrationResult, ConfigImportError> {
    let mut result = TaskNotesViewMigrationResult::default();
    let mut source_paths = BTreeSet::new();
    let mut target_sources = BTreeMap::<String, String>::new();
    let explicit_commands = raw
        .get("commandFileMapping")
        .and_then(Value::as_object)
        .map_or_default(|mapping| mapping.keys().cloned().collect::<BTreeSet<_>>());

    for (command, source_path) in tasknotes_command_file_mappings(raw) {
        let Some(target_path) = tasknotes_view_target_path(&command) else {
            continue;
        };
        let source_path = match normalize_tasknotes_import_path(&source_path) {
            Ok(path) => path,
            Err(error) => {
                result.skipped.push(ImportSkippedSetting {
                    source: format!("commandFileMapping.{command}"),
                    reason: error.to_string(),
                });
                continue;
            }
        };

        if let Some(previous_source) =
            target_sources.insert(target_path.to_string(), source_path.clone())
        {
            if previous_source != source_path {
                result.skipped.push(ImportSkippedSetting {
                    source: format!("commandFileMapping.{command}"),
                    reason: format!(
                        "target `{target_path}` already maps to `{previous_source}` during import"
                    ),
                });
                continue;
            }
        }

        let source_absolute = paths.vault_root().join(&source_path);
        if !source_absolute.exists() {
            if explicit_commands.contains(&command) {
                result.skipped.push(ImportSkippedSetting {
                    source: format!("commandFileMapping.{command}"),
                    reason: format!("view file `{source_path}` was not found"),
                });
            }
            continue;
        }
        source_paths.insert(source_absolute.clone());

        let info = match inspect_base_file(paths, &source_path) {
            Ok(info) => info,
            Err(error) => {
                result.skipped.push(ImportSkippedSetting {
                    source: format!("commandFileMapping.{command}"),
                    reason: format!("view file `{source_path}` could not be parsed: {error}"),
                });
                continue;
            }
        };

        if let Some(diagnostic) = info.diagnostics.first() {
            result.skipped.push(ImportSkippedSetting {
                source: format!("commandFileMapping.{command}"),
                reason: format!(
                    "view file `{source_path}` has unsupported syntax: {}",
                    diagnostic.message
                ),
            });
            continue;
        }

        let normalized_source_type = normalize_tasknotes_import_source_type(&info.source_type);
        if !matches!(normalized_source_type.as_str(), "file" | "tasknotes") {
            result.skipped.push(ImportSkippedSetting {
                source: format!("commandFileMapping.{command}"),
                reason: format!(
                    "view file `{source_path}` uses unsupported source type `{}`",
                    info.source_type
                ),
            });
            continue;
        }
        if info.views.is_empty() {
            result.skipped.push(ImportSkippedSetting {
                source: format!("commandFileMapping.{command}"),
                reason: format!("view file `{source_path}` does not define any views"),
            });
            continue;
        }

        let unsupported_view_types = info
            .views
            .iter()
            .filter(|view| !supports_tasknotes_import_view_type(&view.view_type))
            .map(|view| view.view_type.clone())
            .collect::<BTreeSet<_>>();
        if !unsupported_view_types.is_empty() {
            result.skipped.push(ImportSkippedSetting {
                source: format!("commandFileMapping.{command}"),
                reason: format!(
                    "view file `{source_path}` uses unsupported view types: {}",
                    unsupported_view_types
                        .into_iter()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
            continue;
        }

        let source_contents = fs::read_to_string(&source_absolute)?;
        let migrated_contents =
            tasknotes_base_contents_for_vulcan(&source_contents, &info.source_type);
        let target_absolute = paths.vault_root().join(target_path);
        let action = if target_absolute.exists() {
            let existing_contents = fs::read_to_string(&target_absolute)?;
            if existing_contents == migrated_contents {
                ImportMigratedFileAction::ValidateOnly
            } else if source_absolute == target_absolute {
                ImportMigratedFileAction::Copy
            } else {
                result.skipped.push(ImportSkippedSetting {
                    source: format!("commandFileMapping.{command}"),
                    reason: format!(
                        "target `{target_path}` already exists with different contents"
                    ),
                });
                continue;
            }
        } else {
            ImportMigratedFileAction::Copy
        };

        if matches!(action, ImportMigratedFileAction::Copy) && !dry_run {
            if let Some(parent) = target_absolute.parent() {
                fs::create_dir_all(parent)?;
            }
            crate::paths::write_file_atomic(&target_absolute, migrated_contents)?;
        }

        result.migrated_files.push(ImportMigratedFile {
            source: source_absolute,
            target: target_absolute,
            action,
        });
    }

    result.source_paths = source_paths.into_iter().collect();
    Ok(result)
}

#[allow(clippy::too_many_lines)]
pub(super) fn tasknotes_skipped_settings(raw: &Value) -> Vec<ImportSkippedSetting> {
    let Some(settings) = raw.as_object() else {
        return Vec::new();
    };

    let mut skipped = Vec::new();
    if let Some(format) = settings.get("taskFilenameFormat").and_then(Value::as_str) {
        if TaskNotesFilenameFormat::from_tasknotes_setting(format).is_none() {
            skipped.push(ImportSkippedSetting {
                source: "taskFilenameFormat".to_string(),
                reason: format!(
                    "the `{format}` filename format is not yet supported; new task notes are named after their title"
                ),
            });
        }
    }
    push_tasknotes_skipped_group(
        &mut skipped,
        settings,
        &["calendarViewSettings"],
        "calendar view settings are not yet supported",
    );
    push_tasknotes_skipped_group(
        &mut skipped,
        settings,
        &[
            "pomodoroAutoStartBreaks",
            "pomodoroAutoStartWork",
            "pomodoroNotifications",
            "pomodoroSoundEnabled",
            "pomodoroSoundVolume",
            "pomodoroMobileSidebar",
        ],
        "advanced pomodoro automation settings are not yet supported",
    );
    push_tasknotes_skipped_group(
        &mut skipped,
        settings,
        &[
            "moveArchivedTasks",
            "hideIdentifyingTagsInCards",
            "taskOrgFiltersCollapsed",
            "storeTitleInFilename",
            "customFilenameTemplate",
            "enableTaskLinkOverlay",
            "disableOverlayOnAlias",
            "enableInstantTaskConvert",
            "useDefaultsOnInstantConvert",
            "uiLanguage",
            "statusSuggestionTrigger",
            "projectAutosuggest",
            "singleClickAction",
            "doubleClickAction",
            "inlineTaskConvertFolder",
            "disableNoteIndexing",
            "suggestionDebounceMs",
            "recurrenceMigrated",
            "lastSeenVersion",
            "showReleaseNotesOnUpdate",
            "showTrackedTasksInStatusBar",
            "autoStopTimeTrackingOnComplete",
            "autoStopTimeTrackingNotification",
            "showRelationships",
            "relationshipsPosition",
            "showTaskCardInNote",
            "showExpandableSubtasks",
            "subtaskChevronPosition",
            "viewsButtonAlignment",
            "hideCompletedFromOverdue",
            "enableNotifications",
            "notificationType",
            "modalFieldsConfig",
            "enableModalSplitLayout",
            "defaultVisibleProperties",
            "inlineVisibleProperties",
        ],
        "UI and editor settings are not yet supported",
    );
    push_tasknotes_skipped_group(
        &mut skipped,
        settings,
        &["icsIntegration"],
        "ICS integration settings are not yet supported",
    );
    push_tasknotes_skipped_group(
        &mut skipped,
        settings,
        &["enableBases", "autoCreateDefaultBasesFiles"],
        "TaskNotes Bases view integration settings are not yet supported",
    );
    push_tasknotes_skipped_group(
        &mut skipped,
        settings,
        &[
            "enableAPI",
            "apiPort",
            "apiAuthToken",
            "enableMCP",
            "webhooks",
        ],
        "API and webhook settings are not yet supported",
    );
    push_tasknotes_skipped_group(
        &mut skipped,
        settings,
        &[
            "googleOAuthClientId",
            "googleOAuthClientSecret",
            "enableGoogleCalendar",
            "enabledGoogleCalendars",
            "googleCalendarSyncTokens",
            "googleCalendarExport",
        ],
        "Google Calendar integration settings are not yet supported",
    );
    push_tasknotes_skipped_group(
        &mut skipped,
        settings,
        &[
            "microsoftOAuthClientId",
            "microsoftOAuthClientSecret",
            "enableMicrosoftCalendar",
            "enabledMicrosoftCalendars",
            "microsoftCalendarSyncTokens",
        ],
        "Microsoft Calendar integration settings are not yet supported",
    );
    skipped
}

fn push_tasknotes_skipped_group(
    skipped: &mut Vec<ImportSkippedSetting>,
    settings: &serde_json::Map<String, Value>,
    keys: &[&str],
    reason: &str,
) {
    let present = keys
        .iter()
        .filter(|key| settings.contains_key(**key))
        .copied()
        .collect::<Vec<_>>();
    if present.is_empty() {
        return;
    }

    skipped.push(ImportSkippedSetting {
        source: present.join(", "),
        reason: reason.to_string(),
    });
}

#[allow(clippy::too_many_lines)]
fn kanban_config_import_mappings(
    config: &KanbanConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let mut mappings = Vec::new();
    push_config_import_mapping(
        &mut mappings,
        "date-trigger",
        "kanban.date_trigger",
        &config.date_trigger,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "time-trigger",
        "kanban.time_trigger",
        &config.time_trigger,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "date-format",
        "kanban.date_format",
        &config.date_format,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "time-format",
        "kanban.time_format",
        &config.time_format,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "date-display-format",
        "kanban.date_display_format",
        &config.date_display_format,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "date-time-display-format",
        "kanban.date_time_display_format",
        &config.date_time_display_format,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "link-date-to-daily-note",
        "kanban.link_date_to_daily_note",
        &config.link_date_to_daily_note,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "metadata-keys",
        "kanban.metadata_keys",
        &config.metadata_keys,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "archive-with-date",
        "kanban.archive_with_date",
        &config.archive_with_date,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "append-archive-date",
        "kanban.append_archive_date",
        &config.append_archive_date,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "archive-date-format",
        "kanban.archive_date_format",
        &config.archive_date_format,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "archive-date-separator",
        "kanban.archive_date_separator",
        &config.archive_date_separator,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "new-card-insertion-method",
        "kanban.new_card_insertion_method",
        &config.new_card_insertion_method,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "new-line-trigger",
        "kanban.new_line_trigger",
        &config.new_line_trigger,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "new-note-folder",
        "kanban.new_note_folder",
        &config.new_note_folder,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "new-note-template",
        "kanban.new_note_template",
        &config.new_note_template,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "hide-card-count",
        "kanban.hide_card_count",
        &config.hide_card_count,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "hide-tags-in-title",
        "kanban.hide_tags_in_title",
        &config.hide_tags_in_title,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "hide-tags-display",
        "kanban.hide_tags_display",
        &config.hide_tags_display,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "inline-metadata-position",
        "kanban.inline_metadata_position",
        &config.inline_metadata_position,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "lane-width",
        "kanban.lane_width",
        &config.lane_width,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "full-list-lane-width",
        "kanban.full_list_lane_width",
        &config.full_list_lane_width,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "list-collapse",
        "kanban.list_collapse",
        &config.list_collapse,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "max-archive-size",
        "kanban.max_archive_size",
        &config.max_archive_size,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "show-checkboxes",
        "kanban.show_checkboxes",
        &config.show_checkboxes,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "move-dates",
        "kanban.move_dates",
        &config.move_dates,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "move-tags",
        "kanban.move_tags",
        &config.move_tags,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "move-task-metadata",
        "kanban.move_task_metadata",
        &config.move_task_metadata,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "show-add-list",
        "kanban.show_add_list",
        &config.show_add_list,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "show-archive-all",
        "kanban.show_archive_all",
        &config.show_archive_all,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "show-board-settings",
        "kanban.show_board_settings",
        &config.show_board_settings,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "show-relative-date",
        "kanban.show_relative_date",
        &config.show_relative_date,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "show-search",
        "kanban.show_search",
        &config.show_search,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "show-set-view",
        "kanban.show_set_view",
        &config.show_set_view,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "show-view-as-markdown",
        "kanban.show_view_as_markdown",
        &config.show_view_as_markdown,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "date-picker-week-start",
        "kanban.date_picker_week_start",
        &config.date_picker_week_start,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "table-sizing",
        "kanban.table_sizing",
        &config.table_sizing,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "tag-action",
        "kanban.tag_action",
        &config.tag_action,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "tag-colors",
        "kanban.tag_colors",
        &config.tag_colors,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "tag-sort",
        "kanban.tag_sort",
        &config.tag_sort,
    )?;
    push_config_import_mapping(
        &mut mappings,
        "date-colors",
        "kanban.date_colors",
        &config.date_colors,
    )?;
    Ok(mappings)
}

fn periodic_daily_notes_import_mappings(
    config: &ObsidianDailyNotesConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let mut mappings = Vec::new();
    if config.folder.is_some() {
        push_config_import_mapping(
            &mut mappings,
            "daily-notes.folder",
            "periodic.daily.folder",
            &normalize_optional_text(config.folder.clone()).map(normalize_periodic_folder),
        )?;
    }
    if config.format.is_some() {
        push_config_import_mapping(
            &mut mappings,
            "daily-notes.format",
            "periodic.daily.format",
            &normalize_optional_text(config.format.clone()),
        )?;
    }
    if config.template.is_some() {
        push_config_import_mapping(
            &mut mappings,
            "daily-notes.template",
            "periodic.daily.template",
            &normalize_optional_text(config.template.clone()),
        )?;
    }
    Ok(mappings)
}

fn periodic_plugin_import_mappings(
    config: &ObsidianPeriodicNotesConfig,
) -> Result<Vec<ConfigImportMapping>, ConfigImportError> {
    let mut mappings = Vec::new();
    push_periodic_plugin_mappings(&mut mappings, "daily", "daily", config.daily.as_ref(), None)?;
    push_periodic_plugin_mappings(
        &mut mappings,
        "weekly",
        "weekly",
        config.weekly.as_ref(),
        None,
    )?;
    push_periodic_plugin_mappings(
        &mut mappings,
        "monthly",
        "monthly",
        config.monthly.as_ref(),
        None,
    )?;
    push_periodic_plugin_mappings(
        &mut mappings,
        "quarterly",
        "quarterly",
        config.quarterly.as_ref(),
        None,
    )?;
    push_periodic_plugin_mappings(
        &mut mappings,
        "yearly",
        "yearly",
        config.yearly.as_ref(),
        None,
    )?;

    if let Some(calendar) = active_periodic_calendar_set(config) {
        let label = calendar
            .id
            .as_deref()
            .or(calendar.name.as_deref())
            .unwrap_or("active");
        let prefix = format!("calendarSets[{label}]");
        push_periodic_plugin_mappings(
            &mut mappings,
            &format!("{prefix}.day"),
            "daily",
            calendar.day.as_ref(),
            None,
        )?;
        push_periodic_plugin_mappings(
            &mut mappings,
            &format!("{prefix}.week"),
            "weekly",
            calendar.week.as_ref(),
            config.week_start,
        )?;
        push_periodic_plugin_mappings(
            &mut mappings,
            &format!("{prefix}.month"),
            "monthly",
            calendar.month.as_ref(),
            None,
        )?;
        push_periodic_plugin_mappings(
            &mut mappings,
            &format!("{prefix}.quarter"),
            "quarterly",
            calendar.quarter.as_ref(),
            None,
        )?;
        push_periodic_plugin_mappings(
            &mut mappings,
            &format!("{prefix}.year"),
            "yearly",
            calendar.year.as_ref(),
            None,
        )?;
    }
    Ok(mappings)
}

fn active_periodic_calendar_set(
    config: &ObsidianPeriodicNotesConfig,
) -> Option<&ObsidianPeriodicCalendarSet> {
    config
        .active_calendar_set
        .as_deref()
        .and_then(|active| {
            config
                .calendar_sets
                .iter()
                .find(|calendar| calendar.id.as_deref() == Some(active))
        })
        .or_else(|| config.calendar_sets.first())
}

fn push_periodic_plugin_mappings(
    mappings: &mut Vec<ConfigImportMapping>,
    source_prefix: &str,
    period_type: &str,
    config: Option<&ObsidianPeriodicNoteSettings>,
    fallback_start_of_week: Option<PeriodicStartOfWeek>,
) -> Result<(), ConfigImportError> {
    let Some(config) = config else {
        return Ok(());
    };

    if config.enabled.is_some() {
        push_config_import_mapping(
            mappings,
            &format!("{source_prefix}.enabled"),
            &format!("periodic.{period_type}.enabled"),
            &config.enabled,
        )?;
    }
    if config.folder.is_some() {
        push_config_import_mapping(
            mappings,
            &format!("{source_prefix}.folder"),
            &format!("periodic.{period_type}.folder"),
            &normalize_optional_text(config.folder.clone()).map(normalize_periodic_folder),
        )?;
    }
    if config.format.is_some() {
        push_config_import_mapping(
            mappings,
            &format!("{source_prefix}.format"),
            &format!("periodic.{period_type}.format"),
            &normalize_optional_text(config.format.clone()),
        )?;
    }
    if config.template_path.is_some() {
        push_config_import_mapping(
            mappings,
            &format!("{source_prefix}.templatePath"),
            &format!("periodic.{period_type}.template"),
            &normalize_optional_text(config.template_path.clone()),
        )?;
    }
    if config.start_of_week.is_some() || fallback_start_of_week.is_some() {
        let nested_source = format!("{source_prefix}.startOfWeek");
        let source = if config.start_of_week.is_some() {
            nested_source.as_str()
        } else {
            "weekStart"
        };
        push_config_import_mapping(
            mappings,
            source,
            &format!("periodic.{period_type}.start_of_week"),
            &config.start_of_week.or(fallback_start_of_week),
        )?;
    }

    Ok(())
}

fn load_config_value(path: &Path) -> Result<toml::Value, ConfigImportError> {
    if !path.exists() {
        return Ok(toml::Value::Table(toml::map::Map::new()));
    }

    let contents = fs::read_to_string(path)?;
    if contents.trim().is_empty() {
        return Ok(toml::Value::Table(toml::map::Map::new()));
    }

    let value = toml::from_str::<toml::Value>(&contents)?;
    if value.is_table() {
        Ok(value)
    } else {
        Err(ConfigImportError::InvalidConfig(
            "expected .vulcan config file to contain a TOML table".to_string(),
        ))
    }
}

/// Waypoint's `data.json` keys this importer maps; anything else is reported
/// as skipped.
const WAYPOINT_KNOWN_KEYS: [&str; 15] = [
    "waypointFlag",
    "landmarkFlag",
    "stopScanAtFolderNotes",
    "showFolderNotes",
    "showNonMarkdownFiles",
    "foldersOnTop",
    "debugLogging",
    "useWikiLinks",
    "useFrontMatterTitle",
    "showEnclosingNote",
    "folderNoteType",
    "folderNoteFilename",
    "ignorePaths",
    "useSpaces",
    "numSpaces",
];

/// A Waypoint boolean, its Vulcan key, and how its value maps.
type WaypointBoolSetting = (&'static str, &'static str, fn(bool) -> Value);

impl PluginImporter for WaypointImporter {
    fn name(&self) -> &'static str {
        "waypoint"
    }

    fn display_name(&self) -> &'static str {
        "Waypoint plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/waypoint/data.json",
        )]
    }

    #[allow(clippy::too_many_lines)]
    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        if target == ImportTarget::Local {
            return Err(ConfigImportError::InvalidConfig(
                "Waypoint markers and folder-note conventions are repository-level and must be imported into shared config"
                    .to_string(),
            ));
        }
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let Value::Object(raw) = raw else {
            return Err(ConfigImportError::InvalidConfig(
                "Waypoint settings must be a JSON object".to_string(),
            ));
        };
        let mut skipped = Vec::new();
        let mut mappings = Vec::new();
        let mut skip = |source: &str, reason: String| {
            skipped.push(ImportSkippedSetting {
                source: source.to_string(),
                reason,
            });
        };
        let mut map = |source: &str, target: &str, value: Value| {
            mappings.push(ConfigImportMapping {
                source: source.to_string(),
                target: target.to_string(),
                value,
            });
        };

        for (source, target) in [
            ("waypointFlag", "navigation.waypoint_marker"),
            ("landmarkFlag", "navigation.landmark_marker"),
        ] {
            match raw.get(source) {
                Some(Value::String(marker)) => {
                    match crate::navigation::validate_marker(target, marker) {
                        Ok(()) => map(source, target, Value::String(marker.trim().to_string())),
                        Err(reason) => skip(source, format!("unsupported value: {reason}")),
                    }
                }
                Some(value) => skip(
                    source,
                    format!("unsupported value: expected a string, got {value}"),
                ),
                None => {}
            }
        }

        let bool_settings: [WaypointBoolSetting; 7] = [
            ("stopScanAtFolderNotes", "navigation.stop_at", |value| {
                Value::String(if value { "folder_notes" } else { "waypoints" }.to_string())
            }),
            (
                "showFolderNotes",
                "navigation.include_folder_notes",
                Value::Bool,
            ),
            (
                "showNonMarkdownFiles",
                "navigation.include_attachments",
                Value::Bool,
            ),
            ("foldersOnTop", "navigation.folders_first", Value::Bool),
            (
                "showEnclosingNote",
                "navigation.show_enclosing_note",
                Value::Bool,
            ),
            ("useWikiLinks", "navigation.link_style", |value| {
                Value::String(if value { "wikilink" } else { "markdown" }.to_string())
            }),
            ("useFrontMatterTitle", "navigation.label", |value| {
                Value::String(if value { "title" } else { "file_name" }.to_string())
            }),
        ];
        for (source, target, convert) in bool_settings {
            match raw.get(source) {
                Some(Value::Bool(value)) => map(source, target, convert(*value)),
                Some(value) => skip(
                    source,
                    format!("unsupported value: expected true or false, got {value}"),
                ),
                None => {}
            }
        }

        match raw.get("useSpaces") {
            Some(Value::Bool(spaces)) => map(
                "useSpaces",
                "navigation.indent",
                Value::String(if *spaces { "spaces" } else { "tab" }.to_string()),
            ),
            Some(value) => skip(
                "useSpaces",
                format!("unsupported value: expected true or false, got {value}"),
            ),
            None => {}
        }
        match raw.get("numSpaces") {
            Some(Value::Number(width))
                if width
                    .as_u64()
                    .is_some_and(|width| (1..=16).contains(&width)) =>
            {
                map(
                    "numSpaces",
                    "navigation.indent_width",
                    Value::Number(width.clone()),
                );
            }
            Some(value) => skip(
                "numSpaces",
                format!("unsupported value: expected a whole number from 1 to 16, got {value}"),
            ),
            None => {}
        }

        match raw.get("ignorePaths") {
            Some(Value::Array(patterns)) => {
                let mut kept = Vec::new();
                for (index, pattern) in patterns.iter().enumerate() {
                    let source = format!("ignorePaths[{index}]");
                    match pattern {
                        Value::String(pattern) if pattern.is_empty() => {}
                        Value::String(pattern) => match regex::Regex::new(pattern) {
                            Ok(_) => kept.push(Value::String(pattern.clone())),
                            Err(error) => skip(
                                &source,
                                format!(
                                    "unsupported JavaScript regex `{pattern}`: Vulcan's regex syntax rejects it ({error})"
                                ),
                            ),
                        },
                        value => skip(
                            &source,
                            format!("unsupported value: expected a string, got {value}"),
                        ),
                    }
                }
                map("ignorePaths", "navigation.exclude", Value::Array(kept));
            }
            Some(value) => skip(
                "ignorePaths",
                format!("unsupported value: expected a list of regexes, got {value}"),
            ),
            None => {}
        }

        let custom_name = match raw.get("folderNoteFilename") {
            Some(Value::String(name)) if !name.trim().is_empty() => Some(name.trim().to_string()),
            Some(value) => {
                skip(
                    "folderNoteFilename",
                    format!("unsupported value: expected a file name, got {value}"),
                );
                None
            }
            None => None,
        };
        match raw.get("folderNoteType") {
            Some(Value::String(kind)) => {
                let convention = match kind.as_str() {
                    "INSIDE_FOLDER" => {
                        Some(("inside", crate::folder_notes::FOLDER_NAME_TOKEN.to_string()))
                    }
                    "OUTSIDE_FOLDER" => Some((
                        "outside",
                        crate::folder_notes::FOLDER_NAME_TOKEN.to_string(),
                    )),
                    // Waypoint's own default name for custom folder notes.
                    "CUSTOM_FILENAME" => Some((
                        "inside",
                        custom_name.clone().unwrap_or_else(|| "index".to_string()),
                    )),
                    _ => None,
                };
                match convention {
                    Some((placement, name)) => {
                        let candidate = FolderNotesConfig {
                            placement: if placement == "inside" {
                                FolderNotePlacement::Inside
                            } else {
                                FolderNotePlacement::Outside
                            },
                            name: name.clone(),
                        };
                        match candidate.validate() {
                            Ok(()) => {
                                map("folderNoteType", "folder_notes.placement", Value::String(placement.to_string()));
                                map("folderNoteType", "folder_notes.name", Value::String(name));
                            }
                            Err(reason) => skip("folderNoteType", format!("unsupported folder-note convention: {reason}")),
                        }
                    }
                    None => skip(
                        "folderNoteType",
                        format!("unsupported value: expected INSIDE_FOLDER, OUTSIDE_FOLDER, or CUSTOM_FILENAME, got `{kind}`"),
                    ),
                }
                if kind != "CUSTOM_FILENAME" && custom_name.is_some() {
                    skip(
                        "folderNoteFilename",
                        "ignored: Waypoint uses it only with the CUSTOM_FILENAME folder-note type"
                            .to_string(),
                    );
                }
            }
            Some(value) => skip(
                "folderNoteType",
                format!("unsupported value: expected a string, got {value}"),
            ),
            None => {
                if custom_name.is_some() {
                    skip(
                        "folderNoteFilename",
                        "ignored: Waypoint uses it only with the CUSTOM_FILENAME folder-note type"
                            .to_string(),
                    );
                }
            }
        }

        if raw.contains_key("debugLogging") {
            skip(
                "debugLogging",
                "not imported: Waypoint's console logging has no Vulcan equivalent".to_string(),
            );
        }
        for key in raw.keys() {
            if !WAYPOINT_KNOWN_KEYS.contains(&key.as_str()) {
                skip(key, "unknown Waypoint setting".to_string());
            }
        }

        // The markers must still differ once both are applied.
        let mut candidate = load_vault_config(paths).config.navigation;
        for mapping in &mappings {
            match (mapping.target.as_str(), &mapping.value) {
                ("navigation.waypoint_marker", Value::String(marker)) => {
                    candidate.waypoint_marker.clone_from(marker);
                }
                ("navigation.landmark_marker", Value::String(marker)) => {
                    candidate.landmark_marker.clone_from(marker);
                }
                _ => {}
            }
        }
        if candidate.waypoint_marker.trim() == candidate.landmark_marker.trim() {
            return Err(ConfigImportError::InvalidConfig(
                "Waypoint's waypoint and landmark flags must differ".to_string(),
            ));
        }

        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

/// Auto Link Title settings with no Vulcan meaning, and why.
const AUTO_LINK_TITLE_SKIPPED_KEYS: [(&str, &str); 11] = [
    (
        "enhanceDefaultPaste",
        "not imported: paste interception is editor behavior (Phase 14)",
    ),
    (
        "enhanceDropEvents",
        "not imported: drop interception is editor behavior (Phase 14)",
    ),
    (
        "shouldPreserveSelectionAsTitle",
        "not imported: selection-sensitive pasting is editor behavior (Phase 14)",
    ),
    (
        "useBetterPasteId",
        "not imported: Vulcan writes no placeholder while it fetches",
    ),
    (
        "useNewScraper",
        "not imported: Vulcan has one title fetcher, the guarded web fetch",
    ),
    (
        "linkPreviewApiKey",
        "never imported: a credential; Vulcan does not call LinkPreview",
    ),
    (
        "regex",
        "not imported: the plugin's stored regexes are inert",
    ),
    (
        "lineRegex",
        "not imported: the plugin's stored regexes are inert",
    ),
    (
        "linkRegex",
        "not imported: the plugin's stored regexes are inert",
    ),
    (
        "linkLineRegex",
        "not imported: the plugin's stored regexes are inert",
    ),
    (
        "imageRegex",
        "not imported: the plugin's stored regexes are inert",
    ),
];

impl PluginImporter for AutoLinkTitleImporter {
    fn name(&self) -> &'static str {
        "auto-link-title"
    }

    fn display_name(&self) -> &'static str {
        "Auto Link Title plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/obsidian-auto-link-title/data.json",
        )]
    }

    /// Maps `websiteBlacklist` onto `link_titles.exclude` and
    /// `maximumTitleLength` onto `link_titles.max_length`, reviewed against
    /// Auto Link Title 1.5.5 (`zolrath/obsidian-auto-link-title` `6b9da366`).
    /// The plugin matches a blacklist entry anywhere in the URL; a bare host
    /// entry becomes a host exclusion (the host and its subdomains), an
    /// entry with a scheme a URL prefix, and an entry with a path but no
    /// scheme is reported, since no exclusion means the same.
    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let Value::Object(raw) = raw else {
            return Err(ConfigImportError::InvalidConfig(
                "Auto Link Title settings must be a JSON object".to_string(),
            ));
        };
        let mut skipped = Vec::new();
        let mut mappings = Vec::new();
        let mut skip = |source: &str, reason: String| {
            skipped.push(ImportSkippedSetting {
                source: source.to_string(),
                reason,
            });
        };

        match raw.get("websiteBlacklist") {
            Some(Value::String(list)) => {
                let mut exclude = Vec::new();
                let mut lossy = Vec::new();
                for entry in list
                    .split([',', '\n'])
                    .map(str::trim)
                    .filter(|entry| !entry.is_empty())
                {
                    if entry.contains("://") || !entry.contains('/') {
                        exclude.push(Value::String(entry.to_string()));
                    } else {
                        lossy.push(entry);
                    }
                }
                if !lossy.is_empty() {
                    skip(
                        "websiteBlacklist",
                        format!(
                            "not imported: {} (a path without a scheme; add a `https://` URL prefix to `link_titles.exclude` by hand)",
                            lossy.join(", ")
                        ),
                    );
                }
                mappings.push(ConfigImportMapping {
                    source: "websiteBlacklist".to_string(),
                    target: "link_titles.exclude".to_string(),
                    value: Value::Array(exclude),
                });
            }
            Some(value) => skip(
                "websiteBlacklist",
                format!("unsupported value: expected a string, got {value}"),
            ),
            None => {}
        }
        match raw.get("maximumTitleLength") {
            Some(Value::Number(number)) if number.as_u64().is_some() => {
                mappings.push(ConfigImportMapping {
                    source: "maximumTitleLength".to_string(),
                    target: "link_titles.max_length".to_string(),
                    value: Value::Number(number.clone()),
                });
            }
            Some(value) => skip(
                "maximumTitleLength",
                format!("unsupported value: expected a non-negative integer, got {value}"),
            ),
            None => {}
        }
        for (key, reason) in AUTO_LINK_TITLE_SKIPPED_KEYS {
            if raw.contains_key(key) {
                skip(key, reason.to_string());
            }
        }
        for key in raw.keys() {
            if !matches!(key.as_str(), "websiteBlacklist" | "maximumTitleLength")
                && !AUTO_LINK_TITLE_SKIPPED_KEYS
                    .iter()
                    .any(|(known, _)| known == key)
            {
                skip(key, "unknown Auto Link Title setting".to_string());
            }
        }

        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

/// LanguageTool settings with no Vulcan equivalent, each with why.
const LANGUAGETOOL_SKIPPED_KEYS: [(&str, &str); 13] = [
    (
        "apikey",
        "never imported: set `language_check.api_key_env` to the variable holding the key",
    ),
    (
        "apikeySecret",
        "never imported: set `language_check.api_key_env` to the variable holding the key",
    ),
    (
        "endpoint",
        "not imported: Vulcan uses `language_check.endpoint` as the server",
    ),
    (
        "shouldAutoCheck",
        "not imported: Vulcan checks only when `vulcan lint language` runs",
    ),
    (
        "autoCheckDelay",
        "not imported: Vulcan checks only when `vulcan lint language` runs",
    ),
    (
        "synonyms",
        "not imported: synonym lookup is an editor feature",
    ),
    (
        "preferredLanguages",
        "not imported: list the variants in `language_check.preferred_variants`",
    ),
    (
        "syncDictionary",
        "not imported: Vulcan keeps the dictionary in the vault, not the account",
    ),
    (
        "remoteDictionary",
        "not imported: Vulcan keeps the dictionary in the vault, not the account",
    ),
    (
        "pendingDictEdits",
        "not imported: Vulcan keeps the dictionary in the vault, not the account",
    ),
    ("longCheckNotification", "not imported: editor notification"),
    (
        "injectProperties",
        "not imported: Vulcan reads `lt-*` properties through `language_check.property_adapters`",
    ),
    ("debugMode", "not imported: editor logging"),
];

/// Keys the importer maps.
const LANGUAGETOOL_MAPPED_KEYS: [&str; 11] = [
    "serverUrl",
    "username",
    "staticLanguage",
    "motherTongue",
    "languageVariety",
    "pickyMode",
    "enabledRules",
    "disabledRules",
    "enabledCategories",
    "disabledCategories",
    "dictionary",
];

impl PluginImporter for LanguageToolImporter {
    fn name(&self) -> &'static str {
        "languagetool"
    }

    fn display_name(&self) -> &'static str {
        "LanguageTool plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/languagetool/data.json",
        )]
    }

    /// Maps the server, account name, language, variants, mother tongue,
    /// picky mode, rule and category lists, and dictionary onto
    /// `[language_check]`, reviewed against LanguageTool 1.6.0
    /// (`wrenger/obsidian-languagetool` `cdcc8e7b`, `src/settings.ts`). Rule
    /// and category lists may be arrays or the legacy comma-separated
    /// strings, as the plugin's own migration accepts. The API key, legacy
    /// `apikey` or `apikeySecret`, is never imported.
    #[allow(clippy::too_many_lines)]
    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let Value::Object(raw) = raw else {
            return Err(ConfigImportError::InvalidConfig(
                "LanguageTool settings must be a JSON object".to_string(),
            ));
        };
        let mut skipped = Vec::new();
        let mut mappings = Vec::new();
        let mut skip = |source: &str, reason: String| {
            skipped.push(ImportSkippedSetting {
                source: source.to_string(),
                reason,
            });
        };
        let mut map = |source: &str, target: &str, value: Value| {
            mappings.push(ConfigImportMapping {
                source: source.to_string(),
                target: target.to_string(),
                value,
            });
        };

        for (source, target) in [
            ("serverUrl", "language_check.endpoint"),
            ("username", "language_check.username"),
            ("motherTongue", "language_check.mother_tongue"),
        ] {
            match raw.get(source) {
                Some(Value::String(value)) if !value.trim().is_empty() => {
                    let value = value.trim().trim_end_matches('/');
                    if source == "serverUrl"
                        && !(value.starts_with("http://") || value.starts_with("https://"))
                    {
                        skip(
                            source,
                            format!("not imported: `{value}` is not an http(s) URL"),
                        );
                    } else {
                        map(source, target, Value::String(value.to_string()));
                    }
                }
                Some(Value::String(_) | Value::Null) | None => {}
                Some(value) => skip(
                    source,
                    format!("unsupported value: expected a string, got {value}"),
                ),
            }
        }
        match raw.get("staticLanguage") {
            Some(Value::String(language)) => map(
                "staticLanguage",
                "language_check.language",
                Value::String(if language.trim().is_empty() {
                    "auto".to_string()
                } else {
                    language.trim().to_string()
                }),
            ),
            Some(value) => skip(
                "staticLanguage",
                format!("unsupported value: expected a string, got {value}"),
            ),
            None => {}
        }
        match raw.get("languageVariety") {
            Some(Value::Object(varieties)) => {
                let variants = varieties
                    .values()
                    .filter_map(Value::as_str)
                    .filter(|variant| !variant.trim().is_empty())
                    .map(|variant| Value::String(variant.trim().to_string()))
                    .collect();
                map(
                    "languageVariety",
                    "language_check.preferred_variants",
                    Value::Array(variants),
                );
            }
            Some(value) => skip(
                "languageVariety",
                format!("unsupported value: expected an object, got {value}"),
            ),
            None => {}
        }
        match raw.get("pickyMode") {
            Some(Value::Bool(picky)) => {
                map("pickyMode", "language_check.picky", Value::Bool(*picky));
            }
            Some(value) => skip(
                "pickyMode",
                format!("unsupported value: expected a boolean, got {value}"),
            ),
            None => {}
        }
        for (source, target) in [
            ("enabledRules", "language_check.enabled_rules"),
            ("disabledRules", "language_check.disabled_rules"),
            ("enabledCategories", "language_check.enabled_categories"),
            ("disabledCategories", "language_check.disabled_categories"),
            ("dictionary", "language_check.dictionary"),
        ] {
            let items = match raw.get(source) {
                Some(Value::String(list)) if source != "dictionary" => list
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(ToString::to_string)
                    .collect(),
                Some(value) => {
                    skip(
                        source,
                        format!("unsupported value: expected a list, got {value}"),
                    );
                    continue;
                }
                None => continue,
            };
            map(
                source,
                target,
                Value::Array(items.into_iter().map(Value::String).collect()),
            );
        }
        for (key, reason) in LANGUAGETOOL_SKIPPED_KEYS {
            if raw.contains_key(key) {
                skip(key, reason.to_string());
            }
        }
        for key in raw.keys() {
            if !LANGUAGETOOL_MAPPED_KEYS.contains(&key.as_str())
                && !LANGUAGETOOL_SKIPPED_KEYS
                    .iter()
                    .any(|(known, _)| known == key)
            {
                skip(key, "unknown LanguageTool setting".to_string());
            }
        }

        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

/// Local Images Plus settings with no Vulcan equivalent, each with why.
const LOCAL_IMAGES_PLUS_UNMAPPED: [(&str, &str); 25] = [
    ("processCreated", "not imported: Vulcan localizes only when `vulcan assets localize` runs"),
    ("processAll", "not imported: Vulcan localizes only when `vulcan assets localize` runs"),
    ("realTimeUpdate", "not imported: Vulcan never downloads while notes are edited"),
    ("realTimeUpdateInterval", "not imported: Vulcan never downloads while notes are edited"),
    ("showNotifications", "not imported: editor notifications"),
    ("contextMenuDownload", "not imported: editor context menu"),
    ("useCaptions", "not imported: Vulcan keeps each reference's alt text and caption as written"),
    ("pathInTags", "not imported: Vulcan writes paths relative to the note for Markdown and HTML, vault paths for embeds and frontmatter"),
    ("useMarkdownLinkFormat", "not imported: Vulcan keeps each reference's syntax (Markdown, embed, HTML, frontmatter)"),
    ("plainFmPaths", "not imported: Vulcan writes frontmatter values as `\"[[path]]\"` links"),
    ("saveSourceUrl", "not imported: Vulcan does not add source lines to notes"),
    ("convertHtmlToMd", "not imported: Vulcan rewrites HTML images in place"),
    ("downUnknown", "not imported: Vulcan stores only content it recognizes as an image"),
    ("ignoredExt", "not imported: Vulcan stores only content it recognizes as an image"),
    ("includeps", "not imported: Vulcan localizes Markdown notes chosen by a query"),
    ("includepattern", "not imported: Vulcan localizes Markdown notes chosen by a query"),
    ("processCanvas", "not imported: canvas files are not localized"),
    ("removeMediaFolder", "not imported: localization never deletes; attachment folders are not trashed with their notes"),
    ("removeOrphansCompl", "not imported: orphan cleanup is a separate, explicit command"),
    ("PngToJpeg", "not imported: localization stores bytes as downloaded; convert on request with `vulcan assets convert`"),
    ("PngToJpegLocal", "not imported: localization stores bytes as downloaded; convert on request with `vulcan assets convert`"),
    ("JpegQuality", "not imported: localization stores bytes as downloaded; convert on request with `vulcan assets convert`"),
    ("ImgCompressionType", "not imported: localization stores bytes as downloaded; convert on request with `vulcan assets convert`"),
    ("DoNotCreateObsFolder", "not imported: Vulcan creates the configured folder when it writes into it"),
    ("disAddCom", "not imported: editor command"),
];

/// Turns a Local Images Plus `${...}` template into Vulcan's `{...}` one,
/// or names the variable that has no equivalent.
fn local_images_plus_template(template: &str) -> Result<String, String> {
    let pattern = regex::Regex::new(r"\$\{(\w+)(?::(\d+))?\}").expect("template pattern");
    let mut unsupported = None;
    let converted = pattern.replace_all(template, |captures: &regex::Captures<'_>| {
        let length = captures.get(2).map(|length| length.as_str());
        match (&captures[1], length) {
            ("md5", None) => "{hash:32}".to_string(),
            ("md5", Some(length)) => format!("{{hash:{length}}}"),
            ("originalname", None) => "{source}".to_string(),
            ("notename", None) => "{note}".to_string(),
            (name, _) => {
                unsupported.get_or_insert_with(|| format!("${{{name}}}"));
                String::new()
            }
        }
    });
    match unsupported {
        Some(variable) => Err(variable),
        None => Ok(converted.into_owned()),
    }
}

impl PluginImporter for LocalImagesPlusImporter {
    fn name(&self) -> &'static str {
        "local-images-plus"
    }

    fn display_name(&self) -> &'static str {
        "Local Images Plus plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/obsidian-local-images-plus/data.json",
        )]
    }

    #[allow(clippy::too_many_lines)]
    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let Value::Object(raw) = raw else {
            return Err(ConfigImportError::InvalidConfig(
                "Local Images Plus settings must be a JSON object".to_string(),
            ));
        };
        let mut skipped = Vec::new();
        let mut mappings = Vec::new();
        let mut skip = |source: &str, reason: String| {
            skipped.push(ImportSkippedSetting {
                source: source.to_string(),
                reason,
            });
        };
        let mut map = |source: &str, target: &str, value: Value| {
            mappings.push(ConfigImportMapping {
                source: source.to_string(),
                target: target.to_string(),
                value,
            });
        };
        let string = |key: &str| raw.get(key).and_then(Value::as_str);

        // Where attachments go.
        match (string("saveAttE"), string("mediaRootDir")) {
            (Some("obsFolder") | None, _) => {
                if raw.contains_key("mediaRootDir") {
                    skip(
                        "mediaRootDir",
                        "not imported: with \"Copy Obsidian settings\" the attachment folder is links.attachment_folder, which applies while assets.localize.folder is unset".to_string(),
                    );
                }
            }
            (Some(mode @ ("inFolderBelow" | "nextToNoteS")), Some(root)) => {
                match local_images_plus_template(root.trim().trim_matches('/')) {
                    Ok(folder) if folder.split('/').any(|part| part == "..") => skip(
                        "mediaRootDir",
                        "unsupported value: the folder leaves the vault".to_string(),
                    ),
                    Ok(folder) => {
                        let folder = if mode == "nextToNoteS" {
                            format!("./{folder}")
                        } else {
                            folder
                        };
                        map("mediaRootDir", "assets.localize.folder", Value::String(folder));
                    }
                    Err(variable) => skip(
                        "mediaRootDir",
                        format!("unsupported value: Vulcan has no {variable} folder variable"),
                    ),
                }
            }
            (Some(mode @ ("inFolderBelow" | "nextToNoteS")), None) => skip(
                "saveAttE",
                format!("unsupported value: `{mode}` needs mediaRootDir"),
            ),
            (Some(mode), _) => skip(
                "saveAttE",
                format!("unsupported value: expected obsFolder, inFolderBelow, or nextToNoteS, got `{mode}`"),
            ),
        }
        if raw.get("saveAttE").is_some_and(|value| !value.is_string()) {
            skip(
                "saveAttE",
                "unsupported value: expected a string".to_string(),
            );
        }

        // How they are named; older versions only had a boolean.
        let template = match (raw.get("FileNameTemplate"), raw.get("useMD5ForNewAtt")) {
            (Some(Value::String(template)), _) => Some(("FileNameTemplate", template.clone())),
            (Some(value), _) => {
                skip(
                    "FileNameTemplate",
                    format!("unsupported value: expected a string, got {value}"),
                );
                None
            }
            (None, Some(Value::Bool(md5))) => Some((
                "useMD5ForNewAtt",
                if *md5 {
                    "${md5}_MD5"
                } else {
                    "${originalname}"
                }
                .to_string(),
            )),
            _ => None,
        };
        if let Some((source, template)) = template {
            match local_images_plus_template(template.trim()) {
                Ok(name) => match crate::assets::naming::validate_name_template(&name) {
                    Ok(()) => {
                        if name.contains("{hash") {
                            skip(
                                &format!("{source} (hash)"),
                                "note: Vulcan's {hash} is BLAKE3, not MD5, so new names differ from the plugin's; existing files keep theirs".to_string(),
                            );
                        }
                        map(source, "assets.localize.name", Value::String(name));
                    }
                    Err(reason) => skip(source, format!("unsupported value: {reason}")),
                },
                Err(variable) => skip(
                    source,
                    format!("unsupported value: Vulcan has no {variable} name variable"),
                ),
            }
        }

        match raw.get("processFrontmatter") {
            Some(Value::Bool(enabled)) => map(
                "processFrontmatter",
                "assets.localize.frontmatter_fields",
                Value::Array(if *enabled {
                    vec![Value::String("*".to_string())]
                } else {
                    Vec::new()
                }),
            ),
            Some(value) => skip(
                "processFrontmatter",
                format!("unsupported value: expected true or false, got {value}"),
            ),
            None => {}
        }

        match raw.get("tryCount") {
            Some(Value::Number(count))
                if count
                    .as_u64()
                    .is_some_and(|count| (1..=11).contains(&count)) =>
            {
                let retries = count.as_u64().unwrap_or(1) - 1;
                map("tryCount", "assets.localize.retries", Value::from(retries));
            }
            Some(value) => skip(
                "tryCount",
                format!("unsupported value: expected a whole number from 1 to 11, got {value}"),
            ),
            None => {}
        }

        match raw.get("filesizeLimit") {
            Some(Value::Number(limit)) if limit.as_f64() == Some(0.0) => {}
            Some(_) => skip(
                "filesizeLimit",
                "not imported: Vulcan has no lower size limit (assets.localize.max_bytes is an upper one)".to_string(),
            ),
            None => {}
        }

        match raw.get("ExcludedFoldersList") {
            Some(Value::String(list)) => {
                let folders = list
                    .lines()
                    .map(|line| line.trim_matches([' ', '|', '/', '\\']).replace('\\', "/"))
                    .filter(|line| !line.is_empty())
                    .map(Value::String)
                    .collect::<Vec<_>>();
                if !folders.is_empty() {
                    map(
                        "ExcludedFoldersList",
                        "assets.localize.exclude_paths",
                        Value::Array(folders),
                    );
                }
            }
            Some(value) => skip(
                "ExcludedFoldersList",
                format!("unsupported value: expected folder lines, got {value}"),
            ),
            None => {}
        }
        if raw.contains_key("ExcludedFoldersListRegexp") {
            skip(
                "ExcludedFoldersListRegexp",
                "not imported: derived from ExcludedFoldersList".to_string(),
            );
        }

        match raw.get("UrlExcludeRegexps") {
            Some(Value::String(lines)) => {
                let mut patterns = Vec::new();
                for (index, line) in lines
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .enumerate()
                {
                    // The plugin matches case-insensitively.
                    let pattern = format!("(?i){line}");
                    match regex::Regex::new(&pattern) {
                        Ok(_) => patterns.push(Value::String(pattern)),
                        Err(error) => skip(
                            &format!("UrlExcludeRegexps[{index}]"),
                            format!("unsupported JavaScript regex `{line}`: Vulcan's regex syntax rejects it ({error})"),
                        ),
                    }
                }
                if !patterns.is_empty() {
                    map(
                        "UrlExcludeRegexps",
                        "assets.localize.exclude_urls",
                        Value::Array(patterns),
                    );
                }
            }
            Some(value) => skip(
                "UrlExcludeRegexps",
                format!("unsupported value: expected pattern lines, got {value}"),
            ),
            None => {}
        }

        if raw.contains_key("DateFormat") {
            skip(
                "DateFormat",
                "not imported: Vulcan has no ${date} variable".to_string(),
            );
        }
        let handled = [
            "saveAttE",
            "mediaRootDir",
            "FileNameTemplate",
            "useMD5ForNewAtt",
            "processFrontmatter",
            "tryCount",
            "filesizeLimit",
            "ExcludedFoldersList",
            "ExcludedFoldersListRegexp",
            "UrlExcludeRegexps",
            "DateFormat",
        ];
        for key in raw.keys() {
            if handled.contains(&key.as_str()) {
                continue;
            }
            match LOCAL_IMAGES_PLUS_UNMAPPED
                .iter()
                .find(|(name, _)| name == key)
            {
                Some((_, reason)) => skip(key, (*reason).to_string()),
                None => skip(key, "unknown Local Images Plus setting".to_string()),
            }
        }

        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

/// VCF Contacts 2.4.2 `data.json` keys this importer knows; anything else is
/// reported as skipped.
const VCF_CONTACTS_KNOWN_KEYS: [&str; 8] = [
    "contactsFolder",
    "defaultHashtag",
    "processors",
    "syncSelected",
    "syncEnabled",
    "groupInsights",
    "CardDAV",
    "createFieldsKeys",
];

impl PluginImporter for VcfContactsImporter {
    fn name(&self) -> &'static str {
        "vcf-contacts"
    }

    fn display_name(&self) -> &'static str {
        "VCF Contacts plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/vcf-contacts/data.json",
        )]
    }

    #[allow(clippy::too_many_lines)]
    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        if target == ImportTarget::Local {
            return Err(ConfigImportError::InvalidConfig(
                "contact folders and note formats are repository-level and must be imported into shared config"
                    .to_string(),
            ));
        }
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let Value::Object(raw) = raw else {
            return Err(ConfigImportError::InvalidConfig(
                "VCF Contacts settings must be a JSON object".to_string(),
            ));
        };
        let mut skipped = Vec::new();
        let mut mappings = Vec::new();
        let mut skip = |source: &str, reason: String| {
            skipped.push(ImportSkippedSetting {
                source: source.to_string(),
                reason,
            });
        };
        let mut map = |source: &str, target: &str, value: Value| {
            mappings.push(ConfigImportMapping {
                source: source.to_string(),
                target: target.to_string(),
                value,
            });
        };

        // A vault that uses the plugin keeps its notes readable by it.
        map(
            "(note format)",
            "contacts.format",
            Value::String("vcf-contacts".to_string()),
        );
        map(
            "(note format)",
            "contacts.avatars",
            Value::String("keep".to_string()),
        );
        map(
            "(note format)",
            "contacts.notes_heading",
            Value::String("Notes".to_string()),
        );

        match raw.get("contactsFolder") {
            Some(Value::String(folder)) => {
                let folder = folder.trim().trim_matches('/').to_string();
                let candidate = crate::contacts::ContactsConfig {
                    folder: folder.clone(),
                    ..crate::contacts::ContactsConfig::default()
                };
                match candidate.validate() {
                    Ok(()) => map("contactsFolder", "contacts.folder", Value::String(folder)),
                    Err(reason) => skip("contactsFolder", format!("unsupported value: {reason}")),
                }
            }
            Some(value) => skip(
                "contactsFolder",
                format!("unsupported value: expected a folder path, got {value}"),
            ),
            None => {}
        }
        match raw.get("defaultHashtag") {
            Some(Value::String(hashtag)) => {
                let mut words = hashtag.split_whitespace();
                let tag = words
                    .next()
                    .map_or_default(|word| word.trim_start_matches('#').to_string());
                map("defaultHashtag", "contacts.tag", Value::String(tag));
                if words.next().is_some() {
                    skip(
                        "defaultHashtag",
                        "only the first hashtag is imported; contacts carry one tag".to_string(),
                    );
                }
            }
            Some(value) => skip(
                "defaultHashtag",
                format!("unsupported value: expected a hashtag, got {value}"),
            ),
            None => {}
        }
        match raw.get("createFieldsKeys") {
            Some(Value::Array(keys)) => {
                let mut kept = Vec::new();
                for (index, key) in keys.iter().enumerate() {
                    match key {
                        Value::String(key) if !key.trim().is_empty() => {
                            kept.push(Value::String(key.trim().to_string()));
                        }
                        value => skip(
                            &format!("createFieldsKeys[{index}]"),
                            format!("unsupported value: expected a key, got {value}"),
                        ),
                    }
                }
                map(
                    "createFieldsKeys",
                    "contacts.default_fields",
                    Value::Array(kept),
                );
            }
            Some(value) => skip(
                "createFieldsKeys",
                format!("unsupported value: expected a list of keys, got {value}"),
            ),
            None => {}
        }
        match raw.get("processors") {
            Some(Value::Object(processors)) => {
                for (name, value) in processors {
                    let source = format!("processors.{name}");
                    match (name.as_str(), value) {
                        ("UidProcessor", Value::Bool(enabled)) => {
                            map(&source, "contacts.assign_uids", Value::Bool(*enabled));
                        }
                        ("SyncUnknownProcessor", _) => skip(
                            &source,
                            "not imported: it belongs to the plugin's CardDAV synchronization, which Vulcan does not do"
                                .to_string(),
                        ),
                        _ => skip(&source, "unknown VCF Contacts processor".to_string()),
                    }
                }
            }
            Some(value) => skip(
                "processors",
                format!("unsupported value: expected an object, got {value}"),
            ),
            None => {}
        }
        for key in ["syncSelected", "syncEnabled"] {
            if raw.contains_key(key) {
                skip(
                    key,
                    "not imported: read CardDAV address books as contact sources (`[integrations.routes]` with a `carddav` connector)"
                        .to_string(),
                );
            }
        }
        if let Some(carddav) = raw.get("CardDAV") {
            let fields: Vec<String> = carddav
                .as_object()
                .map_or_default(|object| object.keys().cloned().collect());
            for field in fields {
                let reason = if field == "authKey" {
                    "never imported: a credential stays out of shared config".to_string()
                } else {
                    "not imported: read CardDAV address books as contact sources (`[integrations.routes]` with a `carddav` connector)"
                        .to_string()
                };
                skip(&format!("CardDAV.{field}"), reason);
            }
        }
        if raw.contains_key("groupInsights") {
            skip(
                "groupInsights",
                "not imported: the plugin's sidebar grouping has no headless equivalent"
                    .to_string(),
            );
        }
        for key in raw.keys() {
            if !VCF_CONTACTS_KNOWN_KEYS.contains(&key.as_str()) {
                skip(key, "unknown VCF Contacts setting".to_string());
            }
        }

        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

impl PluginImporter for WikilinkTypesImporter {
    fn name(&self) -> &'static str {
        "wikilink-types"
    }

    fn display_name(&self) -> &'static str {
        "Wikilink Types plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/wikilink-types/data.json",
        )]
    }

    /// Reviewed against Wikilink Types 1.0.1 (`src/config.ts`): the plugin
    /// drops a repeated key, and falls back to its default registry when
    /// `relationshipTypes` is missing or any entry is malformed.
    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        if target == ImportTarget::Local {
            return Err(ConfigImportError::InvalidConfig(
                "the relationship registry is repository-level and must be imported into shared config"
                    .to_string(),
            ));
        }
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let Value::Object(raw) = raw else {
            return Err(ConfigImportError::InvalidConfig(
                "Wikilink Types settings must be a JSON object".to_string(),
            ));
        };
        let mut skipped = Vec::new();
        let mut skip = |source: &str, reason: String| {
            skipped.push(ImportSkippedSetting {
                source: source.to_string(),
                reason,
            });
        };

        let authored = raw
            .get("relationshipTypes")
            .and_then(wikilink_types_registry_entries);
        let entries = if let Some(entries) = authored {
            entries
        } else {
            skip(
                "relationshipTypes",
                if raw.contains_key("relationshipTypes") {
                    "malformed: Wikilink Types uses its 24 default types instead, so their keys are imported (labels derived from the keys, descriptions left empty)"
                } else {
                    "missing: Wikilink Types uses its 24 default types, so their keys are imported (labels derived from the keys, descriptions left empty)"
                }
                .to_string(),
            );
            crate::relationships::wikilink_types_default_registry()
        };

        let mut seen = BTreeSet::new();
        let mut kept = Vec::new();
        for (index, entry) in entries.into_iter().enumerate() {
            let source = format!("relationshipTypes[{index}]");
            if let Err(reason) = crate::relationships::validate_relationship_key(&entry.key) {
                skip(&source, format!("rejected: {reason}"));
            } else if !seen.insert(entry.key.to_lowercase()) {
                skip(
                    &source,
                    format!(
                        "rejected: relationship type `{}` is already defined (Wikilink Types keeps the first)",
                        entry.key
                    ),
                );
            } else {
                let mut table = serde_json::Map::new();
                table.insert("key".to_string(), Value::String(entry.key));
                table.insert("label".to_string(), Value::String(entry.label));
                table.insert("description".to_string(), Value::String(entry.description));
                kept.push(Value::Object(table));
            }
        }
        for key in raw.keys() {
            if key != "relationshipTypes" {
                skip(key, "unknown Wikilink Types setting".to_string());
            }
        }

        let mappings = vec![
            ConfigImportMapping {
                source: "relationshipTypes".to_string(),
                target: "relationships.types".to_string(),
                value: Value::Array(kept),
            },
            // The plugin rewrites the frontmatter properties from the
            // annotations on every save: they mirror each other.
            ConfigImportMapping {
                source: "relationshipTypes".to_string(),
                target: "relationships.frontmatter".to_string(),
                value: Value::String("mirror".to_string()),
            },
        ];
        let settings = import_settings_from_mappings(mappings);
        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

/// The registry entries as Wikilink Types reads them, or `None` when the
/// plugin would reject the whole list: not a list, or an entry without a
/// string `key`, `label`, and `description`.
fn wikilink_types_registry_entries(
    value: &Value,
) -> Option<Vec<crate::relationships::RelationshipType>> {
    value
        .as_array()?
        .iter()
        .map(|entry| {
            let text = |field: &str| entry.get(field)?.as_str().map(ToOwned::to_owned);
            Some(crate::relationships::RelationshipType {
                key: text("key")?,
                label: text("label")?,
                description: text("description")?,
            })
        })
        .collect()
}

/// Wayback Archiver profile settings with no Vulcan meaning, and why.
const WAYBACK_ARCHIVER_SKIPPED_PROFILE_KEYS: [(&str, &str); 22] = [
    (
        "pathPatterns",
        "not imported: Vulcan has no folder allowlist; select notes with `vulcan web archive --query` or note arguments, or list the other folders in `exclude_paths`",
    ),
    (
        "wordPatterns",
        "not imported: Vulcan does not filter notes by their text; select notes with `vulcan web archive --query`",
    ),
    (
        "archivePolicies",
        "not imported: Vulcan has no per-URL provider policies; use one profile per provider list",
    ),
    (
        "maxRetries",
        "not imported: retries are device-local; set `web.archive.providers.wayback.retries` in the device config",
    ),
    (
        "maxFreshCaptureWaitSeconds",
        "not imported: capture waits are device-local; set `web.archive.providers.wayback.max_wait_seconds` in the device config",
    ),
    (
        "apiDelay",
        "not imported: Vulcan bounds requests with `concurrency` and `max_urls` instead of a delay",
    ),
    (
        "throttleRetryDelayMs",
        "not imported: Vulcan retries throttled requests itself (`web.archive.providers.wayback.retries`)",
    ),
    (
        "maxThrottleRetries",
        "not imported: Vulcan retries throttled requests itself (`web.archive.providers.wayback.retries`)",
    ),
    (
        "fallbackToLatestSnapshot",
        "not imported: Vulcan always falls back to the next provider and records no snapshot it cannot find",
    ),
    (
        "captureScreenshot",
        "not imported: Vulcan sends no Save Page Now capture options",
    ),
    (
        "captureAll",
        "not imported: Vulcan sends no Save Page Now capture options",
    ),
    (
        "jsBehaviorTimeout",
        "not imported: Vulcan sends no Save Page Now capture options",
    ),
    (
        "forceGet",
        "not imported: Vulcan sends no Save Page Now capture options",
    ),
    (
        "captureOutlinks",
        "not imported: Vulcan sends no Save Page Now capture options",
    ),
    (
        "autoClearFailedLogs",
        "not imported: Vulcan keeps no failed-archive log; the notes are the state",
    ),
    (
        "archiveTodayExperimentalSubmit",
        "not imported: Vulcan never submits to archive.today (a CAPTCHA-guarded browser flow)",
    ),
    (
        "archiveTodaySubmitDelayMs",
        "not imported: Vulcan never submits to archive.today (a CAPTCHA-guarded browser flow)",
    ),
    (
        "archiveTodayPendingPollIntervalMs",
        "not imported: Vulcan never submits to archive.today (a CAPTCHA-guarded browser flow)",
    ),
    (
        "archiveTodayPendingPollBatchSize",
        "not imported: Vulcan never submits to archive.today (a CAPTCHA-guarded browser flow)",
    ),
    (
        "archiveTodayPendingMaxWaitMs",
        "not imported: Vulcan never submits to archive.today (a CAPTCHA-guarded browser flow)",
    ),
    (
        "archiveTodayMaxPendingCount",
        "not imported: Vulcan never submits to archive.today (a CAPTCHA-guarded browser flow)",
    ),
    (
        "manualSaveBatchSize",
        "not imported: Vulcan has no manual-save batches; `max_urls` bounds a run",
    ),
];

/// Wayback Archiver top-level keys other than the profiles, and why they
/// are not imported.
const WAYBACK_ARCHIVER_SKIPPED_KEYS: [(&str, &str); 7] = [
    (
        "spnAccessKey",
        "never imported: a credential; export it as `VULCAN_WAYBACK_ACCESS_KEY`, or name another variable in the device-local `web.archive.providers.wayback.access_key_env`",
    ),
    (
        "spnSecretKey",
        "never imported: a credential; export it as `VULCAN_WAYBACK_SECRET_KEY`, or name another variable in the device-local `web.archive.providers.wayback.secret_key_env`",
    ),
    (
        "spnAccessKeySecretName",
        "not imported: names an Obsidian SecretStorage entry; Vulcan reads the key from an environment variable",
    ),
    (
        "spnSecretKeySecretName",
        "not imported: names an Obsidian SecretStorage entry; Vulcan reads the key from an environment variable",
    ),
    (
        "spnCredentialStorageMode",
        "not imported: Vulcan reads Save Page Now keys from environment variables",
    ),
    (
        "failedArchives",
        "not imported: Vulcan keeps no failed-archive log; rerun `vulcan web archive`",
    ),
    (
        "pendingArchives",
        "not imported: Vulcan never submits to archive.today, so nothing is pending",
    ),
];

impl PluginImporter for WaybackArchiverImporter {
    fn name(&self) -> &'static str {
        "wayback-archiver"
    }

    fn display_name(&self) -> &'static str {
        "Wayback Archiver plugin"
    }

    fn source_paths(&self, paths: &VaultPaths) -> Vec<PathBuf> {
        vec![importer_source_path(
            paths,
            ".obsidian/plugins/wayback-archiver/data.json",
        )]
    }

    /// Maps each plugin profile onto `web.archive.profiles.<id>` and
    /// `activeProfileId` onto `web.archive.default_profile`, reviewed against
    /// Wayback Archiver 3.1.1 (`ishizueitaro/obsidian-wayback-archiver`
    /// `8f0e35f8`). Only settings present in the profile are written, so
    /// the rest keep Vulcan's defaults. Patterns are case-insensitive
    /// regular expressions in both; one Vulcan's engine rejects is reported
    /// rather than imported. The Save Page Now keys are never imported.
    fn import_with_mode(
        &self,
        paths: &VaultPaths,
        target: ImportTarget,
        dry_run: bool,
    ) -> Result<ConfigImportReport, ConfigImportError> {
        let source_path = self
            .source_paths(paths)
            .into_iter()
            .next()
            .expect("source path");
        if !source_path.exists() {
            return Err(ConfigImportError::MissingSource(source_path));
        }
        let raw = serde_json::from_str::<Value>(&fs::read_to_string(&source_path)?)?;
        let Value::Object(raw) = raw else {
            return Err(ConfigImportError::InvalidConfig(
                "Wayback Archiver settings must be a JSON object".to_string(),
            ));
        };
        let mut settings = Vec::new();
        let mut skipped = Vec::new();

        import_wayback_archiver_profiles(&raw, &mut settings, &mut skipped)?;
        match raw.get("activeProfileId") {
            Some(Value::String(id))
                if raw
                    .get("profiles")
                    .and_then(Value::as_object)
                    .is_some_and(|profiles| profiles.get(id).is_some_and(Value::is_object)) =>
            {
                import_setting(
                    &mut settings,
                    "activeProfileId",
                    &["web", "archive", "default_profile"],
                    id,
                )?;
            }
            Some(value) => skipped.push(ImportSkippedSetting {
                source: "activeProfileId".to_string(),
                reason: format!("not imported: {value} names no imported profile"),
            }),
            None => {}
        }
        for (key, reason) in WAYBACK_ARCHIVER_SKIPPED_KEYS {
            if raw.contains_key(key) {
                skipped.push(ImportSkippedSetting {
                    source: key.to_string(),
                    reason: reason.to_string(),
                });
            }
        }
        for key in raw.keys() {
            if !matches!(key.as_str(), "profiles" | "activeProfileId")
                && !WAYBACK_ARCHIVER_SKIPPED_KEYS
                    .iter()
                    .any(|(known, _)| known == key)
            {
                skipped.push(ImportSkippedSetting {
                    source: key.clone(),
                    reason: "unknown Wayback Archiver setting".to_string(),
                });
            }
        }

        let mut report = apply_import_settings(
            paths,
            self.name(),
            source_path.clone(),
            vec![source_path],
            &settings,
            target,
            dry_run,
        )?;
        report.skipped = skipped;
        Ok(report)
    }
}

/// Imports each Wayback Archiver profile into `web.archive.profiles.<id>`.
fn import_wayback_archiver_profiles(
    raw: &serde_json::Map<String, Value>,
    settings: &mut Vec<ImportSetting>,
    skipped: &mut Vec<ImportSkippedSetting>,
) -> Result<(), ConfigImportError> {
    match raw.get("profiles") {
        Some(Value::Object(profiles)) => {
            for (id, profile) in profiles {
                let source = format!("profiles.{id}");
                let Value::Object(profile) = profile else {
                    skipped.push(ImportSkippedSetting {
                        source,
                        reason: format!("unsupported value: expected an object, got {profile}"),
                    });
                    continue;
                };
                let target = ["web", "archive", "profiles", id.as_str()];
                for (key, value, reason) in wayback_archiver_profile(profile) {
                    let source = format!("{source}.{key}");
                    match (value, reason) {
                        (Some(value), reason) => {
                            let mut path =
                                target.iter().map(ToString::to_string).collect::<Vec<_>>();
                            path.push(key_target(key).to_string());
                            import_setting_path(settings, &source, path, &value)?;
                            if let Some(reason) = reason {
                                skipped.push(ImportSkippedSetting { source, reason });
                            }
                        }
                        (None, Some(reason)) => {
                            skipped.push(ImportSkippedSetting { source, reason });
                        }
                        (None, None) => {}
                    }
                }
            }
        }
        Some(value) => skipped.push(ImportSkippedSetting {
            source: "profiles".to_string(),
            reason: format!("unsupported value: expected an object, got {value}"),
        }),
        None => {}
    }
    Ok(())
}

/// The profile field a Wayback Archiver profile key maps to.
fn key_target(key: &str) -> &'static str {
    match key {
        "archiveLinkMode" => "record",
        "archiveLinkText" => "link_text",
        "dateFormat" => "date_format",
        "ignorePatterns" => "exclude",
        "ignoredDomains" => "exclude_domains",
        "urlPatterns" => "include",
        "substitutionRules" => "substitutions",
        "archiveBareUrls" => "bare_urls",
        "archiveProperties" => "properties",
        "archiveFreshnessDays" => "freshness_days",
        "defaultArchiveProviders" => "providers",
        _ => unreachable!("unmapped Wayback Archiver key {key}"),
    }
}

/// One profile's keys as `(key, imported value, reason reported)`: a value
/// without a reason is imported whole, a reason without a value is skipped,
/// and both is a partial import whose dropped parts the reason names.
fn wayback_archiver_profile(
    profile: &serde_json::Map<String, Value>,
) -> Vec<(&str, Option<Value>, Option<String>)> {
    let mut entries = Vec::new();
    for (key, value) in profile {
        let key = key.as_str();
        let entry = match key {
            "archiveLinkMode" => match value.as_str() {
                Some(mode @ ("append" | "replace")) => (Some(Value::from(mode)), None),
                _ => (
                    None,
                    Some(format!(
                        "unsupported value: expected \"append\" or \"replace\", got {value}"
                    )),
                ),
            },
            "archiveLinkText" => match value {
                Value::String(_) => (Some(value.clone()), None),
                _ => (None, Some(format!("unsupported value: expected a string, got {value}"))),
            },
            "dateFormat" => match value.as_str().map(date_fns_to_strftime) {
                Some(Ok(format)) => (Some(Value::String(format)), None),
                Some(Err(token)) => (
                    None,
                    Some(format!(
                        "not imported: the date-fns token `{token}` has no `strftime` equivalent; set `date_format` by hand"
                    )),
                ),
                None => (None, Some(format!("unsupported value: expected a string, got {value}"))),
            },
            "ignorePatterns" | "urlPatterns" => wayback_archiver_patterns(value),
            "ignoredDomains" => match string_list(value) {
                Some(domains) => (
                    Some(Value::from(
                        domains
                            .into_iter()
                            .map(|domain| domain.trim().to_string())
                            .filter(|domain| !domain.is_empty())
                            .collect::<Vec<_>>(),
                    )),
                    None,
                ),
                None => (
                    None,
                    Some(format!("unsupported value: expected a list of strings, got {value}")),
                ),
            },
            "substitutionRules" => wayback_archiver_substitutions(value),
            "archiveBareUrls" | "archiveProperties" => match value {
                Value::Bool(_) => (Some(value.clone()), None),
                _ => (None, Some(format!("unsupported value: expected a boolean, got {value}"))),
            },
            "archiveFreshnessDays" => match value.as_u64() {
                Some(days) if days <= 36_500 => (Some(Value::from(days)), None),
                _ => (
                    None,
                    Some(format!(
                        "unsupported value: expected a whole number of days from 0 to 36500, got {value}"
                    )),
                ),
            },
            "defaultArchiveProviders" => wayback_archiver_providers(value),
            _ => match WAYBACK_ARCHIVER_SKIPPED_PROFILE_KEYS
                .iter()
                .find(|(known, _)| *known == key)
            {
                Some((_, reason)) => (None, Some((*reason).to_string())),
                None => (None, Some("unknown Wayback Archiver setting".to_string())),
            },
        };
        entries.push((key, entry.0, entry.1));
    }
    entries
}

fn string_list(value: &Value) -> Option<Vec<&str>> {
    value
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()
}

/// The plugin tests each pattern as a case-insensitive regular expression
/// (falling back to a substring for one JavaScript rejects); Vulcan tests
/// the same, so a pattern Vulcan's engine accepts carries over unchanged.
fn wayback_archiver_patterns(value: &Value) -> (Option<Value>, Option<String>) {
    let Some(patterns) = string_list(value) else {
        return (
            None,
            Some(format!(
                "unsupported value: expected a list of strings, got {value}"
            )),
        );
    };
    let (accepted, rejected): (Vec<&str>, Vec<&str>) = patterns
        .into_iter()
        .filter(|pattern| !pattern.trim().is_empty())
        .partition(|pattern| regex::Regex::new(&format!("(?i){pattern}")).is_ok());
    let reason = (!rejected.is_empty()).then(|| {
        format!(
            "not imported: {} (not a regular expression Vulcan accepts; rewrite it by hand)",
            rejected.join(", ")
        )
    });
    (Some(Value::from(accepted)), reason)
}

fn wayback_archiver_substitutions(value: &Value) -> (Option<Value>, Option<String>) {
    let Some(rules) = value.as_array() else {
        return (
            None,
            Some(format!("unsupported value: expected a list, got {value}")),
        );
    };
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    for rule in rules {
        let find = rule.get("find").and_then(Value::as_str).unwrap_or_default();
        let replace = rule
            .get("replace")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let regex = rule.get("regex").and_then(Value::as_bool).unwrap_or(false);
        if find.is_empty() {
            // The plugin skips such rules too.
            continue;
        }
        let replace = if regex {
            match js_replacement_to_rust(replace) {
                Some(replace) if regex::Regex::new(find).is_ok() => replace,
                _ => {
                    rejected.push(find.to_string());
                    continue;
                }
            }
        } else {
            replace.to_string()
        };
        accepted.push(serde_json::json!({
            "find": find,
            "replace": replace,
            "regex": regex,
        }));
    }
    let reason = (!rejected.is_empty()).then(|| {
        format!(
            "not imported: the rules finding {} (a pattern or replacement Vulcan's regular expressions do not accept; rewrite them by hand)",
            rejected.join(", ")
        )
    });
    (Some(Value::Array(accepted)), reason)
}

/// A JavaScript `String.replace` replacement in the `regex` crate's syntax:
/// `$1` becomes `${1}` so a following letter does not extend the group name.
/// `$&`, `` $` ``, `$'`, and named groups have no equivalent.
fn js_replacement_to_rust(replace: &str) -> Option<String> {
    let mut result = String::new();
    let mut chars = replace.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '$' {
            result.push(character);
            continue;
        }
        match chars.peek() {
            Some('$') => {
                chars.next();
                result.push_str("$$");
            }
            Some(digit) if digit.is_ascii_digit() => {
                let mut group = String::new();
                while let Some(digit) = chars.peek().filter(|digit| digit.is_ascii_digit()) {
                    group.push(*digit);
                    chars.next();
                }
                result.push_str("${");
                result.push_str(&group);
                result.push('}');
            }
            Some('&' | '`' | '\'' | '<') => return None,
            _ => result.push_str("$$"),
        }
    }
    Some(result)
}

fn wayback_archiver_providers(value: &Value) -> (Option<Value>, Option<String>) {
    let Some(providers) = string_list(value) else {
        return (
            None,
            Some(format!(
                "unsupported value: expected a list of strings, got {value}"
            )),
        );
    };
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    for provider in providers {
        let id = match provider {
            "wayback" => "wayback",
            "archiveToday" => "archive_today",
            other => {
                rejected.push(other);
                continue;
            }
        };
        if !accepted.contains(&id) {
            accepted.push(id);
        }
    }
    let reason = (!rejected.is_empty()).then(|| {
        format!(
            "not imported: {} (Vulcan has adapters for `wayback` and `archive_today` only)",
            rejected.join(", ")
        )
    });
    if accepted.is_empty() {
        return (
            None,
            Some(reason.unwrap_or_else(|| {
                "not imported: an empty list; Vulcan's default `wayback` applies".to_string()
            })),
        );
    }
    (Some(Value::from(accepted)), reason)
}

/// A date-fns format (as Wayback Archiver's `dateFormat` uses) in
/// `strftime` syntax, or the first token with no equivalent.
pub(super) fn date_fns_to_strftime(format: &str) -> Result<String, String> {
    let chars = format.chars().collect::<Vec<_>>();
    let mut result = String::new();
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if character == '\'' {
            // Quoted literal text; `''` is a single quote.
            if chars.get(index + 1) == Some(&'\'') {
                result.push('\'');
                index += 2;
                continue;
            }
            index += 1;
            while index < chars.len() {
                if chars[index] == '\'' {
                    if chars.get(index + 1) == Some(&'\'') {
                        result.push('\'');
                        index += 2;
                        continue;
                    }
                    break;
                }
                push_literal(&mut result, chars[index]);
                index += 1;
            }
            index += 1;
            continue;
        }
        if !character.is_ascii_alphabetic() {
            push_literal(&mut result, character);
            index += 1;
            continue;
        }
        let run = chars[index..]
            .iter()
            .take_while(|next| **next == character)
            .count();
        let token = chars[index..index + run].iter().collect::<String>();
        let converted = match (character, run) {
            ('y', 4) => "%Y",
            ('y', 2) => "%y",
            ('M', 1) => "%-m",
            ('M', 2) => "%m",
            ('M', 3) => "%b",
            ('M', 4) => "%B",
            ('d', 1) => "%-d",
            ('d', 2) => "%d",
            ('E', 1..=3) => "%a",
            ('E', 4) => "%A",
            ('H', 1) => "%-H",
            ('H', 2) => "%H",
            ('h', 1) => "%-I",
            ('h', 2) => "%I",
            ('m', 1) => "%-M",
            ('m', 2) => "%M",
            ('s', 1) => "%-S",
            ('s', 2) => "%S",
            ('a', 1..=3) => "%p",
            _ => return Err(token),
        };
        result.push_str(converted);
        index += run;
    }
    Ok(result)
}

fn push_literal(result: &mut String, character: char) {
    if character == '%' {
        result.push_str("%%");
    } else {
        result.push(character);
    }
}
