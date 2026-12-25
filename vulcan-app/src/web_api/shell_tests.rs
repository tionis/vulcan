//! What the wiki shell's layout reads (`docs/specs/wiki-shell.md` §4 and
//! §10, slice 3): note titles, the renderer's headings, and folder pages
//! bounded by the site and the reader's profile.

use std::fs;

use serde_json::Value;
use vulcan_core::{scan_vault, ScanMode, VaultPaths};

use super::*;

const ADDRESS: WebAppAddress<'static> = WebAppAddress {
    base: "/app/",
    vault: "v",
};

fn vault_with(files: &[(&str, &str)], config: &str) -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (path, content) in files {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(root.join(".vulcan/config.toml"), config).unwrap();
    let paths = VaultPaths::new(root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (temporary, paths)
}

fn vault() -> (tempfile::TempDir, VaultPaths) {
    vault_with(
        &[
            (
                "wiki/Home.md",
                "# Home\n\nWelcome. See [[Setup 10]].\n\n## Next steps\n\nMore.\n",
            ),
            (
                "wiki/Guides/Guides.md",
                "---\ntitle: All the guides\n---\n# Guides\n\nThe guides.\n",
            ),
            ("wiki/Guides/Setup 10.md", "# Setup ten\n\nText.\n"),
            ("wiki/Guides/Setup 9.md", "No heading here.\n"),
            ("wiki/Guides/Deep/Inner.md", "# Inner\n"),
            ("wiki/Private/Secret.md", "# Secret\n"),
            ("wiki/Draft/Draft.md", "---\ntags: [draft]\n---\n# Draft\n"),
            ("wiki/Draft/Other.md", "---\ntags: [draft]\n---\n# Other\n"),
            ("scripts/Tool.md", "# Tool\n"),
        ],
        r#"
[sites]
default = "wiki"

[sites.wiki]
root = "wiki"
title = "Wiki"
selection = { exclusions = { query = "from notes where tags contains draft" } }

[permissions.profiles.nosecret]
read = { allow = ["note:wiki/Home.md", "folder:wiki/Guides/**", "folder:scripts/**"] }
"#,
    )
}

fn get_as(paths: &VaultPaths, profile: &str, route: &str, query: &str) -> WebApiResponse {
    let response = handle_web_api(
        paths,
        Some(profile),
        ADDRESS,
        &WebApiRequest {
            method: "GET",
            route,
            query,
            body: b"",
        },
    );
    assert!(response.status < 500, "{route}?{query}: {}", response.body);
    response
}

fn get(paths: &VaultPaths, route: &str, query: &str) -> WebApiResponse {
    get_as(paths, "unrestricted", route, query)
}

fn entry<'a>(list: &'a Value, path: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == path)
        .unwrap_or_else(|| panic!("no `{path}` in {list}"))
}

fn listed(list: &Value) -> Vec<&str> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect()
}

#[test]
fn notes_carry_their_titles_and_the_folder_they_stand_for() {
    let (_temporary, paths) = vault();
    let body = get(&paths, "notes", "").body;
    let notes = &body["notes"];
    let guides = entry(notes, "wiki/Guides/Guides.md");
    assert_eq!(guides["title"], "All the guides");
    assert_eq!(guides["h1_is_title"], false);
    assert_eq!(guides["folder_note"], "wiki/Guides");
    let home = entry(notes, "wiki/Home.md");
    assert_eq!(home["title"], "Home");
    assert_eq!(home["h1_is_title"], true);
    assert_eq!(home["folder_note"], Value::Null);
    assert_eq!(entry(notes, "wiki/Guides/Setup 9.md")["title"], "Setup 9");
    assert_eq!(
        entry(notes, "wiki/Guides/Setup 10.md")["title"],
        "Setup ten"
    );
}

#[test]
fn a_note_carries_its_title_and_the_renderers_headings() {
    let (_temporary, paths) = vault();
    let body = get(&paths, "note", "path=wiki/Home.md").body;
    assert_eq!(body["title"], "Home");
    assert_eq!(body["h1_is_title"], true);
    let headings = body["headings"].as_array().unwrap();
    assert_eq!(headings.len(), 2);
    assert_eq!(headings[1]["level"], 2);
    assert_eq!(headings[1]["text"], "Next steps");
    let id = headings[1]["id"].as_str().unwrap();
    let html = body["html"].as_str().unwrap();
    assert!(html.contains(&format!("id=\"{id}\"")), "{id} in {html}");

    let guides = get(&paths, "note", "path=wiki/Guides/Guides.md").body;
    assert_eq!(guides["title"], "All the guides");
    assert_eq!(guides["h1_is_title"], false);
}

#[test]
fn the_sites_root_folder_lists_its_pages() {
    let (_temporary, paths) = vault();
    let body = get(&paths, "folder", "").body;
    assert_eq!(body["path"], "wiki");
    assert_eq!(body["title"], "Wiki");
    assert_eq!(body["note"], Value::Null);
    assert_eq!(listed(&body["notes"]), ["wiki/Home.md"]);
    // The drafts the site leaves out leave no folder behind.
    assert_eq!(listed(&body["folders"]), ["wiki/Guides", "wiki/Private"]);
    let guides = entry(&body["folders"], "wiki/Guides");
    assert_eq!(guides["title"], "All the guides");
    assert_eq!(guides["note"], "wiki/Guides/Guides.md");
    assert_eq!(guides["count"], 4);
    assert_eq!(get(&paths, "folder", "path=wiki").body, body);
}

#[test]
fn a_folder_page_is_its_folder_notes_body_and_its_children() {
    let (_temporary, paths) = vault();
    let body = get(&paths, "folder", "path=wiki/Guides").body;
    assert_eq!(body["title"], "All the guides");
    assert_eq!(body["note"]["path"], "wiki/Guides/Guides.md");
    assert!(body["note"]["html"]
        .as_str()
        .unwrap()
        .contains("The guides."));
    assert_eq!(
        listed(&body["notes"]),
        ["wiki/Guides/Setup 10.md", "wiki/Guides/Setup 9.md"]
    );
    assert_eq!(listed(&body["folders"]), ["wiki/Guides/Deep"]);
    let deep = get(&paths, "folder", "path=wiki/Guides/Deep").body;
    assert_eq!(deep["title"], "Deep");
    assert_eq!(deep["note"], Value::Null);
    assert_eq!(listed(&deep["notes"]), ["wiki/Guides/Deep/Inner.md"]);
}

#[test]
fn folder_pages_hold_to_the_profile() {
    let (_temporary, paths) = vault();
    let root = get_as(&paths, "nosecret", "folder", "").body;
    assert_eq!(listed(&root["folders"]), ["wiki/Guides"]);
    let hidden = get_as(&paths, "nosecret", "folder", "path=wiki/Private");
    assert_eq!(hidden.status, 404);
    assert_eq!(
        get(&paths, "folder", "path=wiki/Nowhere").status,
        404,
        "a hidden folder reads as a missing one"
    );
}

#[test]
fn folder_pages_hold_to_the_site() {
    let (_temporary, paths) = vault();
    assert_eq!(get(&paths, "folder", "path=wiki/Draft").status, 404);
    assert_eq!(get(&paths, "folder", "path=scripts").status, 404);
    let drafts = get(&paths, "folder", "path=wiki/Draft&site=all").body;
    assert_eq!(
        listed(&drafts["notes"]),
        ["wiki/Draft/Other.md"],
        "the folder note is the body, not a child"
    );
    assert_eq!(drafts["note"]["path"], "wiki/Draft/Draft.md");
    let tools = get(&paths, "folder", "path=scripts&site=all").body;
    assert_eq!(listed(&tools["notes"]), ["scripts/Tool.md"]);
    let top = get(&paths, "folder", "site=all").body;
    assert_eq!(top["path"], "");
    assert_eq!(listed(&top["folders"]), ["scripts", "wiki"]);
}

#[test]
fn folder_notes_placed_outside_stand_for_their_folder() {
    let (_temporary, paths) = vault_with(
        &[
            ("Topics.md", "# Topics\n\nAll topics.\n"),
            ("Topics/A.md", "# A\n"),
            ("Loose.md", "# Loose\n"),
        ],
        "[folder_notes]\nplacement = \"outside\"\nname = \"{{folder_name}}\"\n",
    );
    let top = get(&paths, "folder", "").body;
    assert_eq!(listed(&top["notes"]), ["Loose.md"]);
    let topics = entry(&top["folders"], "Topics");
    assert_eq!(topics["note"], "Topics.md");
    assert_eq!(topics["title"], "Topics");
    let folder = get(&paths, "folder", "path=Topics").body;
    assert_eq!(folder["note"]["path"], "Topics.md");
    assert_eq!(listed(&folder["notes"]), ["Topics/A.md"]);
    let notes = get(&paths, "notes", "").body;
    assert_eq!(entry(&notes["notes"], "Topics.md")["folder_note"], "Topics");
}

#[test]
fn folder_pages_match_names_decomposed_on_disk() {
    // macOS stores "é" decomposed; the site's root is typed composed.
    let (_temporary, paths) = vault_with(
        &[
            ("Cafe\u{301}/Menu.md", "# Menu\n"),
            ("Cafe\u{301}/Re\u{301}sume\u{301}/Note.md", "# Note\n"),
        ],
        "[sites]\ndefault = \"cafe\"\n\n[sites.cafe]\nroot = \"Caf\u{e9}\"\n",
    );
    let root = get(&paths, "folder", "").body;
    assert_eq!(root["path"], "Caf\u{e9}");
    assert_eq!(listed(&root["notes"]), ["Cafe\u{301}/Menu.md"]);
    assert_eq!(listed(&root["folders"]), ["Caf\u{e9}/R\u{e9}sum\u{e9}"]);
    for spelling in [
        "Caf\u{e9}/R\u{e9}sum\u{e9}",
        "Cafe\u{301}/Re\u{301}sume\u{301}",
    ] {
        let inner = get(&paths, "folder", &format!("path={spelling}"));
        assert_eq!(inner.status, 200, "{spelling}: {}", inner.body);
        assert_eq!(
            listed(&inner.body["notes"]),
            ["Cafe\u{301}/Re\u{301}sume\u{301}/Note.md"]
        );
    }
}

#[test]
fn a_page_and_the_listing_agree_on_titles_of_any_string() {
    let (_temporary, paths) = vault_with(
        &[
            ("Dated.md", "---\ntitle: 2024-01-01\n---\n# Dated\n"),
            ("Linked.md", "---\ntitle: \"[[Dated]]\"\n---\n# Linked\n"),
        ],
        "",
    );
    let notes = get(&paths, "notes", "").body;
    for (path, title) in [("Dated.md", "2024-01-01"), ("Linked.md", "[[Dated]]")] {
        assert_eq!(entry(&notes["notes"], path)["title"], title);
        assert_eq!(
            get(&paths, "note", &format!("path={path}")).body["title"],
            title
        );
    }
}
