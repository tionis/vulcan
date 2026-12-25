//! Work (`docs/specs/hub-attention.md` §6.2, §7.3): the vault's task notes
//! as one reader may read them, with the facets the Work page filters by.
//!
//! Work items are task notes, read from the index and judged by the
//! reader's universe ([`super::universe::readable_notes`]): path and tag
//! rules and policy hooks, as every other listing. A task note outside it is
//! absent, and an item page for it is not found, exactly as for a slug no
//! note has.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use vulcan_core::{ProfilePermissionGuard, VaultPaths};

use crate::hub::tasks::project_label;

/// One task note on Work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkItem {
    pub slug: String,
    pub path: String,
    pub title: String,
    pub status: String,
    /// Whether the status completes the task.
    pub closed: bool,
    pub priority: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// From `[hub] project_property`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// From the property `[hub.reminders] field` names (`owner`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Another readable task note has the same slug: references to it are
    /// refused.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ambiguous: bool,
}

/// What `GET work` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkList {
    pub items: Vec<WorkItem>,
    /// Open and closed items among those the filters (but `state`) select.
    pub open: usize,
    pub closed: usize,
    /// The values the facets offer, over every readable item.
    pub projects: Vec<String>,
    pub statuses: Vec<String>,
    pub owners: Vec<String>,
    pub tags: Vec<String>,
}

/// The filters of `GET work`; `None` selects all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkFilter {
    pub project: Option<String>,
    pub status: Option<String>,
    pub owner: Option<String>,
    pub tag: Option<String>,
    /// `open`, `closed` or `all` (the default: `open`).
    pub state: Option<String>,
}

/// Every task note `guard` may read, by path.
///
/// # Errors
///
/// When the index cannot be read.
pub fn work_items(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<Vec<WorkItem>, String> {
    let config = vulcan_core::load_vault_config(paths).config;
    let universe = super::universe::readable_notes(paths, guard).map_err(|e| e.to_string())?;
    let completed: BTreeSet<String> = config
        .tasknotes
        .statuses
        .iter()
        .filter(|status| status.is_completed)
        .map(|status| status.value.clone())
        .collect();
    let slugs: BTreeMap<String, String> =
        vulcan_core::tasknotes::tasknote_slugs(paths, &config.tasknotes.id_property)
            .map_err(|error| error.to_string())?
            .into_iter()
            .collect();
    if !paths.cache_db().exists() {
        return Ok(Vec::new());
    }
    let connection = vulcan_core::open_cache_connection(paths).map_err(|e| e.to_string())?;
    let mut statement = connection
        .prepare(
            "SELECT d.path, t.title, t.status, t.priority, t.due, t.tags_json,
                    (SELECT COALESCE(pv.value_text,
                        (SELECT li.value_text FROM property_list_items li
                         WHERE li.document_id = d.id AND li.key = ?1
                         ORDER BY li.item_index LIMIT 1))
                     FROM property_values pv
                     WHERE pv.document_id = d.id AND pv.key = ?1 AND pv.origin = 'frontmatter'
                     LIMIT 1),
                    (SELECT COALESCE(pv.value_text,
                        (SELECT li.value_text FROM property_list_items li
                         WHERE li.document_id = d.id AND li.key = ?2
                         ORDER BY li.item_index LIMIT 1))
                     FROM property_values pv
                     WHERE pv.document_id = d.id AND pv.key = ?2 AND pv.origin = 'frontmatter'
                     LIMIT 1)
             FROM tasknotes_tasks t JOIN documents d ON d.id = t.document_id
             ORDER BY d.path",
        )
        .map_err(|error| error.to_string())?;
    let project_property = config.hub.project_property.clone().unwrap_or_default();
    let rows = statement
        .query_map(
            [
                project_property.as_str(),
                config.hub.reminders.field.as_str(),
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            },
        )
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    let mut items: Vec<WorkItem> = rows
        .into_iter()
        .filter(|row| universe.as_ref().is_none_or(|notes| notes.contains(&row.0)))
        .map(
            |(path, title, status, priority, due, tags, project, owner)| WorkItem {
                slug: slugs.get(&path).cloned().unwrap_or_default(),
                title: crate::hub::sanitize_title(&title),
                closed: completed.contains(&status),
                status,
                priority,
                due,
                project: project
                    .filter(|_| !project_property.is_empty())
                    .map(|value| project_label(&value))
                    .filter(|label| !label.is_empty()),
                owner: owner
                    .map(|value| project_label(&value))
                    .filter(|label| !label.is_empty()),
                tags: serde_json::from_str(&tags).unwrap_or_default(),
                ambiguous: false,
                path,
            },
        )
        .collect();
    let mut counts = BTreeMap::<String, usize>::new();
    for item in &items {
        *counts.entry(item.slug.clone()).or_default() += 1;
    }
    for item in &mut items {
        item.ambiguous =
            !item.slug.is_empty() && counts.get(&item.slug).copied().unwrap_or_default() > 1;
    }
    Ok(items)
}

/// The Work list: `items` filtered, with counts and facets.
#[must_use]
pub fn work_list(items: Vec<WorkItem>, filter: &WorkFilter) -> WorkList {
    let facet = |values: &mut dyn Iterator<Item = String>| -> Vec<String> {
        values.collect::<BTreeSet<_>>().into_iter().collect()
    };
    let projects = facet(&mut items.iter().filter_map(|item| item.project.clone()));
    let statuses = facet(&mut items.iter().map(|item| item.status.clone()));
    let owners = facet(&mut items.iter().filter_map(|item| item.owner.clone()));
    let tags = facet(&mut items.iter().flat_map(|item| item.tags.clone()));
    let selected: Vec<WorkItem> = items
        .into_iter()
        .filter(|item| {
            filter
                .project
                .as_ref()
                .is_none_or(|project| item.project.as_ref() == Some(project))
                && filter
                    .status
                    .as_ref()
                    .is_none_or(|status| &item.status == status)
                && filter
                    .owner
                    .as_ref()
                    .is_none_or(|owner| item.owner.as_ref() == Some(owner))
                && filter
                    .tag
                    .as_ref()
                    .is_none_or(|tag| item.tags.iter().any(|item_tag| item_tag == tag))
        })
        .collect();
    let closed = selected.iter().filter(|item| item.closed).count();
    let open = selected.len() - closed;
    let items = selected
        .into_iter()
        .filter(|item| match filter.state.as_deref() {
            Some("all") => true,
            Some("closed") => item.closed,
            _ => !item.closed,
        })
        .collect();
    WorkList {
        items,
        open,
        closed,
        projects,
        statuses,
        owners,
        tags,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::Value;
    use vulcan_core::{scan_vault, ScanMode, VaultPaths};

    use crate::web_api::{handle_web_api, WebApiRequest, WebAppAddress};

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        for (path, content) in [
            (
                "Tasks/Secret plan.md",
                "---\ntitle: Secret plan\nstatus: open\ntags: [task, secret]\nid: secret-plan\nproject: \"[[Projects/Apollo|Apollo]]\"\nowner: Eric\n---\n",
            ),
            (
                "Tasks/Open task.md",
                "---\ntitle: Open task\nstatus: open\ntags: [task, ops]\nproject: Logistics\nowner: \"[[People/Anna]]\"\n---\n",
            ),
            (
                "Tasks/Done task.md",
                "---\ntitle: Done task\nstatus: done\ntags: [task]\nid: done-1\nproject: Logistics\n---\n",
            ),
            ("Notes/Plain.md", "# Plain\n"),
        ] {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        fs::write(
            root.join(".vulcan/config.toml"),
            "[hub]\nproject_property = \"project\"\n\n[permissions.profiles.tagdeny]\nread = { allow = [\"folder:**\"], deny = [\"tag:secret\"] }\n\n[permissions.profiles.pathdeny]\nread = { allow = [\"folder:Notes/**\"] }\n",
        )
        .unwrap();
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        (temporary, paths)
    }

    fn work(paths: &VaultPaths, profile: &str, query: &str) -> Value {
        route(paths, profile, "work", query)
    }

    fn route(paths: &VaultPaths, profile: &str, route: &str, query: &str) -> Value {
        let response = handle_web_api(
            paths,
            Some(profile),
            WebAppAddress {
                base: "/app/",
                vault: "v",
            },
            &WebApiRequest {
                method: "GET",
                route,
                query,
                body: b"",
            },
        );
        assert_eq!(response.status, 200, "{}", response.body);
        response.body
    }

    fn slugs(body: &Value) -> Vec<&str> {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["slug"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn work_lists_the_task_notes_the_reader_may_read_with_facets_and_counts() {
        let (_temporary, paths) = vault();
        let all = work(&paths, "unrestricted", "");
        assert_eq!(slugs(&all), ["Open task", "secret-plan"]);
        assert_eq!(
            (all["open"].as_u64(), all["closed"].as_u64()),
            (Some(2), Some(1))
        );
        assert_eq!(all["projects"], serde_json::json!(["Apollo", "Logistics"]));
        assert_eq!(all["owners"], serde_json::json!(["Anna", "Eric"]));
        let everything = work(&paths, "unrestricted", "state=all&project=Logistics");
        assert_eq!(slugs(&everything), ["done-1", "Open task"]);
        assert_eq!(
            slugs(&work(&paths, "unrestricted", "state=closed")),
            ["done-1"]
        );
        assert_eq!(
            slugs(&work(&paths, "unrestricted", "tag=ops")),
            ["Open task"]
        );
        assert_eq!(
            slugs(&work(&paths, "unrestricted", "owner=Eric")),
            ["secret-plan"]
        );

        // Tag and path rules keep notes, and every facet value of theirs, away.
        let tagged = work(&paths, "tagdeny", "state=all");
        assert_eq!(slugs(&tagged), ["done-1", "Open task"]);
        let text = tagged.to_string();
        for secret in ["Secret plan", "secret-plan", "Apollo", "Eric"] {
            assert!(!text.contains(secret), "{secret}: {text}");
        }
        let pathed = work(&paths, "pathdeny", "state=all");
        assert!(slugs(&pathed).is_empty());
        assert_eq!(pathed["open"], 0);
        assert_eq!(pathed["projects"], serde_json::json!([]));
    }

    #[test]
    fn an_item_page_reads_one_slug_and_no_more() {
        let (_temporary, paths) = vault();
        let item = route(&paths, "unrestricted", "work/secret-plan", "");
        assert_eq!(slugs(&item), ["secret-plan"]);
        assert_eq!(item["items"][0]["path"], "Tasks/Secret plan.md");
        assert_eq!(
            slugs(&route(&paths, "unrestricted", "work/done-1", "")),
            ["done-1"]
        );
        // Not readable and not there read the same.
        assert_eq!(
            route(&paths, "tagdeny", "work/secret-plan", ""),
            route(&paths, "tagdeny", "work/nothing", "")
        );
        assert!(slugs(&route(&paths, "tagdeny", "work/secret-plan", "")).is_empty());
        // A slug two readable notes share lists both, each marked.
        fs::write(
            paths.vault_root().join("Tasks/Twin.md"),
            "---\ntitle: Twin\nstatus: open\ntags: [task]\nid: done-1\n---\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let twins = route(&paths, "unrestricted", "work/done-1", "");
        assert_eq!(slugs(&twins), ["done-1", "done-1"]);
        assert_eq!(twins["items"][0]["ambiguous"], true);
    }
}
