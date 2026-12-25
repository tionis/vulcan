use std::fs;

use serde_json::Value;
use vulcan_core::{scan_vault, ScanMode, VaultPaths};

use super::*;

const ADDRESS: WebAppAddress<'static> = WebAppAddress {
    base: "/mcp/app/",
    vault: "my notes",
};

fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (path, content) in [
        (
            "Home.md",
            "---\ntags: [dashboard]\n---\n# Home\n\nSee [[Projects/Alpha]], [[Private/Secret]] and \
             ![[media/pic.png]]. Tagged #index. By name: [[alpha|Alpha by name]].\n\n\
             ## Later\n\nMore.\n",
        ),
        ("Projects/Alpha.md", "# Alpha\n\nBack to [[Home]].\n"),
        ("Private/Secret.md", "# Secret\n\nAlso [[Home]].\n"),
        ("media/pic.png", "\u{89}PNG fake"),
        ("media/page.svg", "<svg onload=\"alert(1)\"/>"),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(
        root.join(".vulcan/config.toml"),
        "[permissions.profiles.scoped]\n\
         read = { allow = [\"note:Home.md\", \"folder:Projects/**\", \"folder:media/**\"] }\n",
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

fn note_paths(body: &Value) -> Vec<&str> {
    body["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|note| note["path"].as_str().unwrap())
        .collect()
}

#[test]
fn a_note_comes_rendered_with_app_links_and_its_neighbourhood() {
    let (_temporary, paths) = vault();
    let response = get(&paths, "unrestricted", "note", "path=Home");
    assert_eq!(response.status, 200, "{}", response.body);
    let body = &response.body;
    assert_eq!(body["path"], "Home.md");
    let html = body["html"].as_str().unwrap();
    assert!(
        html.contains(r#"href="/mcp/app/my%20notes/n/Projects/Alpha.md""#),
        "{html}"
    );
    assert!(
        html.contains(r#"href="/mcp/app/my%20notes/n/Projects/Alpha.md">Alpha by name</a>"#),
        "a link by name reaches the nested note it resolves to: {html}"
    );
    assert!(
        html.contains("/mcp/app/api/my%20notes/files/media/pic.png"),
        "{html}"
    );
    assert!(html.contains("/mcp/app/my%20notes/tags/index"), "{html}");
    assert!(
        !html.contains("tags: [dashboard]"),
        "frontmatter is not body"
    );
    assert_eq!(body["frontmatter"]["tags"][0], "dashboard");
    assert!(body["content_hash"]
        .as_str()
        .is_some_and(|hash| !hash.is_empty()));
    assert!(body["outline"]
        .as_array()
        .is_some_and(|sections| !sections.is_empty()));
    let backlinks = body["backlinks"].as_array().unwrap();
    assert_eq!(backlinks.len(), 2);
    assert!(body["info"]["word_count"].as_u64().is_some());
}

#[test]
fn a_profile_hides_what_it_may_not_read_everywhere() {
    let (_temporary, paths) = vault();
    let everything = get(&paths, "unrestricted", "notes", "");
    assert_eq!(
        note_paths(&everything.body),
        ["Home.md", "Private/Secret.md", "Projects/Alpha.md"]
    );
    let scoped = get(&paths, "scoped", "notes", "");
    assert_eq!(note_paths(&scoped.body), ["Home.md", "Projects/Alpha.md"]);

    let home = get(&paths, "scoped", "note", "path=Home.md");
    assert_eq!(home.status, 200, "{}", home.body);
    let html = home.body["html"].as_str().unwrap();
    assert!(!html.contains("/n/Private/Secret.md"), "{html}");
    assert!(
        html.contains(r#"<a class="internal-link is-unresolved">Private/Secret</a>"#),
        "an unreadable note is not linked: {html}"
    );
    let sources = home.body["backlinks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| link["source_path"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(sources, ["Projects/Alpha.md"]);

    let secret = get(&paths, "scoped", "note", "path=Private/Secret.md");
    assert_eq!(secret.status, 404, "{}", secret.body);
    let hits = get(&paths, "scoped", "search", "q=Also");
    assert_eq!(hits.status, 200, "{}", hits.body);
    assert!(
        !hits.body.to_string().contains("Private/Secret"),
        "{}",
        hits.body
    );
}

#[test]
fn search_tags_and_their_notes() {
    let (_temporary, paths) = vault();
    let hits = get(&paths, "unrestricted", "search", "q=Alpha&limit=5");
    assert_eq!(hits.status, 200, "{}", hits.body);
    assert!(hits.body.to_string().contains("Projects/Alpha.md"));
    assert_eq!(
        get(&paths, "unrestricted", "search", "q=").body["notes"],
        serde_json::json!([])
    );
    assert_eq!(
        get(&paths, "unrestricted", "search", "q=x&limit=many").status,
        400
    );
    let tags = get(&paths, "unrestricted", "tags", "");
    assert!(tags.body.to_string().contains("index"), "{}", tags.body);
    let tagged = get(&paths, "unrestricted", "tags/index", "");
    assert_eq!(note_paths(&tagged.body), ["Home.md"]);
}

#[test]
fn attachments_are_served_only_when_readable_and_never_as_script() {
    let (_temporary, paths) = vault();
    let picture = get(&paths, "scoped", "files/media/pic.png", "");
    let file = picture.file.expect("a file");
    assert_eq!(file.media_type, "image/png");
    assert!(file.inline);
    let svg = get(&paths, "unrestricted", "files/media/page.svg", "")
        .file
        .expect("a file");
    assert!(!svg.inline, "SVG can carry script: always a download");
    assert_eq!(svg.media_type, "application/octet-stream");
    assert_eq!(
        get(&paths, "scoped", "files/Private/Secret.md", "").status,
        404
    );
    for escape in [
        "files/../outside",
        "files/%2e%2e/outside",
        "files//etc",
        "files/a\\b",
    ] {
        assert_eq!(
            get(&paths, "unrestricted", escape, "").status,
            400,
            "{escape}"
        );
    }
}

#[test]
fn only_reads_and_known_routes_are_answered() {
    let (_temporary, paths) = vault();
    let post = handle_web_api(
        &paths,
        Some("unrestricted"),
        ADDRESS,
        &WebApiRequest {
            method: "POST",
            route: "notes",
            query: "",
            body: b"",
        },
    );
    assert_eq!(post.status, 405);
    assert_eq!(get(&paths, "unrestricted", "nope", "").status, 404);
    assert_eq!(get(&paths, "unrestricted", "note", "").status, 400);
    assert_eq!(get(&paths, "no-such-profile", "notes", "").status, 403);
}

#[test]
fn a_preview_is_the_start_of_a_note_or_section_rendered_with_app_links() {
    let (_temporary, paths) = vault();
    let response = get(&paths, "unrestricted", "preview", "path=Home");
    assert_eq!(response.status, 200, "{}", response.body);
    let body = &response.body;
    assert_eq!(body["path"], "Home.md");
    let html = body["html"].as_str().unwrap();
    assert!(
        html.contains(r#"href="/mcp/app/my%20notes/n/Projects/Alpha.md""#),
        "{html}"
    );
    assert!(!html.contains("tags: [dashboard]"), "{html}");

    let section = get(&paths, "unrestricted", "preview", "path=Home&heading=Later");
    assert_eq!(section.status, 200, "{}", section.body);
    let html = section.body["html"].as_str().unwrap();
    assert!(html.contains("More."), "{html}");
    assert!(!html.contains("Alpha"), "{html}");
    // As a rendered link's fragment names it.
    let slug = get(
        &paths,
        "unrestricted",
        "preview",
        "path=Home&heading=h-later",
    );
    assert_eq!(slug.body["html"], section.body["html"]);
    let unknown = get(
        &paths,
        "unrestricted",
        "preview",
        "path=Home&heading=nowhere",
    );
    assert_eq!(unknown.body["html"], response.body["html"]);
    assert_eq!(get(&paths, "unrestricted", "preview", "").status, 400);
}

#[test]
fn a_preview_of_a_note_outside_the_read_paths_is_absent() {
    let (_temporary, paths) = vault();
    let secret = get(&paths, "scoped", "preview", "path=Private/Secret.md");
    assert_eq!(secret.status, 404, "{}", secret.body);
    let home = get(&paths, "scoped", "preview", "path=Home.md");
    assert_eq!(home.status, 200, "{}", home.body);
    let html = home.body["html"].as_str().unwrap();
    assert!(!html.contains("/n/Private/Secret.md"), "{html}");
}

#[test]
fn a_preview_never_shows_a_comment_its_cut_would_open() {
    let (_temporary, paths) = vault();
    // A comment longer than the budget, which a cut would leave unclosed.
    let comment = "private line\n".repeat(150);
    fs::write(
        paths.vault_root().join("Commented.md"),
        format!("%%\n{comment}%%\nVisible start.\n"),
    )
    .unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();

    let response = get(&paths, "unrestricted", "preview", "path=Commented.md");
    assert_eq!(response.status, 200, "{}", response.body);
    let html = response.body["html"].as_str().unwrap();
    assert!(!html.contains("private line"), "{html}");
    assert!(html.contains("Visible start."), "{html}");

    // A comment spanning headings: the section holds only its closing marker.
    fs::write(
        paths.vault_root().join("Spanning.md"),
        "# First\n\nIntro %%\nsecret one\n\n## Second\n\nsecret two\n%% tail\n\n## Third\n\nShown.\n",
    )
    .unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    for heading in ["Second", "Third", "First"] {
        let response = get(
            &paths,
            "unrestricted",
            "preview",
            &format!("path=Spanning.md&heading={heading}"),
        );
        assert_eq!(response.status, 200, "{}", response.body);
        let html = response.body["html"].as_str().unwrap();
        assert!(!html.contains("secret"), "{heading}: {html}");
    }
}

#[test]
fn a_preview_keeps_whole_blocks_within_its_budget() {
    let (text, truncated) = leading_blocks("# A\n\nOne.\n\nTwo.\n", 600);
    assert_eq!(text, "# A\n\nOne.\n\nTwo.\n");
    assert!(!truncated);

    let long = format!("First.\n\n{}\n\nLast.\n", "word ".repeat(40));
    let (text, truncated) = leading_blocks(&long, 30);
    assert_eq!(text, "First.\n");
    assert!(truncated);

    // A blank line inside a fence does not end the block.
    let (text, _) = leading_blocks("```\na\n\nb\n```\n\nAfter.\n", 12);
    assert_eq!(text, "```\na\n\nb\n```\n");

    // A huge first block is cut at a line and its fence closed.
    let code = format!("~~~\n{}~~~\n", "line of code\n".repeat(50));
    let (text, truncated) = leading_blocks(&code, 40);
    assert!(truncated);
    assert!(text.starts_with("~~~\nline of code\n"), "{text}");
    assert!(text.ends_with("line of code\n~~~\n"), "{text}");
}

fn graph_paths(body: &Value) -> Vec<&str> {
    let mut paths = body["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["path"].as_str().unwrap())
        .collect::<Vec<_>>();
    paths.sort_unstable();
    paths
}

fn graph_edges(body: &Value) -> Vec<(&str, &str)> {
    let mut edges = body["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| {
            (
                edge["source"].as_str().unwrap(),
                edge["target"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    edges.sort_unstable();
    edges
}

#[test]
fn the_graph_has_the_site_schema_with_app_addresses() {
    let (_temporary, paths) = vault();
    let response = get(&paths, "unrestricted", "graph", "");
    assert_eq!(response.status, 200, "{}", response.body);
    let body = &response.body;
    assert_eq!(
        graph_paths(body),
        ["Home.md", "Private/Secret.md", "Projects/Alpha.md"]
    );
    let alpha = body["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["path"] == "Projects/Alpha.md")
        .unwrap();
    assert_eq!(alpha["id"], "Projects/Alpha.md");
    assert_eq!(alpha["title"], "Alpha");
    assert_eq!(alpha["url"], "/mcp/app/my%20notes/n/Projects/Alpha.md");
    assert!(graph_edges(body).contains(&("Home.md", "Projects/Alpha.md")));
    assert_eq!(body["around"], Value::Null);
}

#[test]
fn a_local_graph_reaches_as_far_as_asked() {
    let (temporary, paths) = vault();
    fs::write(
        temporary.path().join("Projects/Beta.md"),
        "# Beta\n\nSee [[Alpha]].\n",
    )
    .unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    let near = get(&paths, "unrestricted", "graph", "around=Projects/Beta");
    assert_eq!(near.status, 200, "{}", near.body);
    assert_eq!(near.body["around"], "Projects/Beta.md");
    assert_eq!(
        graph_paths(&near.body),
        ["Projects/Alpha.md", "Projects/Beta.md"]
    );
    let far = get(
        &paths,
        "unrestricted",
        "graph",
        "around=Projects/Beta&depth=2",
    );
    assert_eq!(
        graph_paths(&far.body),
        ["Home.md", "Projects/Alpha.md", "Projects/Beta.md"]
    );
    for bad in ["depth=0", "depth=9", "depth=x"] {
        assert_eq!(
            get(&paths, "unrestricted", "graph", bad).status,
            400,
            "{bad}"
        );
    }
    assert_eq!(
        get(&paths, "unrestricted", "graph", "around=Nowhere").status,
        404
    );
}

#[test]
fn the_graph_leaves_out_what_the_profile_may_not_read() {
    let (_temporary, paths) = vault();
    let scoped = get(&paths, "scoped", "graph", "");
    assert_eq!(scoped.status, 200, "{}", scoped.body);
    assert_eq!(graph_paths(&scoped.body), ["Home.md", "Projects/Alpha.md"]);
    assert!(
        !scoped.body.to_string().contains("Private/Secret"),
        "no node and no edge: {}",
        scoped.body
    );
    let local = get(&paths, "scoped", "graph", "around=Home&depth=3");
    assert!(!local.body.to_string().contains("Private/Secret"));
    assert_eq!(
        get(&paths, "scoped", "graph", "around=Private/Secret").status,
        404
    );
}

#[test]
fn properties_list_keys_then_values_with_their_notes() {
    let (temporary, paths) = vault();
    fs::write(
        temporary.path().join("Projects/Alpha.md"),
        "---\nstatus: active\ntags: [dashboard, work]\n---\n# Alpha\n\nBack to [[Home]].\n",
    )
    .unwrap();
    fs::write(
        temporary.path().join("Private/Secret.md"),
        "---\nstatus: hidden\n---\n# Secret\n\nAlso [[Home]].\n",
    )
    .unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();

    let keys = get(&paths, "unrestricted", "properties", "");
    assert_eq!(keys.status, 200, "{}", keys.body);
    let status = keys.body["properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["key"] == "status")
        .unwrap();
    assert_eq!(status["count"], 2);
    let tags = get(&paths, "unrestricted", "properties", "key=tags");
    assert_eq!(tags.body["key"], "tags");
    assert_eq!(tags.body["values"][0]["value"], "dashboard");
    assert_eq!(tags.body["values"][0]["count"], 2);
    assert_eq!(
        tags.body["values"][0]["notes"],
        serde_json::json!(["Home.md", "Projects/Alpha.md"])
    );
}

#[test]
fn properties_count_and_name_only_readable_notes() {
    let (temporary, paths) = vault();
    fs::write(
        temporary.path().join("Private/Secret.md"),
        "---\nstatus: hidden\ncodename: owl\n---\n# Secret\n",
    )
    .unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    let keys = get(&paths, "scoped", "properties", "");
    assert_eq!(keys.status, 200, "{}", keys.body);
    let listed = keys.body.to_string();
    assert!(!listed.contains("codename"), "{listed}");
    assert!(!listed.contains("status"), "{listed}");
    let status = get(&paths, "scoped", "properties", "key=status");
    assert_eq!(status.body["values"], serde_json::json!([]));
    let everyone = get(&paths, "unrestricted", "properties", "key=status");
    assert!(everyone.body.to_string().contains("Private/Secret.md"));
}

fn git(root: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("git should launch");
    assert!(output.status.success(), "git {args:?} failed");
}

/// The test vault as a Git repository where Home.md changed twice.
fn repository() -> (tempfile::TempDir, VaultPaths) {
    let (temporary, paths) = vault();
    let root = temporary.path();
    git(root, &["-c", "init.defaultBranch=main", "init", "-q"]);
    git(root, &["config", "user.name", "Vulcan Test"]);
    git(root, &["config", "user.email", "vulcan@example.com"]);
    fs::write(root.join(".gitignore"), ".vulcan/\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "Start the vault"]);
    fs::write(root.join("Home.md"), "# Home\n\nRewritten.\n").unwrap();
    git(root, &["commit", "-q", "-am", "Rewrite the home page"]);
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    (temporary, paths)
}

#[test]
fn a_notes_history_lists_its_commits_newest_first() {
    let (_temporary, paths) = repository();
    let response = get(&paths, "unrestricted", "history", "path=Home");
    assert_eq!(response.status, 200, "{}", response.body);
    let body = &response.body;
    assert_eq!(body["path"], "Home.md");
    assert_eq!(body["unavailable"], Value::Null);
    let summaries = body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["summary"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(summaries, ["Rewrite the home page", "Start the vault"]);
    let newest = &body["entries"][0];
    assert_eq!(newest["author"], "Vulcan Test");
    assert_eq!(newest["short"].as_str().unwrap().len(), 12);
    assert!(newest["committed_at"].as_str().is_some());
    assert!(
        !body.to_string().contains("vulcan@example.com"),
        "no addresses"
    );
    let one = get(&paths, "unrestricted", "history", "path=Home&limit=1");
    assert_eq!(one.body["entries"].as_array().unwrap().len(), 1);
    assert_eq!(
        get(&paths, "unrestricted", "history", "path=Home&limit=0").status,
        400
    );
    assert_eq!(get(&paths, "unrestricted", "history", "").status, 400);
}

#[test]
fn a_history_is_empty_outside_git_and_absent_outside_the_read_paths() {
    let (_temporary, plain) = vault();
    let response = get(&plain, "unrestricted", "history", "path=Home");
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.body["entries"], serde_json::json!([]));
    assert_eq!(response.body["unavailable"], "not_a_repository");

    let (_temporary, paths) = repository();
    assert_eq!(
        get(&paths, "scoped", "history", "path=Private/Secret.md").status,
        404
    );
    let scoped = get(&paths, "scoped", "history", "path=Home.md");
    assert_eq!(scoped.status, 200, "{}", scoped.body);
    assert_eq!(scoped.body["entries"], serde_json::json!([]));
    assert_eq!(scoped.body["unavailable"], "git_not_permitted");
}
