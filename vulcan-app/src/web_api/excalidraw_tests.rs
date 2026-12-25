use std::fs;

use serde_json::{json, Value};
use vulcan_core::{scan_vault, ScanMode, VaultPaths};

use super::*;

const ADDRESS: WebAppAddress<'static> = WebAppAddress {
    base: "/mcp/app/",
    vault: "v",
};

// A 1×1 PNG.
const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGAAAAAFAAH/q842AAAAAElFTkSuQmCC";

fn map() -> String {
    json!({
        "type": "excalidraw",
        "version": 2,
        "elements": [
            {"id": "box", "type": "rectangle", "x": 10, "y": 20, "width": 200, "height": 100,
             "angle": 0.5, "strokeColor": "#1e1e1e", "backgroundColor": "#a5d8ff",
             "fillStyle": "hachure", "strokeWidth": 2, "strokeStyle": "dashed",
             "roughness": 1, "opacity": 80, "roundness": {"type": 3},
             "link": "[[Projects/Alpha#Goals]]", "customData": {"private": "not drawn"}},
            {"id": "label", "type": "text", "x": 20, "y": 50, "width": 180, "height": 25,
             "text": "Quokka\nhabitats", "originalText": "Quokka habitats", "fontSize": 20,
             "fontFamily": 5, "textAlign": "center", "verticalAlign": "middle",
             "containerId": "box", "lineHeight": 1.25},
            {"id": "gone", "type": "text", "x": 0, "y": 0, "text": "deleted words",
             "isDeleted": true},
            {"id": "arrow", "type": "arrow", "x": 210, "y": 70, "width": 100, "height": 0,
             "points": [[0, 0], [100, 0]], "endArrowhead": "arrow",
             "startBinding": {"elementId": "box"}},
            {"id": "pic", "type": "image", "x": 0, "y": 200, "width": 1, "height": 1,
             "fileId": "f1", "scale": [1, 1]},
            {"id": "html", "type": "image", "x": 0, "y": 300, "width": 1, "height": 1,
             "fileId": "f2"},
            {"id": "web", "type": "ellipse", "x": 300, "y": 200, "width": 50, "height": 50,
             "link": "https://example.com/page"},
            {"id": "script", "type": "ellipse", "x": 300, "y": 300, "width": 50, "height": 50,
             "link": "javascript:alert(1)"},
            {"id": "secret", "type": "diamond", "x": 400, "y": 200, "width": 50, "height": 50,
             "link": "[[Private/Secret]]"},
            {"id": "missing", "type": "diamond", "x": 400, "y": 300, "width": 50, "height": 50,
             "link": "[[Projects/Gone]]"},
            {"id": "sketch", "type": "rectangle", "x": 500, "y": 200, "width": 50, "height": 50,
             "link": "[[Drawings/Other.excalidraw]]"},
            {"id": "f", "type": "frame", "x": 0, "y": 0, "width": 600, "height": 400,
             "name": "Overview"}
        ],
        "appState": {"viewBackgroundColor": "#fffce8"},
        "files": {
            "f1": {"mimeType": "image/png", "id": "f1", "dataURL": PNG},
            "f2": {"mimeType": "text/html", "id": "f2",
                   "dataURL": "data:text/html;base64,PHNjcmlwdD48L3NjcmlwdD4="}
        }
    })
    .to_string()
}

fn sketch_note() -> String {
    let scene = json!({
        "type": "excalidraw",
        "elements": [
            {"id": "shown", "type": "image", "x": 0, "y": 0, "width": 10, "height": 10,
             "fileId": "aaa"},
            {"id": "hidden", "type": "image", "x": 20, "y": 0, "width": 10, "height": 10,
             "fileId": "bbb"}
        ],
        "files": {"bbb": {"mimeType": "image/png", "id": "bbb", "dataURL": PNG}}
    });
    format!(
        "---\nexcalidraw-plugin: parsed\n---\n# Excalidraw Data\n\n## Text Elements\n\n\
         ## Embedded Files\naaa: [[media/pic.png]]\n\nbbb: [[Private/pic.png]]\n\n\
         %%\n## Drawing\n```json\n{scene}\n```\n%%\n"
    )
}

fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let map = map();
    let sketch = sketch_note();
    for (path, content) in [
        ("Home.md", "# Home\n\nSee [[Drawings/Map.excalidraw]].\n"),
        ("Projects/Alpha.md", "# Alpha\n\n## Goals\n\nShip it.\n"),
        ("Private/Secret.md", "# Secret\n\nHidden words.\n"),
        ("Private/pic.png", "\u{89}PNG fake"),
        (
            "Private/Hidden.excalidraw",
            r#"{"type":"excalidraw","elements":[]}"#,
        ),
        ("media/pic.png", "\u{89}PNG fake"),
        ("Drawings/Map.excalidraw", map.as_str()),
        (
            "Drawings/Other.excalidraw",
            r#"{"type":"excalidraw","elements":[]}"#,
        ),
        ("Drawings/Sketch.excalidraw.md", sketch.as_str()),
        (
            "Drawings/Broken.excalidraw",
            r#"{"type":"excalidraw","elements":[{"type":"text"}]}"#,
        ),
        (
            "Boards/Plan.canvas",
            r#"{"nodes":[{"id":"d","type":"file","x":0,"y":0,"width":10,"height":10,"file":"Drawings/Other.excalidraw"}]}"#,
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
[permissions.profiles.scoped]
read = { allow = ["note:Home.md", "folder:Projects/**", "folder:media/**", "folder:Drawings/**", "folder:Boards/**"] }
"#,
    )
    .unwrap();
    let paths = VaultPaths::new(root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (temporary, paths)
}

fn get(paths: &VaultPaths, profile: &str, route: &str) -> WebApiResponse {
    handle_web_api(
        paths,
        Some(profile),
        ADDRESS,
        &WebApiRequest {
            method: "GET",
            route,
            query: "",
            body: b"",
        },
    )
}

fn element<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|element| element["id"] == id)
        .unwrap_or_else(|| panic!("no element {id}"))
}

#[test]
fn a_drawing_comes_with_its_elements_as_drawn() {
    let (_temporary, paths) = vault();
    let response = get(&paths, "unrestricted", "excalidraw/Drawings/Map.excalidraw");
    assert_eq!(response.status, 200, "{}", response.body);
    let body = &response.body;
    assert_eq!(body["path"], "Drawings/Map.excalidraw");
    assert_eq!(body["title"], "Map");
    assert_eq!(body["format"], "excalidraw");
    assert_eq!(body["background"], "#fffce8");
    let ids = body["elements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|element| element["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "box", "label", "arrow", "pic", "html", "web", "script", "secret", "missing", "sketch",
            "f"
        ],
        "scene order, deleted elements dropped"
    );

    let shape = element(body, "box");
    assert_eq!(shape["type"], "rectangle");
    assert_eq!(shape["width"], 200.0);
    assert_eq!(shape["angle"], 0.5);
    assert_eq!(shape["stroke_color"], "#1e1e1e");
    assert_eq!(shape["background_color"], "#a5d8ff");
    assert_eq!(shape["fill_style"], "hachure");
    assert_eq!(shape["stroke_style"], "dashed");
    assert_eq!(shape["opacity"], 80);
    assert_eq!(shape["roundness"]["type"], 3);
    assert!(shape.get("customData").is_none() && shape.get("custom_data").is_none());
    assert_eq!(
        shape["link"],
        json!({
            "status": "note",
            "path": "Projects/Alpha.md",
            "title": "Alpha",
            "heading": "Goals",
            "href": "/mcp/app/v/n/Projects/Alpha.md",
        })
    );

    let label = element(body, "label");
    assert_eq!(label["text"], "Quokka\nhabitats");
    assert_eq!(label["font_size"], 20);
    assert_eq!(label["font_family"], 5);
    assert_eq!(label["text_align"], "center");
    assert_eq!(label["container_id"], "box");
    assert_eq!(element(body, "arrow")["points"], json!([[0, 0], [100, 0]]));
    assert_eq!(element(body, "arrow")["end_arrowhead"], "arrow");
    assert_eq!(element(body, "f")["name"], "Overview");

    assert_eq!(
        element(body, "web")["link"],
        json!({ "status": "external", "url": "https://example.com/page" })
    );
    assert_eq!(
        element(body, "script")["link"],
        json!({ "status": "unavailable" })
    );
    assert_eq!(element(body, "secret")["link"]["status"], "note");
    assert_eq!(
        element(body, "missing")["link"],
        json!({ "status": "unavailable" })
    );
    assert_eq!(
        element(body, "sketch")["link"],
        json!({
            "status": "drawing",
            "path": "Drawings/Other.excalidraw",
            "title": "Other",
            "href": "/mcp/app/v/d/Drawings/Other.excalidraw",
        })
    );
}

#[test]
fn images_come_from_readable_vault_files_or_the_drawings_own_image_data() {
    let (_temporary, paths) = vault();
    let map = get(&paths, "unrestricted", "excalidraw/Drawings/Map.excalidraw");
    assert_eq!(
        element(&map.body, "pic")["image"],
        json!({ "status": "embedded", "href": PNG })
    );
    // Only image data: anything else the browser would run or show is dropped.
    assert_eq!(
        element(&map.body, "html")["image"],
        json!({ "status": "unavailable" })
    );

    let sketch = get(&paths, "scoped", "excalidraw/Drawings/Sketch.excalidraw.md");
    assert_eq!(sketch.status, 200, "{}", sketch.body);
    assert_eq!(sketch.body["format"], "json");
    assert_eq!(sketch.body["title"], "Sketch");
    assert_eq!(
        element(&sketch.body, "shown")["image"],
        json!({
            "status": "file",
            "path": "media/pic.png",
            "href": "/mcp/app/api/v/files/media/pic.png",
        })
    );
    // A vault image the reader may not read stays unavailable, even when
    // the scene carries data for it.
    assert_eq!(
        element(&sketch.body, "hidden")["image"],
        json!({ "status": "unavailable" })
    );
    let unrestricted = get(
        &paths,
        "unrestricted",
        "excalidraw/Drawings/Sketch.excalidraw.md",
    );
    assert_eq!(
        element(&unrestricted.body, "hidden")["image"]["path"],
        "Private/pic.png"
    );
}

#[test]
fn links_to_hidden_notes_read_as_missing_ones() {
    let (_temporary, paths) = vault();
    let response = get(&paths, "scoped", "excalidraw/Drawings/Map.excalidraw");
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(
        element(&response.body, "secret")["link"],
        element(&response.body, "missing")["link"]
    );
    assert!(!response.body.to_string().contains("Private"));
    assert_eq!(element(&response.body, "box")["link"]["status"], "note");
}

#[test]
fn hidden_missing_invalid_and_other_files_are_refused() {
    let (_temporary, paths) = vault();
    for (profile, route) in [
        ("scoped", "excalidraw/Private/Hidden.excalidraw"),
        ("unrestricted", "excalidraw/Drawings/Nothing.excalidraw"),
        ("unrestricted", "excalidraw/Home.md"),
        ("unrestricted", "excalidraw/Boards/Plan.canvas"),
        ("unrestricted", "excalidraw/../Drawings/Map.excalidraw"),
        // A unique name finds a drawing for `vulcan canvas`, not here.
        ("unrestricted", "excalidraw/Map"),
    ] {
        let response = get(&paths, profile, route);
        assert_eq!(response.status, 404, "{route}: {}", response.body);
        assert_eq!(response.body["error"]["code"], "not_found");
    }
    // Hidden and missing read exactly alike.
    let hidden = get(&paths, "scoped", "excalidraw/Private/Hidden.excalidraw");
    let missing = get(&paths, "scoped", "excalidraw/Private/Nothing.excalidraw");
    assert_eq!(
        hidden.body["error"]["message"]
            .as_str()
            .unwrap()
            .replace("Hidden", "Nothing"),
        missing.body["error"]["message"]
    );

    let broken = get(
        &paths,
        "unrestricted",
        "excalidraw/Drawings/Broken.excalidraw",
    );
    assert_eq!(broken.status, 422, "{}", broken.body);
    assert_eq!(broken.body["error"]["code"], "invalid_drawing");
    assert!(broken.body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("elements[0]"));
}

#[test]
fn drawings_are_listed_linked_and_offered_from_their_notes() {
    let (_temporary, paths) = vault();
    let listed = get(&paths, "scoped", "canvas");
    let drawings = listed.body["canvases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == "drawing")
        .map(|entry| {
            (
                entry["path"].as_str().unwrap(),
                entry["title"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    // Drawing notes are notes; hidden drawings are not listed.
    assert_eq!(
        drawings,
        [
            ("Drawings/Broken.excalidraw", "Broken"),
            ("Drawings/Map.excalidraw", "Map"),
            ("Drawings/Other.excalidraw", "Other")
        ]
    );
    assert_eq!(listed.body["canvases"][0]["kind"], "canvas");

    let home = get(&paths, "scoped", "note");
    assert_eq!(home.status, 400);
    let home = handle_web_api(
        &paths,
        Some("scoped"),
        ADDRESS,
        &WebApiRequest {
            method: "GET",
            route: "note",
            query: "path=Home.md",
            body: b"",
        },
    );
    let html = home.body["html"].as_str().unwrap();
    assert!(
        html.contains(r#"href="/mcp/app/v/d/Drawings/Map.excalidraw""#),
        "{html}"
    );
    assert_eq!(home.body["drawing_href"], Value::Null);
    let sketch = handle_web_api(
        &paths,
        Some("scoped"),
        ADDRESS,
        &WebApiRequest {
            method: "GET",
            route: "note",
            query: "path=Drawings/Sketch.excalidraw.md",
            body: b"",
        },
    );
    assert_eq!(
        sketch.body["drawing_href"],
        "/mcp/app/v/d/Drawings/Sketch.excalidraw.md"
    );

    let canvas = get(&paths, "scoped", "canvas/Boards/Plan.canvas");
    assert_eq!(
        canvas.body["nodes"][0]["ref"]["href"],
        "/mcp/app/v/d/Drawings/Other.excalidraw"
    );
    assert_eq!(canvas.body["nodes"][0]["ref"]["status"], "drawing");
}
