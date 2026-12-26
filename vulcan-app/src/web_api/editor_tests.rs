use std::fs;

use serde_json::{json, Value};
use vulcan_core::{scan_vault, ScanMode, VaultPaths};

use super::*;

const ADDRESS: WebAppAddress<'static> = WebAppAddress {
    base: "/mcp/app/",
    vault: "default",
};

const TASK_TYPE: &str = "---\nkind: mdbase.type\nname: task\nmatch:\n  where:\n    type: task\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n    required: [status]\n    properties:\n      status:\n        enum: [open, done]\n      due:\n        type: string\n        format: date\n      done:\n        type: boolean\n---\n";

/// A vault where `editor` reads `Home.md`, `Projects/` and the mdbase
/// files but writes only `Projects/`, and nobody but `unrestricted` reads
/// `Private/`.
fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (path, content) in [
        ("Home.md", "# Home\n\nSee [[Projects/Alpha]]. #project\n"),
        (
            "Projects/Alpha.md",
            "---\nstatus: open\nrating: 3\n---\n# Alpha\n\nBack to [[Home]].\n",
        ),
        (
            "Projects/Beta.md",
            "# Beta\n\n## Plans\n\nA list. #project/beta\n",
        ),
        (
            "Private/Secret.md",
            "# Secret\n\n## Hidden heading\n\n#secret\n",
        ),
        ("mdbase.yaml", "spec_version: '0.3.0'\n"),
        ("_types/task.md", TASK_TYPE),
        (
            ".obsidian/types.json",
            "{\"when\": \"datetime\", \"people\": \"multitext\"}",
        ),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(
        root.join(".vulcan/config.toml"),
        "[permissions.profiles.editor]\n\
         read = { allow = [\"note:Home.md\", \"folder:Projects/**\", \"folder:_types/**\", \"note:mdbase.yaml\"] }\n\
         write = { allow = [\"folder:Projects/**\"] }\n",
    )
    .unwrap();
    let paths = VaultPaths::new(root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (temporary, paths)
}

fn call(paths: &VaultPaths, profile: &str, route: &str, body: &Value) -> WebApiResponse {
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

/// Completes `text` at its `|`, in `Projects/Alpha.md` under `profile`.
fn complete(paths: &VaultPaths, profile: &str, text: &str) -> Value {
    let offset = text.find('|').unwrap();
    let before = &text[..offset];
    let line = before.matches('\n').count();
    let character = before[before.rfind('\n').map_or(0, |at| at + 1)..]
        .encode_utf16()
        .count();
    let response = call(
        paths,
        profile,
        "editor/complete",
        &json!({
            "path": "Projects/Alpha.md",
            "text": text.replace('|', ""),
            "line": line,
            "character": character,
        }),
    );
    assert_eq!(response.status, 200, "{}", response.body);
    response.body
}

fn labels(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["label"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn completes_only_what_the_profile_reads() {
    let (_dir, paths) = vault();
    let body = complete(&paths, "editor", "See [[|");
    let found = labels(&body);
    assert!(found.contains(&"Home".to_string()), "{found:?}");
    assert!(found.contains(&"Beta".to_string()), "{found:?}");
    assert!(!found.contains(&"Secret".to_string()), "{found:?}");
    assert_eq!(body["range"]["start"], json!({ "line": 0, "character": 6 }));
    let beta = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == "Beta")
        .unwrap();
    assert_eq!(beta["kind"], "note");
    assert_eq!(beta["insert"], "Beta");

    // The unrestricted profile sees the private note.
    let found = labels(&complete(&paths, "unrestricted", "See [[Sec|"));
    assert_eq!(found, vec!["Secret"]);
    assert!(labels(&complete(&paths, "editor", "See [[Sec|")).is_empty());
}

#[test]
fn completes_headings_and_tags() {
    let (_dir, paths) = vault();
    assert_eq!(
        labels(&complete(&paths, "editor", "[[Beta#Pl|")),
        vec!["Plans"]
    );
    assert!(labels(&complete(&paths, "editor", "[[Secret#|")).is_empty());

    let tags = labels(&complete(&paths, "editor", "Tagged #pro|"));
    assert!(tags.contains(&"#project".to_string()), "{tags:?}");
    assert!(tags.contains(&"#project/beta".to_string()), "{tags:?}");
    assert!(labels(&complete(&paths, "editor", "Tagged #sec|")).is_empty());

    // Plain prose completes nothing.
    let body = complete(&paths, "editor", "Just words|");
    assert!(labels(&body).is_empty());
}

#[test]
fn counts_columns_in_utf16_code_units() {
    let (_dir, paths) = vault();
    let body = complete(&paths, "editor", "🙂 [[Bet|");
    assert_eq!(labels(&body), vec!["Beta"]);
    assert_eq!(body["range"]["start"], json!({ "line": 0, "character": 5 }));
    assert_eq!(body["range"]["end"], json!({ "line": 0, "character": 8 }));
}

#[test]
fn refuses_notes_the_reader_may_not_edit() {
    let (_dir, paths) = vault();
    let request = |route: &str, path: &str| {
        if route == "editor/complete" {
            json!({ "path": path, "text": "x", "line": 0, "character": 1 })
        } else {
            json!({ "path": path, "text": "x" })
        }
    };
    // Readable but not writable.
    let response = call(
        &paths,
        "editor",
        "editor/complete",
        &request("editor/complete", "Home.md"),
    );
    assert_eq!(response.status, 403, "{}", response.body);
    assert_eq!(response.body["error"]["code"], "permission_denied");
    // Not readable: absent, as a missing note.
    for route in ["editor/complete", "editor/preview", "editor/properties"] {
        let response = call(
            &paths,
            "editor",
            route,
            &request(route, "Private/Secret.md"),
        );
        assert_eq!(response.status, 404, "{route}: {}", response.body);
        assert_eq!(response.body["error"]["code"], "not_found");
    }
    // A malformed body.
    let response = call(
        &paths,
        "editor",
        "editor/preview",
        &json!({ "path": "Projects/Alpha.md" }),
    );
    assert_eq!(response.status, 400, "{}", response.body);
    // Reads only through POST.
    let response = handle_web_api(
        &paths,
        Some("editor"),
        ADDRESS,
        &WebApiRequest {
            method: "GET",
            route: "editor/preview",
            query: "",
            body: b"",
        },
    );
    assert_eq!(response.status, 404, "{}", response.body);
}

#[test]
fn previews_the_unsaved_text_with_app_links() {
    let (_dir, paths) = vault();
    let response = call(
        &paths,
        "editor",
        "editor/preview",
        &json!({
            "path": "Projects/Alpha.md",
            "text": "---\nstatus: open\n---\n# Alpha\n\nNot saved yet: [[Beta]], [[Secret]] and #project.\n",
        }),
    );
    assert_eq!(response.status, 200, "{}", response.body);
    let html = response.body["html"].as_str().unwrap();
    assert!(html.contains("Not saved yet"), "{html}");
    assert!(
        html.contains("/mcp/app/default/n/Projects/Beta.md"),
        "{html}"
    );
    assert!(!html.contains("Private/Secret"), "{html}");
    assert!(html.contains("/mcp/app/default/tags/project"), "{html}");
    assert!(!html.contains("status: open"), "{html}");
    assert_eq!(response.body["headings"][0]["text"], "Alpha");

    // A note not indexed yet previews too.
    let response = call(
        &paths,
        "editor",
        "editor/preview",
        &json!({ "path": "Projects/New.md", "text": "Fresh *text*\n" }),
    );
    assert_eq!(response.status, 200, "{}", response.body);
    assert!(response.body["html"]
        .as_str()
        .unwrap()
        .contains("<em>text</em>"));
}

fn property<'a>(body: &'a Value, key: &str) -> Option<&'a Value> {
    body["properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["key"] == key)
}

#[test]
fn blanks_frontmatter_lines() {
    assert_eq!(
        editor::blank_frontmatter("---\na: 1\n---\n# T\n"),
        "\n\n\n# T\n"
    );
    assert_eq!(editor::blank_frontmatter("# T\n---\n"), "# T\n---\n");
    assert_eq!(editor::blank_frontmatter("---\na: 1\n"), "---\na: 1\n");
}

#[test]
fn types_properties_from_schema_vault_types_and_observed_values() {
    let (_dir, paths) = vault();
    let response = call(
        &paths,
        "editor",
        "editor/properties",
        &json!({ "path": "Projects/Alpha.md", "text": "---\ntype: task\nstatus: open\n---\n# Alpha\n" }),
    );
    assert_eq!(response.status, 200, "{}", response.body);
    let body = &response.body;
    let status = property(body, "status").unwrap();
    assert_eq!(status["source"], "schema");
    assert_eq!(status["values"], json!(["open", "done"]));
    assert_eq!(status["required"], true);
    assert_eq!(status["declared"], true);
    assert_eq!(property(body, "due").unwrap()["type"], "date");
    assert_eq!(property(body, "done").unwrap()["type"], "checkbox");
    let when = property(body, "when").unwrap();
    assert_eq!(
        (&when["type"], &when["source"]),
        (&json!("datetime"), &json!("vault"))
    );
    assert_eq!(property(body, "people").unwrap()["type"], "list");
    let rating = property(body, "rating").unwrap();
    assert_eq!(
        (&rating["type"], &rating["source"]),
        (&json!("number"), &json!("observed"))
    );

    // Without the matching frontmatter no schema applies.
    let response = call(
        &paths,
        "editor",
        "editor/properties",
        &json!({ "path": "Projects/Alpha.md", "text": "---\nstatus: open\n---\n" }),
    );
    let status = property(&response.body, "status").unwrap();
    assert_eq!(status["source"], "observed");
    assert!(property(&response.body, "due").is_none());
}
