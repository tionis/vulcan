//! `vulcan canvas`: indexed JSON Canvas files, and how canvases show in
//! search, backlinks, and doctor.

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

/// The `canvas` fixture vault, scanned.
fn vault() -> (TempDir, String) {
    let temp = TempDir::new().expect("temp dir");
    let root = temp.path().join("vault");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults/canvas"),
        &root,
    );
    let root = root.to_str().expect("utf-8 path").to_string();
    vulcan(&root).args(["init"]).assert().success();
    vulcan(&root).args(["scan"]).assert().success();
    (temp, root)
}

fn vulcan(root: &str) -> Command {
    let mut command = Command::cargo_bin("vulcan").expect("binary should build");
    command.args(["--root", root]);
    command
}

fn json(root: &str, args: &[&str]) -> Value {
    let assert = vulcan(root)
        .args(["--output", "json"])
        .args(args)
        .assert()
        .success();
    serde_json::from_slice(&assert.get_output().stdout).expect("JSON output")
}

fn json_lines(root: &str, args: &[&str]) -> Vec<Value> {
    let assert = vulcan(root)
        .args(["--output", "json"])
        .args(args)
        .assert()
        .success();
    String::from_utf8_lossy(&assert.get_output().stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect()
}

#[test]
fn list_without_or_with_the_subcommand_shows_every_canvas() {
    let (_temp, root) = vault();
    for args in [&["canvas"][..], &["canvas", "list"]] {
        let rows = json_lines(&root, args);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["path"], "Boards/Broken.canvas");
        assert_eq!(rows[0]["valid"], false);
        assert_eq!(rows[1]["path"], "Boards/Plan.canvas");
        assert_eq!(rows[1]["nodes"], 6);
        assert_eq!(rows[1]["edges"], 2);
        assert_eq!(rows[1]["broken_refs"], 1);
    }
}

#[test]
fn a_canvas_alone_or_show_summarizes_it() {
    let (_temp, root) = vault();
    for args in [
        &["canvas", "Plan"][..],
        &["canvas", "show", "Boards/Plan.canvas"],
    ] {
        let summary = json(&root, args);
        assert_eq!(summary["path"], "Boards/Plan.canvas");
        assert_eq!(summary["node_counts"]["file"], 3);
        assert_eq!(summary["edge_count"], 2);
        assert_eq!(summary["refs_found"], 3);
        assert_eq!(summary["refs_missing"], 1);
        assert_eq!(summary["groups"][0]["children"][0], "idea");
    }
}

#[test]
fn nodes_edges_and_refs_list_the_indexed_canvas() {
    let (_temp, root) = vault();
    let nodes = json(&root, &["canvas", "nodes", "Plan"]);
    assert_eq!(nodes["nodes"].as_array().map(Vec::len), Some(6));
    assert_eq!(nodes["nodes"][1]["type"], "text");
    assert_eq!(nodes["nodes"][1]["group"], "research");

    let edges = json(&root, &["canvas", "edges", "Plan"]);
    assert_eq!(edges["edges"][0]["label"], "informs");
    assert_eq!(edges["edges"][0]["to_preview"], "Projects/Alpha.md");

    let refs = json(&root, &["canvas", "refs", "Plan"]);
    let statuses = refs["refs"]
        .as_array()
        .expect("refs")
        .iter()
        .map(|reference| {
            format!(
                "{}:{}",
                reference["target"].as_str().unwrap_or_default(),
                reference["status"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        statuses,
        [
            "Assets/backdrop.png:found",
            "Projects/Alpha.md:found",
            "Projects/Beta.md:found",
            "Projects/Gone.md:missing"
        ]
    );

    vulcan(&root)
        .args(["canvas", "nodes", "Nowhere"])
        .assert()
        .failure();
}

#[test]
fn validate_fails_on_an_invalid_canvas_and_warns_otherwise() {
    let (_temp, root) = vault();
    let report = json(&root, &["canvas", "validate", "Plan"]);
    assert_eq!(report["valid"], true);
    assert_eq!(report["warnings"][0]["code"], "broken_canvas_ref");

    let assert = vulcan(&root)
        .args([
            "--output",
            "json",
            "canvas",
            "validate",
            "Boards/Broken.canvas",
        ])
        .assert()
        .failure();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout);
    let report: Value =
        serde_json::from_str(stdout.lines().next().expect("report")).expect("JSON report");
    assert_eq!(report["errors"][0]["code"], "invalid_canvas");
}

#[test]
fn canvases_show_in_search_backlinks_and_doctor() {
    let (_temp, root) = vault();
    let hits = json_lines(&root, &["search", "quokkas"]);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["document_path"], "Boards/Plan.canvas");
    assert_eq!(hits[0]["heading_path"][1], "Research");

    let backlinks = json_lines(&root, &["note", "backlinks", "Projects/Alpha"]);
    assert_eq!(backlinks.len(), 1);
    assert_eq!(backlinks[0]["source_path"], "Boards/Plan.canvas");
    assert_eq!(backlinks[0]["link_kind"], "canvas_file_ref");
    assert_eq!(backlinks[0]["context"]["text"], "Plan.canvas: informs");

    let assert = vulcan(&root).args(["--output", "json", "doctor"]).assert();
    let doctor: Value = serde_json::from_slice(&assert.get_output().stdout).expect("doctor JSON");
    assert_eq!(doctor["summary"]["broken_canvas_refs"], 1);
    assert_eq!(
        doctor["broken_canvas_refs"][0]["target"],
        "Projects/Gone.md"
    );
}
