//! Sites as navigation scope in the wiki API (`docs/specs/wiki-shell.md`
//! §10, slice 2): listings cover the site's pages, single-note reads stay
//! bounded by the profile and flag notes outside the site.

use std::fs;

use serde_json::Value;
use vulcan_core::{scan_vault, ScanMode, VaultPaths};

use super::*;

const ADDRESS: WebAppAddress<'static> = WebAppAddress {
    base: "/app/",
    vault: "grimoire",
};

/// A vault whose wiki is a folder, next to scripts and agent files.
fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (path, content) in [
        (
            "wiki/Home.md",
            "---\nstatus: live\n---\n# Home\n\nSee [[Guide]] and [[AGENTS]]. #wiki\n\
             Shared word: lantern.\n",
        ),
        (
            "wiki/Guides/Guide.md",
            "---\nowner: eric\n---\n# Guide\n\nBack to [[Home]]. lantern #wiki\n",
        ),
        (
            "wiki/Draft.md",
            "---\ntags: [draft]\nreview: soon\n---\n# Draft\n\nlantern [[Home]]\n",
        ),
        (
            "AGENTS.md",
            "---\nagentonly: yes\n---\n# Agents\n\nlantern #agents [[Home]]\n",
        ),
        ("scripts/Tool.md", "# Tool\n\nlantern [[Guide]]\n"),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(
        root.join(".vulcan/config.toml"),
        r#"
[sites]
default = "wiki"

[sites.wiki]
root = "wiki"
title = "Grimoire"
selection = { exclusions = { query = "from notes where tags contains draft" } }
properties = { show = ["status"], hide = ["review"] }

[sites.broken]
root = "wiki"
selection = { clauses = [{ type = "graph", seeds = ["wiki/Home.md"] }], max_nodes = 1 }

[permissions.profiles.nowiki]
read = { allow = ["folder:scripts/**", "note:AGENTS.md", "note:wiki/Home.md"] }
"#,
    )
    .unwrap();
    let paths = VaultPaths::new(root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (temporary, paths)
}

fn get(paths: &VaultPaths, route: &str, query: &str) -> WebApiResponse {
    get_as(paths, "unrestricted", route, query)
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
        },
    );
    assert!(
        response.status < 500,
        "{route}?{query}: {} {}",
        response.status,
        response.body
    );
    response
}

fn paths_in(values: &Value, key: &str) -> Vec<String> {
    let mut paths = values
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value[key].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    paths
}

#[test]
fn notes_list_the_default_sites_pages_and_its_home() {
    let (_temporary, paths) = vault();
    let wiki = get(&paths, "notes", "");
    assert_eq!(
        paths_in(&wiki.body["notes"], "path"),
        ["wiki/Guides/Guide.md", "wiki/Home.md"]
    );
    assert_eq!(wiki.body["site"]["name"], "wiki");
    assert_eq!(wiki.body["site"]["title"], "Grimoire");
    assert_eq!(wiki.body["site"]["root"], "wiki");
    assert_eq!(wiki.body["site"]["home"], "wiki/Home.md");
    assert_eq!(get(&paths, "notes", "site=wiki").body, wiki.body);

    let all = get(&paths, "notes", "site=all");
    assert_eq!(
        paths_in(&all.body["notes"], "path"),
        [
            "AGENTS.md",
            "scripts/Tool.md",
            "wiki/Draft.md",
            "wiki/Guides/Guide.md",
            "wiki/Home.md"
        ]
    );
    assert_eq!(all.body["site"]["name"], "all");
    assert_eq!(all.body["site"]["home"], Value::Null);

    let unknown = get(&paths, "notes", "site=nope");
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.body["error"]["code"], "not_found");
}

#[test]
fn search_is_scoped_to_the_pages_whatever_the_query_says() {
    let (_temporary, paths) = vault();
    let hits = |query: &str| {
        let response = get(&paths, "search", query);
        assert_eq!(response.status, 200, "{}", response.body);
        paths_in(&response.body["hits"], "document_path")
    };
    assert_eq!(hits("q=lantern"), ["wiki/Guides/Guide.md", "wiki/Home.md"]);
    // The site is a note-set filter, not the user's `path:`.
    assert_eq!(hits("q=lantern%20path%3Ascripts"), Vec::<String>::new());
    assert_eq!(hits("q=lantern&path_prefix=scripts"), Vec::<String>::new());
    assert_eq!(hits("q=lantern&site=all").len(), 5);
}

#[test]
fn graph_tags_and_properties_count_only_the_pages() {
    let (_temporary, paths) = vault();
    let graph = get(&paths, "graph", "").body;
    assert_eq!(
        paths_in(&graph["nodes"], "id"),
        ["wiki/Guides/Guide.md", "wiki/Home.md"]
    );
    let text = graph.to_string();
    assert!(!text.contains("AGENTS"), "{text}");
    assert!(!text.contains("scripts/"), "{text}");

    let tags = get(&paths, "tags", "").body;
    let names = paths_in(&tags["tags"], "name");
    assert_eq!(names, ["wiki"], "{tags}");
    assert_eq!(tags["tags"][0]["count"], 2);
    assert_eq!(
        get(&paths, "tags/agents", "").body["notes"],
        serde_json::json!([])
    );
    assert_eq!(
        paths_in(
            &get(&paths, "tags/agents", "site=all").body["notes"],
            "path"
        ),
        ["AGENTS.md"]
    );

    let properties = get(&paths, "properties", "").body;
    let keys = paths_in(&properties["properties"], "key");
    assert_eq!(keys, ["owner", "status"], "{properties}");
    let values = get(&paths, "properties", "key=agentonly").body;
    assert_eq!(values["values"], serde_json::json!([]));
    let all_keys = paths_in(
        &get(&paths, "properties", "site=all").body["properties"],
        "key",
    );
    assert!(all_keys.contains(&"agentonly".to_string()), "{all_keys:?}");
}

#[test]
fn a_readable_note_outside_the_site_still_opens_and_is_flagged() {
    let (_temporary, paths) = vault();
    let outside = get(&paths, "note", "path=AGENTS.md");
    assert_eq!(outside.status, 200, "{}", outside.body);
    assert_eq!(outside.body["outside"], true);
    assert_eq!(outside.body["site"], "wiki");
    let inside = get(&paths, "note", "path=wiki/Home.md");
    assert_eq!(inside.body["outside"], false);
    // Links still reach the universe: AGENTS.md is linked, not redacted.
    let html = inside.body["html"].as_str().unwrap();
    assert!(
        html.contains(r#"href="/app/grimoire/n/AGENTS.md""#),
        "{html}"
    );
    // Backlinks come from the universe too.
    assert!(paths_in(&inside.body["backlinks"], "source_path").contains(&"AGENTS.md".to_string()));
    let draft = get(&paths, "note", "path=wiki/Draft.md");
    assert_eq!(draft.body["outside"], true, "excluded by the selection");
    assert_eq!(
        get(&paths, "note", "path=AGENTS.md&site=all").body["outside"],
        false
    );

    let preview = get(&paths, "preview", "path=scripts/Tool.md");
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert_eq!(preview.body["outside"], true);
    assert_eq!(get(&paths, "history", "path=AGENTS.md").status, 200);
}

#[test]
fn a_site_never_widens_what_the_profile_reads() {
    let (_temporary, paths) = vault();
    let notes = get_as(&paths, "nowiki", "notes", "");
    assert_eq!(paths_in(&notes.body["notes"], "path"), ["wiki/Home.md"]);
    let guide = handle_web_api(
        &paths,
        Some("nowiki"),
        ADDRESS,
        &WebApiRequest {
            method: "GET",
            route: "note",
            query: "path=wiki/Guides/Guide.md",
        },
    );
    assert_eq!(guide.status, 404);
}

#[test]
fn a_failing_selection_is_reported() {
    let (_temporary, paths) = vault();
    let response = handle_web_api(
        &paths,
        Some("unrestricted"),
        ADDRESS,
        &WebApiRequest {
            method: "GET",
            route: "notes",
            query: "site=broken",
        },
    );
    assert_eq!(response.status, 500, "{}", response.body);
    assert_eq!(response.body["error"]["code"], "site_selection_failed");
}

#[test]
fn me_lists_the_sites_and_retained_renders_cache_their_pages() {
    let (_temporary, paths) = vault();
    let guard = ProfilePermissionGuard::new(
        &paths,
        resolve_permission_profile(&paths, Some("unrestricted")).unwrap(),
    );
    let sites = sites::web_sites(&paths, &guard);
    assert_eq!(sites["default_site"], "wiki");
    let names = paths_in(&sites["sites"], "name");
    assert_eq!(names, ["all", "broken", "wiki"]);
    let wiki = sites["sites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|site| site["name"] == "wiki")
        .unwrap();
    assert_eq!(wiki["home"], "wiki/Home.md");
    assert_eq!(wiki["properties"]["show"], serde_json::json!(["status"]));
    assert_eq!(wiki["properties"]["hide"], serde_json::json!(["review"]));
    assert_eq!(sites["sites"][0]["title"], "All notes");

    let renders = RetainedRenders::new(&paths);
    let request = WebApiRequest {
        method: "GET",
        route: "notes",
        query: "",
    };
    let first = handle_web_api_retained(&paths, None, ADDRESS, &request, Some(&renders));
    let (cache, _) = renders.site_pages(&paths).unwrap();
    assert_eq!(cache.len(), 1);
    let second = handle_web_api_retained(&paths, None, ADDRESS, &request, Some(&renders));
    assert_eq!(first, second);
    // A change to the vault advances the store clock: the pages follow.
    fs::write(paths.vault_root().join("wiki/New.md"), "# New\n").unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    let third = handle_web_api_retained(&paths, None, ADDRESS, &request, Some(&renders));
    assert!(paths_in(&third.body["notes"], "path").contains(&"wiki/New.md".to_string()));
}
