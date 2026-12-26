use super::*;
use std::collections::BTreeMap as Map;
use std::fs;
use vulcan_core::config::{HedgeDocProfileConfig, OutlinePublishProfileConfig};
use vulcan_core::{scan_vault, ScanMode};

fn route(text: &str) -> IntegrationRouteConfig {
    toml::from_str(text).unwrap()
}

fn config() -> VaultConfig {
    let mut config = VaultConfig::default();
    config.integrations.hedgedoc.profiles.insert(
        "pad".into(),
        HedgeDocProfileConfig {
            server_url: Some("https://md.example/".into()),
            ..Default::default()
        },
    );
    config.publish.outline.profiles.insert(
        "docs".into(),
        OutlinePublishProfileConfig {
            collection_id: Some("collection".into()),
            ..Default::default()
        },
    );
    for (name, text) in [
        (
            "space",
            "connector = \"silverbullet\"\nprofile = \"sb\"\ndirection = \"pull\"\n",
        ),
        (
            "pad",
            "connector = \"hedgedoc\"\nprofile = \"pad\"\ndirection = \"mirror\"\nauthority = \"review\"\n",
        ),
        (
            "rpg",
            "connector = \"rpgengine\"\nprofile = \"rpg\"\ndirection = \"mirror\"\n",
        ),
        (
            "team",
            "connector = \"caldav\"\nprofile = \"cal\"\ndirection = \"pull\"\n",
        ),
        (
            "wiki",
            "connector = \"outline\"\nprofile = \"docs\"\ndirection = \"push\"\n",
        ),
    ] {
        config.integrations.routes.insert(name.into(), route(text));
    }
    config
}

fn write_state(paths: &VaultPaths, relative: &str, value: &Value) {
    let path = crate::device_state::path(paths, std::path::Path::new(relative)).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

/// A vault with notes bound through frontmatter, a HedgeSync property, and
/// the route state of SilverBullet, HedgeDoc, rpg-engine and Outline
/// publication.
fn vault() -> (tempfile::TempDir, VaultPaths) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::create_dir_all(root.join("Space")).unwrap();
    let notes = [
        ("Space/Page.md", "Pulled page\n"),
        (
            "Space/Conflict.md",
            "---\nvulcan:\n  bindings:\n    - {route: space, remote_id: Other.md, relation: import}\n---\nBody\n",
        ),
        ("Pad.md", "---\nhedgedoc: plan\n---\nBody\n"),
        (
            "Shared.md",
            "---\nvulcan:\n  bindings:\n    - {route: rpg, remote_id: P1, relation: publication}\n---\nBody\n",
        ),
        ("Lore.md", "Pushed lore\n"),
        (
            "Meeting.md",
            "---\nvulcan:\n  bindings:\n    - {route: team, remote_id: standup, relation: reference}\n---\nBody\n",
        ),
        ("Published.md", "Published to Outline\n"),
        ("Plain.md", "Nothing bound\n"),
    ];
    for (path, text) in notes {
        fs::write(root.join(path), text).unwrap();
    }
    let paths = VaultPaths::new(root);
    scan_vault(&paths, ScanMode::Full).unwrap();

    let sb_mapping = |local: &str| {
        serde_json::json!({
            "local_path": local, "revision": "r1", "last_modified": 1, "size": 3, "local_hash": "h", "base": "b"
        })
    };
    let mut pending = sb_mapping("Space/Page.md");
    pending["pending"] = serde_json::json!({
        "revision": "r2", "last_modified": 2, "size": 4, "base": "b"
    });
    write_state(
        &paths,
        "integrations/silverbullet/space.json",
        &serde_json::json!({
            "version": 1,
            "space_url": "https://sb.example/",
            "files": {
                "Page.md": pending,
                "Conflict.md": sb_mapping("Space/Conflict.md"),
                "Old.md": sb_mapping("Space/Old.md"),
            }
        }),
    );
    write_state(
        &paths,
        "integrations/hedgedoc/pad.json",
        &serde_json::json!({
            "version": 1,
            "server_url": "https://md.example",
            "notes": {
                "https://md.example/plan": {
                    "local_path": "Pad.md", "public_id": "plan", "created": "2026-12-01", "base": "b"
                }
            }
        }),
    );
    write_state(
        &paths,
        "integrations/rpgengine/rpg.json",
        &serde_json::json!({
            "version": 1,
            "base_url": "https://rpg.example",
            "wiki": "w",
            "pushed": { "Lore.md": { "id": "p1", "remote_edited": true, "title": "Lore" } }
        }),
    );
    let mut lock = crate::publish::outline::lock_outline_state(&paths, "docs").unwrap();
    let mut state = crate::publish::outline::OutlinePublishState::empty("docs", "collection");
    state.documents.insert(
        "source".into(),
        crate::publish::outline::OutlineDocumentMapping {
            source_path: "Published.md".into(),
            source_document_id: "source".into(),
            remote_document_id: "0193F7A2-AAAA-7D8E-9F00-AABBCCDDEEFF".into(),
            last_published_content_hash: "hash".into(),
            last_published_title: "Published".into(),
            remote_parent_id: None,
            last_observed_remote: None,
            pending_create: false,
            pending_archive: false,
            attachments: Map::new(),
        },
    );
    lock.save(&mut state).unwrap();
    drop(lock);
    (dir, paths)
}

type EdgeSummary<'a> = (
    Option<&'a str>,
    &'a str,
    &'a str,
    BindingOrigin,
    Vec<&'a str>,
);

fn summary(edges: &[BindingEdge]) -> Vec<EdgeSummary<'_>> {
    edges
        .iter()
        .map(|edge| {
            (
                edge.path.as_deref(),
                edge.route.as_str(),
                edge.edge.as_str(),
                edge.origin,
                edge.issues.iter().map(|issue| issue.as_str()).collect(),
            )
        })
        .collect()
}

#[test]
fn projection_joins_frontmatter_properties_and_every_route_state() {
    let (_dir, paths) = vault();
    let projection = refresh_binding_projection(&paths, &config()).unwrap();
    assert_eq!(projection.route_errors, []);
    assert_eq!(
        summary(&projection.edges),
        [
            (
                Some("Lore.md"),
                "rpg",
                "published_to",
                BindingOrigin::RouteState,
                vec!["multiply-bound", "pending-conflict"]
            ),
            (
                Some("Meeting.md"),
                "team",
                "references",
                BindingOrigin::Frontmatter,
                vec![]
            ),
            // The HedgeSync property and the route state that tracks it
            // fold into one edge.
            (
                Some("Pad.md"),
                "pad",
                "mirrors",
                BindingOrigin::Property,
                vec![]
            ),
            (
                Some("Published.md"),
                "wiki",
                "published_to",
                BindingOrigin::RouteState,
                vec![]
            ),
            (
                Some("Shared.md"),
                "rpg",
                "published_to",
                BindingOrigin::Frontmatter,
                vec!["multiply-bound"]
            ),
            (
                Some("Space/Conflict.md"),
                "space",
                "imported_from",
                BindingOrigin::RouteState,
                vec!["conflicting-binding"]
            ),
            (
                Some("Space/Conflict.md"),
                "space",
                "imported_from",
                BindingOrigin::Frontmatter,
                vec!["conflicting-binding"]
            ),
            (
                Some("Space/Page.md"),
                "space",
                "imported_from",
                BindingOrigin::RouteState,
                vec!["pending-conflict"]
            ),
            (
                None,
                "space",
                "imported_from",
                BindingOrigin::RouteState,
                vec!["unbound-remote"]
            ),
        ]
    );
    let pad = &projection.edges[2];
    assert_eq!(pad.authored, Some(serde_json::json!("plan")));
    assert_eq!(pad.remote_id, "https://md.example/plan");
    assert_eq!(
        pad.resolved.as_ref().unwrap()["note_url"],
        "https://md.example/plan"
    );
    // Outline UUIDs compare without ASCII case.
    assert_eq!(
        projection.edges[3].remote_key,
        "0193f7a2-aaaa-7d8e-9f00-aabbccddeeff"
    );
    assert_eq!(projection.edges[7].remote_type.as_deref(), Some("page"));
    let unbound = projection.edges.last().unwrap();
    assert_eq!(
        unbound.resolved.as_ref().unwrap()["local_path"],
        "Space/Old.md"
    );

    // Stored for file.bindings.
    let index = vulcan_core::properties::load_note_index_with_filter(&paths, None).unwrap();
    let file = &index["Lore"].bindings;
    assert_eq!(file[0]["remote_id"], "p1");
    assert_eq!(file[0]["connector"], "rpgengine");
}

#[test]
fn reports_filter_by_query_and_permissions() {
    let (_dir, paths) = vault();
    let config = config();
    let all = binding_graph_report(&paths, &config, None, &BindingGraphQuery::default()).unwrap();
    assert_eq!(all.summary.edges, 9);
    assert_eq!(all.summary.unbound, 1);
    assert_eq!(all.summary.by_edge["imported_from"], 4);
    assert_eq!(all.summary.by_issue["multiply-bound"], 2);

    let published = binding_graph_report(
        &paths,
        &config,
        None,
        &BindingGraphQuery {
            edge: Some(BindingEdgeKind::PublishedTo),
            ..BindingGraphQuery::default()
        },
    )
    .unwrap();
    assert_eq!(published.summary.notes, 3);

    let problems = binding_graph_report(
        &paths,
        &config,
        None,
        &BindingGraphQuery {
            route: Some("space".into()),
            issues_only: true,
            ..BindingGraphQuery::default()
        },
    )
    .unwrap();
    assert_eq!(problems.summary.edges, 4);

    let filter = PermissionFilter::new(vulcan_core::permissions::PathPermission {
        allow: vec![vulcan_core::permissions::ResourceSpecifier::Folder(
            "Space/**".into(),
        )],
        deny: Vec::new(),
    });
    let scoped = binding_graph_report(
        &paths,
        &config,
        Some(&filter),
        &BindingGraphQuery::default(),
    )
    .unwrap();
    assert_eq!(
        scoped
            .edges
            .iter()
            .map(|edge| edge.path.as_deref())
            .collect::<Vec<_>>(),
        [
            Some("Space/Conflict.md"),
            Some("Space/Conflict.md"),
            Some("Space/Page.md")
        ]
    );
}

#[test]
fn doctor_reports_validation_and_route_state_findings_once() {
    let (_dir, paths) = vault();
    let mut config = config();
    // An authored binding to a route that does not exist.
    fs::write(
        paths.vault_root().join("Plain.md"),
        "---\nvulcan:\n  bindings:\n    - {route: nowhere, remote_id: x, relation: import}\n---\n",
    )
    .unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    // A route whose state cannot be read.
    config.integrations.routes.insert(
        "broken".into(),
        route("connector = \"silverbullet\"\nprofile = \"sb\"\ndirection = \"pull\"\n"),
    );
    write_state(
        &paths,
        "integrations/silverbullet/broken.json",
        &serde_json::json!({ "version": 99 }),
    );
    let issues = doctor::binding_doctor_issues(&paths, &config, None).unwrap();
    let codes: Vec<(Option<&str>, &str)> = issues
        .iter()
        .map(|issue| {
            (
                issue.document_path.as_deref(),
                issue.code.as_deref().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        codes,
        [
            (Some("Plain.md"), "unknown-route"),
            (Some("Lore.md"), "multiply-bound"),
            (Some("Lore.md"), "pending-conflict"),
            (Some("Space/Conflict.md"), "conflicting-binding"),
            (Some("Space/Page.md"), "pending-conflict"),
            (Some("Space/Old.md"), "unbound-remote"),
            (None, "route-state-unreadable"),
        ]
    );
    assert!(issues[1]
        .message
        .ends_with("held by more than one note: Lore.md, Shared.md"));
    assert!(issues[3].message.contains("`Other.md`"));
    assert!(issues[0].message.starts_with("vulcan.bindings[0]:"));

    // Under a filter, only readable notes' findings, and no route errors.
    let filter = PermissionFilter::new(vulcan_core::permissions::PathPermission {
        allow: vec![vulcan_core::permissions::ResourceSpecifier::Note(
            "Lore.md".into(),
        )],
        deny: Vec::new(),
    });
    let scoped = doctor::binding_doctor_issues(&paths, &config, Some(&filter)).unwrap();
    assert_eq!(scoped.len(), 2);
    assert!(scoped[0].message.ends_with("held by more than one note"));
}
