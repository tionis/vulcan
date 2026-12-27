//! Typed relationships (OBS.4): edges derived from `@type` alias annotations
//! and registry-named frontmatter properties, over the Wikilink Types
//! fixture vault and hand-written notes.

use std::fs;
use std::path::Path;
use tempfile::TempDir;
use vulcan_app::relationships::{
    relationship_graph_report, RelationshipGraphQuery, RelationshipGroupBy,
};
use vulcan_core::config::import_wikilink_types_plugin_config;
use vulcan_core::relationships::{load_relationship_edges, scan_relationships, RelationshipOrigin};
use vulcan_core::{load_vault_config, query_links, scan_vault, ScanMode, VaultPaths};

fn copy_dir(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A scanned copy of the Wikilink Types fixture with its settings imported.
fn fixture() -> (TempDir, VaultPaths) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("vault");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults/obsidian-plugins/wikilink-types"),
        &root,
    );
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    let paths = VaultPaths::new(&root);
    import_wikilink_types_plugin_config(&paths).unwrap();
    scan_vault(&paths, ScanMode::Full).unwrap();
    (dir, paths)
}

/// A scanned vault of `notes` with the given `[relationships]` registry.
fn vault(registry: &[&str], notes: &[(&str, &str)]) -> (TempDir, VaultPaths) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("vault");
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    let config = registry
        .iter()
        .map(|key| format!("[[relationships.types]]\nkey = \"{key}\"\n"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(root.join(".vulcan/config.toml"), config).unwrap();
    for (path, content) in notes {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let paths = VaultPaths::new(&root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (dir, paths)
}

fn edges(paths: &VaultPaths) -> Vec<(String, String, RelationshipOrigin, Option<String>)> {
    let connection = vulcan_core::open_cache_connection(paths).unwrap();
    load_relationship_edges(
        &connection,
        &load_vault_config(paths).config.relationships,
        None,
    )
    .unwrap()
    .into_iter()
    .map(|edge| {
        (
            edge.relationship,
            edge.raw_text,
            edge.origin,
            edge.target_path,
        )
    })
    .collect()
}

#[test]
fn fixture_annotations_and_frontmatter_lists_become_typed_edges() {
    let (_dir, paths) = fixture();
    let links_before = query_links(&paths, "Decisions/ADR 2.md").unwrap().links;

    let connection = vulcan_core::open_cache_connection(&paths).unwrap();
    let all = load_relationship_edges(
        &connection,
        &load_vault_config(&paths).config.relationships,
        None,
    )
    .unwrap();
    let alias = all
        .iter()
        .filter(|edge| edge.origin == RelationshipOrigin::Alias)
        .map(|edge| (edge.relationship.as_str(), edge.target.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        alias,
        [
            ("supersedes", "ADR 1"),
            ("depends_on", "Library"),
            ("references", "Library"),
            ("references", "Café"),
        ]
    );
    let frontmatter = all
        .iter()
        .filter(|edge| edge.origin == RelationshipOrigin::Frontmatter)
        .map(|edge| (edge.relationship.as_str(), edge.target_path.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        frontmatter,
        [
            ("supersedes", Some("Decisions/ADR 1.md")),
            ("depends_on", Some("Decisions/Library.md")),
            ("references", Some("Decisions/Library.md")),
            ("references", Some("Decisions/Café.md")),
        ]
    );
    // Offsets point at the links as written, in both forms.
    let source =
        fs::read_to_string(paths.vault_root().join("Decisions/ADR 2.md")).expect("note source");
    for edge in &all {
        assert_eq!(
            &source[edge.byte_offset..edge.byte_offset + edge.raw_text.len()],
            edge.raw_text,
            "{edge:?}"
        );
        assert!(!edge.label.is_empty());
    }
    // Natural @ text, unknown types, and code are not relationships.
    assert!(
        all.iter()
            .all(|edge| !edge.raw_text.contains("@noon")
                && !edge.raw_text.contains("ops@example.com"))
    );

    // The untyped link graph and alias text are unchanged.
    assert_eq!(
        query_links(&paths, "Decisions/ADR 2.md").unwrap().links,
        links_before
    );
    let display = links_before
        .iter()
        .find(|link| link.raw_text == "[[ADR 1|@supersedes the first decision]]")
        .and_then(|link| link.display_text.clone());
    assert_eq!(display.as_deref(), Some("@supersedes the first decision"));
}

#[test]
fn scalar_lists_markdown_links_embeds_and_repeats_are_read() {
    let (_dir, paths) = vault(
        &["supersedes", "depends_on", "references", "depicts"],
        &[
            ("A.md", "# A\n"),
            ("B.md", "# B\n"),
            ("img.png", "png"),
            (
                "Note.md",
                concat!(
                    "---\n",
                    "supersedes: \"[[A]]\"\n",
                    "depends_on:\n  - \"[B](B.md)\"\n  - \"[[Missing]]\"\n",
                    "unrelated: \"[[A]]\"\n",
                    "---\n",
                    "First [[A|@references]] and again [[A|see @references]].\n",
                    "![[img.png|@depicts]] and [text @supersedes](B.md).\n",
                    "%% [[B|@supersedes]] %%\n",
                    "```\n[[B|@supersedes]]\n```\n",
                ),
            ),
        ],
    );
    let edges = edges(&paths);
    assert_eq!(
        edges,
        [
            (
                "references".to_string(),
                "[[A|@references]]".to_string(),
                RelationshipOrigin::Alias,
                Some("A.md".to_string())
            ),
            (
                "references".to_string(),
                "[[A|see @references]]".to_string(),
                RelationshipOrigin::Alias,
                Some("A.md".to_string())
            ),
            (
                "depicts".to_string(),
                "![[img.png|@depicts]]".to_string(),
                RelationshipOrigin::Alias,
                Some("img.png".to_string())
            ),
            (
                "supersedes".to_string(),
                "[[A]]".to_string(),
                RelationshipOrigin::Frontmatter,
                Some("A.md".to_string())
            ),
            (
                "depends_on".to_string(),
                "[B](B.md)".to_string(),
                RelationshipOrigin::Frontmatter,
                Some("B.md".to_string())
            ),
            (
                "depends_on".to_string(),
                "[[Missing]]".to_string(),
                RelationshipOrigin::Frontmatter,
                None
            ),
        ]
    );
}

#[test]
fn property_values_without_links_are_reported_apart() {
    let (_dir, paths) = vault(
        &["supersedes", "depends_on", "references"],
        &[
            ("A.md", "# A\n"),
            (
                "Note.md",
                "---\nsupersedes: 3\ndepends_on:\n  - plain text\n  - \"[[A]]\"\nreferences:\n---\n# Note\n",
            ),
        ],
    );
    let connection = vulcan_core::open_cache_connection(&paths).unwrap();
    let scan = scan_relationships(
        &connection,
        &load_vault_config(&paths).config.relationships,
        None,
    )
    .unwrap();
    assert_eq!(scan.edges.len(), 1);
    let values = scan
        .non_link_values
        .iter()
        .map(|value| (value.key.as_str(), value.index))
        .collect::<Vec<_>>();
    assert_eq!(values, [("supersedes", None), ("depends_on", Some(0))]);
}

#[test]
fn changing_the_registry_changes_the_edges_without_a_rescan() {
    let (_dir, paths) = vault(
        &["supersedes"],
        &[
            ("A.md", "# A\n"),
            (
                "Note.md",
                "---\ncites: \"[[A]]\"\n---\n[[A|@supersedes @cites]]\n",
            ),
        ],
    );
    assert_eq!(edges(&paths).len(), 1);
    fs::write(
        paths.vault_root().join(".vulcan/config.toml"),
        "[[relationships.types]]\nkey = \"supersedes\"\n\n[[relationships.types]]\nkey = \"cites\"\n",
    )
    .unwrap();
    assert_eq!(edges(&paths).len(), 3);
    fs::write(paths.vault_root().join(".vulcan/config.toml"), "").unwrap();
    assert!(edges(&paths).is_empty());
}

#[test]
fn reports_filter_and_group_edges_and_note_records_list_them() {
    let (_dir, paths) = fixture();
    let config = load_vault_config(&paths).config;
    let report = |query: RelationshipGraphQuery| {
        relationship_graph_report(&paths, &config, None, &query).unwrap()
    };
    let all = report(RelationshipGraphQuery::default());
    assert_eq!(all.edges.len(), 8);
    assert_eq!(
        all.types
            .iter()
            .map(|entry| (entry.key.as_str(), entry.label.as_str(), entry.count))
            .collect::<Vec<_>>(),
        [
            ("supersedes", "Supersedes", 2),
            ("depends_on", "Depends on", 2),
            ("references", "References", 4)
        ]
    );
    let references = report(RelationshipGraphQuery {
        relationship: Some("references".to_string()),
        origin: Some(RelationshipOrigin::Alias),
        ..RelationshipGraphQuery::default()
    });
    assert_eq!(references.edges.len(), 2);
    let to_library = report(RelationshipGraphQuery {
        target: Some("Decisions/Library.md".to_string()),
        group_by: Some(RelationshipGroupBy::Type),
        ..RelationshipGraphQuery::default()
    });
    assert_eq!(
        to_library
            .groups
            .iter()
            .map(|group| (group.key.as_str(), group.count))
            .collect::<Vec<_>>(),
        [("depends_on", 2), ("references", 2)]
    );
    let by_target = report(RelationshipGraphQuery {
        group_by: Some(RelationshipGroupBy::Target),
        ..RelationshipGraphQuery::default()
    });
    assert_eq!(
        by_target
            .groups
            .iter()
            .map(|group| group.key.as_str())
            .collect::<Vec<_>>(),
        [
            "Decisions/ADR 1.md",
            "Decisions/Café.md",
            "Decisions/Library.md"
        ]
    );
    let unknown = relationship_graph_report(
        &paths,
        &config,
        None,
        &RelationshipGraphQuery {
            relationship: Some("noon".to_string()),
            ..RelationshipGraphQuery::default()
        },
    )
    .expect_err("unknown type");
    assert!(unknown.to_string().contains("supersedes"), "{unknown}");

    let notes = vulcan_core::properties::load_note_index(&paths).unwrap();
    let note = |path: &str| {
        notes
            .values()
            .find(|note| note.document_path == path)
            .expect("note record")
    };
    let adr = note("Decisions/ADR 2.md");
    assert_eq!(adr.relationships.len(), 8);
    assert_eq!(adr.relationships[0]["type"], "supersedes");
    assert_eq!(adr.relationships[0]["origin"], "alias");
    assert_eq!(adr.relationships[0]["target"], "Decisions/ADR 1.md");
    assert!(note("Decisions/ADR 1.md").relationships.is_empty());
}

fn doctor_codes(paths: &VaultPaths) -> Vec<(Option<String>, String)> {
    vulcan_core::doctor_vault(paths)
        .unwrap()
        .relationships
        .into_iter()
        .map(|issue| (issue.document_path, issue.code.unwrap_or_default()))
        .collect()
}

#[test]
fn doctor_reports_registry_annotation_property_target_and_drift_problems() {
    let (_dir, paths) = fixture();
    // The fixture's annotations and mirrored lists agree; `meet @noon`
    // and the e-mail address are text.
    assert!(
        doctor_codes(&paths).is_empty(),
        "{:?}",
        doctor_codes(&paths)
    );

    fs::write(
        paths.vault_root().join("Decisions/More.md"),
        concat!(
            "---\n",
            "supersedes:\n  - \"[[ADR 1]]\"\n  - \"[[Decisions/ADR 1]]\"\n  - 5\n",
            "references: \"[[Library]]\"\n",
            "---\n",
            "[[ADR 1|@supersedes]] [[Library|@Supersedes]] [[Nowhere|@depends_on]]\n",
            "[[Café|@ @references @cites]] [[Café|meet @noon]] [[Café|@]]\n",
        ),
    )
    .unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    let more = Some("Decisions/More.md".to_string());
    let codes = doctor_codes(&paths);
    let of = |code: &str| {
        codes
            .iter()
            .filter(|(path, found)| found == code && *path == more)
            .count()
    };
    assert_eq!(of("duplicate-typed-target"), 1, "{codes:?}");
    assert_eq!(of("relationship-property-mismatch"), 1, "{codes:?}");
    // `@Supersedes` (case), and the lone `@` beside a type and alone.
    assert_eq!(of("malformed-relationship-annotation"), 3, "{codes:?}");
    assert_eq!(of("unknown-relationship-type"), 1, "{codes:?}");
    assert_eq!(of("unresolved-relationship-target"), 1, "{codes:?}");
    // Nowhere and Café are annotated but not listed; Library is listed but
    // not annotated.
    assert_eq!(of("relationship-drift"), 3, "{codes:?}");

    // Drift is reported only when frontmatter mirrors annotations.
    let config = paths.vault_root().join(".vulcan/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace("frontmatter = \"mirror\"", "frontmatter = \"independent\""),
    )
    .unwrap();
    assert!(!doctor_codes(&paths)
        .iter()
        .any(|(_, code)| code == "relationship-drift"));
}

#[test]
fn doctor_reports_unusable_registry_entries_and_plugin_disagreement() {
    let (_dir, paths) = fixture();
    let config = paths.vault_root().join(".vulcan/config.toml");
    fs::write(
        &config,
        "[[relationships.types]]\nkey = \"supersedes\"\n\n[[relationships.types]]\nkey = \"tags\"\n\n[[relationships.types]]\nkey = \"Supersedes\"\n",
    )
    .unwrap();
    let codes = doctor_codes(&paths);
    assert_eq!(
        codes[..3],
        [
            (None, "unsafe-relationship-key".to_string()),
            (None, "duplicate-relationship-type".to_string()),
            (
                Some(".obsidian/plugins/wikilink-types/data.json".to_string()),
                "conflicting-relationship-definition".to_string()
            ),
        ]
    );
    fs::remove_file(
        paths
            .vault_root()
            .join(".obsidian/plugins/wikilink-types/data.json"),
    )
    .unwrap();
    assert!(!doctor_codes(&paths)
        .iter()
        .any(|(_, code)| code == "conflicting-relationship-definition"));
}

mod reconcile {
    use super::*;
    use vulcan_app::relationships::{
        reconcile_relationships, RelationshipFormat, RelationshipReconcileDirection,
        RelationshipReconcileReport, RelationshipReconcileRequest,
    };

    const NOTE: &str = concat!(
        "---\n",
        "title:   Kept   # spacing and comment kept\n",
        "references: \"[[Café]]\"\n",
        "supersedes:\n  - \"[[ADR 1]]\"\n",
        "tags: [b, a]\n",
        "---\n",
        "See [[Library|@depends_on @references lib]], [[ADR 1]], and [[Library]].\n",
    );

    fn note_vault() -> (TempDir, VaultPaths) {
        vault(
            &["supersedes", "depends_on", "references"],
            &[
                ("ADR 1.md", "# ADR 1\n"),
                ("Library.md", "# Library\n"),
                ("Café.md", "# Café\n"),
                ("N.md", NOTE),
            ],
        )
    }

    fn run(
        paths: &VaultPaths,
        direction: Option<RelationshipReconcileDirection>,
        format: RelationshipFormat,
        dry_run: bool,
    ) -> RelationshipReconcileReport {
        reconcile_relationships(
            paths,
            &load_vault_config(paths).config,
            &RelationshipReconcileRequest {
                direction,
                format,
                dry_run,
                ..RelationshipReconcileRequest::default()
            },
            None,
        )
        .unwrap()
    }

    fn read(paths: &VaultPaths) -> String {
        fs::read_to_string(paths.vault_root().join("N.md")).unwrap()
    }

    fn codes(report: &RelationshipReconcileReport) -> Vec<&str> {
        report
            .notes
            .iter()
            .flat_map(|note| note.conflicts.iter().map(|conflict| conflict.code))
            .collect()
    }

    #[test]
    fn without_a_direction_it_reports_conflicts_and_writes_nothing() {
        let (_dir, paths) = note_vault();
        let report = run(&paths, None, RelationshipFormat::Native, false);
        assert!(report.dry_run);
        assert!(report.updated.is_empty());
        assert_eq!(
            codes(&report),
            [
                "missing-in-frontmatter",
                "missing-in-frontmatter",
                "missing-in-alias",
                "missing-in-alias"
            ]
        );
        assert_eq!(read(&paths), NOTE);
    }

    /// More notes than an ordinary write batch holds (32) reconcile as one
    /// journaled change.
    #[test]
    fn reconciling_many_notes_writes_them_in_one_change() {
        let mut notes = vec![("Library.md".to_string(), "# Library\n".to_string())];
        notes.extend((0..40).map(|index| {
            (
                format!("N{index:02}.md"),
                "Uses [[Library|@depends_on]].\n".to_string(),
            )
        }));
        let notes = notes
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect::<Vec<_>>();
        let (_dir, paths) = vault(&["depends_on"], &notes);
        let report = run(
            &paths,
            Some(RelationshipReconcileDirection::AliasToFrontmatter),
            RelationshipFormat::Native,
            false,
        );
        assert_eq!(report.updated.len(), 40);
        assert!(fs::read_to_string(paths.vault_root().join("N39.md"))
            .unwrap()
            .starts_with("---\ndepends_on: \"[[Library]]\"\n---\n"),);
    }

    #[test]
    fn alias_to_frontmatter_adds_entries_only_and_dry_runs_change_nothing() {
        let (_dir, paths) = note_vault();
        let planned = run(
            &paths,
            Some(RelationshipReconcileDirection::AliasToFrontmatter),
            RelationshipFormat::Native,
            true,
        );
        assert_eq!(planned.updated, ["N.md"]);
        assert_eq!(read(&paths), NOTE);

        let applied = run(
            &paths,
            Some(RelationshipReconcileDirection::AliasToFrontmatter),
            RelationshipFormat::Native,
            false,
        );
        assert_eq!(applied.summary.additions, 2);
        let text = read(&paths);
        // A new property with one link is a value; an existing scalar grows
        // into a list; everything else is byte-for-byte.
        assert!(
            text.starts_with("---\ntitle:   Kept   # spacing and comment kept\n"),
            "{text}"
        );
        assert!(text.contains("supersedes:\n  - \"[[ADR 1]]\"\n"), "{text}");
        assert!(text.contains("tags: [b, a]\n"), "{text}");
        assert!(text.contains("depends_on: \"[[Library]]\"\n"), "{text}");
        assert!(
            text.contains("references:\n  - \"[[Café]]\"\n  - \"[[Library]]\"\n"),
            "{text}"
        );
        assert!(text.ends_with(
            "---\nSee [[Library|@depends_on @references lib]], [[ADR 1]], and [[Library]].\n"
        ));
        // The frontmatter-only entries are kept and still reported.
        assert_eq!(codes(&applied), ["missing-in-alias", "missing-in-alias"]);

        let again = run(
            &paths,
            Some(RelationshipReconcileDirection::AliasToFrontmatter),
            RelationshipFormat::Native,
            false,
        );
        assert!(again.updated.is_empty());
        assert_eq!(read(&paths), text);
    }

    #[test]
    fn wikilink_types_format_always_writes_lists() {
        let (_dir, paths) = note_vault();
        run(
            &paths,
            Some(RelationshipReconcileDirection::AliasToFrontmatter),
            RelationshipFormat::WikilinkTypes,
            false,
        );
        assert!(read(&paths).contains("depends_on:\n  - \"[[Library]]\"\n"));
    }

    #[test]
    fn frontmatter_to_alias_annotates_existing_links_and_never_adds_links() {
        let (_dir, paths) = note_vault();
        let report = run(
            &paths,
            Some(RelationshipReconcileDirection::FrontmatterToAlias),
            RelationshipFormat::Native,
            false,
        );
        let text = read(&paths);
        assert!(
            text.ends_with("See [[Library|@depends_on @references lib]], [[ADR 1|ADR 1 @supersedes]], and [[Library]].\n"),
            "{text}"
        );
        assert!(text.starts_with(&NOTE[..NOTE.find("\n---\n").unwrap()]));
        assert_eq!(
            codes(&report),
            [
                "missing-in-frontmatter",
                "missing-in-frontmatter",
                "no-link-to-annotate"
            ]
        );
        let again = run(
            &paths,
            Some(RelationshipReconcileDirection::FrontmatterToAlias),
            RelationshipFormat::Native,
            false,
        );
        assert!(again.updated.is_empty());
        let edges = edges(&paths);
        assert!(edges.iter().any(|(key, raw, origin, _)| key == "supersedes"
            && raw == "[[ADR 1|ADR 1 @supersedes]]"
            && *origin == RelationshipOrigin::Alias));
    }

    #[test]
    fn properties_holding_non_links_are_left_alone() {
        let (_dir, paths) = vault(
            &["depends_on"],
            &[
                ("Library.md", "# Library\n"),
                (
                    "N.md",
                    "---\ndepends_on: someday\n---\n[[Library|@depends_on]]\n",
                ),
            ],
        );
        let report = run(
            &paths,
            Some(RelationshipReconcileDirection::AliasToFrontmatter),
            RelationshipFormat::Native,
            false,
        );
        assert_eq!(codes(&report), ["property-not-links"]);
        assert!(report.updated.is_empty());
    }
}
