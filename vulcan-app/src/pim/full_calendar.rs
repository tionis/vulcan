//! Full Calendar Remastered adapter: its local event notes (read in place,
//! migrated to native `event` keys on request) and a settings importer for
//! its `iCal` and `CalDAV` calendars. Credentials are never imported.

use std::collections::BTreeSet;
use std::fs;

use serde::Serialize;
use serde_json::Value;
use toml::Value as TomlValue;
use vulcan_core::pim::full_calendar::{convert_full_calendar_note, NativeConversion};
use vulcan_core::{VaultConfig, VaultPaths};

use crate::config::{apply_config_set_report, plan_config_set_report_to, ConfigTarget};
use crate::AppError;

/// The plugin's settings: the first `.obsidian/plugins/*/data.json` with a
/// `calendarSources` list.
pub fn load_settings(paths: &VaultPaths) -> Result<Option<(String, Value)>, AppError> {
    let plugins = paths.vault_root().join(".obsidian/plugins");
    let Ok(entries) = fs::read_dir(&plugins) else {
        return Ok(None);
    };
    let mut dirs: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    for dir in dirs {
        let Ok(text) = fs::read_to_string(dir.join("data.json")) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if value.get("calendarSources").is_some_and(Value::is_array) {
            let name = dir
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            return Ok(Some((name, value)));
        }
    }
    Ok(None)
}

fn sources(settings: &Value) -> impl Iterator<Item = &Value> {
    settings
        .get("calendarSources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// One local event note and its native form (or why it has none).
#[derive(Debug, Clone, Serialize)]
pub struct LocalEventNote {
    pub path: String,
    pub calendar: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeConversion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The event notes of every local calendar, from the cache.
pub fn local_event_notes(paths: &VaultPaths) -> Result<Vec<LocalEventNote>, AppError> {
    let Some((_, settings)) = load_settings(paths)? else {
        return Err(AppError::operation(
            "no Full Calendar settings found under .obsidian/plugins",
        ));
    };
    let index = vulcan_core::properties::load_note_index_with_filter(paths, None)
        .map_err(AppError::operation)?;
    let mut notes = Vec::new();
    for source in sources(&settings) {
        if source.get("type").and_then(Value::as_str) != Some("local") {
            continue;
        }
        let Some(directory) = source.get("directory").and_then(Value::as_str) else {
            continue;
        };
        let prefix = format!("{}/", directory.trim_matches('/'));
        let calendar = source
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(directory)
            .to_string();
        let mut records: Vec<&vulcan_core::properties::NoteRecord> = index
            .values()
            .filter(|note| note.document_path.starts_with(&prefix))
            .collect();
        records.sort_by(|left, right| left.document_path.cmp(&right.document_path));
        for note in records {
            let path = &note.document_path;
            let (native, error) =
                match convert_full_calendar_note(&note.frontmatter, &note.file_name) {
                    Ok(native) => (Some(native), None),
                    Err(error) => (None, Some(error)),
                };
            notes.push(LocalEventNote {
                path: path.clone(),
                calendar: calendar.clone(),
                native,
                error,
            });
        }
    }
    Ok(notes)
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationReport {
    pub dry_run: bool,
    pub notes: Vec<LocalEventNote>,
    pub changed: Vec<String>,
}

/// Rewrites every convertible local event note to native keys, each under
/// the vault write lock. Notes that cannot be converted are reported and
/// left alone. Full Calendar no longer reads a migrated note.
pub fn migrate_local_events(
    paths: &VaultPaths,
    dry_run: bool,
    permission_profile: Option<&str>,
) -> Result<MigrationReport, AppError> {
    let notes = local_event_notes(paths)?;
    let mut changed = Vec::new();
    for note in &notes {
        if note.native.is_none() {
            continue;
        }
        let stem = std::path::Path::new(&note.path)
            .file_stem()
            .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
        let plan =
            vulcan_core::refactor::plan_update_note_properties(paths, &note.path, &|frontmatter| {
                // Convert again from what is on disk now, not the cached read.
                let current = convert_full_calendar_note(frontmatter, &stem).ok()?;
                let mut edits: Vec<(String, Value)> = current
                    .remove
                    .iter()
                    .map(|key| (key.clone(), Value::Null))
                    .collect();
                edits.extend(current.set);
                Some(edits)
            })
            .map_err(AppError::operation)?;
        let report =
            crate::refactor::apply_refactor_plan(paths, plan, dry_run, permission_profile)?;
        if !report.files.is_empty() {
            changed.push(note.path.clone());
        }
    }
    Ok(MigrationReport {
        dry_run,
        notes,
        changed,
    })
}

/// One calendar the importer turns into a reference-source route.
#[derive(Debug, Clone, Serialize)]
pub struct ImportedSource {
    pub route: String,
    pub name: String,
    pub connector: &'static str,
    /// Environment variable to hold the password, for `CalDAV`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password_env: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SettingsImport {
    pub dry_run: bool,
    pub plugin: String,
    pub imported: Vec<ImportedSource>,
    /// Calendars left out, with the reason.
    pub skipped: Vec<String>,
    pub warnings: Vec<String>,
}

/// Imports the plugin's `iCal` and `CalDAV` calendars as reference-source
/// routes: names and connectors in the shared config, URLs and user names
/// in `config.local.toml` (feed URLs often embed secrets). Passwords are
/// never copied; a `CalDAV` calendar gets `password_env` instead.
pub fn import_settings(
    paths: &VaultPaths,
    config: &VaultConfig,
    dry_run: bool,
) -> Result<SettingsImport, AppError> {
    let Some((plugin, settings)) = load_settings(paths)? else {
        return Err(AppError::operation(
            "no Full Calendar settings found under .obsidian/plugins",
        ));
    };
    let mut result = SettingsImport {
        dry_run,
        plugin,
        imported: Vec::new(),
        skipped: Vec::new(),
        warnings: Vec::new(),
    };
    let mut taken: BTreeSet<String> = config.integrations.routes.keys().cloned().collect();
    taken.extend(config.integrations.profiles.keys().cloned());
    for source in sources(&settings) {
        let kind = source.get("type").and_then(Value::as_str).unwrap_or("");
        let name = source
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("calendar")
            .to_string();
        let connector = match kind {
            "ical" => "webcal",
            "caldav" => "caldav",
            "local" => {
                result.skipped.push(format!(
                    "{name}: a local calendar of notes; `vulcan calendar full-calendar list` reads it"
                ));
                continue;
            }
            other => {
                result
                    .skipped
                    .push(format!("{name}: `{other}` calendars are not imported"));
                continue;
            }
        };
        let Some(url) = source
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
        else {
            result.skipped.push(format!("{name}: no URL"));
            continue;
        };
        let route = unique_slug(&name, &mut taken);
        let mut shared = toml::map::Map::new();
        shared.insert("connector".into(), TomlValue::String(connector.into()));
        let mut local = toml::map::Map::new();
        local.insert("url".into(), TomlValue::String(url.to_string()));
        let mut password_env = None;
        if connector == "caldav" {
            if let Some(user) = source
                .get("username")
                .and_then(Value::as_str)
                .filter(|user| !user.is_empty())
            {
                local.insert("username".into(), TomlValue::String(user.to_string()));
                let variable = format!("{}_PASSWORD", route.to_ascii_uppercase().replace('-', "_"));
                local.insert("password_env".into(), TomlValue::String(variable.clone()));
                password_env = Some(variable);
            }
            if source
                .get("password")
                .and_then(Value::as_str)
                .is_some_and(|password| !password.is_empty())
            {
                result.warnings.push(format!(
                    "{name}: the plugin's data.json holds this calendar's password in plain text; it was not copied. Remove it from the plugin if data.json is synced"
                ));
            }
        }
        let mut route_table = toml::map::Map::new();
        route_table.insert("connector".into(), TomlValue::String(connector.into()));
        route_table.insert("profile".into(), TomlValue::String(route.clone()));
        route_table.insert("direction".into(), TomlValue::String("pull".into()));
        route_table.insert("authority".into(), TomlValue::String("remote".into()));
        route_table.insert("schedule".into(), TomlValue::String("every 1h".into()));
        write_source(paths, &route, shared, local, route_table, dry_run)?;
        result.imported.push(ImportedSource {
            route,
            name,
            connector,
            password_env,
        });
    }
    if !result.imported.is_empty() {
        result.warnings.push(
            "the plugin still shows these calendars itself; that is fine, but keep shared calendars read-only there: it rewrites whole events and drops attendees".to_string(),
        );
    }
    Ok(result)
}

/// Writes one imported source: the shared profile and route, and the
/// device-local endpoint and user.
fn write_source(
    paths: &VaultPaths,
    route: &str,
    shared: toml::map::Map<String, TomlValue>,
    local: toml::map::Map<String, TomlValue>,
    route_table: toml::map::Map<String, TomlValue>,
    dry_run: bool,
) -> Result<(), AppError> {
    for (key, value, target) in [
        (
            format!("integrations.profiles.{route}"),
            TomlValue::Table(shared),
            ConfigTarget::Shared,
        ),
        (
            format!("integrations.profiles.{route}"),
            TomlValue::Table(local),
            ConfigTarget::Local,
        ),
        (
            format!("integrations.routes.{route}"),
            TomlValue::Table(route_table),
            ConfigTarget::Shared,
        ),
    ] {
        let report = plan_config_set_report_to(paths, &key, &value, target, dry_run)?;
        if !dry_run {
            apply_config_set_report(paths, report)?;
        }
    }
    Ok(())
}

fn unique_slug(name: &str, taken: &mut BTreeSet<String>) -> String {
    let base: String = name
        .to_lowercase()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let base = if base.is_empty() {
        "calendar".to_string()
    } else {
        base
    };
    let mut candidate = base.clone();
    let mut counter = 2;
    while taken.contains(&candidate) {
        candidate = format!("{base}-{counter}");
        counter += 1;
    }
    taken.insert(candidate.clone());
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use vulcan_core::{scan_vault, ScanMode};

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = VaultPaths::new(root);
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        fs::create_dir_all(root.join(".obsidian/plugins/full-calendar")).unwrap();
        fs::write(
            root.join(".obsidian/plugins/full-calendar/data.json"),
            serde_json::json!({
                "calendarSources": [
                    {"type": "local", "id": "local_1", "name": "Personal", "directory": "Calendar"},
                    {"type": "ical", "id": "ical_1", "name": "Team Feed", "url": "https://feeds.example.invalid/secret-token.ics"},
                    {"type": "caldav", "id": "caldav_1", "name": "Work", "url": "https://dav.example.invalid/cal/", "homeUrl": "https://dav.example.invalid/", "username": "me", "password": "hunter2"},
                    {"type": "google", "id": "g_1", "name": "Google"}
                ],
                "googleAccounts": [{"refreshToken": "secret"}]
            })
            .to_string(),
        )
        .unwrap();
        fs::create_dir_all(root.join("Calendar")).unwrap();
        fs::write(
            root.join("Calendar/2026-12-03 Dentist.md"),
            "---\ntitle: Dentist\ndate: 2026-12-03\nallDay: false\nstartTime: \"09:30\"\nendTime: \"10:00\"\nlocation: Main St\n---\nBring the card.\n",
        )
        .unwrap();
        fs::write(root.join("Calendar/Broken.md"), "---\ntitle: Broken\n---\n").unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        (dir, paths)
    }

    #[test]
    fn local_notes_are_read_and_migrated_in_place() {
        let (dir, paths) = vault();
        let notes = local_event_notes(&paths).unwrap();
        assert_eq!(notes.len(), 2);
        assert!(notes[1].error.is_some(), "Broken.md has no date");
        assert_eq!(
            notes[0].native.as_ref().unwrap().set["start"],
            "2026-12-03T09:30:00"
        );

        let preview = migrate_local_events(&paths, true, None).unwrap();
        assert_eq!(preview.changed, ["Calendar/2026-12-03 Dentist.md"]);
        assert!(
            fs::read_to_string(dir.path().join("Calendar/2026-12-03 Dentist.md"))
                .unwrap()
                .contains("startTime")
        );

        migrate_local_events(&paths, false, None).unwrap();
        let text = fs::read_to_string(dir.path().join("Calendar/2026-12-03 Dentist.md")).unwrap();
        assert!(
            !text.contains("startTime") && !text.contains("allDay"),
            "{text}"
        );
        assert!(text.contains("type: event"), "{text}");
        assert!(
            text.contains("start: 2026-12-03T09:30:00")
                || text.contains("start: '2026-12-03T09:30:00'"),
            "{text}"
        );
        assert!(
            text.contains("location: Main St") && text.ends_with("Bring the card.\n"),
            "{text}"
        );
    }

    #[test]
    fn settings_import_routes_without_credentials() {
        let (dir, paths) = vault();
        let config = vulcan_core::load_vault_config(&paths).config;
        let preview = import_settings(&paths, &config, true).unwrap();
        assert_eq!(
            preview
                .imported
                .iter()
                .map(|source| source.route.as_str())
                .collect::<Vec<_>>(),
            ["team-feed", "work"]
        );
        assert!(!dir.path().join(".vulcan/config.local.toml").exists());

        let imported = import_settings(&paths, &config, false).unwrap();
        assert_eq!(imported.skipped.len(), 2);
        assert!(imported.warnings[0].contains("plain text"));
        let shared = fs::read_to_string(paths.config_file()).unwrap();
        let local = fs::read_to_string(paths.local_config_file()).unwrap();
        assert!(
            !shared.contains("secret-token") && !shared.contains("hunter2"),
            "{shared}"
        );
        assert!(
            local.contains("secret-token") && !local.contains("hunter2"),
            "{local}"
        );
        assert!(local.contains("WORK_PASSWORD"), "{local}");
        let config = vulcan_core::load_vault_config(&paths).config;
        let report = crate::integrations::validate_routes(&config);
        assert!(report.valid, "{:?}", report.diagnostics);
        // Importing again does not overwrite: the names are taken.
        let again = import_settings(&paths, &config, true).unwrap();
        assert_eq!(again.imported[0].route, "team-feed-2");
    }
}
