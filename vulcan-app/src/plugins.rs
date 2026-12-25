use crate::config::{load_config_file_toml, set_config_toml_value};
use crate::mdbase::mdbase_js_mutation_committer;
use crate::tools::build_custom_tool_js_registry;
use crate::{trust, AppError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use vulcan_core::Verbosity;
use vulcan_core::{
    ensure_vulcan_dir, evaluate_dataview_js_with_options, load_vault_config,
    resolve_permission_profile, validate_vulcan_overrides_toml, DataviewJsEvalOptions,
    DataviewJsResult, JsRuntimeSandbox, PluginEvent, PluginRegistration, VaultPaths,
};

const PLUGINS_DIR: &str = ".vulcan/plugins";
/// Device-local record of each plugin's last post-hook failure, in the
/// vault's operational state directory.
const PLUGIN_FAILURES_FILE: &str = "plugin-failures.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[allow(clippy::struct_excessive_bools)] // a report: each flag is one fact
pub struct PluginDescriptor {
    pub name: String,
    pub path: PathBuf,
    pub exists: bool,
    pub registered: bool,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<PluginEvent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<JsRuntimeSandbox>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `on_source_change` also runs for baseline deltas.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub source_change_baseline: bool,
    /// The plugin's most recent post-hook failure on this device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<PluginFailure>,
}

/// A post hook that threw: post hooks never undo or retry what triggered
/// them, so the failure is kept for `vulcan plugin list` instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginFailure {
    /// The handler that failed, such as `on_source_change`.
    pub event: String,
    pub message: String,
    /// RFC 3339 UTC.
    pub at: String,
}

/// What became of one plugin's hook for an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginHookOutcome {
    pub plugin: String,
    pub status: PluginHookStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginHookStatus {
    Ran,
    Failed,
    /// Not run, with the reason in `message`.
    Skipped,
}

#[derive(Debug, Clone)]
struct ResolvedPlugin {
    descriptor: PluginDescriptor,
    absolute_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginToggleOutcome {
    pub name: String,
    pub enabled: bool,
    pub updated: bool,
    pub registered: bool,
    pub config_path: PathBuf,
    pub path: PathBuf,
}

#[must_use]
pub fn list_plugins(paths: &VaultPaths) -> Vec<PluginDescriptor> {
    let registered = load_vault_config(paths).config.plugins;
    let discovered = discover_plugin_files(paths);
    let mut names = registered.keys().cloned().collect::<Vec<_>>();
    for name in discovered.keys() {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    names.sort();
    let mut failures = plugin_failures(paths);
    names
        .into_iter()
        .map(|name| {
            let registration = registered.get(&name);
            let mut descriptor =
                resolve_plugin_descriptor(paths, &name, registration, discovered.get(&name));
            descriptor.last_failure = failures.remove(&name);
            descriptor
        })
        .collect()
}

#[must_use]
pub fn plugin_default_config_path(name: &str) -> PathBuf {
    PathBuf::from(PLUGINS_DIR).join(format!("{name}.js"))
}

pub fn run_plugin(
    paths: &VaultPaths,
    active_permission_profile: Option<&str>,
    name: &str,
) -> Result<DataviewJsResult, AppError> {
    let plugin = resolve_plugin(paths, name)?;
    require_trusted_plugin_execution(paths, Some(&plugin.descriptor.name))?;
    invoke_plugin(
        paths,
        &plugin,
        active_permission_profile,
        "main",
        &json!({
            "kind": "manual",
            "plugin": plugin.descriptor.name,
        }),
    )
}

pub fn dispatch_plugin_event(
    paths: &VaultPaths,
    active_permission_profile: Option<&str>,
    event: PluginEvent,
    payload: &Value,
    verbosity: Verbosity,
) -> Result<(), AppError> {
    let plugins = list_plugins(paths)
        .into_iter()
        .filter(|plugin| {
            plugin.registered && plugin.enabled && plugin.exists && plugin.events.contains(&event)
        })
        .collect::<Vec<_>>();
    if plugins.is_empty() {
        return Ok(());
    }

    if !trust::is_trusted(paths.vault_root()) {
        let _ = verbosity;
        return Ok(());
    }

    for descriptor in plugins {
        let resolved = resolve_plugin(paths, &descriptor.name)?;
        let result = invoke_plugin(
            paths,
            &resolved,
            active_permission_profile,
            event.handler_name(),
            payload,
        );
        if event.is_blocking() {
            result?;
            continue;
        }
        if let Err(error) = result {
            record_plugin_failure(paths, &descriptor.name, event, &error.to_string());
        }
    }

    Ok(())
}

/// Runs the `on_source_change` post hook of every enabled plugin that
/// registered it, for a change of `source` on the route's owner device.
/// Baseline deltas reach only plugins with `source_change_baseline`. A
/// plugin whose permission profile cannot read the source is skipped, and
/// so is every plugin in an untrusted vault or inside a trusted scheduled
/// run, whose approved digest does not bind plugin scripts. A thrown error
/// is recorded as the plugin's last failure and not retried.
#[must_use]
pub fn dispatch_source_change(
    paths: &VaultPaths,
    source: &str,
    baseline: bool,
    payload: &Value,
) -> Vec<PluginHookOutcome> {
    let event = PluginEvent::OnSourceChange;
    let plugins = list_plugins(paths)
        .into_iter()
        .filter(|plugin| {
            plugin.registered
                && plugin.enabled
                && plugin.exists
                && plugin.events.contains(&event)
                && (!baseline || plugin.source_change_baseline)
        })
        .collect::<Vec<_>>();
    let skipped = |plugin: &PluginDescriptor, message: String| PluginHookOutcome {
        plugin: plugin.name.clone(),
        status: PluginHookStatus::Skipped,
        message: Some(message),
    };
    if !trust::is_trusted(paths.vault_root()) {
        return plugins
            .iter()
            .map(|plugin| {
                skipped(
                    plugin,
                    "plugins require a trusted vault; run `vulcan trust add` first".to_string(),
                )
            })
            .collect();
    }
    if vulcan_core::pinned_files::is_active() {
        return plugins
            .iter()
            .map(|plugin| {
                skipped(
                    plugin,
                    "a trusted scheduled run does not run plugin hooks, since its digest does not bind plugin scripts"
                        .to_string(),
                )
            })
            .collect();
    }
    plugins
        .iter()
        .map(|plugin| {
            if let Some(profile) = plugin.permission_profile.as_deref() {
                match resolve_permission_profile(paths, Some(profile)) {
                    Ok(resolved) if resolved.grant.sources_read.allows(source) => {}
                    Ok(_) => {
                        return skipped(
                            plugin,
                            format!(
                                "permission profile `{profile}` may not read source `{source}`"
                            ),
                        )
                    }
                    Err(error) => return skipped(plugin, error.to_string()),
                }
            }
            let result = resolve_plugin(paths, &plugin.name).and_then(|resolved| {
                invoke_plugin(paths, &resolved, None, event.handler_name(), payload)
            });
            match result {
                Ok(_) => PluginHookOutcome {
                    plugin: plugin.name.clone(),
                    status: PluginHookStatus::Ran,
                    message: None,
                },
                Err(error) => {
                    let message = error.to_string();
                    record_plugin_failure(paths, &plugin.name, event, &message);
                    PluginHookOutcome {
                        plugin: plugin.name.clone(),
                        status: PluginHookStatus::Failed,
                        message: Some(message),
                    }
                }
            }
        })
        .collect()
}

fn plugin_failures_path(paths: &VaultPaths) -> Option<PathBuf> {
    paths
        .operational_state_dir()
        .ok()
        .map(|directory| directory.join(PLUGIN_FAILURES_FILE))
}

fn plugin_failures(paths: &VaultPaths) -> BTreeMap<String, PluginFailure> {
    plugin_failures_path(paths)
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Best effort: a failure that cannot be recorded is still reported by the
/// caller.
fn record_plugin_failure(paths: &VaultPaths, name: &str, event: PluginEvent, message: &str) {
    let Some(path) = plugin_failures_path(paths) else {
        return;
    };
    let mut failures = plugin_failures(paths);
    failures.insert(
        name.to_string(),
        PluginFailure {
            event: event.handler_name().to_string(),
            message: message.to_string(),
            at: jiff::Timestamp::now()
                .strftime("%Y-%m-%dT%H:%M:%SZ")
                .to_string(),
        },
    );
    if let Ok(text) = serde_json::to_string_pretty(&failures) {
        if path
            .parent()
            .is_some_and(|parent| fs::create_dir_all(parent).is_ok())
        {
            let _ = vulcan_core::paths::write_file_atomic(&path, text);
        }
    }
}

pub fn require_trusted_plugin_execution(
    paths: &VaultPaths,
    plugin_name: Option<&str>,
) -> Result<(), AppError> {
    if trust::is_trusted(paths.vault_root()) {
        return Ok(());
    }

    let target = plugin_name.map_or("plugins".to_string(), |name| format!("plugin `{name}`"));
    Err(AppError::operation(format!(
        "{target} require a trusted vault; run `vulcan trust add` first"
    )))
}

pub fn set_plugin_enabled(
    paths: &VaultPaths,
    name: &str,
    enabled: bool,
) -> Result<PluginToggleOutcome, AppError> {
    let config_path = paths.config_file().to_path_buf();
    let created_config = !config_path.exists();
    let existing_contents = fs::read_to_string(&config_path).ok();
    let descriptor = list_plugins(paths)
        .into_iter()
        .find(|plugin| plugin.name == name)
        .unwrap_or_else(|| PluginDescriptor {
            name: name.to_string(),
            path: plugin_default_config_path(name),
            exists: false,
            registered: false,
            enabled: false,
            events: Vec::new(),
            sandbox: None,
            permission_profile: None,
            description: None,
            source_change_baseline: false,
            last_failure: None,
        });

    let mut config_value = load_config_file_toml(&config_path)?;
    set_config_toml_value(
        &mut config_value,
        &["plugins", name, "enabled"],
        toml::Value::Boolean(enabled),
    )?;
    let default_path = plugin_default_config_path(name);
    if !descriptor.registered && descriptor.path != default_path {
        set_config_toml_value(
            &mut config_value,
            &["plugins", name, "path"],
            toml::Value::String(descriptor.path.to_string_lossy().into_owned()),
        )?;
    }

    let rendered = toml::to_string_pretty(&config_value).map_err(AppError::operation)?;
    validate_vulcan_overrides_toml(&rendered).map_err(AppError::operation)?;
    let updated = existing_contents.as_deref() != Some(rendered.as_str());
    if updated {
        ensure_vulcan_dir(paths).map_err(AppError::operation)?;
        vulcan_core::paths::write_file_atomic(&config_path, rendered)
            .map_err(AppError::operation)?;
    }

    Ok(PluginToggleOutcome {
        name: name.to_string(),
        enabled,
        updated,
        registered: descriptor.registered || updated || created_config,
        config_path,
        path: descriptor.path,
    })
}

fn resolve_plugin(paths: &VaultPaths, name: &str) -> Result<ResolvedPlugin, AppError> {
    let registered = load_vault_config(paths).config.plugins;
    let discovered = discover_plugin_files(paths);
    let descriptor =
        resolve_plugin_descriptor(paths, name, registered.get(name), discovered.get(name));
    if !descriptor.exists {
        return Err(AppError::operation(format!(
            "plugin `{name}` was not found at {}",
            descriptor.path.display()
        )));
    }
    let absolute_path =
        absolute_plugin_path(paths, registered.get(name), discovered.get(name), name);
    Ok(ResolvedPlugin {
        descriptor,
        absolute_path,
    })
}

fn invoke_plugin(
    paths: &VaultPaths,
    plugin: &ResolvedPlugin,
    active_permission_profile: Option<&str>,
    handler_name: &str,
    payload: &Value,
) -> Result<DataviewJsResult, AppError> {
    let source = fs::read_to_string(&plugin.absolute_path).map_err(AppError::operation)?;
    let effective_permission_profile =
        effective_plugin_permission_profile(paths, active_permission_profile, &plugin.descriptor)?;
    let runtime_permission_profile = effective_permission_profile.clone();
    let source = build_plugin_invocation_source(
        strip_shebang_line(&source),
        handler_name,
        payload,
        &plugin.descriptor,
    )?;
    evaluate_dataview_js_with_options(
        paths,
        &source,
        current_file_for_plugin(paths, &plugin.absolute_path).as_deref(),
        DataviewJsEvalOptions {
            timeout: None,
            sandbox: plugin.descriptor.sandbox,
            permission_profile: effective_permission_profile,
            mutation_committer: Some(mdbase_js_mutation_committer(
                paths,
                runtime_permission_profile.as_deref(),
                Verbosity::Quiet,
            )),
            tool_registry: Some(build_custom_tool_js_registry(
                paths,
                runtime_permission_profile.as_deref(),
                &format!("plugin.{}.{}", plugin.descriptor.name, handler_name),
            )),
            ..DataviewJsEvalOptions::default()
        },
    )
    .map_err(AppError::operation)
}

fn build_plugin_invocation_source(
    source: &str,
    handler_name: &str,
    payload: &Value,
    descriptor: &PluginDescriptor,
) -> Result<String, AppError> {
    let handler_name = serde_json::to_string(handler_name).map_err(AppError::operation)?;
    let payload = serde_json::to_string(payload).map_err(AppError::operation)?;
    let context = serde_json::to_string(&json!({
        "plugin": {
            "name": descriptor.name,
            "path": descriptor.path,
            "registered": descriptor.registered,
            "enabled": descriptor.enabled,
            "events": descriptor.events,
            "sandbox": descriptor.sandbox,
            "permission_profile": descriptor.permission_profile,
            "description": descriptor.description,
        }
    }))
    .map_err(AppError::operation)?;

    Ok(format!(
        "const __vulcanPluginEvent = {payload};\n\
const __vulcanPluginContext = {context};\n\
{source}\n\
const __vulcanPluginHandlerName = {handler_name};\n\
const __vulcanPluginHandler = globalThis[__vulcanPluginHandlerName];\n\
if (typeof __vulcanPluginHandler !== 'function') {{\n\
  throw new Error(`plugin handler ${{__vulcanPluginHandlerName}} is not defined`);\n\
}}\n\
__vulcanPluginHandler(__vulcanPluginEvent, __vulcanPluginContext);\n"
    ))
}

fn effective_plugin_permission_profile(
    paths: &VaultPaths,
    active_permission_profile: Option<&str>,
    descriptor: &PluginDescriptor,
) -> Result<Option<String>, AppError> {
    match (
        active_permission_profile,
        descriptor.permission_profile.as_deref(),
    ) {
        (None, None) => Ok(None),
        (None, Some(requested)) => {
            resolve_permission_profile(paths, Some(requested)).map_err(AppError::operation)?;
            Ok(Some(requested.to_string()))
        }
        (Some(active), None) => Ok(Some(active.to_string())),
        (Some(active), Some(requested)) => {
            let active_profile =
                resolve_permission_profile(paths, Some(active)).map_err(AppError::operation)?;
            let requested_profile =
                resolve_permission_profile(paths, Some(requested)).map_err(AppError::operation)?;
            if requested_profile.grant.is_subset_of(&active_profile.grant) {
                Ok(Some(requested.to_string()))
            } else {
                Err(AppError::operation(format!(
                    "plugin `{}` requires permission profile `{requested}`, which is broader than active profile `{active}`",
                    descriptor.name
                )))
            }
        }
    }
}

fn current_file_for_plugin(paths: &VaultPaths, absolute_path: &Path) -> Option<String> {
    absolute_path
        .strip_prefix(paths.vault_root())
        .ok()
        .map(path_to_forward_string)
}

fn strip_shebang_line(source: &str) -> &str {
    if let Some(stripped) = source.strip_prefix("#!") {
        stripped
            .split_once('\n')
            .map_or("", |(_, remainder)| remainder)
    } else {
        source
    }
}

fn discover_plugin_files(paths: &VaultPaths) -> BTreeMap<String, PathBuf> {
    let plugin_root = paths.vault_root().join(PLUGINS_DIR);
    let Ok(entries) = fs::read_dir(plugin_root) else {
        return BTreeMap::new();
    };

    let mut discovered = BTreeMap::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("js") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        discovered.insert(name.to_string(), path);
    }
    discovered
}

fn resolve_plugin_descriptor(
    paths: &VaultPaths,
    name: &str,
    registration: Option<&PluginRegistration>,
    discovered_path: Option<&PathBuf>,
) -> PluginDescriptor {
    let absolute_path = absolute_plugin_path(paths, registration, discovered_path, name);
    PluginDescriptor {
        name: name.to_string(),
        path: relativize_plugin_path(paths, &absolute_path),
        exists: absolute_path.is_file(),
        registered: registration.is_some(),
        enabled: registration.is_some_and(|plugin| plugin.enabled),
        events: registration.map_or_default(|plugin| plugin.events.clone()),
        sandbox: registration.and_then(|plugin| plugin.sandbox),
        permission_profile: registration.and_then(|plugin| plugin.permission_profile.clone()),
        description: registration.and_then(|plugin| plugin.description.clone()),
        source_change_baseline: registration.is_some_and(|plugin| plugin.source_change_baseline),
        last_failure: None,
    }
}

fn absolute_plugin_path(
    paths: &VaultPaths,
    registration: Option<&PluginRegistration>,
    discovered_path: Option<&PathBuf>,
    name: &str,
) -> PathBuf {
    if let Some(path) = registration.and_then(|plugin| plugin.path.as_ref()) {
        if path.is_absolute() {
            return path.clone();
        }
        return paths.vault_root().join(path);
    }
    if let Some(path) = discovered_path {
        return path.clone();
    }
    paths.vault_root().join(plugin_default_config_path(name))
}

fn relativize_plugin_path(paths: &VaultPaths, path: &Path) -> PathBuf {
    path.strip_prefix(paths.vault_root())
        .map_or_else(|_| path.to_path_buf(), Path::to_path_buf)
}

fn path_to_forward_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn discovers_js_plugins_from_default_directory() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path();
        fs::create_dir_all(vault_root.join(PLUGINS_DIR)).expect("plugin dir should exist");
        fs::write(
            vault_root.join(PLUGINS_DIR).join("lint.js"),
            "function main() {}",
        )
        .expect("plugin should write");

        let plugins = list_plugins(&VaultPaths::new(vault_root));

        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].name, "lint");
        assert!(!plugins[0].registered);
        assert!(!plugins[0].enabled);
        assert!(plugins[0].exists);
    }

    #[test]
    fn restricted_invocations_reject_broader_plugin_permission_profiles() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path();
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            r#"
[permissions.profiles.agent]
read = "all"
write = { allow = ["folder:Projects/**"] }
refactor = "none"
git = "deny"
network = "deny"
index = "deny"
config = "read"
execute = "allow"
shell = "deny"

[permissions.profiles.readonly]
read = "all"
write = "none"
refactor = "none"
git = "deny"
network = "deny"
index = "deny"
config = "read"
execute = "allow"
shell = "deny"
"#,
        )
        .expect("config should write");
        let paths = VaultPaths::new(vault_root);
        let descriptor = PluginDescriptor {
            name: "lint".to_string(),
            path: plugin_default_config_path("lint"),
            exists: true,
            registered: true,
            enabled: true,
            events: vec![PluginEvent::OnNoteWrite],
            sandbox: Some(JsRuntimeSandbox::Strict),
            permission_profile: Some("agent".to_string()),
            description: None,
            source_change_baseline: false,
            last_failure: None,
        };

        let error = effective_plugin_permission_profile(&paths, Some("readonly"), &descriptor)
            .expect_err("broader profile should fail");
        assert!(
            error
                .to_string()
                .contains("plugin `lint` requires permission profile `agent`"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn restricted_invocations_allow_subset_plugin_permission_profiles() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path();
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            r#"
[permissions.profiles.agent]
read = "all"
write = { allow = ["folder:Projects/**"], deny = ["folder:Projects/Secret/**"] }
refactor = "none"
git = "deny"
network = { allow = true, domains = ["example.com"] }
index = "deny"
config = "read"
execute = "allow"
shell = "deny"
cpu_limit_ms = 5000
memory_limit_mb = 64

[permissions.profiles.plugin]
read = { allow = ["note:Projects/Alpha.md"] }
write = "none"
refactor = "none"
git = "deny"
network = "deny"
index = "deny"
config = "none"
execute = "allow"
shell = "deny"
cpu_limit_ms = 100
memory_limit_mb = 32
"#,
        )
        .expect("config should write");
        let paths = VaultPaths::new(vault_root);
        let descriptor = PluginDescriptor {
            name: "lint".to_string(),
            path: plugin_default_config_path("lint"),
            exists: true,
            registered: true,
            enabled: true,
            events: vec![PluginEvent::OnNoteWrite],
            sandbox: Some(JsRuntimeSandbox::Strict),
            permission_profile: Some("plugin".to_string()),
            description: None,
            source_change_baseline: false,
            last_failure: None,
        };

        let effective = effective_plugin_permission_profile(&paths, Some("agent"), &descriptor)
            .expect("subset profile should be accepted");
        assert_eq!(effective.as_deref(), Some("plugin"));
    }

    #[test]
    fn set_plugin_enabled_creates_plugin_registration_from_discovered_file() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path();
        fs::create_dir_all(vault_root.join(PLUGINS_DIR)).expect("plugin dir should exist");
        fs::write(
            vault_root.join(PLUGINS_DIR).join("lint.js"),
            "function main() {}",
        )
        .expect("plugin should write");
        let paths = VaultPaths::new(vault_root);

        let outcome = set_plugin_enabled(&paths, "lint", true).expect("plugin should be enabled");
        let config = fs::read_to_string(paths.config_file()).expect("config should be written");

        assert!(outcome.updated);
        assert!(outcome.registered);
        assert_eq!(outcome.path, plugin_default_config_path("lint"));
        assert!(config.contains("[plugins.lint]"));
        assert!(config.contains("enabled = true"));
    }
}
