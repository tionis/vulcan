//! Doctor checks over Obsidian plugin settings that touch calendars:
//! credentials in `.obsidian/plugins/*/data.json` (usually synced with the
//! vault) and a collection whose tasks (VTODO) more than one tool writes.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::doctor::DoctorDiagnosticIssue;

fn issue(path: &str, message: String) -> DoctorDiagnosticIssue {
    DoctorDiagnosticIssue {
        document_path: Some(path.to_string()),
        message,
        byte_range: None,
        line: None,
        ..Default::default()
    }
}

fn normalize(url: &str) -> String {
    url.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// Every plugin-settings problem in the vault at `root`.
#[must_use]
pub fn plugin_settings_issues(root: &Path) -> Vec<DoctorDiagnosticIssue> {
    let Ok(entries) = fs::read_dir(root.join(".obsidian/plugins")) else {
        return Vec::new();
    };
    let mut dirs: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    let mut issues = Vec::new();
    // Collection URL -> tools that write its tasks.
    let mut task_writers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for dir in dirs {
        let plugin = dir
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let path = format!(".obsidian/plugins/{plugin}/data.json");
        let Ok(text) = fs::read_to_string(dir.join("data.json")) else {
            continue;
        };
        let Ok(settings) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(sources) = settings.get("calendarSources").and_then(Value::as_array) {
            for source in sources {
                let kind = source.get("type").and_then(Value::as_str).unwrap_or("");
                let name = source
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("a calendar");
                if source
                    .get("password")
                    .and_then(Value::as_str)
                    .is_some_and(|password| !password.is_empty())
                {
                    issues.push(issue(
                        &path,
                        format!("`{plugin}` stores the password of `{name}` in plain text in its settings, which are synced with the vault; use the plugin's secure storage or a Vulcan calendar source with `password_env`"),
                    ));
                }
                if kind == "caldavtasks" {
                    if let Some(url) = source.get("url").and_then(Value::as_str) {
                        task_writers
                            .entry(normalize(url))
                            .or_default()
                            .push(format!("{plugin} ({name})"));
                    }
                }
            }
            for account_list in ["googleAccounts", "microsoftAccounts"] {
                let has_token = settings
                    .get(account_list)
                    .and_then(Value::as_array)
                    .is_some_and(|accounts| {
                        accounts.iter().any(|account| {
                            ["refreshToken", "accessToken"].iter().any(|key| {
                                account
                                    .get(*key)
                                    .and_then(Value::as_str)
                                    .is_some_and(|token| !token.is_empty())
                            })
                        })
                    });
                if has_token {
                    issues.push(issue(
                        &path,
                        format!("`{plugin}` keeps `{account_list}` tokens in its settings, which are synced with the vault"),
                    ));
                }
            }
        }
        // Other plugins that write tasks to CalDAV (TaskNotes, for one):
        // any URL under a key that mentions CalDAV.
        if settings.get("calendarSources").is_none() {
            let mut urls = Vec::new();
            collect_caldav_urls(&settings, false, &mut urls);
            for url in urls {
                task_writers
                    .entry(normalize(&url))
                    .or_default()
                    .push(plugin.clone());
            }
        }
    }
    for (url, writers) in task_writers {
        if writers.len() > 1 {
            issues.push(issue(
                ".obsidian/plugins",
                format!(
                    "{} all write tasks (VTODO) to {url}; let only one tool write a collection's tasks",
                    writers.join(", ")
                ),
            ));
        }
    }
    issues
}

fn collect_caldav_urls(value: &Value, under_caldav: bool, urls: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let caldav = under_caldav || key.to_ascii_lowercase().contains("caldav");
                collect_caldav_urls(child, caldav, urls);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_caldav_urls(item, under_caldav, urls);
            }
        }
        Value::String(text) if under_caldav && text.starts_with("http") => {
            urls.push(text.clone());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_and_shared_task_collections_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let plugins = dir.path().join(".obsidian/plugins");
        fs::create_dir_all(plugins.join("full-calendar")).unwrap();
        fs::create_dir_all(plugins.join("tasknotes")).unwrap();
        fs::write(
            plugins.join("full-calendar/data.json"),
            r#"{"calendarSources":[{"type":"caldav","name":"Work","url":"https://dav.example.invalid/cal/","password":"hunter2"},{"type":"caldavtasks","name":"Todo","url":"https://dav.example.invalid/tasks/"}],"googleAccounts":[{"refreshToken":"t"}]}"#,
        )
        .unwrap();
        fs::write(
            plugins.join("tasknotes/data.json"),
            r#"{"caldavSync":{"collectionUrl":"https://DAV.example.invalid/tasks"}}"#,
        )
        .unwrap();
        let issues = plugin_settings_issues(dir.path());
        let messages: Vec<&str> = issues.iter().map(|issue| issue.message.as_str()).collect();
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert!(messages[0].contains("password of `Work`"));
        assert!(!messages[0].contains("hunter2"));
        assert!(messages[1].contains("googleAccounts"));
        assert!(messages[2].contains("full-calendar (Todo), tasknotes"));
        assert!(plugin_settings_issues(&dir.path().join("missing")).is_empty());
    }
}
