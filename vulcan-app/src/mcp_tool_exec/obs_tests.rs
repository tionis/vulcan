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
