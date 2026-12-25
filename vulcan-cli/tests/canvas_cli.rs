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
    assert_eq!(hits[0]["document_type"], "canvas");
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

/// The `excalidraw` fixture vault, scanned.
fn drawing_vault() -> (TempDir, String) {
    let temp = TempDir::new().expect("temp dir");
    let root = temp.path().join("vault");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults/excalidraw"),
        &root,
    );
    let root = root.to_str().expect("utf-8 path").to_string();
    vulcan(&root).args(["init"]).assert().success();
    vulcan(&root).args(["scan"]).assert().success();
    (temp, root)
}

#[test]
fn list_show_nodes_and_refs_cover_excalidraw_drawings() {
    let (_temp, root) = drawing_vault();
    let rows = json_lines(&root, &["canvas", "list"]);
    let listed = rows
        .iter()
        .map(|row| {
            format!(
                "{} {} {} {}",
                row["path"].as_str().unwrap_or_default(),
                row["kind"].as_str().unwrap_or_default(),
                row["nodes"],
                row["valid"]
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        [
            "Drawings/Broken.excalidraw excalidraw 0 false",
            "Drawings/Hidden.excalidraw.md excalidraw 1 true",
            "Drawings/Map.excalidraw.md excalidraw 6 true",
            "Drawings/Sketch.excalidraw excalidraw 3 true",
        ]
    );

    for args in [
        &["canvas", "Map"][..],
        &["canvas", "show", "Map.excalidraw"],
    ] {
        let summary = json(&root, args);
        assert_eq!(summary["path"], "Drawings/Map.excalidraw.md");
        assert_eq!(summary["kind"], "excalidraw");
        assert_eq!(summary["format"], "compressed-json");
        assert_eq!(summary["element_counts"]["image"], 1);
        assert_eq!(summary["refs_found"], 2);
        assert_eq!(summary["refs_missing"], 1);
        assert_eq!(summary["text"][1], "Quokka habitats");
    }

    let nodes = json(&root, &["canvas", "nodes", "Map"]);
    assert_eq!(nodes["elements"].as_array().map(Vec::len), Some(6));
    assert_eq!(nodes["elements"][4]["type"], "arrow");
    assert_eq!(nodes["elements"][4]["start"], "box");
    assert_eq!(nodes["elements"][3]["file"], "[[backdrop.png]]");

    let refs = json(&root, &["canvas", "refs", "Hidden"]);
    assert_eq!(refs["refs"][0]["target"], "Projects/Beta");
    assert_eq!(refs["refs"][0]["status"], "found");
    assert_eq!(refs["refs"][0]["resolved_path"], "Projects/Beta.md");

    let human = vulcan(&root)
        .args(["canvas", "refs", "Map"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&human.get_output().stdout).to_string();
    assert!(stdout.contains("[missing] Gone (link `lost`)"), "{stdout}");

    // Drawings have no edges; `canvas edges` says where to look.
    let assert = vulcan(&root)
        .args(["canvas", "edges", "Map"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).to_string();
    assert!(stderr.contains("canvas nodes"), "{stderr}");
}

#[test]
fn validate_reads_drawings_and_search_finds_their_text() {
    let (_temp, root) = drawing_vault();
    let report = json(&root, &["canvas", "validate", "Sketch"]);
    assert_eq!(report["valid"], true);
    let assert = vulcan(&root)
        .args([
            "--output",
            "json",
            "canvas",
            "validate",
            "Drawings/Broken.excalidraw",
        ])
        .assert()
        .failure();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout);
    let report: Value =
        serde_json::from_str(stdout.lines().next().expect("report")).expect("JSON report");
    assert_eq!(report["errors"][0]["code"], "invalid_drawing");

    let hits = json_lines(&root, &["search", "kangaroo type:excalidraw"]);
    assert_eq!(hits[0]["document_path"], "Drawings/Sketch.excalidraw");
    assert_eq!(hits[0]["document_type"], "excalidraw");
    let hits = json_lines(&root, &["search", "quokka type:excalidraw"]);
    assert_eq!(hits[0]["document_path"], "Drawings/Map.excalidraw.md");
    assert_eq!(hits[0]["document_type"], "excalidraw");
    let backlinks = json_lines(&root, &["note", "backlinks", "Projects/Beta"]);
    let sources = backlinks
        .iter()
        .map(|row| row["source_path"].as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    assert!(
        sources.contains(&"Drawings/Sketch.excalidraw".to_string()),
        "{sources:?}"
    );
    assert!(
        sources.contains(&"Drawings/Hidden.excalidraw.md".to_string()),
        "{sources:?}"
    );
}

#[test]
fn excalidraw_drawings_are_graph_nodes_not_notes() {
    let (_temp, root) = drawing_vault();
    let stats = json(&root, &["graph", "stats"]);
    // Sketch and Broken; the .excalidraw.md drawings are notes.
    assert_eq!(stats["excalidraw_count"], 2);
    // Home, Alpha, Beta, the two drawing notes and the two drawings.
    assert_eq!(stats["note_count"], 7);
    assert_eq!(stats["attachment_count"], 1);
    assert!(stats.get("canvas_count").is_none(), "{stats}");

    let backlinks = json_lines(&root, &["note", "backlinks", "Projects/Beta"]);
    let sketch = backlinks
        .iter()
        .find(|row| row["source_path"] == "Drawings/Sketch.excalidraw")
        .expect("the drawing links Beta");
    assert_eq!(sketch["context"]["text"], "Sketch.excalidraw");

    // The note listing (browse, the web explorer) leaves drawing files out.
    let notes = json_lines(&root, &["ls"]);
    let paths = notes.iter().filter_map(Value::as_str).collect::<Vec<_>>();
    assert!(
        paths.iter().all(|path| !path.ends_with(".excalidraw")),
        "{paths:?}"
    );
    assert!(paths.contains(&"Drawings/Map.excalidraw.md"), "{paths:?}");
}

#[test]
fn link_and_graph_commands_accept_a_canvas() {
    let (_temp, root) = vault();
    let links = json_lines(&root, &["note", "links", "Plan.canvas"]);
    let targets = links
        .iter()
        .map(|link| link["resolved_target_path"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        targets,
        [
            Some("Assets/backdrop.png"),
            Some("Projects/Alpha.md"),
            Some("Projects/Beta.md"),
            None
        ]
    );
    let backlinks = json_lines(&root, &["note", "backlinks", "Boards/Plan.canvas"]);
    assert_eq!(backlinks.len(), 1);
    assert_eq!(backlinks[0]["source_path"], "Home.md");

    let path = json(
        &root,
        &["graph", "path", "Boards/Plan.canvas", "Projects/Beta"],
    );
    assert_eq!(
        path["path"],
        serde_json::json!(["Boards/Plan.canvas", "Projects/Beta.md"])
    );
    // A canvas is named with its extension, never by its bare name.
    vulcan(&root)
        .args(["--output", "json", "note", "links", "Plan"])
        .assert()
        .failure();
}

#[test]
fn status_and_cache_inspect_count_canvases_and_drawings_as_their_own_kinds() {
    let (_temp, root) = vault();
    let status = json(&root, &["status"]);
    assert_eq!(status["note_count"], 3);
    assert_eq!(status["canvas_count"], 2);
    assert_eq!(status["attachment_count"], 1, "{status}");
    assert!(status.get("excalidraw_count").is_none(), "{status}");
    let human = vulcan(&root).arg("status").assert().success();
    let human = String::from_utf8_lossy(&human.get_output().stdout).to_string();
    assert!(
        human.contains("Notes:      3  attachments: 1  canvases: 2\n"),
        "{human}"
    );

    let cache = json(&root, &["cache", "inspect"]);
    assert_eq!(cache["documents"], 6);
    assert_eq!(cache["notes"], 3);
    assert_eq!(cache["canvases"], 2);
    assert_eq!(cache["drawings"], 0);
    assert_eq!(cache["attachments"], 1, "{cache}");

    let (_temp, root) = drawing_vault();
    let status = json(&root, &["status"]);
    // Home, Alpha, Beta and the two `.excalidraw.md` drawing notes.
    assert_eq!(status["note_count"], 5);
    assert_eq!(status["excalidraw_count"], 2);
    assert_eq!(status["attachment_count"], 1, "{status}");
    assert!(status.get("canvas_count").is_none(), "{status}");

    let cache = json(&root, &["cache", "inspect"]);
    assert_eq!(cache["documents"], 8);
    assert_eq!(cache["drawings"], 2);
    assert_eq!(cache["canvases"], 0);
    assert_eq!(cache["attachments"], 1, "{cache}");
}

#[test]
fn a_profile_reads_hidden_canvases_and_files_as_missing() {
    let (_temp, root) = vault();
    fs::write(
        Path::new(&root).join("Projects/Beta.md"),
        "---\ntags: [secret]\n---\n# Beta\n",
    )
    .expect("write note");
    fs::write(
        Path::new(&root).join(".vulcan/config.local.toml"),
        "[permissions.profiles.reader]\nread = { allow = [\"folder:**\"], deny = [\"tag:secret\", \"note:Boards/Broken.canvas\"] }\n",
    )
    .expect("write config");
    vulcan(&root).args(["scan"]).assert().success();
    let as_reader = |args: &[&str]| {
        let mut all = vec!["--permissions", "reader"];
        all.extend_from_slice(args);
        all.into_iter().map(str::to_string).collect::<Vec<_>>()
    };
    let run = |args: &[&str]| {
        json(
            &root,
            &as_reader(args)
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        )
    };

    let summary = run(&["canvas", "Plan"]);
    assert_eq!(summary["refs_found"], 2);
    assert_eq!(summary["refs_missing"], 2);
    let beta = &summary["refs"][2];
    assert_eq!(beta["target"], "Projects/Beta.md");
    assert_eq!(beta["status"], "missing");
    assert!(beta.get("resolved_path").is_none());

    let rows = json_lines(
        &root,
        &as_reader(&["canvas", "list"])
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["broken_refs"], 2);

    // A hidden canvas fails exactly as a missing one does.
    let failure = |reference: &str| {
        let assert = vulcan(&root)
            .args(as_reader(&["canvas", "show", reference]))
            .assert()
            .failure();
        String::from_utf8_lossy(&assert.get_output().stderr).replace(reference, "<ref>")
    };
    assert_eq!(
        failure("Boards/Broken.canvas"),
        failure("Boards/Nowhere.canvas")
    );
}
