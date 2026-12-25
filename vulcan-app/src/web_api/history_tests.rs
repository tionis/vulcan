use std::fs;
use std::path::Path;

use serde_json::{json, Value};
use vulcan_core::{scan_vault, ScanMode, VaultPaths};

use super::*;

const ADDRESS: WebAppAddress<'static> = WebAppAddress {
    base: "/mcp/app/",
    vault: "default",
};

fn git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("git should launch");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn commit(root: &Path, message: &str) -> String {
    git(root, &["add", "-A", "."]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn write(root: &Path, path: &str, content: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, content).unwrap();
}

/// The commits of [`repository`], oldest first.
struct Commits {
    start: String,
    /// Home.md rewritten together with Private/Secret.md.
    mixed: String,
    /// Home.md rewritten alone.
    alone: String,
    /// Private/Draft.md moved to Projects/Alpha.md.
    published: String,
}

/// A repository where `historian` reads `Home.md` and `Projects/` with Git
/// access, `writer` may also write them, `reader` reads them without Git,
/// and nobody but `unrestricted` reads `Private/`.
fn repository() -> (tempfile::TempDir, VaultPaths, Commits) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    git(root, &["-c", "init.defaultBranch=main", "init", "-q"]);
    git(root, &["config", "user.name", "Vulcan Test"]);
    git(root, &["config", "user.email", "vulcan@example.com"]);
    write(root, ".gitignore", ".vulcan/\n");
    write(root, "Home.md", "# Home\n\nFirst.\n");
    write(root, "Private/Secret.md", "# Secret\n\nclassified one\n");
    write(root, "Private/Draft.md", "# Draft\n\nnot yet public\n");
    let start = commit(root, "Start the vault");
    write(root, "Home.md", "# Home\n\nSecond.\n");
    write(root, "Private/Secret.md", "# Secret\n\nclassified two\n");
    let mixed = commit(root, "Edit Home and Private/Secret");
    write(root, "Home.md", "# Home\n\nThird.\n");
    let alone = commit(root, "Rewrite the home page");
    fs::create_dir_all(root.join("Projects")).unwrap();
    git(root, &["mv", "Private/Draft.md", "Projects/Alpha.md"]);
    let published = commit(root, "Publish the draft");
    write(
        root,
        "Projects/Alpha.md",
        "# Alpha\n\nnot yet public\n\nNow it is.\n",
    );
    commit(root, "Expand Alpha");
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(
        root.join(".vulcan/config.toml"),
        "[permissions.profiles.historian]\n\
         read = { allow = [\"note:Home.md\", \"folder:Projects/**\"] }\n\
         git = \"allow\"\n\n\
         [permissions.profiles.writer]\n\
         read = { allow = [\"note:Home.md\", \"folder:Projects/**\"] }\n\
         write = { allow = [\"note:Home.md\", \"folder:Projects/**\"] }\n\
         git = \"allow\"\n\n\
         [permissions.profiles.reader]\n\
         read = { allow = [\"note:Home.md\", \"folder:Projects/**\"] }\n\
         write = { allow = [\"note:Home.md\", \"folder:Projects/**\"] }\n",
    )
    .unwrap();
    let paths = VaultPaths::new(root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    let commits = Commits {
        start,
        mixed,
        alone,
        published,
    };
    (temporary, paths, commits)
}

fn get(paths: &VaultPaths, profile: &str, route: &str, query: &str) -> WebApiResponse {
    handle_web_api(
        paths,
        Some(profile),
        ADDRESS,
        &WebApiRequest {
            method: "GET",
            route,
            query,
            body: b"",
        },
    )
}

fn post(paths: &VaultPaths, profile: &str, route: &str, body: &Value) -> WebApiResponse {
    let body = body.to_string();
    handle_web_api(
        paths,
        Some(profile),
        ADDRESS,
        &WebApiRequest {
            method: "POST",
            route,
            query: "",
            body: body.as_bytes(),
        },
    )
}

fn summaries(body: &Value) -> Vec<Value> {
    body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["summary"].clone())
        .collect()
}

#[test]
fn a_timeline_pages_through_every_commit_of_the_note() {
    let (_temporary, paths, commits) = repository();
    let first = get(&paths, "unrestricted", "history", "path=Home&limit=2");
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(
        summaries(&first.body),
        ["Rewrite the home page", "Edit Home and Private/Secret"]
    );
    assert_eq!(first.body["next"], 2);
    assert_eq!(first.body["pending"], false);
    assert_eq!(first.body["entries"][0]["commit"], commits.alone.as_str());
    assert_eq!(first.body["entries"][0]["path"], "Home.md");
    assert_eq!(first.body["entries"][0]["redacted"], false);
    assert_eq!(
        first.body["entries"][1]["files"],
        json!(["Home.md", "Private/Secret.md"])
    );

    let last = get(
        &paths,
        "unrestricted",
        "history",
        "path=Home&limit=2&skip=2",
    );
    assert_eq!(summaries(&last.body), ["Start the vault"]);
    assert_eq!(last.body["next"], Value::Null);
    for query in [
        "path=Home&skip=-1",
        "path=Home&skip=x",
        "path=Home&limit=101",
    ] {
        assert_eq!(
            get(&paths, "unrestricted", "history", query).status,
            400,
            "{query}"
        );
    }
}

#[test]
fn a_commit_that_touched_hidden_files_shows_only_what_the_reader_may_see() {
    let (_temporary, paths, commits) = repository();
    let response = get(&paths, "historian", "history", "path=Home");
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(
        summaries(&response.body),
        [json!("Rewrite the home page"), Value::Null, Value::Null]
    );
    let mixed = &response.body["entries"][1];
    assert_eq!(mixed["commit"], commits.mixed.as_str());
    assert_eq!(mixed["redacted"], true);
    assert_eq!(mixed["files"], json!(["Home.md"]));
    let text = response.body.to_string();
    assert!(
        !text.contains("Private") && !text.contains("Secret"),
        "{text}"
    );

    let version = get(
        &paths,
        "historian",
        "history/version",
        &format!("path=Home&commit={}", commits.mixed),
    );
    assert_eq!(version.status, 200, "{}", version.body);
    assert_eq!(version.body["version"]["content"], "# Home\n\nSecond.\n");
    assert_eq!(version.body["version"]["summary"], Value::Null);
    assert!(!version.body.to_string().contains("Secret"));
}

#[test]
fn a_timeline_follows_renames_only_through_readable_paths() {
    let (_temporary, paths, commits) = repository();
    let everyone = get(&paths, "unrestricted", "history", "path=Projects/Alpha");
    assert_eq!(
        summaries(&everyone.body),
        ["Expand Alpha", "Publish the draft", "Start the vault"]
    );
    assert_eq!(everyone.body["entries"][2]["path"], "Private/Draft.md");

    // Before the move the note lived where the historian may not read: the
    // timeline ends at the move, which also changed that hidden path.
    let historian = get(
        &paths,
        "historian",
        "history",
        "path=Projects/Alpha&limit=1",
    );
    assert_eq!(historian.body["next"], 1);
    let historian = get(&paths, "historian", "history", "path=Projects/Alpha&skip=1");
    assert_eq!(historian.status, 200, "{}", historian.body);
    assert_eq!(
        historian.body["entries"][0]["commit"],
        commits.published.as_str()
    );
    assert_eq!(historian.body["entries"][0]["summary"], Value::Null);
    assert_eq!(
        historian.body["entries"][0]["files"],
        json!(["Projects/Alpha.md"])
    );
    assert_eq!(historian.body["entries"].as_array().unwrap().len(), 1);
    assert_eq!(historian.body["next"], Value::Null);
    assert!(!historian.body.to_string().contains("Private"));
    let before = get(
        &paths,
        "historian",
        "history/version",
        &format!("path=Projects/Alpha&commit={}", commits.start),
    );
    assert_eq!(before.status, 404, "{}", before.body);

    // Diffs work across the rename from the note's content.
    let diff = get(
        &paths,
        "unrestricted",
        "history/diff",
        &format!("path=Projects/Alpha&from={}", &commits.start[..10]),
    );
    assert_eq!(diff.status, 200, "{}", diff.body);
    assert_eq!(diff.body["from"]["path"], "Private/Draft.md");
    assert_eq!(diff.body["from"]["content"], "# Draft\n\nnot yet public\n");
    assert_eq!(diff.body["to"]["commit"], Value::Null);
    assert_eq!(
        diff.body["to"]["content"],
        "# Alpha\n\nnot yet public\n\nNow it is.\n"
    );
}

#[test]
fn versions_and_diffs_name_only_commits_of_the_note() {
    let (_temporary, paths, commits) = repository();
    let version = get(
        &paths,
        "historian",
        "history/version",
        &format!("path=Home.md&commit={}", &commits.start[..7]),
    );
    assert_eq!(version.status, 200, "{}", version.body);
    assert_eq!(version.body["note"], "Home.md");
    assert_eq!(version.body["version"]["commit"], commits.start.as_str());
    assert_eq!(version.body["version"]["content"], "# Home\n\nFirst.\n");

    let diff = get(
        &paths,
        "historian",
        "history/diff",
        &format!("path=Home&from={}&to={}", commits.start, commits.alone),
    );
    assert_eq!(diff.status, 200, "{}", diff.body);
    assert_eq!(diff.body["from"]["content"], "# Home\n\nFirst.\n");
    assert_eq!(diff.body["to"]["content"], "# Home\n\nThird.\n");
    assert_eq!(diff.body["to"]["commit"], commits.alone.as_str());

    // A commit that did not change Home.md names no version of it.
    let other = get(
        &paths,
        "historian",
        "history/version",
        &format!("path=Home&commit={}", commits.published),
    );
    assert_eq!(other.status, 404, "{}", other.body);
    for commit in ["HEAD", "main", "--all", "abc"] {
        let refused = get(
            &paths,
            "historian",
            "history/version",
            &format!("path=Home&commit={commit}"),
        );
        assert_eq!(refused.status, 400, "{commit}");
    }
    assert_eq!(
        get(&paths, "historian", "history/diff", "path=Home").status,
        400
    );
}

#[test]
fn a_hidden_note_has_no_history_exactly_like_a_missing_one() {
    let (_temporary, paths, commits) = repository();
    let ask = |note: &str| {
        let query = format!(
            "path={note}&commit={}&from={}",
            commits.mixed, commits.start
        );
        [
            get(&paths, "historian", "history", &query),
            get(&paths, "historian", "history/version", &query),
            get(&paths, "historian", "history/diff", &query),
            get(&paths, "historian", "pending", &query),
            post(
                &paths,
                "writer",
                "notes/restore",
                &json!({ "path": note, "commit": commits.mixed }),
            ),
        ]
    };
    for (hidden, missing) in ask("Private/Secret.md")
        .iter()
        .zip(ask("Private/Absent.md"))
    {
        assert_eq!(hidden.status, 404, "{}", hidden.body);
        assert_eq!(
            hidden.body.to_string().replace("Secret", "Absent"),
            missing.body.to_string()
        );
    }
}

#[test]
fn git_is_needed_for_versions_diffs_and_pending_changes() {
    let (_temporary, paths, commits) = repository();
    let timeline = get(&paths, "reader", "history", "path=Home");
    assert_eq!(timeline.status, 200);
    assert_eq!(timeline.body["unavailable"], "git_not_permitted");
    let pending = get(&paths, "reader", "pending", "");
    assert_eq!(pending.body["unavailable"], "git_not_permitted");
    let query = format!("path=Home&commit={0}&from={0}", commits.start);
    for route in ["history/version", "history/diff"] {
        assert_eq!(get(&paths, "reader", route, &query).status, 403, "{route}");
    }
    assert_eq!(get(&paths, "reader", "pending", "path=Home").status, 403);
    let restore = post(
        &paths,
        "reader",
        "notes/restore",
        &json!({ "path": "Home", "commit": commits.start }),
    );
    assert_eq!(restore.status, 403, "{}", restore.body);
}

#[test]
fn pending_changes_list_and_diff_only_readable_files() {
    let (temporary, paths, _commits) = repository();
    let root = temporary.path();
    write(root, "Home.md", "# Home\n\nThird, edited.\n");
    write(root, "Projects/Beta.md", "# Beta\n");
    write(root, "Private/Secret.md", "# Secret\n\nclassified three\n");
    write(root, "Private/New.md", "# New\n");
    scan_vault(&paths, ScanMode::Incremental).unwrap();

    let list = get(&paths, "historian", "pending", "");
    assert_eq!(list.status, 200, "{}", list.body);
    assert_eq!(
        list.body["files"],
        json!([
            { "path": "Home.md", "untracked": false, "exists": true },
            { "path": "Projects/Beta.md", "untracked": true, "exists": true },
        ])
    );
    let everything = get(&paths, "unrestricted", "pending", "");
    assert_eq!(everything.body["files"].as_array().unwrap().len(), 4);

    let home = get(&paths, "historian", "pending", "path=Home");
    assert_eq!(home.status, 200, "{}", home.body);
    assert_eq!(home.body["pending"], true);
    assert_eq!(home.body["from"]["content"], "# Home\n\nThird.\n");
    assert_eq!(home.body["to"]["content"], "# Home\n\nThird, edited.\n");
    let timeline = get(&paths, "historian", "history", "path=Home");
    assert_eq!(timeline.body["pending"], true);

    let beta = get(&paths, "historian", "pending", "path=Projects/Beta");
    assert_eq!(beta.body["pending"], true);
    assert_eq!(beta.body["from"], Value::Null);
    let alpha = get(&paths, "historian", "pending", "path=Projects/Alpha");
    assert_eq!(alpha.body["pending"], false);
    assert_eq!(alpha.body["from"]["content"], alpha.body["to"]["content"]);
}

#[test]
fn a_restore_sets_the_note_back_through_the_write_workflow() {
    let (temporary, paths, commits) = repository();
    let root = temporary.path();
    let preview = post(
        &paths,
        "writer",
        "notes/restore",
        &json!({ "path": "Home", "commit": commits.start, "dry_run": true }),
    );
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert_eq!(preview.body["would_change"], true);
    assert_eq!(preview.body["commit"], commits.start.as_str());
    assert_eq!(
        fs::read_to_string(root.join("Home.md")).unwrap(),
        "# Home\n\nThird.\n"
    );

    let stale = post(
        &paths,
        "writer",
        "notes/restore",
        &json!({ "path": "Home", "commit": commits.start, "expected_hash": "0".repeat(64) }),
    );
    assert_eq!(stale.status, 409, "{}", stale.body);

    let hash = preview.body["content_hash"].as_str().unwrap();
    let restored = post(
        &paths,
        "writer",
        "notes/restore",
        &json!({ "path": "Home", "commit": commits.start, "expected_hash": hash }),
    );
    assert_eq!(restored.status, 200, "{}", restored.body);
    assert_eq!(restored.body["path"], "Home.md");
    assert_eq!(
        fs::read_to_string(root.join("Home.md")).unwrap(),
        "# Home\n\nFirst.\n"
    );
    let pending = get(&paths, "writer", "pending", "path=Home");
    assert_eq!(pending.body["pending"], true);
    assert_eq!(pending.body["to"]["content"], "# Home\n\nFirst.\n");

    // Reading is not writing, and an unknown commit restores nothing.
    let read_only = post(
        &paths,
        "historian",
        "notes/restore",
        &json!({ "path": "Home", "commit": commits.start }),
    );
    assert_eq!(read_only.status, 403, "{}", read_only.body);
    let unknown = post(
        &paths,
        "writer",
        "notes/restore",
        &json!({ "path": "Home", "commit": commits.published }),
    );
    assert_eq!(unknown.status, 404, "{}", unknown.body);
}
