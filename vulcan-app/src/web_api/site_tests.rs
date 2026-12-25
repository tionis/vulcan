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

[sites.tools]
root = "scripts"

[permissions.profiles.nowiki]
read = { allow = ["folder:scripts/**", "note:AGENTS.md", "note:wiki/Home.md"] }

[permissions.profiles.wikionly]
read = { allow = ["folder:wiki/**"] }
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
            body: b"",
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
        paths_in(&response.body["notes"], "path")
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
            body: b"",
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
            body: b"",
        },
    );
    assert_eq!(response.status, 500, "{}", response.body);
    assert_eq!(response.body["error"]["code"], "site_selection_failed");
    // The reader gets no detail (it can name notes); the host logs it.
    let message = response.body["error"]["message"].as_str().unwrap();
    assert!(!message.contains("Home"), "{message}");
    assert!(response.log.unwrap().contains("max_nodes"));
    // Reads of one note do not depend on the site's pages.
    for route in ["note", "preview"] {
        let read = get(&paths, route, "path=wiki/Home.md&site=broken");
        assert_eq!(read.status, 200, "{}", read.body);
        assert_eq!(read.body["outside"], Value::Null);
    }
}

#[test]
fn me_lists_the_sites_a_reader_has_pages_in() {
    let (_temporary, paths) = vault();
    let guard = |profile: &str| {
        ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some(profile)).unwrap(),
        )
    };
    let sites = sites::web_sites(&paths, &guard("unrestricted"), None);
    assert_eq!(sites["default_site"], "wiki");
    let names = paths_in(&sites["sites"], "name");
    assert_eq!(names, ["all", "broken", "tools", "wiki"]);
    let site = |sites: &Value, name: &str| {
        sites["sites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|site| site["name"] == name)
            .cloned()
            .unwrap()
    };
    let wiki = site(&sites, "wiki");
    assert_eq!(wiki["home"], "wiki/Home.md");
    assert_eq!(wiki["properties"]["show"], serde_json::json!(["status"]));
    assert_eq!(wiki["properties"]["hide"], serde_json::json!(["review"]));
    assert_eq!(sites["sites"][0]["title"], "All notes");
    // A site whose pages fail stays listed, without a home, so opening it
    // says why.
    assert_eq!(site(&sites, "broken")["home"], Value::Null);

    // A reader with no page in a site does not learn it exists.
    let wiki_only = sites::web_sites(&paths, &guard("wikionly"), None);
    assert_eq!(
        paths_in(&wiki_only["sites"], "name"),
        ["all", "broken", "wiki"]
    );
    // Homes are among the reader's pages.
    let nowiki = sites::web_sites(&paths, &guard("nowiki"), None);
    assert_eq!(site(&nowiki, "wiki")["home"], "wiki/Home.md");
    assert_eq!(site(&nowiki, "all")["home"], Value::Null);
}

#[test]
fn retained_renders_cache_pages_per_vault_profile_and_clock() {
    let (_temporary, paths) = vault();
    let (_other_temporary, other) = vault();
    let renders = RetainedRenders::new(&paths);
    let cache = renders.site_cache();
    let request = |query: &'static str| WebApiRequest {
        method: "GET",
        route: "notes",
        query,
        body: b"",
    };
    let notes = |paths: &VaultPaths, profile: Option<&str>| {
        handle_web_api_retained(paths, profile, ADDRESS, &request(""), Some(&renders))
    };
    let first = notes(&paths, None);
    assert_eq!(cache.len(), 1);
    assert_eq!(notes(&paths, None), first);
    assert_eq!(cache.len(), 1);
    // Another profile, and another vault of the same host, get their own.
    let nowiki = notes(&paths, Some("nowiki"));
    assert_eq!(paths_in(&nowiki.body["notes"], "path"), ["wiki/Home.md"]);
    assert_eq!(cache.len(), 2);
    assert_eq!(notes(&other, None).body["notes"], first.body["notes"]);
    assert_eq!(cache.len(), 3);
    assert_eq!(
        paths_in(&notes(&paths, None).body["notes"], "path"),
        ["wiki/Guides/Guide.md", "wiki/Home.md"]
    );

    // A change to the vault advances the store clock: the pages follow.
    fs::write(paths.vault_root().join("wiki/New.md"), "# New\n").unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    assert!(
        paths_in(&notes(&paths, None).body["notes"], "path").contains(&"wiki/New.md".to_string())
    );

    // So does a changed site definition, or a changed profile.
    let config = paths.vault_root().join(".vulcan/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace(
            "selection = { exclusions = { query = \"from notes where tags contains draft\" } }",
            "",
        )
        .replace(
            "\"note:wiki/Home.md\"",
            "\"note:wiki/Home.md\", \"note:wiki/Draft.md\"",
        ),
    )
    .unwrap();
    assert!(
        paths_in(&notes(&paths, None).body["notes"], "path").contains(&"wiki/Draft.md".to_string())
    );
    assert_eq!(
        paths_in(&notes(&paths, Some("nowiki")).body["notes"], "path"),
        ["wiki/Draft.md", "wiki/Home.md"]
    );
}

/// Rendered pages are kept in the vault's [`sites::WikiRenders`] and equal
/// renders without them, across repeats, profiles, edits to the page and to
/// notes it reads, and hover previews (QRY.10).
#[test]
fn retained_renders_keep_pages_equal_to_direct_renders() {
    let (_temporary, paths) = vault();
    let board = "# Board\n\nGuide owner: `= [[Guide]].owner`. See [[Guide]].\n\n\
                 ```dataview\nLIST owner FROM \"wiki\" WHERE owner\n```\n";
    fs::write(paths.vault_root().join("wiki/Board.md"), board).unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    let renders = RetainedRenders::new(&paths);
    let kept = || renders.site_cache().renders(&paths).pages.len();
    let call = |profile: &str, route: &'static str, query: &'static str, retained: bool| {
        handle_web_api_retained(
            &paths,
            Some(profile),
            ADDRESS,
            &WebApiRequest {
                method: "GET",
                route,
                query,
                body: b"",
            },
            retained.then_some(&renders),
        )
    };
    let same = |profile: &str, route: &'static str, query: &'static str| {
        let direct = call(profile, route, query, false);
        assert_eq!(direct.status, 200, "{}", direct.body);
        assert_eq!(call(profile, route, query, true), direct);
        direct
    };

    let first = same("unrestricted", "note", "path=wiki/Board.md");
    let html = first.body["html"].as_str().unwrap().to_string();
    assert!(html.contains("eric"), "{html}");
    assert_eq!(kept(), 1);
    assert_eq!(same("unrestricted", "note", "path=wiki/Board.md"), first);
    assert_eq!(kept(), 1, "a repeated view is answered from the cache");
    same("wikionly", "note", "path=wiki/Board.md");
    same("unrestricted", "preview", "path=wiki/Board.md");
    assert_eq!(kept(), 3, "profiles and previews are kept apart");

    // A note the page reads changes.
    let guide = paths.vault_root().join("wiki/Guides/Guide.md");
    let text = fs::read_to_string(&guide).unwrap();
    fs::write(&guide, text.replace("owner: eric", "owner: ada")).unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    let after = same("unrestricted", "note", "path=wiki/Board.md");
    let html = after.body["html"].as_str().unwrap();
    assert!(html.contains("ada") && !html.contains("eric"), "{html}");

    // The page itself changes.
    fs::write(
        paths.vault_root().join("wiki/Board.md"),
        board.replace("Guide owner", "Owner"),
    )
    .unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    let edited = same("unrestricted", "note", "path=wiki/Board.md");
    assert!(edited.body["html"].as_str().unwrap().contains("Owner: "));
    same("unrestricted", "preview", "path=wiki/Board.md");
}

/// A vault where a tag decides what some profiles read.
fn tag_vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("vault");
    for (path, content) in [
        (
            "wiki/Home.md",
            "# Home\n\nSee [[Secret]] and [[Guide]]. lantern\n",
        ),
        ("wiki/Guide.md", "# Guide\n\nlantern [[Home]]\n"),
        (
            "wiki/Secret.md",
            "---\ntags: [secret]\nclassified: yes\n---\n# Secret\n\nlantern #hush [[Deep]]\n",
        ),
        (
            "wiki/Deep.md",
            "# Deep\n\nlantern, reached only through Secret\n",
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
[sites.g]
root = "wiki"
selection = { clauses = [{ type = "graph", seeds = ["wiki/Home.md"] }] }

[permissions.profiles.tagdeny]
read = { allow = ["folder:**"], deny = ["tag:secret"] }

[permissions.profiles.tagallow]
read = { allow = ["tag:secret"] }

[permissions.profiles.hooked]
read = "all"
policy_hook = ".vulcan/guard.js"
"#,
    )
    .unwrap();
    fs::write(
        root.join(".vulcan/guard.js"),
        "function policy_hook(input) { return input.resource === 'wiki/Guide.md' ? 'deny' : 'pass'; }",
    )
    .unwrap();
    let paths = VaultPaths::new(&root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (temporary, paths)
}

/// Every place a listing could name a note, for `profile` through `site`.
fn listed(paths: &VaultPaths, profile: &str, site: &str) -> Vec<(String, Vec<String>)> {
    let query = format!("site={site}");
    let names = |values: &Value| {
        let mut names = values
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value["name"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let tagged = get_as(paths, profile, "tags/hush", &query);
    let values = get_as(
        paths,
        profile,
        "properties",
        &format!("{query}&key=classified"),
    );
    vec![
        (
            "notes".into(),
            paths_in(
                &get_as(paths, profile, "notes", &query).body["notes"],
                "path",
            ),
        ),
        (
            "graph".into(),
            paths_in(
                &get_as(paths, profile, "graph", &query).body["nodes"],
                "path",
            ),
        ),
        (
            "tags".into(),
            names(&get_as(paths, profile, "tags", &query).body["tags"]),
        ),
        ("tags/hush".into(), paths_in(&tagged.body["notes"], "path")),
        (
            "properties".into(),
            get_as(paths, profile, "properties", &query).body["properties"]
                .as_array()
                .unwrap()
                .iter()
                .map(|key| key["key"].as_str().unwrap().to_string())
                .collect(),
        ),
        (
            "classified".into(),
            values.body["values"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|value| value["notes"].as_array().unwrap().clone())
                .map(|note| note.as_str().unwrap().to_string())
                .collect(),
        ),
    ]
}

#[test]
fn tag_rules_hold_for_every_listing_of_the_whole_vault() {
    let (_temporary, paths) = tag_vault();
    let visible = ["wiki/Deep.md", "wiki/Guide.md", "wiki/Home.md"];
    for (route, paths_listed) in listed(&paths, "tagdeny", "all") {
        assert!(
            !paths_listed.iter().any(|path| path == "wiki/Secret.md"
                || path == "secret"
                || path == "hush"
                || path == "classified"),
            "{route} lists what a tag hides: {paths_listed:?}"
        );
        if route == "notes" || route == "graph" {
            assert_eq!(paths_listed, visible, "{route}");
        }
    }
    // Links to the hidden note stay unresolved in the page that has them.
    let home = get_as(&paths, "tagdeny", "note", "path=wiki/Home.md&site=all");
    assert!(!home.body["html"]
        .as_str()
        .unwrap()
        .contains("n/wiki/Secret.md"));
    assert_eq!(
        get_as(&paths, "tagdeny", "note", "path=wiki/Secret.md&site=all").status,
        404
    );

    let listed = listed(&paths, "tagallow", "all");
    let only = |route: &str| {
        listed
            .iter()
            .find(|(name, _)| name == route)
            .map(|(_, paths)| paths.clone())
            .unwrap()
    };
    assert_eq!(only("notes"), ["wiki/Secret.md"]);
    assert_eq!(only("graph"), ["wiki/Secret.md"]);
    assert_eq!(only("tags"), ["hush", "secret"]);
    assert_eq!(only("tags/hush"), ["wiki/Secret.md"]);
    assert_eq!(only("classified"), ["wiki/Secret.md"]);
}

#[test]
fn a_site_never_reaches_a_page_through_a_note_the_reader_cannot_read() {
    let (_temporary, paths) = tag_vault();
    // `g` follows links from Home: Secret (tag-hidden) leads to Deep.
    let unrestricted = listed(&paths, "unrestricted", "g");
    assert_eq!(
        unrestricted[0].1,
        [
            "wiki/Deep.md",
            "wiki/Guide.md",
            "wiki/Home.md",
            "wiki/Secret.md"
        ]
    );
    for (route, listed) in listed(&paths, "tagdeny", "g") {
        assert!(
            !listed.iter().any(|path| path == "wiki/Secret.md"
                || path == "wiki/Deep.md"
                || path == "hush"
                || path == "classified"),
            "{route}: {listed:?}"
        );
    }
    assert_eq!(
        get_as(&paths, "tagdeny", "note", "path=wiki/Deep.md&site=g").body["outside"],
        true
    );
    // A seed the reader cannot read selects nothing for them.
    for (route, listed) in listed(&paths, "tagallow", "g") {
        assert!(
            listed.is_empty() || route == "properties",
            "{route}: {listed:?}"
        );
    }
}

#[test]
fn a_policy_hook_decides_listings_too() {
    const CHILD: &str = "VULCAN_SITE_HOOK_TEST_ROOT";
    let Some(home) = std::env::var_os(CHILD) else {
        // Trust lives in the user's configuration: run in a child process
        // with its own, so this process's environment stays untouched.
        let temporary = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "web_api::site_tests::a_policy_hook_decides_listings_too",
                "--nocapture",
            ])
            .env(CHILD, temporary.path())
            .env("XDG_CONFIG_HOME", temporary.path().join("xdg"))
            .env("XDG_STATE_HOME", temporary.path().join("state"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    assert!(std::path::Path::new(&home).exists());
    let (_temporary, paths) = tag_vault();
    let trust = vulcan_core::paths::trusted_vaults_file().unwrap();
    fs::create_dir_all(trust.parent().unwrap()).unwrap();
    fs::write(
        &trust,
        json!({ "vaults": [paths.vault_root().canonicalize().unwrap()] }).to_string(),
    )
    .unwrap();
    for site in ["all", "g"] {
        for (route, listed) in listed(&paths, "hooked", site) {
            assert!(
                !listed.iter().any(|path| path == "wiki/Guide.md"),
                "{site} {route}: {listed:?}"
            );
        }
    }
    assert_eq!(
        get_as(&paths, "hooked", "note", "path=wiki/Guide.md&site=all").status,
        404
    );
    assert_eq!(
        paths_in(
            &get_as(&paths, "hooked", "notes", "site=all").body["notes"],
            "path"
        ),
        ["wiki/Deep.md", "wiki/Home.md", "wiki/Secret.md"]
    );
}
