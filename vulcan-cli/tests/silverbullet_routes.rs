//! SilverBullet route hardening (roadmap SB.5.2, SB.8): the conflict
//! lifecycle of pull and mirror routes, and the JSON, permission, and
//! dry-run contracts of the SilverBullet surfaces, against the fake space.

#![allow(clippy::too_many_lines)]

mod support;

use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use support::silverbullet::{spawn_silverbullet_space, SpaceFiles};
use tempfile::TempDir;

const SB_TOKEN_ENV: &str = "VULCAN_TEST_SB_TOKEN";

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
        // Permission profiles take effect from device-local config only.
        let shared: toml::Table = toml::from_str(text).unwrap();
        let mut local = toml::Table::new();
        if let Some(permissions) = shared.get("permissions") {
            local.insert("permissions".to_string(), permissions.clone());
        }
        fs::write(
            self.root.join(".vulcan/config.local.toml"),
            toml::to_string(&local).unwrap(),
        )
        .unwrap();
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
        self.vulcan_with_token("sb-test-token", args)
    }

    fn vulcan_with_token(&self, token: &str, args: &[&str]) -> Output {
        Command::new(assert_cmd::cargo::cargo_bin("vulcan"))
            .env(SB_TOKEN_ENV, token)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env_remove("VULCAN_RUNNER")
            .env_remove("VULCAN_ROUTE")
            .args(["--root", self.root.to_str().unwrap(), "--output", "json"])
            .args(args)
            .output()
            .unwrap()
    }

    /// The one JSON document a successful command prints.
    fn json(&self, args: &[&str]) -> Value {
        let output = self.vulcan(args);
        assert!(
            output.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stdout)))
    }

    /// The JSON a failing command prints: `{error, code}`, or the report of
    /// a route run that stopped.
    fn error(&self, args: &[&str]) -> Value {
        let output = self.vulcan(args);
        assert!(!output.status.success(), "{args:?} should fail");
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stdout)))
    }
}

fn space(files: &[(&str, &str)]) -> SpaceFiles {
    let space: SpaceFiles = Arc::default();
    for (path, text) in files {
        space_put(&space, path, text);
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

fn space_get(space: &SpaceFiles, path: &str) -> Option<String> {
    let map = space.lock().unwrap();
    map.get(path)
        .map(|(_, bytes)| String::from_utf8(bytes.clone()).unwrap())
}

fn mirror_config(space_url: &str, extra: &str) -> String {
    format!(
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
{extra}"#
    )
}

/// A mirror route whose page was edited on the same line in the space and
/// in the vault.
fn conflicted() -> (Vault, SpaceFiles) {
    let vault = Vault::new();
    let garden = space(&[("Garden/A.md", "one\ntwo\nthree\n")]);
    let space_url = spawn_silverbullet_space(Arc::clone(&garden));
    vault.config(&mirror_config(&space_url, ""));
    vault.json(&["integration", "run", "garden"]);
    assert_eq!(vault.read("Garden/A.md").unwrap(), "one\ntwo\nthree\n");
    space_put(&garden, "Garden/A.md", "one\ntwo\nremote\n");
    vault.write("Garden/A.md", "one\ntwo\nlocal\n");
    (vault, garden)
}

#[test]
fn mirror_conflicts_are_marked_reviewed_and_continued_or_aborted() {
    let (vault, garden) = conflicted();

    // Without markers, a review route stops before writing anything, and
    // fails after printing its report.
    let stopped = vault.error(&["integration", "run", "garden"]);
    assert_eq!(stopped["folder_pull"]["conflicts"], 1);
    assert!(stopped["stopped"].as_str().unwrap().contains("conflict"));
    assert!(stopped.get("folder_push").is_none());
    assert_eq!(vault.read("Garden/A.md").unwrap(), "one\ntwo\nlocal\n");

    // A marked run writes diff3 markers and stops before its push phase.
    let planned = vault.json(&[
        "integration",
        "run",
        "garden",
        "--dry-run",
        "--conflict-markers",
    ]);
    assert_eq!(planned["folder_pull"]["conflict_markers"], 1);
    assert_eq!(vault.read("Garden/A.md").unwrap(), "one\ntwo\nlocal\n");
    let marked = vault.json(&["integration", "run", "garden", "--conflict-markers"]);
    assert_eq!(marked["folder_pull"]["conflict_markers"], 1);
    assert_eq!(
        marked["folder_pull"]["actions"][0]["kind"],
        "conflict_markers"
    );
    assert!(marked["stopped"]
        .as_str()
        .unwrap()
        .contains("integration conflicts garden continue"));
    assert!(marked.get("folder_push").is_none());
    let text = vault.read("Garden/A.md").unwrap();
    assert!(text.contains("<<<<<<< LOCAL\nlocal\n||||||| BASE\nthree\n=======\nremote\n"));
    assert!(text.contains(">>>>>>> SILVERBULLET Garden/A.md\n"));
    assert_eq!(
        space_get(&garden, "Garden/A.md").unwrap(),
        "one\ntwo\nremote\n"
    );

    // The route refuses to run, and status and conflicts report the file.
    let refused = vault.error(&["integration", "run", "garden"]);
    assert_eq!(refused["code"], "conflicts_unresolved");
    let status = vault.json(&["integration", "status", "garden"]);
    assert_eq!(status["pending_conflicts"]["pending"], 1);
    let conflicts = vault.json(&["integration", "conflicts", "garden"]);
    assert_eq!(conflicts["operation"], "status");
    assert_eq!(
        (
            conflicts["pending"].as_u64(),
            conflicts["unresolved"].as_u64()
        ),
        (Some(1), Some(1))
    );
    assert_eq!(conflicts["files"][0]["local_path"], "Garden/A.md");
    assert_eq!(conflicts["files"][0]["remote_path"], "Garden/A.md");
    assert_eq!(conflicts["files"][0]["marker_blocks"], 1);
    let refused = vault.error(&["integration", "conflicts", "garden", "continue"]);
    assert_eq!(refused["code"], "conflicts_unresolved");

    // Abort previews, then restores the local side.
    let preview = vault.json(&["integration", "conflicts", "garden", "abort", "--dry-run"]);
    assert_eq!(
        (preview["restored"].as_u64(), preview["applied"].as_bool()),
        (Some(1), Some(false))
    );
    assert!(vault.read("Garden/A.md").unwrap().contains("<<<<<<< LOCAL"));
    let aborted = vault.json(&["integration", "conflicts", "garden", "abort"]);
    assert_eq!(
        (aborted["restored"].as_u64(), aborted["applied"].as_bool()),
        (Some(1), Some(true))
    );
    assert_eq!(vault.read("Garden/A.md").unwrap(), "one\ntwo\nlocal\n");
    assert_eq!(
        vault.json(&["integration", "conflicts", "garden"])["pending"],
        0
    );

    // Marked again, resolved by hand, and continued: the next run pushes
    // the resolution under the space version's precondition.
    vault.json(&["integration", "run", "garden", "--conflict-markers"]);
    vault.write("Garden/A.md", "one\ntwo\nlocal and remote\n");
    let preview = vault.json(&[
        "integration",
        "conflicts",
        "garden",
        "continue",
        "--dry-run",
    ]);
    assert_eq!(
        (preview["continued"].as_u64(), preview["applied"].as_bool()),
        (Some(1), Some(false))
    );
    assert_eq!(
        vault.json(&["integration", "conflicts", "garden"])["pending"],
        1
    );
    let continued = vault.json(&["integration", "conflicts", "garden", "continue"]);
    assert_eq!(
        (
            continued["continued"].as_u64(),
            continued["applied"].as_bool()
        ),
        (Some(1), Some(true))
    );
    let run = vault.json(&["integration", "run", "garden"]);
    assert!(run.get("stopped").is_none_or(Value::is_null), "{run}");
    assert_eq!(run["folder_push"]["updated"], 1);
    assert_eq!(run["folder_push"]["conflicts"], 0);
    assert_eq!(
        space_get(&garden, "Garden/A.md").unwrap(),
        "one\ntwo\nlocal and remote\n"
    );
    let settled = vault.json(&["integration", "run", "garden"]);
    assert_eq!(settled["folder_pull"]["unchanged"], 1);
    assert_eq!(settled["folder_push"]["updated"], 0);
}

#[test]
fn conflict_operations_honor_permission_profiles_and_route_kinds() {
    let (vault, garden) = conflicted();
    let space_url = {
        // The route's space stays the one `conflicted` spawned.
        let config = fs::read_to_string(vault.root.join(".vulcan/config.toml")).unwrap();
        let start = config.find("space_url = \"").unwrap() + 13;
        config[start..start + config[start..].find('"').unwrap()].to_string()
    };
    vault.config(&mirror_config(
        &space_url,
        r#"
[permissions.profiles.elsewhere]
read = "all"
write = { allow = ["folder:Elsewhere/**"] }

[integrations.profiles.team]
connector = "webcal"
url_env = "VULCAN_TEST_UNSET_FEED_URL"
max_retries = 0

[integrations.routes.team]
connector = "webcal"
profile = "team"
direction = "pull"
authority = "remote"
"#,
    ));
    vault.json(&["integration", "run", "garden", "--conflict-markers"]);

    // A profile that may not write the file refuses the abort whole.
    let denied = vault.error(&[
        "--permissions",
        "elsewhere",
        "integration",
        "conflicts",
        "garden",
        "abort",
    ]);
    assert!(
        denied["error"].as_str().unwrap().contains("Garden/A.md"),
        "{denied}"
    );
    assert!(vault.read("Garden/A.md").unwrap().contains("<<<<<<< LOCAL"));
    assert_eq!(
        vault.json(&["integration", "conflicts", "garden"])["pending"],
        1
    );
    // Status only reads.
    vault.json(&[
        "--permissions",
        "elsewhere",
        "integration",
        "conflicts",
        "garden",
    ]);

    // Malformed markers block both changing operations.
    vault.write("Garden/A.md", "<<<<<<< LOCAL\nlocal\n");
    for operation in ["continue", "abort"] {
        let refused = vault.error(&["integration", "conflicts", "garden", operation]);
        assert_eq!(refused["code"], "conflict_markers_malformed");
    }
    assert_eq!(
        vault.json(&["integration", "conflicts", "garden"])["malformed"],
        1
    );

    // Routes of connectors without conflict markers, and unknown routes.
    let refused = vault.error(&["integration", "conflicts", "team"]);
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("keeps no conflict markers"));
    let unknown = vault.error(&["integration", "conflicts", "nowhere"]);
    assert!(unknown["error"].as_str().unwrap().contains("nowhere"));
    assert_eq!(
        space_get(&garden, "Garden/A.md").unwrap(),
        "one\ntwo\nremote\n"
    );
}

/// Every file of the vault but the rebuildable cache and lock files, with
/// its bytes: what a dry run must leave as it found it.
fn snapshot(root: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    fn walk(
        root: &std::path::Path,
        directory: &std::path::Path,
        out: &mut std::collections::BTreeMap<String, Vec<u8>>,
    ) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            // Bookkeeping any first command creates, not content.
            if name.starts_with("cache.db")
                || name.contains("lock")
                || name == "write.intent"
                || relative == ".vulcan/.gitignore"
            {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(relative, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// The paths whose bytes differ between two snapshots.
fn differing(
    left: &std::collections::BTreeMap<String, Vec<u8>>,
    right: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Vec<String> {
    left.keys()
        .chain(right.keys())
        .filter(|path| left.get(*path) != right.get(*path))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn space_snapshot(space: &SpaceFiles) -> std::collections::BTreeMap<String, Vec<u8>> {
    space
        .lock()
        .unwrap()
        .iter()
        .map(|(path, (_, bytes))| (path.clone(), bytes.clone()))
        .collect()
}

/// SB.8's contract sweep over pull, push, and mirror routes: one JSON
/// document per command, deterministic plans, dry runs that change neither
/// the vault, the route state, nor the space, permission denials that stop
/// before writing, errors that never carry the token, repeat runs that stay
/// unchanged after the cache is deleted, and no `.obsidian/` anywhere.
#[test]
fn silverbullet_surfaces_keep_their_json_permission_and_dry_run_contracts() {
    let vault = Vault::new();
    vault.write("Garden/Local.md", "# Local\n");
    vault.write("Publish/Tulips.md", "# Tulips\n\n> [!tip] Water weekly\n");
    let garden = space(&[
        ("Garden/Remote.md", "# Remote\n"),
        ("Inbox/News.md", "# News\n\n> **note** Fresh\n"),
        ("Elsewhere.md", "not ours\n"),
    ]);
    let space_url = spawn_silverbullet_space(Arc::clone(&garden));
    vault.config(&mirror_config(
        &space_url,
        &format!(
            r#"
[integrations.silverbullet.profiles.inbox]
space_url = "{space_url}"
token_env = "{SB_TOKEN_ENV}"
remote_root = "Inbox"
max_retries = 0

[integrations.routes.inbox]
connector = "silverbullet"
profile = "inbox"
direction = "pull"
authority = "remote"
local_root = "Imported/Inbox"

[integrations.silverbullet.profiles.public]
space_url = "{space_url}"
token_env = "{SB_TOKEN_ENV}"
remote_root = "Public"
max_retries = 0

[integrations.routes.public]
connector = "silverbullet"
profile = "public"
direction = "push"
authority = "local"
local_root = "Publish"

[permissions.profiles.readonly]
read = "all"
write = {{ allow = [] }}
"#
        ),
    ));
    let routes = [
        ("garden", vec!["pull", "publish"]),
        ("inbox", vec!["pull"]),
        ("public", vec!["publish"]),
    ];
    assert!(vault.json(&["integration", "validate"])["valid"]
        .as_bool()
        .unwrap());

    // Plans and dry runs: one document each, the same every time, and
    // nothing changes anywhere.
    let before = (snapshot(&vault.root), space_snapshot(&garden));
    for (route, steps) in &routes {
        let plan = vault.json(&["integration", "plan", route]);
        assert_eq!(plan["route"], *route);
        assert_eq!(plan["dry_run"], true);
        assert_eq!(plan["steps"], serde_json::json!(steps));
        for step in ["folder_pull", "folder_push"] {
            if let Some(section) = plan.get(step) {
                assert_eq!(section["dry_run"], true, "{route} {step}");
                assert_eq!(section["applied"], false, "{route} {step}");
                assert_eq!(section["system"], "silverbullet");
            }
        }
        assert_eq!(vault.json(&["integration", "plan", route]), plan, "{route}");
        assert_eq!(
            vault.json(&["integration", "run", route, "--dry-run"]),
            plan,
            "{route}"
        );
    }
    assert_eq!(
        differing(&snapshot(&vault.root), &before.0),
        Vec::<String>::new()
    );
    assert_eq!(
        differing(&space_snapshot(&garden), &before.1),
        Vec::<String>::new()
    );

    // A profile that may not write refuses the pull before writing.
    let denied = vault.error(&["--permissions", "readonly", "integration", "run", "inbox"]);
    assert!(
        denied["error"]
            .as_str()
            .unwrap()
            .contains("Imported/Inbox/News.md"),
        "{denied}"
    );
    // Only the route's history changed, recording the failed run.
    assert_eq!(
        differing(&snapshot(&vault.root), &before.0),
        vec![".vulcan/integrations/routes/inbox.json".to_string()]
    );
    let status = vault.json(&["integration", "status", "inbox"]);
    assert_eq!(
        status["runtime"]["last_run"]["outcome"], "failed",
        "{status}"
    );
    assert_eq!(status["binding_count"], 0);
    assert_eq!(
        differing(&space_snapshot(&garden), &before.1),
        Vec::<String>::new()
    );

    // A refused token: a coded error that names neither token.
    let output = vault.vulcan_with_token(
        "sb-secret-wrong-token-7f3a",
        &["integration", "plan", "inbox"],
    );
    assert!(!output.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!text.contains("sb-secret-wrong-token-7f3a"), "{text}");
    assert!(!text.contains("sb-test-token"), "{text}");
    let refused: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(refused["code"], "remote_unauthorized", "{refused}");

    // Live runs, then repeats that change nothing, also without the cache.
    for (route, _) in &routes {
        vault.json(&["integration", "run", route]);
    }
    assert_eq!(
        vault.read("Imported/Inbox/News.md").unwrap(),
        "# News\n\n> [!note] Fresh\n"
    );
    assert_eq!(vault.read("Garden/Remote.md").unwrap(), "# Remote\n");
    assert_eq!(space_get(&garden, "Garden/Local.md").unwrap(), "# Local\n");
    assert_eq!(
        space_get(&garden, "Public/Tulips.md").unwrap(),
        "# Tulips\n\n> **tip** Water weekly\n"
    );
    assert_eq!(space_get(&garden, "Elsewhere.md").unwrap(), "not ours\n");
    // Pushed pages learn their `lastModified` from the next listing, so the
    // state settles after one more run.
    for (route, _) in &routes {
        vault.json(&["integration", "run", route]);
    }
    let settled = (snapshot(&vault.root), space_snapshot(&garden));
    for drop_cache in [false, true] {
        if drop_cache {
            for suffix in ["", "-wal", "-shm"] {
                let _ = fs::remove_file(vault.root.join(format!(".vulcan/cache.db{suffix}")));
            }
        }
        for (route, _) in &routes {
            let plan = vault.json(&["integration", "plan", route]);
            for step in ["folder_pull", "folder_push"] {
                if let Some(section) = plan.get(step) {
                    let actions = section["actions"].as_array().unwrap();
                    assert!(actions.is_empty(), "{route} {step}: {section}");
                }
            }
            vault.json(&["integration", "run", route]);
        }
        let now = (snapshot(&vault.root), space_snapshot(&garden));
        // Route history grows with each run; files and route state do not.
        let strip = |files: &std::collections::BTreeMap<String, Vec<u8>>| {
            files
                .iter()
                .filter(|(path, _)| !path.starts_with(".vulcan/integrations/routes/"))
                .map(|(path, bytes)| (path.clone(), bytes.clone()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        assert_eq!(
            differing(&strip(&now.0), &strip(&settled.0)),
            Vec::<String>::new(),
            "drop_cache={drop_cache}"
        );
        assert_eq!(differing(&now.1, &settled.1), Vec::<String>::new());
    }
    assert!(!vault.root.join(".obsidian").exists());
}
