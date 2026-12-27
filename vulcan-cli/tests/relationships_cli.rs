//! Typed relationships: the `[relationships]` registry, its Wikilink Types
//! importer, and `vulcan graph relationships`.

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::TempDir;
use vulcan_test_support::vulcan_command;

fn vulcan(vault: &Path) -> Command {
    let mut command = vulcan_command();
    command.arg("--root").arg(vault);
    command
}

fn json(assert: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&assert.get_output().stdout).expect("JSON output")
}

fn json_lines(assert: &assert_cmd::assert::Assert) -> Vec<Value> {
    String::from_utf8_lossy(&assert.get_output().stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect()
}

fn write(vault: &Path, path: &str, contents: &str) {
    let path = vault.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(path, contents).expect("write");
}

fn read(vault: &Path, path: &str) -> String {
    fs::read_to_string(vault.join(path)).expect("read")
}

/// A scanned vault with Wikilink Types settings, not yet imported.
fn fixture() -> TempDir {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    write(
        vault,
        ".obsidian/plugins/wikilink-types/data.json",
        r#"{"relationshipTypes":[
            {"key":"supersedes","label":"Supersedes","description":"Replaces an earlier note"},
            {"key":"references","label":"References","description":"Cites the target"}
        ]}"#,
    );
    write(vault, "ADR 1.md", "# ADR 1\n");
    write(vault, "Library.md", "# Library\n");
    write(
        vault,
        "ADR 2.md",
        "---\nsupersedes:\n  - \"[[ADR 1]]\"\n---\n# ADR 2\n\n[[ADR 1|@supersedes it]], [[Library|@references]], [[Library|meet @noon]].\n",
    );
    fs::create_dir_all(vault.join(".vulcan")).expect(".vulcan");
    vulcan(vault).args(["scan", "--full"]).assert().success();
    temp
}

#[test]
fn import_then_list_filter_and_group_typed_relationships() {
    let temp = fixture();
    let vault = temp.path();

    let none = vulcan(vault)
        .args(["graph", "relationships"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&none.get_output().stdout).contains("No relationship types"));

    let dry_run = json(
        &vulcan(vault)
            .args([
                "--output",
                "json",
                "config",
                "import",
                "wikilink-types",
                "--dry-run",
            ])
            .assert()
            .success(),
    );
    assert_eq!(dry_run["plugin"], "wikilink-types");
    assert!(
        !vault.join(".vulcan/config.toml").exists()
            || !read(vault, ".vulcan/config.toml").contains("relationships")
    );
    vulcan(vault)
        .args(["config", "import", "wikilink-types", "--apply"])
        .assert()
        .success();
    let config = read(vault, ".vulcan/config.toml");
    assert!(config.contains("[[relationships.types]]"), "{config}");
    assert!(config.contains("frontmatter = \"mirror\""), "{config}");

    let edges = json_lines(
        &vulcan(vault)
            .args(["--output", "json", "graph", "relationships"])
            .assert()
            .success(),
    );
    let summary = edges
        .iter()
        .map(|edge| {
            format!(
                "{} {} {}",
                edge["type"].as_str().unwrap(),
                edge["origin"].as_str().unwrap(),
                edge["target_path"].as_str().unwrap()
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        summary,
        [
            "supersedes alias ADR 1.md",
            "references alias Library.md",
            "supersedes frontmatter ADR 1.md"
        ]
    );
    assert_eq!(edges[0]["raw_text"], "[[ADR 1|@supersedes it]]");
    assert_eq!(edges[0]["label"], "Supersedes");

    let grouped = json_lines(
        &vulcan(vault)
            .args([
                "--output",
                "json",
                "graph",
                "relationships",
                "--group-by",
                "type",
                "--target",
                "ADR 1",
            ])
            .assert()
            .success(),
    );
    assert_eq!(grouped.len(), 1);
    assert_eq!(grouped[0]["key"], "supersedes");
    assert_eq!(grouped[0]["count"], 2);

    let human = vulcan(vault)
        .args([
            "graph",
            "relationships",
            "--origin",
            "alias",
            "--type",
            "references",
        ])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&human.get_output().stdout),
        "- ADR 2.md --references--> Library.md (alias)\n"
    );

    vulcan(vault)
        .args(["graph", "relationships", "--type", "noon"])
        .assert()
        .failure();
    vulcan(vault)
        .args(["graph", "relationships", "--origin", "body"])
        .assert()
        .failure();
}

#[test]
fn reconcile_reports_by_default_and_writes_only_with_a_direction() {
    let temp = fixture();
    let vault = temp.path();
    vulcan(vault)
        .args(["config", "import", "wikilink-types", "--apply"])
        .assert()
        .success();
    let before = read(vault, "ADR 2.md");

    let report = json(
        &vulcan(vault)
            .args(["--output", "json", "refactor", "relationships", "reconcile"])
            .assert()
            .success(),
    );
    assert_eq!(report["direction"], Value::Null);
    assert_eq!(report["dry_run"], true);
    assert_eq!(
        report["notes"][0]["conflicts"][0]["code"],
        "missing-in-frontmatter"
    );
    assert_eq!(read(vault, "ADR 2.md"), before);

    let planned = json(
        &vulcan(vault)
            .args([
                "--output",
                "json",
                "refactor",
                "relationships",
                "reconcile",
                "--direction",
                "alias-to-frontmatter",
                "--format",
                "wikilink-types",
                "--dry-run",
            ])
            .assert()
            .success(),
    );
    assert_eq!(planned["updated"][0], "ADR 2.md");
    assert_eq!(planned["notes"][0]["additions"][0]["text"], "[[Library]]");
    assert_eq!(read(vault, "ADR 2.md"), before);

    vulcan(vault)
        .args([
            "refactor",
            "relationships",
            "reconcile",
            "--direction",
            "alias-to-frontmatter",
            "--format",
            "wikilink-types",
        ])
        .assert()
        .success();
    assert!(read(vault, "ADR 2.md").starts_with(
        "---\nsupersedes:\n  - \"[[ADR 1]]\"\nreferences:\n  - \"[[Library]]\"\n---\n"
    ));
    let clean = vulcan(vault)
        .args(["refactor", "relationships", "reconcile"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&clean.get_output().stdout).contains("agree"));
}
