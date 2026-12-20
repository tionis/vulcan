//! Thread metadata (`docs/specs/hub-rethink.md` §4): a thread's project,
//! type, title, archived and pinned state, set by `thread.meta_set` records
//! and folded latest-per-key, and the project names a thread may belong to.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize};

use vulcan_core::config::project_file_format;
use vulcan_core::paths::{
    normalize_relative_input_path, secure_read_to_string, RelativePathOptions,
};
use vulcan_core::{HubConfig, VaultPaths};

use super::tasks::MAX_PROJECT_CHARS;
use super::Hub;

/// Data of a [`super::record::TYPE_THREAD_META_SET`] record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadMetaSetData {
    pub thread: String,
    /// Who set it: the participant key (`grant:<key>`,
    /// `session:<label>/<key>`) or `human:<name>` for a person.
    pub by: String,
    pub fields: ThreadMetaFields,
    /// Stamped by the writing hub for operators and holders of a
    /// `[hub] triage_roles` role, which the fold cannot know.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub as_triage: bool,
}

/// The keys a `thread.meta_set` record changes. An absent key is left as
/// it is; `null` clears it (for `title`, back to the thread's first title).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadMetaFields {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub project: Option<Option<String>>,
    #[serde(
        rename = "type",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub thread_type: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

impl ThreadMetaFields {
    /// Whether the record changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.project.is_none()
            && self.thread_type.is_none()
            && self.title.is_none()
            && self.archived.is_none()
            && self.pinned.is_none()
    }

    /// The keys set, in a fixed order.
    #[must_use]
    pub fn keys(&self) -> Vec<&'static str> {
        [
            ("project", self.project.is_some()),
            ("type", self.thread_type.is_some()),
            ("title", self.title.is_some()),
            ("archived", self.archived.is_some()),
            ("pinned", self.pinned.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, set)| set.then_some(key))
        .collect()
    }
}

/// A key that is present, `null` included: `Some(None)` for `null`.
#[allow(clippy::option_option)] // absent, null and a value differ here
fn present<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Who may set which key (§4.1), the same in the writer and the fold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaRight {
    /// `project` and `type`: the starter, an earlier poster, a person or
    /// triage.
    Poster,
    /// `title`: the starter, a person or triage.
    Starter,
    /// `archived` and `pinned`: a person or triage.
    Triage,
}

/// The right key `key` needs.
#[must_use]
pub fn meta_right(key: &str) -> MetaRight {
    match key {
        "project" | "type" => MetaRight::Poster,
        "title" => MetaRight::Starter,
        _ => MetaRight::Triage,
    }
}

/// Who a participant key is for archive and starter checks: a person, or a
/// grant with all its sessions (any session of a grant counts as it).
#[must_use]
pub fn principal_key(key: &str) -> String {
    super::index::read_principal(key)
}

/// A thread type as a record may hold it: lowercase, valid, not reserved.
#[must_use]
pub fn clean_thread_type(value: &str) -> Option<String> {
    let value = value.trim().to_lowercase();
    (vulcan_core::config::valid_thread_type(&value)
        && !vulcan_core::config::RESERVED_THREAD_TYPES.contains(&value.as_str()))
    .then_some(value)
}

/// A project as a record may hold it: sanitized, at most
/// [`MAX_PROJECT_CHARS`], not empty.
#[must_use]
pub fn clean_project(value: &str) -> Option<String> {
    let text: String = super::sanitize_title(value)
        .chars()
        .take(MAX_PROJECT_CHARS)
        .collect();
    (!text.is_empty()).then_some(text)
}

/// A title as a record may hold it: sanitized, at most
/// [`super::MAX_TITLE_CHARS`], not empty.
#[must_use]
pub fn clean_title(value: &str) -> Option<String> {
    let text: String = super::sanitize_title(value)
        .chars()
        .take(super::MAX_TITLE_CHARS)
        .collect();
    (!text.is_empty()).then_some(text)
}

/// The most valid project names a hint lists.
pub const MAX_HINT_PROJECTS: usize = 20;

/// The project names a hub knows (§4.2): `[hub.projects] names` plus the
/// keys of `table` in the vault file `from`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectNames {
    /// The names in their configured spelling, deduplicated
    /// case-insensitively, first spelling kept.
    pub names: Vec<String>,
    /// Whether projects are configured at all; unconfigured, `project` is
    /// free text.
    pub configured: bool,
    /// Why the `from` file gave no names, if it did not.
    pub diagnostics: Vec<String>,
}

impl ProjectNames {
    /// The configured spelling of `value`, compared case-insensitively
    /// after trimming; `None` when projects are configured and none
    /// matches. Unconfigured, the sanitized free text (at most 24
    /// characters), or `None` when nothing is left.
    #[must_use]
    pub fn resolve(&self, value: &str) -> Option<String> {
        if self.configured {
            let wanted = value.trim().to_lowercase();
            self.names
                .iter()
                .find(|name| name.trim().to_lowercase() == wanted)
                .cloned()
        } else {
            clean_project(value)
        }
    }

    /// Whether `value` names a configured project.
    #[must_use]
    pub fn contains(&self, value: &str) -> bool {
        self.configured && self.resolve(value).is_some()
    }

    /// Up to [`MAX_HINT_PROJECTS`] valid names, comma-separated, with "…"
    /// when there are more.
    #[must_use]
    pub fn listing(&self) -> String {
        let mut text = self
            .names
            .iter()
            .take(MAX_HINT_PROJECTS)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if self.names.len() > MAX_HINT_PROJECTS {
            text.push_str(", …");
        }
        if text.is_empty() {
            text.push_str("(none)");
        }
        text
    }
}

/// Reads the project names `config` declares, the `from` file relative to
/// `vault`. Without a vault, or when the file cannot be read, only `names`
/// count, with a diagnostic.
#[must_use]
pub fn project_names(config: &HubConfig, vault: Option<&VaultPaths>) -> ProjectNames {
    let projects = &config.projects;
    let mut result = ProjectNames {
        configured: !projects.is_empty(),
        ..ProjectNames::default()
    };
    let mut seen = BTreeSet::new();
    let mut add = |name: &str, names: &mut Vec<String>| {
        let name = super::sanitize_title(name);
        if !name.is_empty() && seen.insert(name.to_lowercase()) {
            names.push(name);
        }
    };
    for name in &projects.names {
        add(name, &mut result.names);
    }
    if let Some(from) = &projects.from {
        match vault {
            None => result.diagnostics.push(format!(
                "hub.projects.from `{from}`: no vault to read it from"
            )),
            Some(vault) => {
                match read_project_keys(vault.vault_root(), from, projects.table.as_deref()) {
                    Ok(keys) => {
                        for key in keys {
                            add(&key, &mut result.names);
                        }
                    }
                    Err(message) => result
                        .diagnostics
                        .push(format!("hub.projects.from `{from}`: {message}")),
                }
            }
        }
    }
    result
}

fn read_project_keys(root: &Path, from: &str, table: Option<&str>) -> Result<Vec<String>, String> {
    let relative = normalize_relative_input_path(
        from,
        RelativePathOptions {
            expected_extension: None,
            append_extension_if_missing: false,
        },
    )
    .map_err(|_| "not a path inside the vault".to_string())?;
    let text = secure_read_to_string(root, Path::new(&relative)).map_err(|e| e.to_string())?;
    let value: serde_json::Value = if project_file_format(&relative) == Some("toml") {
        let parsed: toml::Value = toml::from_str(&text).map_err(|e| e.to_string())?;
        serde_json::to_value(parsed).map_err(|e| e.to_string())?
    } else {
        yaml_serde::from_str(&text).map_err(|e| e.to_string())?
    };
    let object = match table {
        Some(table) => value.get(table),
        None => Some(&value),
    }
    .and_then(serde_json::Value::as_object)
    .ok_or_else(|| match table {
        Some(table) => format!("no table `{table}`"),
        None => "the top level is not a table".to_string(),
    })?;
    Ok(object.keys().cloned().collect())
}

impl Hub {
    /// The hub's project names, read afresh (the `from` file may change).
    #[must_use]
    pub fn project_names(&self) -> ProjectNames {
        project_names(&self.config, self.vault.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vulcan_core::HubProjectsConfig;

    fn config(names: &[&str], from: Option<&str>, table: Option<&str>) -> HubConfig {
        HubConfig {
            projects: HubProjectsConfig {
                names: names.iter().map(|name| (*name).to_string()).collect(),
                from: from.map(str::to_string),
                table: table.map(str::to_string),
            },
            ..HubConfig::default()
        }
    }

    #[test]
    fn meta_fields_tell_absent_from_null() {
        let fields: ThreadMetaFields =
            serde_json::from_value(serde_json::json!({"project": null, "type": "incident"}))
                .unwrap();
        assert_eq!(fields.project, Some(None));
        assert_eq!(fields.thread_type, Some(Some("incident".to_string())));
        assert_eq!(fields.title, None);
        assert_eq!(fields.keys(), ["project", "type"]);
        assert_eq!(
            serde_json::to_value(&fields).unwrap(),
            serde_json::json!({"project": null, "type": "incident"})
        );
        assert!(ThreadMetaFields::default().is_empty());
        assert_eq!(meta_right("title"), MetaRight::Starter);
        assert_eq!(meta_right("pinned"), MetaRight::Triage);
        assert_eq!(principal_key("session:a/01K"), "grant:01K");
        assert_eq!(
            clean_thread_type(" Incident "),
            Some("incident".to_string())
        );
        assert_eq!(clean_thread_type("main"), None);
    }

    #[test]
    fn unconfigured_projects_are_sanitized_free_text() {
        let names = project_names(&HubConfig::default(), None);
        assert!(!names.configured);
        assert_eq!(
            names.resolve("  a\nproject name that is far too long "),
            Some("a project name that is f".to_string())
        );
        assert_eq!(names.resolve(" \u{202E} "), None);
        assert!(!names.contains("anything"));
    }

    #[test]
    fn names_match_case_insensitively_and_keep_their_spelling() {
        let names = project_names(
            &config(&["Shop-App", "infra", "shop-app"], None, None),
            None,
        );
        assert!(names.configured);
        assert_eq!(names.names, ["Shop-App", "infra"]);
        assert_eq!(names.resolve("  shop-APP "), Some("Shop-App".to_string()));
        assert_eq!(names.resolve("unknown"), None);
        assert_eq!(names.listing(), "Shop-App, infra");
        let many = (0..25).map(|i| format!("p{i}")).collect::<Vec<_>>();
        let many = project_names(
            &config(
                &many.iter().map(String::as_str).collect::<Vec<_>>(),
                None,
                None,
            ),
            None,
        );
        assert!(many.listing().ends_with("p19, …"));
    }

    #[test]
    fn names_come_from_a_toml_or_yaml_file_in_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(dir.path().join("wiki")).unwrap();
        std::fs::write(
            dir.path().join("wiki/projects.toml"),
            "[project.vulcan]\nstate = \"active\"\n[project.geth]\n[other.x]\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("projects.yaml"),
            "alpha: 1\nbeta:\n  x: 2\n",
        )
        .unwrap();

        let names = project_names(
            &config(&["infra"], Some("wiki/projects.toml"), Some("project")),
            Some(&paths),
        );
        assert_eq!(names.names, ["infra", "geth", "vulcan"]);
        assert!(names.diagnostics.is_empty());

        let names = project_names(&config(&[], Some("projects.yaml"), None), Some(&paths));
        assert_eq!(names.names, ["alpha", "beta"]);

        let names = project_names(
            &config(&["infra"], Some("wiki/projects.toml"), Some("missing")),
            Some(&paths),
        );
        assert_eq!(names.names, ["infra"]);
        assert!(names.diagnostics[0].contains("no table `missing`"));

        let names = project_names(&config(&[], Some("../outside.toml"), None), Some(&paths));
        assert!(names.names.is_empty());
        assert!(names.configured);
        assert!(names.diagnostics[0].contains("not a path inside the vault"));

        let names = project_names(&config(&["infra"], Some("gone.toml"), None), None);
        assert_eq!(names.names, ["infra"]);
        assert!(names.diagnostics[0].contains("no vault"));
    }
}
