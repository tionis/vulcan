//! The search palette's API (`docs/specs/wiki-shell.md` §6, slice 4):
//! grouped results, capabilities, completion and the title index, under
//! profiles (path and tag rules) and sites, never leaking unreadable notes.

use std::fs;

use serde_json::Value;
use vulcan_core::{scan_vault, ScanMode, VaultPaths};

use super::*;
use crate::routed::render::RetainedRenders;

const ADDRESS: WebAppAddress<'static> = WebAppAddress {
    base: "/app/",
    vault: "wiki",
};

fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (path, content) in [
        (
            "wiki/Home.md",
            "---\nstatus: live\naliases: [Start page]\n---\n# Home\n\nThe lantern room. #guide\n",
        ),
        (
            "wiki/Guides/Lantern care.md",
            "---\nstatus: draft\n---\n# Lantern care\n\n## Wicks\n\nTrim the lantern wick.\n\n\
             ## Oil\n\nlantern oil\n\n## Glass\n\nlantern glass\n\n## Storage\n\nlantern box\n",
        ),
        (
            "wiki/Secret plans.md",
            "---\ntags: [secret]\nstatus: classified-value\ncodename: nightjar\n---\n\
             # Secret plans\n\nlantern signal\n",
        ),
        (
            "scripts/Tool.md",
            "---\nstatus: tooling\n---\n# Tool\n\nlantern script\n",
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
[sites]
default = "wiki"

[sites.wiki]
root = "wiki"
title = "Field Guide"

[permissions.profiles.nosecret]
read = { allow = ["folder:**"], deny = ["tag:secret"] }

[permissions.profiles.wikionly]
read = { allow = ["folder:wiki/Guides/**", "note:wiki/Home.md"] }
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

fn ok(paths: &VaultPaths, profile: &str, route: &str, query: &str) -> Value {
    let response = get(paths, profile, route, query);
    assert_eq!(response.status, 200, "{route}?{query}: {}", response.body);
    response.body
}

fn note_paths(body: &Value) -> Vec<String> {
    body["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|note| note["path"].as_str().unwrap().to_string())
        .collect()
}

fn values(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["value"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn results_group_by_note_rank_titles_first_and_page_by_note() {
    let (_temporary, paths) = vault();
    let body = ok(&paths, "unrestricted", "search", "q=lantern");
    let found = note_paths(&body);
    // The title match ranks first; each note appears once.
    assert_eq!(found[0], "wiki/Guides/Lantern care.md");
    assert_eq!(found.len(), 3, "{body}");
    let care = &body["notes"][0];
    assert_eq!(care["title"], "Lantern care");
    assert_eq!(care["matched"], "title");
    assert_eq!(care["sections"].as_array().unwrap().len(), 3);
    assert!(care["more_sections"].as_u64().unwrap() >= 1);
    let section = &care["sections"][0];
    let snippet = section["snippet"].as_str().unwrap();
    let [from, to] = [0, 1]
        .map(|index| usize::try_from(section["highlights"][0][index].as_u64().unwrap()).unwrap());
    assert_eq!(snippet[from..to].to_lowercase(), "lantern");
    assert_eq!(body["site"], "wiki");

    let page = ok(&paths, "unrestricted", "search", "q=lantern&limit=2");
    assert_eq!(note_paths(&page).len(), 2);
    assert_eq!(page["has_more"], true);
    let rest = ok(
        &paths,
        "unrestricted",
        "search",
        "q=lantern&limit=2&offset=2",
    );
    assert_eq!(note_paths(&rest).len(), 1);
    assert_eq!(rest["has_more"], false);
}

#[test]
fn queries_use_filters_and_bad_ones_answer_with_suggestions() {
    let (_temporary, paths) = vault();
    let guides = ok(&paths, "unrestricted", "search", "q=path%3AGuides");
    assert_eq!(note_paths(&guides), ["wiki/Guides/Lantern care.md"]);
    let not_guides = ok(
        &paths,
        "unrestricted",
        "search",
        "q=lantern%20-path%3AGuides",
    );
    assert!(!note_paths(&not_guides).contains(&"wiki/Guides/Lantern care.md".to_string()));
    let broken = get(&paths, "unrestricted", "search", "q=%28lantern");
    assert_eq!(broken.status, 400, "{}", broken.body);
    assert_eq!(broken.body["error"]["code"], "invalid_query");
    assert_eq!(broken.body["error"]["suggestions"][0], "add a closing `)`");
    assert_eq!(broken.body["error"]["start"], 0);
    let typo = ok(&paths, "unrestricted", "search", "q=paht%3Awiki");
    assert_eq!(
        typo["warnings"][0],
        "did you mean `path:` instead of `paht:`?"
    );
}

#[test]
fn filters_find_notes_without_indexed_text() {
    let (temporary, paths) = vault();
    fs::write(
        temporary.path().join("wiki/Person.md"),
        "---\nstatus: stub\n---\n",
    )
    .unwrap();
    fs::write(temporary.path().join("wiki/Empty.md"), "").unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    let found = ok(&paths, "unrestricted", "search", "q=%5Bstatus%3Astub%5D");
    assert_eq!(note_paths(&found), ["wiki/Person.md"]);
    assert_eq!(found["notes"][0]["title"], "Person");
    assert!(found["notes"][0]["sections"].as_array().unwrap().is_empty());
    let found = ok(&paths, "unrestricted", "search", "q=-lantern");
    let found = note_paths(&found);
    assert!(found.contains(&"wiki/Empty.md".to_string()), "{found:?}");
    assert!(found.contains(&"wiki/Person.md".to_string()), "{found:?}");
}

#[test]
fn oversized_and_deeply_nested_queries_answer_400() {
    let (_temporary, paths) = vault();
    let nested = format!("q={}a{}", "%28".repeat(500), "%29".repeat(500));
    let refused = get(&paths, "unrestricted", "search", &nested);
    assert_eq!(refused.status, 400, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "invalid_query");
    let long = format!("q={}", "lantern%20".repeat(500));
    let refused = get(&paths, "unrestricted", "search", &long);
    assert_eq!(refused.status, 400, "{}", refused.body);
}

#[test]
fn search_never_reaches_notes_the_profile_or_site_hides() {
    let (_temporary, paths) = vault();
    // A tag rule hides the secret note: not by text, not by filter, not by
    // exclusion.
    for query in [
        "q=lantern",
        "q=nightjar",
        "q=-path%3AGuides",
        "q=tag%3Asecret",
        "q=%5Bcodename%5D",
    ] {
        let text = ok(&paths, "nosecret", "search", query).to_string();
        assert!(!text.contains("Secret plans"), "{query}: {text}");
    }
    // The site leaves out scripts/ whatever the query says.
    let scripts = ok(
        &paths,
        "unrestricted",
        "search",
        "q=lantern%20path%3Ascripts",
    );
    assert!(note_paths(&scripts).is_empty());
    let all = ok(
        &paths,
        "unrestricted",
        "search",
        "q=path%3Ascripts&site=all",
    );
    assert_eq!(note_paths(&all), ["scripts/Tool.md"]);
    let path_rule = ok(&paths, "wikionly", "search", "q=-path%3AGuides");
    assert_eq!(note_paths(&path_rule), ["wiki/Home.md"]);
}

#[test]
fn capabilities_list_the_supported_operators() {
    let (_temporary, paths) = vault();
    let body = ok(&paths, "unrestricted", "search/capabilities", "");
    let names = body["operators"]
        .as_array()
        .unwrap()
        .iter()
        .map(|operator| operator["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    for name in [
        "path", "file", "tag", "property", "content", "line", "section", "task", "regex",
    ] {
        assert!(names.contains(&name), "{name} in {names:?}");
    }
    // Operators with documented gaps stay out of hints.
    assert!(!names.contains(&"block"));
    assert_eq!(body["backend"], "live");
}

#[test]
fn completion_offers_only_what_readable_pages_hold() {
    let (_temporary, paths) = vault();
    let tags = values(&ok(&paths, "unrestricted", "search/complete", "kind=tag"));
    assert_eq!(tags, ["guide", "secret"]);
    let tags = values(&ok(&paths, "nosecret", "search/complete", "kind=tag"));
    assert_eq!(tags, ["guide"]);
    let keys = values(&ok(&paths, "nosecret", "search/complete", "kind=property"));
    assert!(!keys.contains(&"codename".to_string()), "{keys:?}");
    let statuses = values(&ok(
        &paths,
        "nosecret",
        "search/complete",
        "kind=value&key=status",
    ));
    assert_eq!(statuses, ["draft", "live"]);
    // Values from another site's pages stay out too.
    assert!(!statuses.contains(&"tooling".to_string()));
    let codenames = values(&ok(
        &paths,
        "nosecret",
        "search/complete",
        "kind=value&key=codename",
    ));
    assert!(codenames.is_empty());
    let folders = values(&ok(
        &paths,
        "unrestricted",
        "search/complete",
        "kind=folder&prefix=gui",
    ));
    assert_eq!(folders, ["wiki/Guides"]);
    let all = values(&ok(
        &paths,
        "unrestricted",
        "search/complete",
        "kind=folder&site=all",
    ));
    assert!(all.contains(&"scripts".to_string()));
    let files = values(&ok(&paths, "wikionly", "search/complete", "kind=file"));
    assert_eq!(files, ["Home", "Lantern care"]);
    assert_eq!(
        get(&paths, "unrestricted", "search/complete", "kind=nope").status,
        400
    );
    assert_eq!(
        get(&paths, "unrestricted", "search/complete", "kind=value").status,
        400
    );
}

#[test]
fn the_title_index_lists_readable_pages_and_is_cached_per_profile() {
    let (_temporary, paths) = vault();
    let renders = RetainedRenders::new(&paths);
    let titles = |profile: &str| {
        let response = handle_web_api_retained(
            &paths,
            Some(profile),
            ADDRESS,
            &WebApiRequest {
                method: "GET",
                route: "search/titles",
                query: "",
                body: b"",
            },
            Some(&renders),
        );
        assert_eq!(response.status, 200, "{}", response.body);
        response.body
    };
    let full = titles("unrestricted");
    let entries = full["entries"].as_array().unwrap();
    let care = entries
        .iter()
        .find(|entry| entry["path"] == "wiki/Guides/Lantern care.md")
        .unwrap();
    assert_eq!(care["title"], "Lantern care");
    assert_eq!(
        care["headings"],
        serde_json::json!(["Wicks", "Oil", "Glass", "Storage"])
    );
    let home = entries
        .iter()
        .find(|entry| entry["path"] == "wiki/Home.md")
        .unwrap();
    assert_eq!(home["aliases"], serde_json::json!(["Start page"]));
    assert_eq!(entries.len(), 3);
    let limited = titles("nosecret");
    assert!(!limited.to_string().contains("Secret plans"));
    assert_eq!(renders.site_cache().titles_len(), 2);
    // A second read is the cached one.
    assert_eq!(titles("nosecret"), limited);
    assert_eq!(renders.site_cache().titles_len(), 2);
}

#[test]
fn pages_of_one_search_are_cut_from_one_ranking() {
    let (_temporary, paths) = vault();
    let renders = RetainedRenders::new(&paths);
    let search = |query: &str| {
        let response = handle_web_api_retained(
            &paths,
            Some("unrestricted"),
            ADDRESS,
            &WebApiRequest {
                method: "GET",
                route: "search",
                query,
                body: b"",
            },
            Some(&renders),
        );
        assert_eq!(response.status, 200, "{}", response.body);
        response.body
    };
    let first = search("q=lantern&limit=1");
    let second = search("q=lantern&limit=1&offset=1");
    assert_eq!(renders.site_cache().ranked_len(), 1);
    assert_ne!(first["notes"][0]["path"], second["notes"][0]["path"]);
    assert_eq!(first["total"], second["total"]);
    search("q=lantern%20glass");
    assert_eq!(renders.site_cache().ranked_len(), 2);
}

#[test]
fn hybrid_search_without_a_provider_falls_back_to_keyword() {
    let (_temporary, paths) = vault();
    let response = get(&paths, "unrestricted", "search", "q=lantern&mode=hybrid");
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.body;
    assert!(!note_paths(&body).is_empty());
    // Without the vectors feature, hybrid search is keyword search. With
    // it, readers get a fixed warning, never the provider error (which
    // names config files and settings).
    // The cause goes to the host's log.
    #[cfg(feature = "vectors")]
    {
        assert_eq!(
            body["warnings"],
            serde_json::json!([super::search::HYBRID_FALLBACK_WARNING])
        );
        let log = response.log.expect("the fallback is logged");
        assert!(
            log.starts_with("hybrid search fell back to keyword search: "),
            "{log}"
        );
        assert!(log.contains("embedding"), "{log}");
    }
    #[cfg(not(feature = "vectors"))]
    assert!(response.log.is_none());
    #[cfg(not(feature = "vectors"))]
    assert!(body["warnings"].as_array().is_none_or(Vec::is_empty));
    let text = body.to_string();
    assert!(!text.contains("embedding") && !text.contains("config.toml"));
}
