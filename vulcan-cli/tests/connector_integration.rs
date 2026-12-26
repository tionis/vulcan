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
use support::outline::{
    spawn_outline, OutlineDocument, OutlineWorkspace, SharedOutline, OUTLINE_TOKEN,
};
use support::silverbullet::{spawn_silverbullet_space, SpaceFiles};
use tempfile::TempDir;
use vulcan_test_support::user_dir_env;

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
            .envs(user_dir_env())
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

/// One note bound to two systems: HedgeDoc holds its body live through a
/// frontmatter binding, and an Outline publication route publishes it.
/// Edits from HedgeDoc and from the vault reach both; frontmatter stays
/// local; the cache can go between runs.
#[test]
fn one_note_bound_to_hedgedoc_and_published_to_outline() {
    let server = hedgesync_testserver::TestServer::start();
    server.add_note("plan", "# Plan\n\nfrom HedgeDoc\n");
    let url = server.url().trim_end_matches('/').to_string();
    let outline: SharedOutline = Arc::new(Mutex::new(OutlineWorkspace::default()));
    let outline_url = spawn_outline(Arc::clone(&outline));
    let vault = Vault::new();
    let note = |body: &str| format!("---\nhedgedoc: {url}/plan\n---\n{body}");
    vault.write("Pads/Plan.md", &note(""));
    vault.config(&format!(
        r#"
[integrations.hedgedoc.profiles.pad]
server_url = '{url}'
cookie_store = false

[integrations.routes.pad]
connector = "hedgedoc"
profile = "pad"
direction = "mirror"
authority = "review"
local_root = "Pads"

[publish.outline.profiles.wiki]
base_url = "{outline_url}"
collection_id = "collection"
query = 'from notes where file.path starts_with "Pads/"'
token_env = "{OUTLINE_TOKEN_ENV}"
max_retries = 0

[integrations.routes.wiki]
profile = "wiki"
direction = "push"
authority = "local"
depends_on = ["pad"]
"#
    ));
    assert_eq!(vault.json(&["integration", "validate"])["valid"], true);
    let outline_text = || outline.lock().unwrap().texts("collection")["Plan"].clone();

    let ran = vault.json_lines(&["integration", "run", "--all"]);
    assert_eq!(ran[0]["hedgedoc"]["actions"][0]["kind"], "pull", "{ran:?}");
    assert_eq!(
        vault.read("Pads/Plan.md").unwrap(),
        note("# Plan\n\nfrom HedgeDoc\n")
    );
    assert!(
        outline_text().contains("from HedgeDoc"),
        "{}",
        outline_text()
    );
    assert!(
        !outline_text().contains("hedgedoc:"),
        "frontmatter stays local: {}",
        outline_text()
    );

    // A vault edit goes to HedgeDoc and Outline in one batch, after the
    // cache is deleted.
    vault.write("Pads/Plan.md", &note("# Plan\n\nfrom the vault\n"));
    vault.drop_cache();
    let ran = vault.json_lines(&["integration", "run", "--all"]);
    assert_eq!(ran[0]["hedgedoc"]["actions"][0]["kind"], "push", "{ran:?}");
    assert_eq!(server.text("plan").unwrap(), "# Plan\n\nfrom the vault\n");
    assert!(outline_text().contains("from the vault"));

    // A HedgeDoc edit comes back and goes on to Outline.
    server.edit("plan", "# Plan\n\nedited in HedgeDoc\n");
    let ran = vault.json_lines(&["integration", "run", "--all"]);
    assert_eq!(ran[0]["hedgedoc"]["actions"][0]["kind"], "pull", "{ran:?}");
    assert!(outline_text().contains("edited in HedgeDoc"));

    // Settled: nothing moves, with or without the cache.
    for drop_cache in [false, true] {
        if drop_cache {
            vault.drop_cache();
        }
        let updates = outline.lock().unwrap().count("documents.update");
        let ran = vault.json_lines(&["integration", "run", "--all"]);
        assert_eq!(
            ran[0]["hedgedoc"]["actions"][0]["kind"], "unchanged",
            "{ran:?}"
        );
        assert_eq!(changes(&ran[1]), (0, 0), "{:?}", ran[1]);
        assert_eq!(outline.lock().unwrap().count("documents.update"), updates);
    }
    assert_eq!(
        vault.json(&["integration", "status", "pad"])["binding_count"],
        1
    );
    assert_eq!(server.note_count(), 1, "nothing was created twice");
}

fn git(directory: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(directory)
        .args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=tester@example.invalid",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

/// A scoped local subtree mirrored with one folder of a Git wiki: notes
/// beside the subtree and wiki files beside the remote root are never
/// touched, moves travel, and with the cache deleted before every run the
/// route recovers its mappings from its durable state and commits nothing
/// new once settled.
#[test]
fn gitwiki_routes_mirror_only_their_subtree_and_survive_cache_loss() {
    let vault = Vault::new();
    let temp = vault.root.parent().unwrap().to_path_buf();
    let bare = temp.join("wiki.git");
    fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--quiet", "--bare", "-b", "main"]);
    git(
        &temp,
        &["clone", "--quiet", bare.to_str().unwrap(), "editor"],
    );
    let editor = temp.join("editor");
    git(&editor, &["checkout", "--quiet", "-B", "main"]);
    fs::create_dir_all(editor.join("docs/team")).unwrap();
    fs::write(editor.join("README.md"), "# Not the wiki's pages\n").unwrap();
    fs::write(editor.join("docs/Other.md"), "# Beside the subtree\n").unwrap();
    fs::write(editor.join("docs/team/Remote.md"), "# Remote\n").unwrap();
    git(&editor, &["add", "--all"]);
    git(&editor, &["commit", "--quiet", "-m", "seed"]);
    git(&editor, &["push", "--quiet", "origin", "main"]);
    let published = |path: &str| {
        git(&editor, &["pull", "--quiet", "--rebase", "origin", "main"]);
        fs::read_to_string(editor.join(path)).ok()
    };
    let commits = || {
        git(&editor, &["fetch", "--quiet", "origin"]);
        git(&editor, &["rev-list", "--count", "origin/main"])
            .trim()
            .parse::<u32>()
            .unwrap()
    };

    vault.write("Wiki/Private.md", "# Private\n");
    vault.write("Wiki/Team/Local.md", "# Local\n");
    vault.config(&format!(
        r#"
[integrations.gitwiki.profiles.team]
repository = '{}'
remote_root = "docs/team"
commit_message = "Sync from the vault"

[integrations.routes.team]
connector = "gitwiki"
profile = "team"
direction = "mirror"
authority = "review"
local_root = "Wiki/Team"
missing_policy = "archive"
missing_archive = "Archive/Team"
"#,
        bare.display()
    ));
    assert_eq!(vault.json(&["integration", "validate"])["valid"], true);

    let first = vault.json(&["integration", "run", "team"]);
    assert_eq!(changes(&first), (1, 1), "{first}");
    assert_eq!(vault.read("Wiki/Team/Remote.md").unwrap(), "# Remote\n");
    assert_eq!(published("docs/team/Local.md").unwrap(), "# Local\n");
    assert!(vault.read("Wiki/Team/Other.md").is_none());
    assert!(vault.read("Other.md").is_none() && vault.read("README.md").is_none());
    assert!(published("docs/team/Private.md").is_none());
    assert!(published("docs/Private.md").is_none());
    assert_eq!(published("README.md").unwrap(), "# Not the wiki's pages\n");

    // Settled, with the cache gone before each run: nothing changes and
    // nothing is committed.
    let settled = commits();
    for _ in 0..2 {
        vault.drop_cache();
        let again = vault.json(&["integration", "run", "team"]);
        assert_eq!(changes(&again), (0, 0), "{again}");
    }
    assert_eq!(commits(), settled);
    assert_eq!(
        vault.json(&["integration", "status", "team"])["binding_count"],
        2
    );

    // A remote edit and a local edit, after the cache is gone again.
    fs::write(editor.join("docs/team/Remote.md"), "# Remote\n\nedited\n").unwrap();
    git(&editor, &["commit", "--quiet", "-am", "edit"]);
    git(&editor, &["push", "--quiet", "origin", "main"]);
    vault.write("Wiki/Team/Local.md", "# Local\n\nedited\n");
    vault.drop_cache();
    let edited = vault.json(&["integration", "run", "team"]);
    assert_eq!(changes(&edited), (1, 1), "{edited}");
    assert_eq!(
        vault.read("Wiki/Team/Remote.md").unwrap(),
        "# Remote\n\nedited\n"
    );
    assert_eq!(
        published("docs/team/Local.md").unwrap(),
        "# Local\n\nedited\n"
    );
    assert_eq!(
        published("docs/Other.md").unwrap(),
        "# Beside the subtree\n"
    );
    assert_eq!(vault.read("Wiki/Private.md").unwrap(), "# Private\n");
}

/// An Outline pull route recovers from its durable state alone: with
/// `cache.db` deleted, repeats are unchanged, a conflict stays a conflict
/// without writing, and its bindings read the same; a full reindex twice
/// leaves the same bindings and status.
#[test]
fn outline_pulls_keep_mappings_and_conflicts_without_the_cache() {
    let outline: SharedOutline = Arc::new(Mutex::new(OutlineWorkspace::default()));
    for (id, title, text) in [
        (
            "11111111-1111-4111-8111-111111111111",
            "Rules",
            "Roll dice.\n",
        ),
        (
            "22222222-2222-4222-8222-222222222222",
            "Lore",
            "Old stories.\n",
        ),
    ] {
        outline.lock().unwrap().documents.insert(
            id.to_string(),
            OutlineDocument {
                title: title.to_string(),
                text: text.to_string(),
                collection_id: "collection".to_string(),
                parent_document_id: None,
                archived: false,
                revision: 1,
            },
        );
    }
    let outline_url = spawn_outline(Arc::clone(&outline));
    let vault = Vault::new();
    vault.config(&format!(
        r#"
[publish.outline.profiles.wiki]
base_url = "{outline_url}"
collection_id = "collection"
token_env = "{OUTLINE_TOKEN_ENV}"
max_retries = 0

[integrations.routes.wiki]
profile = "wiki"
direction = "pull"
authority = "review"
local_root = "Imported"
"#
    ));
    let pull = |vault: &Vault| {
        let report = vault.json(&["integration", "run", "wiki"]);
        report["pull"].clone()
    };
    let first = pull(&vault);
    assert_eq!(first["created"], 2, "{first}");
    let rules = vault.read("Imported/Rules.md").unwrap();
    assert!(rules.contains("Roll dice."), "{rules}");
    let bindings = vault.json(&["integration", "bindings", "wiki"]);

    vault.drop_cache();
    let again = pull(&vault);
    assert_eq!(
        (again["unchanged"].clone(), again["created"].clone()),
        (2.into(), 0.into()),
        "{again}"
    );
    assert_eq!(vault.json(&["integration", "bindings", "wiki"]), bindings);

    // Both sides edit the same line: the review route stops and writes
    // nothing, before and after the cache is deleted.
    vault.write(
        "Imported/Rules.md",
        &rules.replace("Roll dice.", "Roll two dice."),
    );
    outline.lock().unwrap().edit("Rules", "Roll three dice.\n");
    let local = vault.read("Imported/Rules.md").unwrap();
    let failed = vault.vulcan(&["integration", "run", "wiki"]);
    assert!(!failed.status.success(), "{failed:?}");
    let report: Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(report["pull"]["conflicts"], 1, "{report}");
    vault.drop_cache();
    let failed = vault.vulcan(&["integration", "run", "wiki"]);
    assert!(!failed.status.success(), "{failed:?}");
    let report: Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(report["pull"]["conflicts"], 1, "{report}");
    assert_eq!(vault.read("Imported/Rules.md").unwrap(), local);

    // Reindexing twice from scratch leaves the same derived state.
    let snapshot = |vault: &Vault| {
        vault.json(&["scan", "--full"]);
        let mut status = vault.json(&["integration", "status", "wiki"]);
        status["runtime"] = Value::Null;
        (
            vault.json(&["integration", "bindings", "wiki"]),
            status,
            vault.json_lines(&["query", "from notes order by file.path"]),
        )
    };
    vault.drop_cache();
    let once = snapshot(&vault);
    let twice = snapshot(&vault);
    assert_eq!(once, twice);
    assert_eq!(once.0, bindings);
    assert_eq!(once.2.len(), 2, "{:?}", once.2);
}

/// A Git wiki route's lifecycle beyond the happy path: identical files on
/// both sides are adopted, differing ones stop the run without writing,
/// a remote rename moves the note, malformed route state fails closed,
/// and a failed Git wiki run keeps the Outline route depending on it from
/// publishing.
#[test]
fn gitwiki_routes_adopt_refuse_move_and_block_their_dependents() {
    let vault = Vault::new();
    let temp = vault.root.parent().unwrap().to_path_buf();
    let bare = temp.join("wiki.git");
    fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--quiet", "--bare", "-b", "main"]);
    git(
        &temp,
        &["clone", "--quiet", bare.to_str().unwrap(), "editor"],
    );
    let editor = temp.join("editor");
    git(&editor, &["checkout", "--quiet", "-B", "main"]);
    fs::create_dir_all(editor.join("docs")).unwrap();
    fs::write(editor.join("docs/Same.md"), "# Same\n").unwrap();
    fs::write(editor.join("docs/Different.md"), "# Remote version\n").unwrap();
    git(&editor, &["add", "--all"]);
    git(&editor, &["commit", "--quiet", "-m", "seed"]);
    git(&editor, &["push", "--quiet", "origin", "main"]);
    let published = |path: &str| {
        git(&editor, &["pull", "--quiet", "--rebase", "origin", "main"]);
        fs::read_to_string(editor.join(path)).ok()
    };
    let outline: SharedOutline = Arc::new(Mutex::new(OutlineWorkspace::default()));
    let outline_url = spawn_outline(Arc::clone(&outline));

    vault.write("Wiki/Same.md", "# Same\n");
    vault.write("Wiki/Different.md", "# Local version\n");
    vault.config(&format!(
        r#"
[integrations.gitwiki.profiles.team]
repository = '{}'
remote_root = "docs"

[integrations.routes.team]
connector = "gitwiki"
profile = "team"
direction = "mirror"
authority = "review"
local_root = "Wiki"
missing_policy = "archive"
missing_archive = "Archive/Wiki"
apply_remote_moves = true

[publish.outline.profiles.wiki]
base_url = "{outline_url}"
collection_id = "collection"
query = 'from notes where file.path starts_with "Wiki/"'
token_env = "{OUTLINE_TOKEN_ENV}"
max_retries = 0

[integrations.routes.wiki]
profile = "wiki"
direction = "push"
authority = "local"
depends_on = ["team"]
"#,
        bare.display()
    ));
    assert_eq!(vault.json(&["integration", "validate"])["valid"], true);

    // An unmanaged file that differs on both sides stops the pull before
    // anything is written on either side, and the dependent route waits.
    let stopped = vault.vulcan(&["integration", "run", "--all"]);
    assert!(!stopped.status.success(), "{stopped:?}");
    let reports = String::from_utf8_lossy(&stopped.stdout).to_string();
    let first: Value = serde_json::from_str(reports.lines().next().unwrap()).unwrap();
    assert_eq!(first["folder_pull"]["conflicts"], 1, "{first}");
    assert!(
        String::from_utf8_lossy(&stopped.stderr).contains("skipped because route `team`"),
        "{stopped:?}"
    );
    assert_eq!(
        vault.read("Wiki/Different.md").unwrap(),
        "# Local version\n"
    );
    assert_eq!(
        published("docs/Different.md").unwrap(),
        "# Remote version\n"
    );
    assert_eq!(outline.lock().unwrap().count("documents.create"), 0);

    // Once the two agree, both files are adopted, nothing is rewritten,
    // and the chain publishes.
    vault.write("Wiki/Different.md", "# Remote version\n");
    let ran = vault.json_lines(&["integration", "run", "--all"]);
    assert_eq!(ran[0]["folder_pull"]["adopted"], 2, "{:?}", ran[0]);
    assert_eq!(changes(&ran[0]), (0, 0), "{:?}", ran[0]);
    assert_eq!(
        vault.json(&["integration", "status", "team"])["binding_count"],
        2
    );
    assert!(outline
        .lock()
        .unwrap()
        .texts("collection")
        .contains_key("Same"));

    // With `apply_remote_moves`, a rename in the wiki moves the note;
    // nothing is duplicated or archived on either side.
    git(&editor, &["mv", "docs/Same.md", "docs/Moved.md"]);
    git(&editor, &["commit", "--quiet", "-m", "rename"]);
    git(&editor, &["push", "--quiet", "origin", "main"]);
    let moved = vault.json(&["integration", "run", "team"]);
    assert_eq!(moved["folder_pull"]["moved"], 1, "{moved}");
    assert!(vault.read("Wiki/Same.md").is_none());
    assert_eq!(vault.read("Wiki/Moved.md").unwrap(), "# Same\n");
    assert!(vault.read("Archive/Wiki/Same.md").is_none());
    assert!(published("docs/Same.md").is_none());
    assert!(published("docs/_archive/Same.md").is_none());
    assert_eq!(published("docs/Moved.md").unwrap(), "# Same\n");

    // Malformed route state fails closed: nothing changes, and the route
    // depending on it does not publish.
    let state = vault.root.join(".vulcan/integrations/gitwiki/team.json");
    assert!(state.is_file());
    fs::write(&state, "{not json").unwrap();
    vault.write("Wiki/Moved.md", "# Same\n\nedited\n");
    let updates = outline.lock().unwrap().count("documents.update");
    let refused = vault.vulcan(&["integration", "run", "--all"]);
    assert!(!refused.status.success(), "{refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("Route `team`"), "{stderr}");
    assert!(stderr.contains("skipped because route `team`"), "{stderr}");
    assert_eq!(published("docs/Moved.md").unwrap(), "# Same\n");
    assert_eq!(outline.lock().unwrap().count("documents.update"), updates);
    let single = vault.vulcan(&["integration", "run", "team"]);
    let error: Value = serde_json::from_slice(&single.stderr)
        .or_else(|_| serde_json::from_slice(&single.stdout))
        .unwrap_or(Value::Null);
    assert_eq!(error["code"], "route_state_invalid", "{single:?}");
}

/// A bound note moved or renamed in the vault keeps its HedgeDoc binding:
/// the binding travels in its frontmatter, so nothing is created twice and
/// later edits still sync.
#[test]
fn hedgedoc_bindings_follow_a_note_moved_in_the_vault() {
    let server = hedgesync_testserver::TestServer::start();
    server.add_note("plan", "# Plan\n\nfrom HedgeDoc\n");
    let url = server.url().trim_end_matches('/').to_string();
    let vault = Vault::new();
    let note = |body: &str| format!("---\nhedgedoc: {url}/plan\n---\n{body}");
    vault.write("Pads/Plan.md", &note(""));
    vault.config(&format!(
        r#"
[integrations.hedgedoc.profiles.pad]
server_url = '{url}'
cookie_store = false

[integrations.routes.pad]
connector = "hedgedoc"
profile = "pad"
direction = "mirror"
authority = "review"
local_root = "Pads"
"#
    ));
    vault.json(&["integration", "run", "pad"]);
    fs::create_dir_all(vault.root.join("Pads/2026")).unwrap();
    fs::rename(
        vault.root.join("Pads/Plan.md"),
        vault.root.join("Pads/2026/Renamed.md"),
    )
    .unwrap();

    let moved = vault.json(&["integration", "run", "pad"]);
    assert_eq!(
        moved["hedgedoc"]["actions"][0]["kind"], "unchanged",
        "{moved}"
    );
    assert_eq!(moved["hedgedoc"]["bound"], 1, "{moved}");
    vault.write("Pads/2026/Renamed.md", &note("# Plan\n\nafter the move\n"));
    let pushed = vault.json(&["integration", "run", "pad"]);
    assert_eq!(pushed["hedgedoc"]["actions"][0]["kind"], "push", "{pushed}");
    assert_eq!(server.text("plan").unwrap(), "# Plan\n\nafter the move\n");
    assert_eq!(server.note_count(), 1);
}

/// Route runs commit what they pull only when the vault opts in to
/// auto-commit, never on `--no-commit` or a dry run, and never commit route
/// state, which `.vulcan/.gitignore` keeps out.
#[test]
fn route_runs_auto_commit_only_when_the_vault_opts_in() {
    let vault = Vault::new();
    git(&vault.root, &["init", "--quiet", "-b", "main"]);
    // Vulcan's auto-commit runs git itself, so the repository needs an
    // identity on CI runners that have no global one.
    git(&vault.root, &["config", "user.name", "Tester"]);
    git(
        &vault.root,
        &["config", "user.email", "tester@example.invalid"],
    );
    let garden = space(&[("Garden/Roses.md", "# Roses\n")]);
    let space_url = spawn_silverbullet_space(Arc::clone(&garden));
    let config = |auto_commit: bool| {
        format!(
            r#"
[git]
auto_commit = {auto_commit}

[integrations.silverbullet.profiles.garden]
space_url = "{space_url}"
token_env = "{SB_TOKEN_ENV}"
remote_root = "Garden"
max_retries = 0

[integrations.routes.garden]
connector = "silverbullet"
profile = "garden"
direction = "pull"
authority = "remote"
local_root = "Garden"
"#
        )
    };
    vault.config(&config(false));
    vault.write(".vulcan/.gitignore", "*\n!.gitignore\n!config.toml\n");
    git(&vault.root, &["add", "--all"]);
    git(&vault.root, &["commit", "--quiet", "-m", "initial"]);
    let commits = || {
        git(&vault.root, &["rev-list", "--count", "HEAD"])
            .trim()
            .parse::<u32>()
            .unwrap()
    };
    let start = commits();

    // Without auto-commit, the pull leaves its writes uncommitted.
    vault.json(&["integration", "run", "garden"]);
    assert_eq!(commits(), start);
    assert!(git(&vault.root, &["status", "--porcelain"]).contains("Garden/"));
    git(&vault.root, &["add", "--all"]);
    git(&vault.root, &["commit", "--quiet", "-m", "pulled by hand"]);

    vault.config(&config(true));
    git(&vault.root, &["commit", "--quiet", "-am", "opt in"]);
    let opted = commits();
    space_put(&garden, "Garden/Roses.md", "# Roses\n\nRed.\n");
    vault.json(&["integration", "run", "garden", "--dry-run"]);
    vault.json(&["integration", "run", "garden", "--no-commit"]);
    assert_eq!(commits(), opted, "dry runs and --no-commit commit nothing");
    git(&vault.root, &["checkout", "--quiet", "--", "Garden"]);

    space_put(&garden, "Garden/Tulips.md", "# Tulips\n");
    vault.json(&["integration", "run", "garden"]);
    assert_eq!(commits(), opted + 1);
    assert_eq!(
        git(&vault.root, &["status", "--porcelain"]).trim(),
        "",
        "the pulled notes are committed and route state stays ignored"
    );
    let committed = git(&vault.root, &["show", "--name-only", "--format=", "HEAD"]);
    assert!(committed.contains("Garden/Tulips.md"), "{committed}");
    assert!(!committed.contains(".vulcan/"), "{committed}");
}
