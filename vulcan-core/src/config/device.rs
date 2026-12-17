//! Device-global configuration declared in the daemon's `daemon.toml`.
//!
//! `daemon.toml` is device-local by construction (it never lives in a
//! vault), so it may define permission profiles that are valid as device
//! ceilings for every vault, and each `[[vault]]` entry may carry a `config`
//! table with the same schema as that vault's `.vulcan/config.local.toml`.
//! Like `trusted_vaults.json`, the file is read from the user configuration
//! directory directly, so every code path that loads vault configuration sees
//! the same layers, with or without the daemon
//! (`docs/specs/declarative-device-config.md`).

#![allow(clippy::wildcard_imports)]

use super::partial::{
    PartialEmbeddingProviderConfig, PartialPermissionsConfig, PartialVulcanConfig,
};
use super::*;

pub const DAEMON_CONFIG_FILE_NAME: &str = "daemon.toml";

/// The `daemon.toml` layers that apply to one vault.
#[derive(Debug, Default)]
pub(super) struct DeviceLayer {
    pub(super) path: PathBuf,
    /// Device-global `[permissions]`, as written.
    pub(super) permissions_raw: Option<TomlValue>,
    /// The vault entry's `config` table, as written.
    pub(super) vault_raw: Option<TomlValue>,
    /// Device-wide `[embedding]`, the default for every vault, as written.
    pub(super) embedding_raw: Option<TomlValue>,
}

impl DeviceLayer {
    /// Device-global permissions, parsed.
    pub(super) fn permissions(
        &self,
        diagnostics: &mut Vec<ConfigDiagnostic>,
    ) -> Option<PartialPermissionsConfig> {
        let wrapped = self.permissions_raw.as_ref().map(|permissions| {
            let mut table = toml::map::Map::new();
            table.insert("permissions".to_string(), permissions.clone());
            TomlValue::Table(table)
        })?;
        parse_validated(&wrapped, "device permissions", &self.path, diagnostics)
            .and_then(|config| config.permissions)
    }

    /// The device-wide embedding default, parsed.
    pub(super) fn embedding(
        &self,
        diagnostics: &mut Vec<ConfigDiagnostic>,
    ) -> Option<PartialEmbeddingProviderConfig> {
        let wrapped = self.embedding_raw.as_ref().map(|embedding| {
            let mut table = toml::map::Map::new();
            table.insert("embedding".to_string(), embedding.clone());
            TomlValue::Table(table)
        })?;
        parse_validated(
            &wrapped,
            "device embedding default",
            &self.path,
            diagnostics,
        )
        .and_then(|config| config.embedding)
    }

    /// The vault entry's `config` table, parsed.
    pub(super) fn vault_config(
        &self,
        diagnostics: &mut Vec<ConfigDiagnostic>,
    ) -> Option<PartialVulcanConfig> {
        parse_validated(
            self.vault_raw.as_ref()?,
            "device vault config",
            &self.path,
            diagnostics,
        )
    }

    /// Both device layers as one table, the way they combine. The
    /// device-wide embedding default is left out: a vault overriding a
    /// default is ordinary, and `config list` reports it as its own source.
    fn combined_raw(&self) -> toml::map::Map<String, TomlValue> {
        let mut combined = toml::map::Map::new();
        if let Some(permissions) = &self.permissions_raw {
            combined.insert("permissions".to_string(), permissions.clone());
        }
        if let Some(TomlValue::Table(vault)) = &self.vault_raw {
            merge_raw(&mut combined, vault);
        }
        combined
    }
}

/// The device-wide defaults `daemon.toml` gives every vault, as raw TOML in
/// the vault config schema (today only `[embedding]`). Below the vault's
/// own `[[vault]]` entry and `config.local.toml`, above its shared config.
#[must_use]
pub fn device_default_config_toml(vault_root: &Path) -> Option<TomlValue> {
    let mut ignored = Vec::new();
    let layer = load_device_layer(vault_root, &mut ignored)?;
    let embedding = layer.embedding_raw?;
    let mut table = toml::map::Map::new();
    table.insert("embedding".to_string(), embedding);
    Some(TomlValue::Table(table))
}

/// `daemon.toml` in the user configuration directory, or the file a caller
/// on this thread is evaluating with [`with_daemon_config_file`].
#[must_use]
pub fn daemon_config_file() -> Option<PathBuf> {
    if let Some(path) = DEVICE_FILE_OVERRIDE.with(|file| file.borrow().clone()) {
        return Some(path);
    }
    #[cfg(test)]
    {
        test_override::get()
    }
    #[cfg(not(test))]
    {
        crate::paths::vulcan_user_config_dir()
            .map(|directory| directory.join(DAEMON_CONFIG_FILE_NAME))
    }
}

thread_local! {
    static DEVICE_FILE_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `operation` with `path` in place of the device's `daemon.toml`, so
/// `vulcan daemon plan --file` checks profiles and settings as the reviewed
/// file would define them, before it is installed.
pub fn with_daemon_config_file<T>(path: &Path, operation: impl FnOnce() -> T) -> T {
    struct Restore(Option<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            DEVICE_FILE_OVERRIDE.with(|file| *file.borrow_mut() = previous);
        }
    }
    let previous = DEVICE_FILE_OVERRIDE.with(|file| file.borrow_mut().replace(path.to_path_buf()));
    let _restore = Restore(previous);
    operation()
}

/// The settings `daemon.toml` contributes to one vault, as raw TOML in the
/// vault config schema: the device-global `[permissions]` merged with the
/// vault entry's `config` table. Used to attribute effective values to the
/// device file; unreadable files contribute nothing here and are reported
/// by the regular config loaders.
#[must_use]
pub fn device_config_toml(vault_root: &Path) -> Option<TomlValue> {
    let mut ignored = Vec::new();
    let layer = load_device_layer(vault_root, &mut ignored)?;
    Some(TomlValue::Table(layer.combined_raw()))
}

pub(super) fn load_device_layer(
    vault_root: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> Option<DeviceLayer> {
    load_device_layer_from(&daemon_config_file()?, vault_root, diagnostics)
}

pub(super) fn load_device_layer_from(
    path: &Path,
    vault_root: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> Option<DeviceLayer> {
    super::memo::consulted(path);
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            diagnostics.push(ConfigDiagnostic::message(
                path,
                format!("failed to read device config: {error}"),
            ));
            return None;
        }
    };
    let document = match toml::from_str::<TomlValue>(&source) {
        Ok(TomlValue::Table(document)) => document,
        Ok(_) => return None,
        Err(error) => {
            diagnostics.push(ConfigDiagnostic::parse_failure(
                path,
                format!("failed to parse device config: {error}"),
            ));
            return None;
        }
    };
    let permissions_raw = document.get("permissions").cloned();
    let embedding_raw = document.get("embedding").cloned();
    let canonical_root = fs::canonicalize(vault_root).ok();
    let entry = canonical_root.and_then(|root| {
        document
            .get("vault")
            .and_then(TomlValue::as_array)?
            .iter()
            .filter_map(TomlValue::as_table)
            .find(|entry| {
                entry
                    .get("path")
                    .and_then(TomlValue::as_str)
                    .and_then(|declared| fs::canonicalize(expand_home(declared)).ok())
                    .is_some_and(|declared| declared == root)
            })
    });
    let vault_raw = entry.and_then(vault_entry_config);
    if permissions_raw.is_none() && vault_raw.is_none() && embedding_raw.is_none() {
        return None;
    }
    Some(DeviceLayer {
        path: path.to_path_buf(),
        permissions_raw,
        vault_raw,
        embedding_raw,
    })
}

/// A `[[vault]]` entry's settings for the vault: its `config` table, with
/// the entry's `site = "…"` (the site the live app opens on this device)
/// as `sites.default`, which it overrides.
fn vault_entry_config(entry: &toml::map::Map<String, TomlValue>) -> Option<TomlValue> {
    let config = entry.get("config").cloned();
    // Only a site name overrides the default; anything else is a mistake
    // the daemon's own parse reports, and must not break this layer's.
    let Some(site) = entry.get("site").filter(|site| site.is_str()).cloned() else {
        return config;
    };
    let mut config = match config {
        Some(TomlValue::Table(table)) => table,
        // A malformed `config` is reported by the loader; keep it as it is.
        Some(other) => return Some(other),
        None => toml::map::Map::new(),
    };
    let sites = config
        .entry("sites")
        .or_insert_with(|| TomlValue::Table(toml::map::Map::new()));
    if let TomlValue::Table(sites) = sites {
        sites.insert("default".to_string(), site);
    }
    Some(TomlValue::Table(config))
}

/// Reports keys that both the device layers and the vault's
/// `config.local.toml` set to different values. `config.local.toml` wins,
/// but never silently.
/// `only` limits the check to one top-level key, such as `permissions`.
pub(super) fn report_local_conflicts(
    device: &DeviceLayer,
    local_path: &Path,
    only: Option<&str>,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    super::memo::consulted(local_path);
    let Ok(source) = fs::read_to_string(local_path) else {
        return;
    };
    let Ok(TomlValue::Table(local)) = toml::from_str::<TomlValue>(&source) else {
        return;
    };
    let mut combined = device.combined_raw();
    if let Some(only) = only {
        combined.retain(|key, _| key == only);
    }
    let mut conflicts = Vec::new();
    collect_conflicts(&combined, &local, "", &mut conflicts);
    for key in conflicts {
        diagnostics.push(ConfigDiagnostic::message(
            local_path,
            format!(
                "`{key}` is set differently in {} and in {}; the vault's local config wins. Keep it in one place",
                device.path.display(),
                local_path.display()
            ),
        ));
    }
}

fn collect_conflicts(
    device: &toml::map::Map<String, TomlValue>,
    local: &toml::map::Map<String, TomlValue>,
    prefix: &str,
    conflicts: &mut Vec<String>,
) {
    for (key, device_value) in device {
        let Some(local_value) = local.get(key) else {
            continue;
        };
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match (device_value, local_value) {
            (TomlValue::Table(device), TomlValue::Table(local)) => {
                collect_conflicts(device, local, &path, conflicts);
            }
            (device, local) if device != local => conflicts.push(path),
            _ => {}
        }
    }
}

fn merge_raw(
    target: &mut toml::map::Map<String, TomlValue>,
    source: &toml::map::Map<String, TomlValue>,
) {
    for (key, value) in source {
        match (target.get_mut(key), value) {
            (Some(TomlValue::Table(target)), TomlValue::Table(source)) => merge_raw(target, source),
            _ => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

fn parse_validated(
    value: &TomlValue,
    description: &str,
    path: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> Option<PartialVulcanConfig> {
    let rendered = match toml::to_string(value) {
        Ok(rendered) => rendered,
        Err(error) => {
            diagnostics.push(ConfigDiagnostic::message(
                path,
                format!("failed to serialize {description}: {error}"),
            ));
            return None;
        }
    };
    let parsed = toml::from_str::<PartialVulcanConfig>(&rendered)
        .map_err(|error| error.to_string())
        .and_then(|config| {
            validate_partial_vulcan_config(&config)
                .map(|()| config)
                .map_err(|error| error.to_string())
        });
    match parsed {
        Ok(config) => Some(config),
        Err(error) => {
            diagnostics.push(ConfigDiagnostic::parse_failure(
                path,
                format!("failed to parse {description}: {error}"),
            ));
            None
        }
    }
}

/// Expands a leading `~/` (or `~` alone) to the home directory, so one
/// `daemon.toml` fits devices with different home directories.
#[must_use]
pub fn expand_home(path: &str) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    if path == "~" {
        if let Some(home) = home() {
            return home;
        }
    } else if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = home() {
            return home.join(rest);
        }
    }
    PathBuf::from(path)
}

#[cfg(test)]
pub(crate) mod test_override {
    use std::cell::RefCell;
    use std::path::PathBuf;

    thread_local! {
        static DEVICE_FILE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// Unit tests never read the developer's real `daemon.toml`; a test
    /// that wants a device file sets one for its own thread.
    pub(crate) fn get() -> Option<PathBuf> {
        DEVICE_FILE.with(|file| file.borrow().clone())
    }

    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            DEVICE_FILE.with(|file| file.borrow_mut().take());
        }
    }

    pub(crate) fn set(path: PathBuf) -> Guard {
        DEVICE_FILE.with(|file| *file.borrow_mut() = Some(path));
        Guard
    }
}
