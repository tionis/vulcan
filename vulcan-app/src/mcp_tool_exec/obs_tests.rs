//! The MCP tools over OBS capabilities: typed relationships, language
//! checks, and link titles. Every result is checked against the tool's
//! declared output schema.

use super::*;
use crate::mcp_catalog::assert_matches_output_schema;
use std::path::Path;
use vulcan_core::resolve_permission_profile;

/// Call `name` as `profile` and return the structured result, checked
/// against the tool's output schema when the call succeeds.
fn call(
    root: &Path,
    profile: &str,
    name: &str,
    arguments: &Value,
) -> Result<Value, McpMethodError> {
    let paths = VaultPaths::new(root);
    let selection = resolve_permission_profile(&paths, Some(profile)).unwrap();
    let guard = ProfilePermissionGuard::new(&paths, selection.clone());
    let executor = McpToolExecution {
        paths: &paths,
        guard: &guard,
        profile_name: &selection.name,
        profile: &selection.profile,
        client: &crate::mcp_authority::McpClientAttribution::default(),
        operations: None,
        progress: None,
        cancellation: None,
        renders: None,
    };
    let arguments = arguments.as_object().cloned().unwrap_or_default();
    let structured = executor
        .call_tool(name, &arguments)?
        .get("structuredContent")
        .cloned()
        .unwrap();
    assert_matches_output_schema(name, &structured);
    Ok(structured)
}

fn tool_error(result: Result<Value, McpMethodError>) -> String {
    match result {
        Err(McpMethodError::Tool { message, .. } | McpMethodError::JsonRpc { message, .. }) => {
            message
        }
        Ok(value) => panic!("expected an error, got {value}"),
    }
}

fn write(root: &Path, path: &str, contents: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

/// A scanned vault with two relationship types, a private folder, and
/// profiles that cannot read it (`outsider`) or anything (`blind`).
fn relationship_vault() -> tempfile::TempDir {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    write(
        root,
        ".vulcan/config.toml",
        "[[relationships.types]]\nkey = \"supersedes\"\nlabel = \"Supersedes\"\n\n\
         [[relationships.types]]\nkey = \"references\"\n\n\
         [permissions.profiles.outsider]\nread = { allow = [\"folder:Public/**\"] }\nadmin_tools = true\n\n\
         [permissions.profiles.blind]\nread = \"none\"\nadmin_tools = true\n\n\
         [permissions.profiles.private_refactor]\nread = \"all\"\nwrite = \"all\"\n\
         refactor = { allow = [\"folder:Private/**\"] }\n",
    );
    write(root, "Public/ADR 1.md", "# ADR 1\n");
    write(root, "Private/Secret.md", "# Secret\n");
    write(
        root,
        "Public/ADR 2.md",
        "---\nsupersedes:\n  - \"[[ADR 1]]\"\n---\n# ADR 2\n\n[[ADR 1|@supersedes it]], [[Secret|@references]].\n",
    );
    vulcan_core::scan_vault(&VaultPaths::new(root), vulcan_core::ScanMode::Full).unwrap();
    temporary
}

#[test]
fn graph_relationships_filters_groups_and_hides_unreadable_notes() {
    let temporary = relationship_vault();
    let root = temporary.path();

    let all = call(root, "unrestricted", "graph_relationships", &json!({})).unwrap();
    assert_eq!(all["edges"].as_array().unwrap().len(), 3, "{all}");
    assert_eq!(all["types"][0]["key"], "supersedes");
    assert_eq!(all["types"][0]["count"], 2);

    let grouped = call(
        root,
        "unrestricted",
        "graph_relationships",
        &json!({"type": "supersedes", "origin": "alias", "target": "ADR 1", "group_by": "source"}),
    )
    .unwrap();
    assert_eq!(grouped["edges"].as_array().unwrap().len(), 1, "{grouped}");
    assert_eq!(grouped["edges"][0]["origin"], "alias");
    assert_eq!(grouped["group_by"], "source");
    assert_eq!(grouped["groups"][0]["key"], "Public/ADR 2.md");

    // An edge to a note the profile cannot read is left out.
    let outsider = call(root, "outsider", "graph_relationships", &json!({})).unwrap();
    assert_eq!(outsider["edges"].as_array().unwrap().len(), 2, "{outsider}");
    assert!(outsider.to_string().find("Secret").is_none(), "{outsider}");
    // A profile without read access does not get the tool at all.
    assert!(
        tool_error(call(root, "blind", "graph_relationships", &json!({})))
            .contains("requires read access")
    );
    assert!(tool_error(call(
        root,
        "outsider",
        "graph_relationships",
        &json!({"note": "Secret"})
    ))
    .contains("Secret"));

    // Bad arguments and unknown types are refused.
    assert!(tool_error(call(
        root,
        "unrestricted",
        "graph_relationships",
        &json!({"group_by": "colour"})
    ))
    .contains("colour"));
    assert!(tool_error(call(
        root,
        "unrestricted",
        "graph_relationships",
        &json!({"type": "parent"})
    ))
    .contains("unknown relationship type `parent`"));

    // The tool belongs to the admin pack, like the other graph tools.
    assert!(
        tool_error(call(root, "readonly", "graph_relationships", &json!({}))).contains("admin")
    );
}

#[test]
fn relationships_reconcile_previews_by_default_and_writes_on_request() {
    let temporary = relationship_vault();
    let root = temporary.path();
    let before = std::fs::read_to_string(root.join("Public/ADR 2.md")).unwrap();

    // Without a direction it only reports, whatever `dry_run` says.
    let report = call(
        root,
        "unrestricted",
        "relationships_reconcile",
        &json!({"dry_run": false}),
    )
    .unwrap();
    assert_eq!(report["direction"], Value::Null);
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["summary"]["conflicts"], 1, "{report}");
    assert_eq!(
        report["notes"][0]["conflicts"][0]["code"],
        "missing-in-frontmatter"
    );

    let preview = call(
        root,
        "unrestricted",
        "relationships_reconcile",
        &json!({"direction": "alias-to-frontmatter"}),
    )
    .unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["updated"], json!(["Public/ADR 2.md"]), "{preview}");
    assert_eq!(preview["notes"][0]["additions"][0]["type"], "references");
    assert!(preview.get("commit").is_none(), "{preview}");
    assert_eq!(
        std::fs::read_to_string(root.join("Public/ADR 2.md")).unwrap(),
        before
    );

    // Refactor access is checked for every note the write would touch.
    assert!(tool_error(call(
        root,
        "private_refactor",
        "relationships_reconcile",
        &json!({"direction": "alias-to-frontmatter", "dry_run": false})
    ))
    .contains("ADR 2"));
    assert_eq!(
        std::fs::read_to_string(root.join("Public/ADR 2.md")).unwrap(),
        before
    );

    let written = call(
        root,
        "unrestricted",
        "relationships_reconcile",
        &json!({"direction": "alias-to-frontmatter", "dry_run": false, "no_commit": true}),
    )
    .unwrap();
    assert_eq!(written["dry_run"], false);
    assert!(written.get("commit").is_some(), "{written}");
    let after = std::fs::read_to_string(root.join("Public/ADR 2.md")).unwrap();
    assert!(after.contains("references: \"[[Secret]]\""), "{after}");
    // The cache was refreshed: reconciling again finds nothing to add.
    let again = call(
        root,
        "unrestricted",
        "relationships_reconcile",
        &json!({"direction": "alias-to-frontmatter"}),
    )
    .unwrap();
    assert_eq!(again["summary"]["additions"], 0, "{again}");

    assert!(tool_error(call(
        root,
        "unrestricted",
        "relationships_reconcile",
        &json!({"direction": "sideways"})
    ))
    .contains("sideways"));
    assert!(tool_error(call(
        root,
        "readonly",
        "relationships_reconcile",
        &json!({"direction": "alias-to-frontmatter"})
    ))
    .contains("refactor access"));
}

/// A local HTTP server answering every request with what `respond`
/// returns for its path and body: `(status line, content type, body)`.
#[cfg(feature = "web")]
fn serve(respond: fn(&str, &str) -> (&'static str, &'static str, String)) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let mut reader = BufReader::new(stream);
            let mut request_line = String::new();
            let _ = reader.read_line(&mut request_line);
            let path = request_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("/")
                .to_string();
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let (status, content_type, answer) = respond(&path, &String::from_utf8_lossy(&body));
            let mut stream = reader.into_inner();
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    base
}

/// A LanguageTool answer flagging every `teh` in the request's text.
#[cfg(feature = "web")]
fn language_tool(_path: &str, body: &str) -> (&'static str, &'static str, String) {
    let data = url::form_urlencoded::parse(body.as_bytes())
        .find(|(key, _)| key == "data")
        .map_or_else(String::new, |(_, value)| value.into_owned());
    let data: Value = serde_json::from_str(&data).unwrap_or_default();
    let text = data["annotation"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("text").or_else(|| item.get("markup")))
        .filter_map(Value::as_str)
        .collect::<String>();
    let matches = text
        .match_indices("teh")
        .map(|(at, word)| {
            json!({
                "message": "Possible spelling mistake found.",
                "replacements": [{"value": "the"}],
                "offset": text[..at].encode_utf16().count(),
                "length": word.len(),
                "rule": {"id": "MORFOLOGIK_RULE_EN_US", "issueType": "misspelling",
                    "category": {"id": "TYPOS"}}
            })
        })
        .collect::<Vec<_>>();
    (
        "200 OK",
        "application/json",
        json!({"language": {"code": "en-US"}, "matches": matches}).to_string(),
    )
}

/// A scanned vault whose language checker is `endpoint`, if any, with a
/// profile whose network rules allow only example.com.
fn language_vault(endpoint: Option<&str>) -> tempfile::TempDir {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let checker = endpoint.map_or_else(String::new, |endpoint| {
        format!("[language_check]\nendpoint = \"{endpoint}\"\nretries = 0\n\n")
    });
    write(
        root,
        ".vulcan/config.toml",
        &format!(
            "{checker}[permissions.profiles.elsewhere]\nread = \"all\"\nwrite = \"all\"\n\
             network = {{ allow = true, domains = [\"example.com\"] }}\n"
        ),
    );
    write(root, "Draft.md", "# Draft\n\nI saw teh cat.\n");
    write(root, "Clean.md", "# Clean\n\nAll good here.\n");
    vulcan_core::scan_vault(&VaultPaths::new(root), vulcan_core::ScanMode::Full).unwrap();
    temporary
}

#[cfg(feature = "web")]
#[test]
fn lint_language_checks_notes_and_lint_apply_fixes_accepted_suggestions() {
    let base = serve(language_tool);
    let temporary = language_vault(Some(&base));
    let root = temporary.path();

    let report = call(root, "unrestricted", "lint_language", &json!({})).unwrap();
    assert_eq!(report["summary"]["diagnostics"], 1, "{report}");
    assert_eq!(report["files"][0]["path"], "Draft.md");
    let diagnostic = &report["files"][0]["diagnostics"][0];
    assert_eq!(diagnostic["text"], "teh");
    assert_eq!(diagnostic["fixable"], true);
    let id = diagnostic["id"].as_str().unwrap().to_string();

    // Applying previews by default.
    let preview = call(
        root,
        "unrestricted",
        "lint_apply",
        &json!({"report": report, "accept": [{"id": id}]}),
    )
    .unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["applied"], 1);
    assert_eq!(
        preview["files"][0]["patches"][0]["line_after"],
        "I saw the cat."
    );
    assert!(preview.get("commit").is_none(), "{preview}");
    assert!(std::fs::read_to_string(root.join("Draft.md"))
        .unwrap()
        .contains("teh"));

    // A profile that may not write the note is refused.
    assert!(tool_error(call(
        root,
        "readonly",
        "lint_apply",
        &json!({"report": report, "all": true, "dry_run": false})
    ))
    .contains("write access"));

    let applied = call(
        root,
        "unrestricted",
        "lint_apply",
        &json!({"report": report, "all": true, "dry_run": false, "no_commit": true}),
    )
    .unwrap();
    assert_eq!(applied["changed_paths"], json!(["Draft.md"]));
    assert!(applied.get("commit").is_some(), "{applied}");
    assert_eq!(
        std::fs::read_to_string(root.join("Draft.md")).unwrap(),
        "# Draft\n\nI saw the cat.\n"
    );
    // The report is stale now: applying it again rejects the edit.
    let stale = call(
        root,
        "unrestricted",
        "lint_apply",
        &json!({"report": report, "all": true, "dry_run": false}),
    )
    .unwrap();
    assert_eq!(stale["applied"], 0);
    assert_eq!(stale["rejected"][0]["reason"], "changed");

    assert!(tool_error(call(
        root,
        "unrestricted",
        "lint_apply",
        &json!({"report": {"files": []}, "all": true})
    ))
    .contains("not a lint_language result"));
}

#[test]
fn lint_language_needs_network_access_and_a_configured_checker() {
    // Without network access the tool is not offered at all.
    let unconfigured = language_vault(None);
    assert!(tool_error(call(
        unconfigured.path(),
        "readonly",
        "lint_language",
        &json!({})
    ))
    .contains("requires network access"));
    if cfg!(feature = "web") {
        assert!(tool_error(call(
            unconfigured.path(),
            "unrestricted",
            "lint_language",
            &json!({})
        ))
        .contains("language_check.endpoint"));
        // The network rules must allow the configured checker.
        let configured = language_vault(Some("http://127.0.0.1:9/"));
        assert!(tool_error(call(
            configured.path(),
            "elsewhere",
            "lint_language",
            &json!({})
        ))
        .contains("127.0.0.1"));
    }
}

/// A web page titled "Example Page", wherever it is asked for.
#[cfg(feature = "web")]
fn titled_page(_path: &str, _body: &str) -> (&'static str, &'static str, String) {
    (
        "200 OK",
        "text/html; charset=utf-8",
        "<html><head><title>Example Page</title></head><body>Hi</body></html>".to_string(),
    )
}

#[cfg(feature = "web")]
#[test]
fn link_titles_previews_by_default_and_respects_network_and_write_access() {
    let base = serve(titled_page);
    let temporary = language_vault(None);
    let root = temporary.path();
    let text = format!("# Links\n\nSee {base}/page for more.\n");
    write(root, "Links.md", &text);
    vulcan_core::scan_vault(&VaultPaths::new(root), vulcan_core::ScanMode::Full).unwrap();

    let preview = call(root, "unrestricted", "link_titles", &json!({})).unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["summary"]["titled"], 1, "{preview}");
    assert_eq!(preview["changed_paths"], json!(["Links.md"]));
    assert_eq!(
        preview["files"][0]["changes"][0]["after"],
        format!("[Example Page]({base}/page)")
    );
    assert!(preview.get("commit").is_none(), "{preview}");
    assert_eq!(
        std::fs::read_to_string(root.join("Links.md")).unwrap(),
        text
    );

    // A profile whose network rules do not allow the host gets the refusal
    // as the URL's failure, and nothing changes.
    let refused = call(root, "elsewhere", "link_titles", &json!({"dry_run": false})).unwrap();
    assert_eq!(refused["summary"]["titled"], 0, "{refused}");
    assert_eq!(refused["fetches"][0]["status"], "failed");
    assert!(
        refused["fetches"][0]["error"]
            .as_str()
            .unwrap()
            .contains("127.0.0.1"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Links.md")).unwrap(),
        text
    );
    // Without network and write access the tool is not offered.
    assert!(
        tool_error(call(root, "readonly", "link_titles", &json!({})))
            .contains("requires network and write access")
    );

    let written = call(
        root,
        "unrestricted",
        "link_titles",
        &json!({"dry_run": false, "no_commit": true}),
    )
    .unwrap();
    assert_eq!(written["dry_run"], false);
    assert!(written.get("commit").is_some(), "{written}");
    assert!(std::fs::read_to_string(root.join("Links.md"))
        .unwrap()
        .contains("[Example Page]("));
}
