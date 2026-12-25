//! Combined connector scenarios (roadmap 15.10): routes chained through the
//! local vault, notes bound to more than one system, scoped Git wiki
//! subtrees, and recovery without the rebuildable cache.

#![allow(clippy::too_many_lines)]

mod support;

use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use support::outline::{spawn_outline, OutlineWorkspace, SharedOutline, OUTLINE_TOKEN};
use support::silverbullet::{spawn_silverbullet_space, SpaceFiles};
use tempfile::TempDir;

const SB_TOKEN_ENV: &str = "VULCAN_TEST_SB_TOKEN";
const OUTLINE_TOKEN_ENV: &str = "VULCAN_TEST_OUTLINE_TOKEN";

struct Vault {
    _temp: TempDir,
    root: PathBuf,
    config_home: PathBuf,
}

impl Vault {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("vault");
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        let config_home = temp.path().join("config-home");
        Self {
            _temp: temp,
            root,
            config_home,
        }
    }

    fn config(&self, text: &str) {
        fs::write(self.root.join(".vulcan/config.toml"), text).unwrap();
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.root.join(path)).ok()
    }

    fn vulcan(&self, args: &[&str]) -> Output {
        Command::new(assert_cmd::cargo::cargo_bin("vulcan"))
            .env(SB_TOKEN_ENV, "sb-test-token")
            .env(OUTLINE_TOKEN_ENV, OUTLINE_TOKEN)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env_remove("VULCAN_RUNNER")
            .env_remove("VULCAN_ROUTE")
            .args(["--root", self.root.to_str().unwrap(), "--output", "json"])
            .args(args)
            .output()
            .unwrap()
    }

    /// Runs `args` and parses each line of its output as one JSON document.
    fn json_lines(&self, args: &[&str]) -> Vec<Value> {
        let output = self.vulcan(args);
        assert!(
            output.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("{line}")))
            .collect()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut lines = self.json_lines(args);
        assert_eq!(lines.len(), 1, "{args:?}: {lines:?}");
        lines.remove(0)
    }

    /// Deletes the rebuildable cache, as a user recovering a vault might.
    fn drop_cache(&self) {
        let cache = self.root.join(".vulcan/cache.db");
        if cache.exists() {
            fs::remove_file(&cache).unwrap();
        }
        for suffix in ["-wal", "-shm"] {
            let _ = fs::remove_file(self.root.join(format!(".vulcan/cache.db{suffix}")));
        }
        assert!(!cache.exists());
    }
}

/// What a route report says it changed: pulled and pushed counts.
fn changes(report: &Value) -> (u64, u64) {
    let count = |section: &str, keys: &[&str]| -> u64 {
        keys.iter()
            .map(|key| report[section][*key].as_u64().unwrap_or(0))
            .sum()
    };
    let pulled = count("folder_pull", &["created", "updated", "merged", "archived"]);
    let pushed = count("folder_push", &["created", "updated", "archived"])
        + report["publish"]["actions"]
            .as_array()
            .map_or(0, |actions| {
                actions
                    .iter()
                    .filter(|action| action["kind"] != "unchanged")
                    .count() as u64
            });
    (pulled, pushed)
}

fn space(files: &[(&str, &str)]) -> SpaceFiles {
    let space: SpaceFiles = Arc::default();
    {
        let mut map = space.lock().unwrap();
        for (index, (path, text)) in files.iter().enumerate() {
            map.insert(
                (*path).to_string(),
                (i64::try_from(index).unwrap() + 1, text.as_bytes().to_vec()),
            );
        }
    }
    space
}

fn space_put(space: &SpaceFiles, path: &str, text: &str) {
    let mut map = space.lock().unwrap();
    let modified = map
        .values()
        .map(|(modified, _)| *modified)
        .max()
        .unwrap_or(0)
        + 1;
    map.insert(path.to_string(), (modified, text.as_bytes().to_vec()));
}

/// SilverBullet -> local namespace -> Outline: a pull route materializes a
/// space folder, and a publication route that depends on it carries the
/// pulled revision on to Outline. Repeats change nothing, also after the
/// cache is deleted, and remote edits travel the whole chain.
#[test]
fn silverbullet_pulls_feed_an_outline_publication_through_depends_on() {
    let vault = Vault::new();
    vault.write("Elsewhere.md", "# Elsewhere\n\nNot published.\n");
    let garden = space(&[
        (
            "Garden/Roses.md",
            "# Roses\n\nRed, see [[Garden/Tulips]].\n",
        ),
        ("Garden/Tulips.md", "# Tulips\n\nYellow.\n"),
        ("Other/Ignored.md", "# Ignored\n"),
    ]);
    let space_url = spawn_silverbullet_space(Arc::clone(&garden));
    let outline: SharedOutline = Arc::new(Mutex::new(OutlineWorkspace::default()));
    let outline_url = spawn_outline(Arc::clone(&outline));
    vault.config(&format!(
        r#"
[integrations.silverbullet.profiles.garden]
space_url = "{space_url}"
token_env = "{SB_TOKEN_ENV}"
remote_root = "Garden"
max_retries = 0

[publish.outline.profiles.wiki]
base_url = "{outline_url}"
collection_id = "collection"
query = 'from notes where file.path starts_with "Garden/"'
token_env = "{OUTLINE_TOKEN_ENV}"
max_retries = 0
page_size = 1

[integrations.routes.garden]
connector = "silverbullet"
profile = "garden"
direction = "pull"
authority = "remote"
local_root = "Garden"

[integrations.routes.wiki]
profile = "wiki"
direction = "push"
authority = "local"
depends_on = ["garden"]
"#
    ));
    assert_eq!(vault.json(&["integration", "validate"])["valid"], true);

    // A dry run of the chain writes nothing anywhere.
    let planned = vault.json_lines(&["integration", "run", "--all", "--dry-run"]);
    assert_eq!(planned.len(), 2, "{planned:?}");
    assert_eq!(planned[0]["route"], "garden");
    assert_eq!(planned[0]["dry_run"], true);
    assert_eq!(planned[0]["folder_pull"]["created"], 2, "{planned:?}");
    assert_eq!(planned[1]["route"], "wiki");
    assert!(vault.read("Garden/Roses.md").is_none());
    assert_eq!(outline.lock().unwrap().count("documents.create"), 0);

    // The live chain runs the pull first, then publishes what it pulled.
    let ran = vault.json_lines(&["integration", "run", "--all"]);
    assert_eq!(
        ran.iter()
            .map(|run| run["route"].clone())
            .collect::<Vec<_>>(),
        ["garden", "wiki"]
    );
    assert_eq!(changes(&ran[0]), (2, 0), "{:?}", ran[0]);
    assert_eq!(
        vault.read("Garden/Tulips.md").unwrap(),
        "# Tulips\n\nYellow.\n"
    );
    let texts = outline.lock().unwrap().texts("collection");
    assert_eq!(
        texts.keys().collect::<Vec<_>>(),
        ["Garden", "Roses", "Tulips"],
        "the folder gets a placeholder: {texts:?}"
    );
    assert!(texts["Tulips"].contains("Yellow."), "{texts:?}");
    assert!(
        !texts["Roses"].contains("[[Garden/Tulips]]"),
        "wikilinks become Outline links: {texts:?}"
    );
    let status = vault.json(&["integration", "status", "wiki"]);
    assert_eq!(status["runtime"]["last_run"]["outcome"], "completed");

    // A repeat changes nothing, also when the cache is gone in between.
    for drop_cache in [false, true] {
        if drop_cache {
            vault.drop_cache();
        }
        let mutations = |outline: &OutlineWorkspace| {
            outline.count("documents.create") + outline.count("documents.update")
        };
        let before = mutations(&outline.lock().unwrap());
        let again = vault.json_lines(&["integration", "run", "--all"]);
        assert_eq!(changes(&again[0]), (0, 0), "{:?}", again[0]);
        assert_eq!(changes(&again[1]), (0, 0), "{:?}", again[1]);
        assert_eq!(mutations(&outline.lock().unwrap()), before);
    }
    assert_eq!(
        vault.json(&["integration", "status", "garden"])["binding_count"],
        2
    );

    // A SilverBullet edit travels to Outline in one batch.
    space_put(&garden, "Garden/Tulips.md", "# Tulips\n\nOrange now.\n");
    vault.drop_cache();
    let edited = vault.json_lines(&["integration", "run", "--all"]);
    assert_eq!(changes(&edited[0]), (1, 0), "{:?}", edited[0]);
    assert_eq!(changes(&edited[1]), (0, 1), "{:?}", edited[1]);
    assert!(outline.lock().unwrap().texts("collection")["Tulips"].contains("Orange now."));
    assert!(!outline
        .lock()
        .unwrap()
        .texts("collection")
        .contains_key("Elsewhere"));
}

/// `vulcan integration plan` and `status` print, for every kind of route,
/// exactly the documents the shared services return, which the daemon's
/// `/integrations/routes/{name}[/plan]` endpoints answer as well (tested in
/// `vulcan-daemon`).
#[test]
fn integration_plan_and_status_print_what_the_rest_api_answers() {
    use vulcan_app::integrations::run::{run_outline_route, RouteRunRequest, UnattendedRun};
    let vault = Vault::new();
    vault.write("Garden/Local.md", "# Local\n");
    let garden = space(&[("Garden/Remote.md", "# Remote\n")]);
    let space_url = spawn_silverbullet_space(Arc::clone(&garden));
    vault.config(&format!(
        r#"
[integrations.silverbullet.profiles.garden]
space_url = "{space_url}"
token_env = "{SB_TOKEN_ENV}"
remote_root = "Garden"
max_retries = 0

[integrations.routes.garden]
connector = "silverbullet"
profile = "garden"
direction = "mirror"
authority = "review"
local_root = "Garden"
missing_policy = "archive"
missing_archive = "Archive/Garden"

[integrations.profiles.team]
connector = "webcal"
url_env = "VULCAN_TEST_UNSET_FEED_URL"
max_retries = 0

[integrations.routes.team]
connector = "webcal"
profile = "team"
direction = "pull"
authority = "remote"
"#
    ));
    let paths = vulcan_core::VaultPaths::new(&vault.root);
    let config = vulcan_core::load_vault_config(&paths).config;
    let guard = vulcan_core::ProfilePermissionGuard::new(
        &paths,
        vulcan_core::resolve_selected_permission_profile(&paths, None).unwrap(),
    );
    let status = |name: &str| {
        serde_json::to_value(
            vulcan_app::integrations::route_status_view(&paths, &config, name, &guard).unwrap(),
        )
        .unwrap()
    };

    // A mirror's plan is one document holding both steps.
    let planned = vault.json(&["integration", "plan", "garden"]);
    assert_eq!(planned["steps"], serde_json::json!(["pull", "publish"]));
    std::env::set_var(SB_TOKEN_ENV, "sb-test-token");
    let expected = run_outline_route(
        &paths,
        &config,
        "garden",
        RouteRunRequest {
            dry_run: true,
            no_commit: true,
            ..RouteRunRequest::default()
        },
        &mut UnattendedRun,
        &|| false,
    )
    .unwrap();
    assert_eq!(planned, serde_json::to_value(expected).unwrap());
    assert!(
        vault.read("Garden/Remote.md").is_none(),
        "plans write nothing"
    );

    vault.json(&["integration", "run", "garden"]);
    assert_eq!(
        vault.json(&["integration", "status", "garden"]),
        status("garden")
    );

    // Reference sources plan a replica refresh and report their replica.
    let planned = vault.json(&["integration", "plan", "team"]);
    assert_eq!(
        planned,
        serde_json::to_value(
            vulcan_app::integrations::reference_route_plan(&config, "team").unwrap()
        )
        .unwrap()
    );
    let team = vault.json(&["integration", "status", "team"]);
    assert_eq!(team, status("team"));
    assert_eq!(team["connector"], "webcal");
}
