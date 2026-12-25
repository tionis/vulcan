use std::fs;

use serde_json::{json, Value};
use vulcan_core::{scan_vault, ScanMode, VaultPaths};

use super::*;

const ADDRESS: WebAppAddress<'static> = WebAppAddress {
    base: "/mcp/app/",
    vault: "default",
};

/// A vault where `editor` reads and writes `Projects/` and `Home.md` but
/// may not delete, `cleaner` may also delete there, `mover` may refactor
/// `Projects/` but only write `Projects/`, and nobody but `unrestricted`
/// reads `Private/`.
fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (path, content) in [
        ("Home.md", "# Home\n\nSee [[Projects/Alpha]].\n"),
        ("Projects/Alpha.md", "# Alpha\n\nBack to [[Home]].\n"),
        ("Projects/Beta.md", "# Beta\n\nLinks [[Alpha]].\n"),
        ("Private/Secret.md", "# Secret\n\nAlso [[Projects/Beta]].\n"),
        (
            "Templates/Meeting.md",
            "---\nkind: meeting\n---\n## Agenda\n",
        ),
        ("Private/Templates/Hidden.md", "hidden template\n"),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    fs::create_dir_all(root.join(".vulcan/templates")).unwrap();
    fs::write(root.join(".vulcan/templates/Daily.md"), "# Daily\n").unwrap();
    fs::write(
        root.join(".vulcan/config.toml"),
        "[templates]\nobsidian_folder = \"Templates\"\ntemplater_folder = \"Private/Templates\"\n\n\
         [inbox]\npath = \"Projects/Inbox\"\nformat = \"- {text}\"\ntimestamp = false\n\n\
         [permissions.profiles.editor]\n\
         read = { allow = [\"note:Home.md\", \"folder:Projects/**\", \"folder:Templates/**\"] }\n\
         write = { allow = [\"note:Home.md\", \"folder:Projects/**\"] }\n\
         refactor = { allow = [\"folder:Projects/**\"] }\n\n\
         [permissions.profiles.cleaner]\n\
         read = { allow = [\"note:Home.md\", \"folder:Projects/**\"] }\n\
         write = { allow = [\"note:Home.md\", \"folder:Projects/**\"] }\n\
         destructive = \"allow\"\n\n\
         [permissions.profiles.mover]\n\
         read = { allow = [\"note:Home.md\", \"folder:Projects/**\"] }\n\
         write = { allow = [\"folder:Projects/**\"] }\n\
         refactor = { allow = [\"folder:Projects/**\"] }\n",
    )
    .unwrap();
    let paths = VaultPaths::new(root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (temporary, paths)
}

fn call(
    paths: &VaultPaths,
    profile: &str,
    method: &str,
    route: &str,
    body: &Value,
) -> WebApiResponse {
    let body = body.to_string();
    handle_web_api(
        paths,
        Some(profile),
        ADDRESS,
        &WebApiRequest {
            method,
            route,
            query: "",
            body: body.as_bytes(),
        },
    )
}

fn post(paths: &VaultPaths, profile: &str, route: &str, body: &Value) -> WebApiResponse {
    call(paths, profile, "POST", route, body)
}

fn exists(paths: &VaultPaths, path: &str) -> bool {
    paths.vault_root().join(path).exists()
}

#[test]
fn templates_list_what_the_reader_may_use() {
    let (_temporary, paths) = vault();
    let response = call(&paths, "editor", "GET", "templates", &json!({}));
    assert_eq!(response.status, 200, "{}", response.body);
    let names: Vec<&str> = response.body["templates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|template| template["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Daily.md", "Meeting.md"], "{}", response.body);
    let all = call(&paths, "unrestricted", "GET", "templates", &json!({}));
    assert!(all.body.to_string().contains("Hidden"), "{}", all.body);
}

#[test]
fn creating_a_note_previews_then_writes_it_with_its_template() {
    let (_temporary, paths) = vault();
    let preview = post(
        &paths,
        "editor",
        "notes/create",
        &json!({"path": "Projects/Gamma", "template": "Meeting", "dry_run": true}),
    );
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert_eq!(preview.body["path"], "Projects/Gamma.md");
    assert_eq!(preview.body["would_create"], true);
    assert!(!exists(&paths, "Projects/Gamma.md"));

    let created = post(
        &paths,
        "editor",
        "notes/create",
        &json!({"path": "Projects/Gamma", "template": "Meeting", "body": "Notes."}),
    );
    assert_eq!(created.status, 200, "{}", created.body);
    let text = fs::read_to_string(paths.vault_root().join("Projects/Gamma.md")).unwrap();
    assert!(
        text.contains("kind: meeting") && text.contains("## Agenda") && text.contains("Notes."),
        "{text}"
    );
    // The index has it at once, so the app reads it straight away.
    let read = call(&paths, "editor", "GET", "notes", &json!({}));
    assert!(
        read.body.to_string().contains("Projects/Gamma.md"),
        "{}",
        read.body
    );

    let again = post(
        &paths,
        "editor",
        "notes/create",
        &json!({"path": "Projects/Gamma"}),
    );
    assert_eq!(again.status, 409, "{}", again.body);
    assert_eq!(again.body["error"]["code"], "exists");
}

#[test]
fn creating_is_bounded_by_the_write_paths_and_the_usable_templates() {
    let (_temporary, paths) = vault();
    for (body, status) in [
        (json!({"path": "Elsewhere/New"}), 403),
        (json!({"path": "Private/New", "dry_run": true}), 403),
        (json!({"path": "Projects/New", "template": "Hidden"}), 404),
        (json!({"path": "Projects/New", "template": "Nope"}), 404),
        (json!({"path": "../Outside"}), 400),
        (json!({"path": "Projects/New", "unknown": 1}), 400),
    ] {
        let response = post(&paths, "editor", "notes/create", &body);
        assert_eq!(response.status, status, "{body}: {}", response.body);
    }
    assert_eq!(
        post(
            &paths,
            "readonly",
            "notes/create",
            &json!({"path": "Projects/New"})
        )
        .status,
        403
    );
    assert!(!exists(&paths, "Projects/New.md"));
    assert!(!exists(&paths, "Elsewhere/New.md"));
}

#[test]
fn moving_previews_the_link_rewrites_then_applies_them() {
    let (_temporary, paths) = vault();
    let preview = post(
        &paths,
        "unrestricted",
        "notes/move",
        &json!({"path": "Projects/Alpha.md", "destination": "Projects/Done/Alpha", "dry_run": true}),
    );
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert_eq!(preview.body["dry_run"], true);
    assert_eq!(preview.body["destination_path"], "Projects/Done/Alpha.md");
    let rewritten: Vec<&str> = preview.body["rewritten_files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(rewritten, ["Home.md"], "{}", preview.body);
    assert!(exists(&paths, "Projects/Alpha.md"));

    let moved = post(
        &paths,
        "unrestricted",
        "notes/move",
        &json!({"path": "Projects/Alpha.md", "destination": "Projects/Done/Alpha"}),
    );
    assert_eq!(moved.status, 200, "{}", moved.body);
    assert!(!exists(&paths, "Projects/Alpha.md"));
    assert!(exists(&paths, "Projects/Done/Alpha.md"));
    let home = fs::read_to_string(paths.vault_root().join("Home.md")).unwrap();
    // The link stays the shortest that resolves.
    assert!(
        home.contains("[[Alpha]]") && !home.contains("Projects/Alpha"),
        "{home}"
    );
}

#[test]
fn a_move_needs_refactor_and_write_on_every_file_it_changes() {
    let (_temporary, paths) = vault();
    // `mover` may not write `Home.md`, whose link the move would rewrite.
    let refused = post(
        &paths,
        "mover",
        "notes/move",
        &json!({"path": "Projects/Alpha.md", "destination": "Projects/A2", "dry_run": true}),
    );
    assert_eq!(refused.status, 403, "{}", refused.body);
    assert!(
        refused.body.to_string().contains("Home.md"),
        "{}",
        refused.body
    );

    // A hidden note linking the moved one is not named.
    let hidden = post(
        &paths,
        "mover",
        "notes/move",
        &json!({"path": "Projects/Beta.md", "destination": "Projects/B2", "dry_run": true}),
    );
    assert_eq!(hidden.status, 403, "{}", hidden.body);
    assert!(
        !hidden.body.to_string().contains("Secret"),
        "{}",
        hidden.body
    );

    // No refactor grant, no move; a destination outside the write paths
    // neither.
    let cleaner = post(
        &paths,
        "cleaner",
        "notes/move",
        &json!({"path": "Projects/Alpha.md", "destination": "Projects/A2"}),
    );
    assert_eq!(cleaner.status, 403, "{}", cleaner.body);
    let outside = post(
        &paths,
        "editor",
        "notes/move",
        &json!({"path": "Projects/Alpha.md", "destination": "Elsewhere/A2"}),
    );
    assert_eq!(outside.status, 403, "{}", outside.body);
    assert!(exists(&paths, "Projects/Alpha.md"));
}

#[test]
fn hidden_notes_answer_as_missing_ones() {
    let (_temporary, paths) = vault();
    for route in ["notes/move", "notes/delete"] {
        let body = |path: &str| {
            let mut body = json!({"path": path, "dry_run": true});
            if route == "notes/move" {
                body["destination"] = json!("Projects/S");
            }
            body
        };
        let hidden = post(&paths, "editor", route, &body("Private/Secret.md"));
        let missing = post(&paths, "editor", route, &body("Private/Nope.md"));
        assert_eq!(hidden.status, 404, "{route}: {}", hidden.body);
        assert_eq!(missing.status, 404, "{route}: {}", missing.body);
        assert_eq!(
            hidden.body["error"]["message"]
                .as_str()
                .unwrap()
                .replace("Secret", "Nope"),
            missing.body["error"]["message"],
            "{route}"
        );
    }
    assert!(exists(&paths, "Private/Secret.md"));
}

#[test]
fn deleting_previews_the_links_it_breaks_and_needs_destructive() {
    let (_temporary, paths) = vault();
    let refused = post(
        &paths,
        "editor",
        "notes/delete",
        &json!({"path": "Projects/Beta.md", "dry_run": true}),
    );
    assert_eq!(refused.status, 403, "{}", refused.body);

    let preview = post(
        &paths,
        "cleaner",
        "notes/delete",
        &json!({"path": "Projects/Beta.md", "dry_run": true}),
    );
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert_eq!(preview.body["deleted"], false);
    // `Private/Secret.md` links it too, but the reader may not know.
    assert_eq!(preview.body["backlink_count"], 0, "{}", preview.body);
    assert!(
        !preview.body.to_string().contains("Secret"),
        "{}",
        preview.body
    );
    let alpha = post(
        &paths,
        "cleaner",
        "notes/delete",
        &json!({"path": "Projects/Alpha.md", "dry_run": true}),
    );
    assert_eq!(alpha.body["backlink_count"], 2, "{}", alpha.body);

    let stale = post(
        &paths,
        "cleaner",
        "notes/delete",
        &json!({"path": "Projects/Beta.md", "expected_hash": "nope"}),
    );
    assert_eq!(stale.status, 409, "{}", stale.body);
    assert!(exists(&paths, "Projects/Beta.md"));

    let deleted = post(
        &paths,
        "cleaner",
        "notes/delete",
        &json!({"path": "Projects/Beta.md"}),
    );
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(deleted.body["deleted"], true);
    assert!(!exists(&paths, "Projects/Beta.md"));
    let gone = call(&paths, "cleaner", "GET", "note", &json!({}));
    assert_ne!(gone.status, 500);
}

#[test]
fn inbox_capture_appends_within_the_write_paths() {
    let (_temporary, paths) = vault();
    let preview = post(
        &paths,
        "editor",
        "inbox",
        &json!({"text": "idea", "dry_run": true}),
    );
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert_eq!(
        preview.body,
        json!({"path": "Projects/Inbox.md", "dry_run": true, "would_create": true})
    );
    assert!(!exists(&paths, "Projects/Inbox.md"));

    let captured = post(&paths, "editor", "inbox", &json!({"text": "first idea"}));
    assert_eq!(captured.status, 200, "{}", captured.body);
    assert_eq!(
        captured.body,
        json!({"path": "Projects/Inbox.md", "appended": true})
    );
    post(&paths, "editor", "inbox", &json!({"text": "second"}));
    let text = fs::read_to_string(paths.vault_root().join("Projects/Inbox.md")).unwrap();
    assert_eq!(text.matches("- ").count(), 2, "{text}");

    assert_eq!(
        post(&paths, "editor", "inbox", &json!({"text": "  "})).status,
        400
    );
    assert_eq!(
        post(&paths, "readonly", "inbox", &json!({"text": "x"})).status,
        403
    );
}

#[test]
fn only_management_routes_take_changes() {
    let (_temporary, paths) = vault();
    assert_eq!(
        post(&paths, "unrestricted", "notes", &json!({})).status,
        405
    );
    assert_eq!(
        call(&paths, "unrestricted", "GET", "inbox", &json!({})).status,
        404
    );
    let not_json = handle_web_api(
        &paths,
        Some("unrestricted"),
        ADDRESS,
        &WebApiRequest {
            method: "POST",
            route: "inbox",
            query: "",
            body: b"text=hi",
        },
    );
    assert_eq!(not_json.status, 400, "{}", not_json.body);
}
