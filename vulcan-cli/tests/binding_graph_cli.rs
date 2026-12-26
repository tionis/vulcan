//! `vulcan graph bindings`, `file.bindings` and the binding findings of
//! `vulcan doctor` (roadmap 15.2) over a vault with authored bindings and
//! route state.

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

fn vulcan(root: &std::path::Path) -> Command {
    let mut command = Command::cargo_bin("vulcan").expect("binary should build");
    command.arg("--root").arg(root).env("TZ", "UTC");
    command
}

fn stdout(command: &mut Command) -> String {
    let output = command.output().expect("vulcan runs");
    assert!(
        output.status.success(),
        "vulcan failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 output")
}

fn json_lines(root: &std::path::Path, args: &[&str]) -> Vec<Value> {
    stdout(vulcan(root).args(["--output", "json"]).args(args))
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect()
}

fn vault() -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    let root = dir.path();
    std::fs::create_dir_all(root.join(".vulcan/integrations/silverbullet")).unwrap();
    std::fs::create_dir_all(root.join("Space")).unwrap();
    std::fs::write(
        root.join(".vulcan/config.toml"),
        "[integrations.routes.space]\nconnector = \"silverbullet\"\nprofile = \"sb\"\ndirection = \"pull\"\n\n\
         [integrations.routes.wiki]\nconnector = \"outline\"\nprofile = \"docs\"\ndirection = \"push\"\n",
    )
    .unwrap();
    for (path, text) in [
        (
            "Published.md",
            "---\nvulcan:\n  bindings:\n    - route: wiki\n      remote_id: 0193f7a2-5b6c-7d8e-9f00-aabbccddeeff\n      relation: publication\n      note: kept\n---\nBody\n",
        ),
        (
            "Copy.md",
            "---\nvulcan:\n  bindings:\n    - {route: wiki, remote_id: 0193F7A2-5B6C-7D8E-9F00-AABBCCDDEEFF, relation: mirror}\n---\nBody\n",
        ),
        ("Space/Page.md", "Pulled\n"),
        ("Plain.md", "Nothing bound\n"),
    ] {
        std::fs::write(root.join(path), text).unwrap();
    }
    let mapping = |local: &str| {
        serde_json::json!({
            "local_path": local, "revision": "r1", "last_modified": 1, "size": 3, "local_hash": "h", "base": "b"
        })
    };
    // Route state in the legacy location, which reads fall back to.
    std::fs::write(
        root.join(".vulcan/integrations/silverbullet/space.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "space_url": "https://sb.example/",
            "files": { "Page.md": mapping("Space/Page.md"), "Gone.md": mapping("Space/Gone.md") }
        }))
        .unwrap(),
    )
    .unwrap();
    stdout(vulcan(root).arg("scan"));
    dir
}

#[test]
fn graph_bindings_lists_typed_edges_with_authored_and_resolved_forms() {
    let dir = vault();
    let root = dir.path();
    let edges = json_lines(root, &["graph", "bindings"]);
    let summary: Vec<(Option<&str>, &str, &str, Vec<&str>)> = edges
        .iter()
        .map(|edge| {
            (
                edge["path"].as_str(),
                edge["edge"].as_str().unwrap(),
                edge["origin"].as_str().unwrap(),
                edge["issues"].as_array().map_or_else(Vec::new, |issues| {
                    issues.iter().filter_map(Value::as_str).collect()
                }),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                Some("Copy.md"),
                "mirrors",
                "frontmatter",
                vec!["multiply-bound"]
            ),
            (
                Some("Published.md"),
                "published_to",
                "frontmatter",
                vec!["unknown-binding-key", "multiply-bound"]
            ),
            (
                Some("Space/Page.md"),
                "imported_from",
                "route_state",
                vec![]
            ),
            (None, "imported_from", "route_state", vec!["unbound-remote"]),
        ]
    );
    // The authored entry is kept exactly, unknown key included.
    assert_eq!(edges[1]["authored"]["note"], "kept");
    assert_eq!(edges[1]["source"], "vulcan.bindings[0]");
    assert_eq!(edges[0]["remote_key"], edges[1]["remote_key"]);
    assert_eq!(edges[3]["resolved"]["local_path"], "Space/Gone.md");

    let imported = json_lines(root, &["graph", "bindings", "--edge", "import", "--issues"]);
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0]["remote_id"], "Gone.md");
    let one = json_lines(root, &["graph", "bindings", "--note", "Page"]);
    assert_eq!(one.len(), 1);

    let human = stdout(vulcan(root).args(["graph", "bindings", "space"]));
    assert!(human.contains("- Space/Page.md --imported_from--> space:Page.md (route_state)"));
    assert!(human
        .contains("- (no note) --imported_from--> space:Gone.md (route_state) [unbound-remote]"));

    vulcan(root)
        .args(["graph", "bindings", "--edge", "sideways"])
        .assert()
        .failure();
}

#[test]
fn file_bindings_answers_queries_and_doctor_reports_findings() {
    let dir = vault();
    let root = dir.path();
    // Doctor refreshes the projection that file.bindings reads.
    let doctor: Value =
        serde_json::from_str(&stdout(vulcan(root).args(["--output", "json", "doctor"]))).unwrap();
    let codes: Vec<(&str, &str)> = doctor["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| {
            (
                issue["document_path"].as_str().unwrap(),
                issue["code"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        codes,
        [
            ("Published.md", "unknown-binding-key"),
            ("Copy.md", "multiply-bound"),
            ("Published.md", "multiply-bound"),
            ("Space/Gone.md", "unbound-remote"),
        ]
    );

    let rows = json_lines(
        root,
        &[
            "query",
            "--format",
            "paths",
            "LIST WHERE any(map(file.bindings, (b) => b.route = \"space\"))",
        ],
    );
    let text = serde_json::to_string(&rows).unwrap();
    assert!(text.contains("Space/Page"), "{text}");
    assert!(!text.contains("Published"), "{text}");
}
