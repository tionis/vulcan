use std::fs;

use serde_json::Value;
use vulcan_core::{scan_vault, ScanMode, VaultPaths};

use super::*;

const ADDRESS: WebAppAddress<'static> = WebAppAddress {
    base: "/mcp/app/",
    vault: "v",
};

const BOARD: &str = r##"{
  "nodes": [
    {"id": "g", "type": "group", "x": -40, "y": -40, "width": 900, "height": 500,
     "label": "Plan", "color": "4", "background": "media/bg.png"},
    {"id": "t", "type": "text", "x": 0, "y": 0, "width": 300, "height": 120,
     "text": "# Start\n\nSee [[Alpha]] and #idea."},
    {"id": "f", "type": "file", "x": 400, "y": 0, "width": 300, "height": 200,
     "file": "Projects/Alpha.md", "subpath": "#Goals"},
    {"id": "s", "type": "file", "x": 400, "y": 250, "width": 300, "height": 200,
     "file": "Private/Secret.md"},
    {"id": "m", "type": "file", "x": 0, "y": 250, "width": 300, "height": 200,
     "file": "Projects/Gone.md"},
    {"id": "i", "type": "file", "x": 0, "y": 500, "width": 300, "height": 200,
     "file": "media/pic.png"},
    {"id": "c", "type": "file", "x": 400, "y": 500, "width": 300, "height": 100,
     "file": "Boards/Other.canvas"},
    {"id": "l", "type": "link", "x": 0, "y": 750, "width": 300, "height": 80,
     "url": "https://example.com/page"}
  ],
  "edges": [
    {"id": "e1", "fromNode": "t", "fromSide": "right", "toNode": "f", "toSide": "left",
     "label": "details", "color": "#ff0000"}
  ]
}"##;

fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (path, content) in [
        ("Home.md", "# Home\n\nTagged #idea.\n"),
        (
            "Projects/Alpha.md",
            "# Alpha\n\nIntro.\n\n## Goals\n\nShip the canvas.\n\n## Later\n\nNot shown.\n",
        ),
        ("Private/Secret.md", "# Secret\n\nHidden words.\n"),
        ("Private/Hidden.canvas", "{}"),
        ("media/pic.png", "\u{89}PNG fake"),
        ("media/bg.png", "\u{89}PNG fake"),
        ("Boards/Plan.canvas", BOARD),
        ("Boards/Other.canvas", r#"{"nodes": []}"#),
        (
            "Boards/Broken.canvas",
            r#"{"nodes": [{"id": "x", "type": "shape"}]}"#,
        ),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(
        root.join(".vulcan/config.toml"),
        r#"
[sites.projects]
root = "Projects"

[permissions.profiles.scoped]
read = { allow = ["note:Home.md", "folder:Projects/**", "folder:media/**", "folder:Boards/**"] }
"#,
    )
    .unwrap();
    let paths = VaultPaths::new(root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (temporary, paths)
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

fn canvas_paths(body: &Value) -> Vec<&str> {
    body["canvases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|canvas| canvas["path"].as_str().unwrap())
        .collect()
}

fn node<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == id)
        .unwrap_or_else(|| panic!("no node {id}"))
}

#[test]
fn canvases_are_listed_where_the_reader_may_read_them_and_the_site_shows_them() {
    let (_temporary, paths) = vault();
    let all = get(&paths, "unrestricted", "canvas", "");
    assert_eq!(all.status, 200, "{}", all.body);
    assert_eq!(
        canvas_paths(&all.body),
        [
            "Boards/Broken.canvas",
            "Boards/Other.canvas",
            "Boards/Plan.canvas",
            "Private/Hidden.canvas"
        ]
    );
    assert_eq!(all.body["canvases"][2]["title"], "Plan");
    // The explorer's note list carries them too.
    let notes = get(&paths, "scoped", "notes", "");
    assert_eq!(
        canvas_paths(&notes.body),
        [
            "Boards/Broken.canvas",
            "Boards/Other.canvas",
            "Boards/Plan.canvas"
        ]
    );
    let site = get(&paths, "unrestricted", "canvas", "site=projects");
    assert!(canvas_paths(&site.body).is_empty(), "{}", site.body);
}

#[test]
fn a_canvas_comes_parsed_with_rendered_text_and_resolved_files() {
    let (_temporary, paths) = vault();
    let response = get(&paths, "unrestricted", "canvas/Boards/Plan.canvas", "");
    assert_eq!(response.status, 200, "{}", response.body);
    let body = &response.body;
    assert_eq!(body["path"], "Boards/Plan.canvas");
    assert_eq!(body["title"], "Plan");
    let ids = body["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        ["g", "t", "f", "s", "m", "i", "c", "l"],
        "z-order kept"
    );

    let text = node(body, "t");
    assert_eq!(text["type"], "text");
    assert_eq!(
        (text["x"].as_f64(), text["width"].as_f64()),
        (Some(0.0), Some(300.0))
    );
    let html = text["html"].as_str().unwrap();
    assert!(html.contains("<h1"), "{html}");
    assert!(
        html.contains(r#"href="/mcp/app/v/n/Projects/Alpha.md""#),
        "{html}"
    );
    assert!(html.contains("/mcp/app/v/tags/idea"), "{html}");

    let file = &node(body, "f")["ref"];
    assert_eq!(file["status"], "note");
    assert_eq!(file["title"], "Alpha");
    assert_eq!(file["heading"], "Goals");
    assert_eq!(file["href"], "/mcp/app/v/n/Projects/Alpha.md");
    let excerpt = file["html"].as_str().unwrap();
    assert!(excerpt.contains("Ship the canvas"), "{excerpt}");
    assert!(
        !excerpt.contains("Not shown"),
        "only the subpath's section: {excerpt}"
    );

    // Unrestricted, the secret note is readable; a missing one is not.
    assert_eq!(node(body, "s")["ref"]["status"], "note");
    assert_eq!(
        node(body, "m")["ref"],
        serde_json::json!({ "status": "unavailable" })
    );

    let image = &node(body, "i")["ref"];
    assert_eq!(image["status"], "file");
    assert_eq!(image["image"], true);
    assert_eq!(image["href"], "/mcp/app/api/v/files/media/pic.png");
    let other = &node(body, "c")["ref"];
    assert_eq!(other["status"], "canvas");
    assert_eq!(other["title"], "Other");
    assert_eq!(other["href"], "/mcp/app/v/c/Boards/Other.canvas");

    let group = node(body, "g");
    assert_eq!(group["label"], "Plan");
    assert_eq!(group["color"], "4");
    assert_eq!(
        group["background_href"],
        "/mcp/app/api/v/files/media/bg.png"
    );
    assert_eq!(node(body, "l")["url"], "https://example.com/page");

    let edge = &body["edges"][0];
    assert_eq!(edge["from_node"], "t");
    assert_eq!(edge["to_side"], "left");
    assert_eq!(edge["from_end"], "none");
    assert_eq!(edge["to_end"], "arrow");
    assert_eq!(edge["label"], "details");
    assert_eq!(edge["color"], "#ff0000");
}

#[test]
fn a_file_node_shows_only_notes_the_reader_may_read() {
    let (_temporary, paths) = vault();
    let response = get(&paths, "scoped", "canvas/Boards/Plan.canvas", "");
    assert_eq!(response.status, 200, "{}", response.body);
    let secret = &node(&response.body, "s")["ref"];
    // Unreadable reads as missing: nothing about the note, not even that it exists.
    assert_eq!(*secret, serde_json::json!({ "status": "unavailable" }));
    assert!(!response.body.to_string().contains("Hidden words"));
    assert_eq!(node(&response.body, "f")["ref"]["status"], "note");
}

#[test]
fn unreadable_missing_invalid_and_other_files_are_refused() {
    let (_temporary, paths) = vault();
    for (profile, route) in [
        ("scoped", "canvas/Private/Hidden.canvas"),
        ("unrestricted", "canvas/Boards/Nothing.canvas"),
        ("unrestricted", "canvas/Home.md"),
        ("unrestricted", "canvas/../Boards/Plan.canvas"),
    ] {
        let response = get(&paths, profile, route, "");
        assert_eq!(response.status, 404, "{route}: {}", response.body);
        assert_eq!(response.body["error"]["code"], "not_found");
    }
    let broken = get(&paths, "unrestricted", "canvas/Boards/Broken.canvas", "");
    assert_eq!(broken.status, 422, "{}", broken.body);
    assert_eq!(broken.body["error"]["code"], "invalid_canvas");
    assert!(broken.body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("nodes[0]"));
    // Paths in the address are percent-encoded, as for files.
    let encoded = get(&paths, "unrestricted", "canvas/Boards/Plan%2Ecanvas", "");
    assert_eq!(encoded.status, 200, "{}", encoded.body);
}
