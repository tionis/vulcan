use super::*;
use crate::permissions::{PathPermission, ResourceSpecifier};
use crate::{scan_vault, CacheDatabase, ScanMode};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn section_context_fixture() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "
        CREATE TABLE documents (id INTEGER PRIMARY KEY, path TEXT);
        CREATE TABLE chunks (id INTEGER PRIMARY KEY, heading_path TEXT, sequence_index INTEGER);
        CREATE TABLE search_chunk_content (chunk_id INTEGER, document_id INTEGER, content TEXT);
        INSERT INTO documents VALUES (1, 'Large.md'), (2, 'Other.md');
    ",
        )
        .unwrap();
    for index in 0..1024 {
        connection
            .execute(
                "INSERT INTO chunks VALUES (?1, ?2, ?1)",
                rusqlite::params![index, format!("[\"Heading {}\"]", index % 512)],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO search_chunk_content VALUES (?1, 1, ?2)",
                rusqlite::params![
                    index,
                    format!(
                        "{} {}",
                        if index < 512 { "alpha" } else { "beta" },
                        index % 512
                    )
                ],
            )
            .unwrap();
    }
    connection.execute("INSERT INTO search_chunk_content SELECT chunk_id, 2, content FROM search_chunk_content WHERE document_id = 1", []).unwrap();
    connection
}

#[test]
fn section_context_reuse_bounds_bytes_and_preserves_repeated_heading_order() {
    let connection = section_context_fixture();
    let mut cache = SectionContextCache::new(SECTION_CONTEXT_CACHE_BYTES);
    let start = std::time::Instant::now();
    for _ in 0..8 {
        let sections = cache.get(&connection, "Large.md").unwrap();
        assert_eq!(sections.len(), 512);
        for (index, section) in sections.iter().enumerate() {
            assert_eq!(section, &format!("alpha {index}\n\nbeta {index}"));
        }
    }
    assert_eq!(cache.loads, 1);
    assert!(cache.peak_bytes <= cache.budget);
    let charge = cache.bytes;
    let mut bounded = SectionContextCache::new(charge);
    for path in ["Large.md", "Other.md", "Large.md"] {
        assert_eq!(bounded.get(&connection, path).unwrap().len(), 512);
        assert!(bounded.bytes <= charge);
        assert_eq!(bounded.entries.len(), 1);
    }
    assert_eq!(bounded.loads, 3); // Evicted contexts reload correctly.
    let mut oversized = SectionContextCache::new(charge - 1);
    assert_eq!(oversized.get(&connection, "Large.md").unwrap().len(), 512);
    assert_eq!(oversized.bytes, 0);
    assert!(oversized.entries.is_empty());
    eprintln!("section fixture: 1024 chunks, 512 headings, 8 batches; loads 8 -> {}; retained charge {charge} bytes; elapsed {:?}", cache.loads, start.elapsed());
}

#[test]
fn section_context_reuse_survives_rejected_batches_and_zero_limit() {
    let connection = section_context_fixture();
    let prepared = prepare_search_query(&SearchQuery {
        text: "section:(alpha beta) /accept/".into(),
        ..Default::default()
    })
    .unwrap();
    let run = |budget, limit| {
        let mut cache = SectionContextCache::new(budget);
        let rows = (0..1024).map(|index| {
            Ok(SearchCandidate {
                hit: SearchHit {
                    document_path: "Large.md".into(),
                    document_type: SearchDocumentType::Note,
                    chunk_id: index.to_string(),
                    heading_path: vec![],
                    snippet: String::new(),
                    matched_line: None,
                    section_id: None,
                    line_spans: vec![],
                    rank: f64::from(index),
                    explain: None,
                },
                content: if index < 900 { "reject" } else { "accept" }.into(),
                document_title: String::new(),
                aliases: String::new(),
                headings: String::new(),
            })
        });
        let hits = collect_filtered_batches(rows, limit, |candidates| {
            filter_search_candidates(&connection, candidates, &prepared, true, true, &mut cache)
        })
        .unwrap();
        (hits, cache)
    };
    let (baseline, uncached) = run(0, usize::MAX);
    let (all, cached) = run(SECTION_CONTEXT_CACHE_BYTES, usize::MAX);
    assert_eq!(all, baseline);
    assert_eq!(all.len(), 124);
    assert_eq!(uncached.loads, 8);
    assert_eq!(cached.loads, 1);
    let (limited, cache) = run(SECTION_CONTEXT_CACHE_BYTES, 3);
    assert_eq!(limited, all[..3]);
    assert_eq!(cache.loads, 1);
    let (zero, cache) = run(SECTION_CONTEXT_CACHE_BYTES, 0);
    assert!(zero.is_empty());
    assert_eq!(cache.loads, 0);
}

#[test]
fn candidate_stream_is_bounded_and_continues_after_rejected_batches() {
    let read = std::cell::Cell::new(0);
    let rows = (0..10_000).map(|index| {
        read.set(read.get() + 1);
        Ok(SearchCandidate {
            hit: SearchHit {
                document_path: format!("{index}.md"),
                document_type: SearchDocumentType::Note,
                chunk_id: index.to_string(),
                heading_path: vec![],
                snippet: String::new(),
                matched_line: None,
                section_id: None,
                line_spans: vec![],
                rank: 0.0,
                explain: None,
            },
            content: index.to_string(),
            document_title: String::new(),
            aliases: String::new(),
            headings: String::new(),
        })
    });
    let hits = collect_filtered_batches(rows, 3, |batch| {
        assert!(batch.len() <= SEARCH_CANDIDATE_BATCH_SIZE);
        batch.retain(|candidate| {
            candidate.content.parse::<usize>().unwrap() >= 2 * SEARCH_CANDIDATE_BATCH_SIZE
        });
        Ok(())
    })
    .unwrap();
    assert_eq!(hits.len(), 3);
    assert_eq!(
        hits[0].document_path,
        format!("{}.md", 2 * SEARCH_CANDIDATE_BATCH_SIZE)
    );
    assert_eq!(read.get(), 3 * SEARCH_CANDIDATE_BATCH_SIZE);
    assert!(collect_filtered_batches(
        std::iter::once(Err(rusqlite::Error::InvalidQuery)),
        0,
        |_| unreachable!()
    )
    .unwrap()
    .is_empty());
}

#[test]
fn batched_regex_and_section_limits_preserve_sorted_results() {
    let temporary = TempDir::new().unwrap();
    let paths = VaultPaths::new(temporary.path());
    fs::create_dir_all(paths.vulcan_dir()).unwrap();
    for index in 0..300 {
        let text = if index < 260 {
            "# Heading\nalpha only\n"
        } else {
            "# Heading\nalpha beta\n"
        };
        fs::write(temporary.path().join(format!("{index:03}.md")), text).unwrap();
    }
    scan_vault(&paths, ScanMode::Full).unwrap();
    for text in ["/beta/", "section:(alpha beta)", "alpha OR /beta/"] {
        for sort in [
            SearchSort::PathAsc,
            SearchSort::PathDesc,
            SearchSort::Relevance,
        ] {
            let mut query = SearchQuery {
                text: text.into(),
                sort: Some(sort),
                limit: None,
                explain: true,
                ..Default::default()
            };
            let all = search_vault(&paths, &query).unwrap();
            assert!(all.hits.len() >= 3);
            query.limit = Some(3);
            let limited = search_vault(&paths, &query).unwrap();
            assert_eq!(limited.hits, all.hits[..3], "{text} {sort:?}");
        }
    }
}

#[test]
fn score_first_ranking_returns_exactly_what_the_full_query_ranks() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    // Identical notes tie on score, so their order is the path order
    // (bytes: upper case before lower, folders interleaved); notes that
    // repeat a term score apart; headed notes have several chunks.
    let mut notes = Vec::new();
    for index in 0..24 {
        let folder = ["", "b/", "B/", "a/z/"][index % 4];
        notes.push((
            format!("{folder}tie-{:02}.md", 23 - index),
            "alpha shared words\n".to_string(),
        ));
    }
    for repeat in 1..=8 {
        notes.push((
            format!("Score {repeat}.md"),
            format!("{}shared\n", "alpha ".repeat(repeat)),
        ));
    }
    for index in 0..6 {
        notes.push((
            format!("headed/h{index}.md"),
            "# One\nalpha shared\n\n# Two\nalpha shared\n\n# Three\nbeta only\n".to_string(),
        ));
    }
    for (path, text) in &notes {
        let path = vault_root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let paths = VaultPaths::new(&vault_root);
    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

    let search = |text: &str, limit: Option<usize>, explain: bool| {
        search_vault(
            &paths,
            &SearchQuery {
                text: text.to_string(),
                limit,
                explain,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed")
    };
    let set = |disabled: bool, tie_join_max: Option<usize>| {
        TOP_RANKED_TEST.with(|test| {
            test.disabled.set(disabled);
            test.tie_join_max.set(tie_join_max);
        });
    };
    let mut compared = 0;
    for text in [
        "alpha",
        "shared",
        "alpha shared",
        "alpha OR beta",
        "words",
        "absent",
    ] {
        for limit in [
            Some(0),
            Some(1),
            Some(3),
            Some(7),
            Some(20),
            Some(45),
            Some(500),
        ] {
            for explain in [false, true] {
                set(true, None);
                let expected = search(text, limit, explain);
                // Joining the tie group whole, then walking notes in path order.
                for tie_join_max in [None, Some(0)] {
                    set(false, tie_join_max);
                    let actual = search(text, limit, explain);
                    assert_eq!(
                        actual, expected,
                        "{text:?} limit {limit:?} explain {explain} tie join {tie_join_max:?}"
                    );
                    compared += 1;
                }
            }
        }
    }
    set(false, None);
    assert_eq!(compared, 6 * 7 * 2 * 2);
    assert!(
        TOP_RANKED_TEST.with(|test| test.used.get()) > 100,
        "the score-first ranking ran"
    );
}

#[test]
fn search_returns_ranked_chunk_hits_with_snippets() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    copy_fixture_vault("basic", &vault_root);
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "dashboard".to_string(),
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    assert_eq!(report.hits.len(), 1);
    assert_eq!(report.hits[0].document_path, "Home.md");
    assert!(report.hits[0].snippet.contains("[dashboard]"));
}

#[test]
fn search_hits_include_note_sections_and_line_spans() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    copy_fixture_vault("basic", &vault_root);
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "references".to_string(),
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    assert_eq!(report.hits.len(), 1);
    let hit = &report.hits[0];
    assert_eq!(hit.document_path, "Projects/Alpha.md");
    assert_eq!(hit.section_id.as_deref(), Some("alpha/status@12"));
    assert_eq!(hit.line_spans.len(), 1);
    assert!(hit.line_spans[0].start_line <= 14);
    assert!(hit.line_spans[0].end_line >= 14);
}

#[test]
fn search_matches_aliases_and_filters_by_tag_and_path_prefix() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    copy_fixture_vault("basic", &vault_root);
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

    let alias_report = search_vault(
        &paths,
        &SearchQuery {
            text: "Robert".to_string(),
            ..SearchQuery::default()
        },
    )
    .expect("alias search should succeed");
    assert_eq!(
        alias_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["People/Bob.md".to_string()]
    );

    let tag_report = search_vault(
        &paths,
        &SearchQuery {
            text: "Owned".to_string(),
            tag: Some("project".to_string()),
            ..SearchQuery::default()
        },
    )
    .expect("tag-filtered search should succeed");
    assert_eq!(
        tag_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Projects/Alpha.md".to_string()]
    );

    let path_report = search_vault(
        &paths,
        &SearchQuery {
            text: "Bob".to_string(),
            path_prefix: Some("People/".to_string()),
            ..SearchQuery::default()
        },
    )
    .expect("path-filtered search should succeed");
    assert_eq!(
        path_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["People/Bob.md".to_string()]
    );
}

#[test]
fn search_matches_extracted_attachment_text() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    copy_fixture_vault("attachments", &vault_root);
    write_attachment_sidecar(
        &vault_root,
        "assets/guide.pdf.txt",
        "dashboard manual reference",
    );
    write_attachment_sidecar(&vault_root, "assets/logo.png.txt", "dashboard logo");
    write_attachment_extraction_config(&vault_root);
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "manual".to_string(),
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    assert!(report
        .hits
        .iter()
        .any(|hit| hit.document_path == "assets/guide.pdf"));
}

#[test]
fn search_filters_by_property_presence_and_where_clauses() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    copy_fixture_vault("mixed-properties", &vault_root);
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "release".to_string(),
            has_property: Some("empty_text".to_string()),
            filters: vec!["reviewed = true".to_string()],
            ..SearchQuery::default()
        },
    )
    .expect("property-filtered search should succeed");
    assert_eq!(
        report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Done.md".to_string()]
    );
}

#[test]
fn search_excludes_dataview_query_metadata_but_keeps_inline_field_values() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(
        vault_root.join("Search.md"),
        concat!(
            "topic:: crimsonnectar\n\n",
            "`= choice(true, \"expressiontoken\", null)`\n\n",
            "```dataview\n",
            "TABLE dqlsentinel\n",
            "FROM #project\n",
            "```\n\n",
            "```dataviewjs\n",
            "dv.table([\"jssentinel\"], [[this.topic]])\n",
            "```\n",
        ),
    )
    .expect("note should be written");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

    let inline_value_report = search_vault(
        &paths,
        &SearchQuery {
            text: "crimsonnectar".to_string(),
            ..SearchQuery::default()
        },
    )
    .expect("inline field value search should succeed");
    assert_eq!(
        inline_value_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Search.md".to_string()]
    );

    for hidden_term in ["expressiontoken", "dqlsentinel", "jssentinel"] {
        let report = search_vault(
            &paths,
            &SearchQuery {
                text: hidden_term.to_string(),
                ..SearchQuery::default()
            },
        )
        .expect("metadata-only term search should succeed");
        assert!(
            report.hits.is_empty(),
            "{hidden_term} should stay out of FTS-indexed note content"
        );
    }
}

#[test]
fn static_search_index_export_includes_chunk_content_and_headings() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    copy_fixture_vault("basic", &vault_root);
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = export_static_search_index(&paths).expect("export should succeed");

    assert_eq!(report.version, 1);
    assert_eq!(report.documents, 3);
    assert_eq!(report.chunks, report.entries.len());
    assert!(report.entries.iter().any(|entry| {
        entry.document_path == "Home.md"
            && entry.heading_path == vec!["Home".to_string()]
            && entry.content.contains("dashboard")
    }));
}

#[test]
fn static_search_index_export_omits_denied_documents_and_content() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    std::fs::create_dir_all(vault_root.join("Public")).expect("public directory");
    std::fs::create_dir_all(vault_root.join("Private")).expect("private directory");
    fs::write(
        vault_root.join("Public/Home.md"),
        "# Public\n\nVisible publication content.\n",
    )
    .expect("public note");
    fs::write(
        vault_root.join("Private/Secret.md"),
        "# Private\n\nClassified search sentinel.\n",
    )
    .expect("private note");
    let paths = VaultPaths::new(&vault_root);
    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let filter = PermissionFilter::new(PathPermission {
        allow: vec![ResourceSpecifier::Folder("Public/**".to_string())],
        deny: Vec::new(),
    });

    let report = export_static_search_index_with_filter(&paths, Some(&filter))
        .expect("filtered export should succeed");

    assert_eq!(report.documents, 1);
    assert!(report
        .entries
        .iter()
        .all(|entry| entry.document_path == "Public/Home.md"));
    assert!(!serde_json::to_string(&report)
        .expect("report should serialize")
        .contains("Classified search sentinel"));
}

#[test]
fn search_parses_inline_filters_and_explain_plan() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    copy_fixture_vault("basic", &vault_root);
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "tag:project \"Owned by\" -Robert".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    assert_eq!(report.tag.as_deref(), Some("project"));
    assert_eq!(report.hits[0].document_path, "Projects/Alpha.md");
    let plan = report.plan.expect("plan should be populated");
    // `-Robert` leaves out notes mentioning Robert anywhere, before ranking.
    assert_eq!(plan.effective_query, "\"Owned by\"");
    assert!(plan
        .parsed_query_explanation
        .iter()
        .any(|line| line == "EXCLUDE NOTES MATCHING (term \"Robert\")"));
    assert!(plan
        .parsed_query_explanation
        .iter()
        .any(|line| line == "FILTER tag:project"));
    assert!(!report.hits[0]
        .explain
        .as_ref()
        .expect("hit explain should be populated")
        .strategy
        .is_empty());
}

#[test]
fn search_parenthesized_grouping_preserves_or_scope() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(vault_root.join("Alpha.md"), "alpha project").expect("note should write");
    fs::write(vault_root.join("Beta.md"), "beta project").expect("note should write");
    fs::write(vault_root.join("Gamma.md"), "alpha only").expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "(alpha OR beta) project".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    let mut hit_paths = report
        .hits
        .iter()
        .map(|hit| hit.document_path.clone())
        .collect::<Vec<_>>();
    hit_paths.sort();
    assert_eq!(
        hit_paths,
        vec!["Alpha.md".to_string(), "Beta.md".to_string()]
    );
    assert_eq!(
        report.plan.expect("plan should exist").effective_query,
        "(\"alpha\" OR \"beta\") AND \"project\""
    );
}

#[test]
fn search_grouped_negation_requires_all_terms_in_negated_group() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(vault_root.join("Both.md"), "alpha work meetup").expect("note should write");
    fs::write(vault_root.join("Work.md"), "alpha work").expect("note should write");
    fs::write(vault_root.join("Meetup.md"), "alpha meetup").expect("note should write");
    fs::write(vault_root.join("Other.md"), "alpha unrelated").expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "alpha -(work meetup)".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    let mut hit_paths = report
        .hits
        .iter()
        .map(|hit| hit.document_path.clone())
        .collect::<Vec<_>>();
    hit_paths.sort();
    assert_eq!(
        hit_paths,
        vec![
            "Meetup.md".to_string(),
            "Other.md".to_string(),
            "Work.md".to_string(),
        ]
    );
    assert_eq!(
        report.plan.expect("plan should exist").effective_query,
        "\"alpha\""
    );
}

#[test]
fn search_file_operator_matches_filename_without_fts_terms() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(vault_root.join("Alpha.md"), "project").expect("note should write");
    fs::write(vault_root.join("Beta.md"), "project").expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "file:Beta".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    assert_eq!(
        report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Beta.md".to_string()]
    );
    assert!(report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "FILTER file:Beta"));
}

#[test]
fn search_content_operator_ignores_title_only_matches() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(
        vault_root.join("AliasOnly.md"),
        "---\naliases:\n  - ReleaseAlias\n---\n\n# Notes\nNothing else here.",
    )
    .expect("note should write");
    fs::write(
        vault_root.join("BodyOnly.md"),
        "# Notes\nReleaseAlias checklist",
    )
    .expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "content:ReleaseAlias".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    assert_eq!(
        report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["BodyOnly.md".to_string()]
    );
    assert!(report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "FILTER content:ReleaseAlias"));
}

#[test]
fn search_match_case_operator_filters_case_sensitive_hits() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(vault_root.join("Upper.md"), "Bob builds dashboards.").expect("note should write");
    fs::write(vault_root.join("Lower.md"), "bob builds dashboards.").expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "match-case:Bob".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    assert_eq!(
        report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Upper.md".to_string()]
    );
    assert_eq!(report.hits[0].matched_line, Some(1));
    assert!(report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "FILTER match-case:Bob"));
}

#[test]
fn search_global_match_case_and_ignore_case_override_work() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(vault_root.join("Upper.md"), "Bob builds dashboards.").expect("note should write");
    fs::write(vault_root.join("Lower.md"), "bob builds dashboards.").expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

    let strict_report = search_vault(
        &paths,
        &SearchQuery {
            text: "Bob".to_string(),
            match_case: Some(true),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("global match-case search should succeed");
    assert_eq!(
        strict_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Upper.md".to_string()]
    );
    assert!(strict_report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "FILTER match-case:*"));

    let override_report = search_vault(
        &paths,
        &SearchQuery {
            text: "ignore-case:Bob".to_string(),
            match_case: Some(true),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("ignore-case override search should succeed");
    assert_eq!(
        override_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Lower.md".to_string(), "Upper.md".to_string()]
    );
    assert!(override_report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "FILTER ignore-case:Bob"));
}

#[test]
fn search_line_operator_requires_terms_on_same_line() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(vault_root.join("SameLine.md"), "mix flour\noven ready").expect("note should write");
    fs::write(vault_root.join("SplitLine.md"), "mix\nflour").expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "line:(mix flour)".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    assert_eq!(
        report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["SameLine.md".to_string()]
    );
    assert_eq!(report.hits[0].matched_line, Some(1));
    assert!(report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "LINE"));
}

#[test]
fn search_explain_adds_no_result_suggestions() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(vault_root.join("Release.md"), "release notes only").expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "contents:release task-todo:ship".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    assert!(report.hits.is_empty());
    let explanation = &report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation;
    assert!(explanation
        .iter()
        .any(|line| line == "SUGGESTION did you mean `content:` instead of `contents:`?"));
    assert!(explanation
        .iter()
        .any(|line| line == "SUGGESTION no tasks found in matched files for `task-todo:`"));
}

#[test]
fn search_rejects_global_match_case_with_raw_query() {
    let error = prepare_search_query(&SearchQuery {
        text: "Bob".to_string(),
        raw_query: true,
        match_case: Some(true),
        ..SearchQuery::default()
    })
    .expect_err("raw query with global match-case should fail");

    assert_eq!(
        error.to_string(),
        "global match-case is not supported with --raw-query"
    );
}

#[test]
fn search_block_operator_requires_terms_in_same_block() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(
        vault_root.join("SameBlock.md"),
        "mix flour\nstir well\n\nserve",
    )
    .expect("note should write");
    fs::write(vault_root.join("SplitBlock.md"), "mix\n\nflour").expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "block:(mix flour)".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    assert_eq!(
        report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["SameBlock.md".to_string()]
    );
    assert!(report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "BLOCK"));
}

#[test]
fn search_section_operator_matches_across_chunks_in_same_heading() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(
        vault_root.join("SameSection.md"),
        "# Plan\n\ndog checklist\n\ncat summary",
    )
    .expect("note should write");
    fs::write(
        vault_root.join("SplitSection.md"),
        "# Dogs\n\ndog checklist\n\n# Cats\n\ncat summary",
    )
    .expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "section:(dog cat)".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("search should succeed");

    let mut hit_paths = report
        .hits
        .iter()
        .map(|hit| hit.document_path.clone())
        .collect::<Vec<_>>();
    hit_paths.sort();
    hit_paths.dedup();
    assert_eq!(hit_paths, vec!["SameSection.md".to_string()]);
    assert!(report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "SECTION"));
}

#[test]
fn search_task_operators_filter_by_task_state() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(
        vault_root.join("Tasks.md"),
        "- [ ] write docs\n- [x] ship release\nplain write docs note",
    )
    .expect("note should write");
    fs::write(vault_root.join("Body.md"), "write docs outside of tasks")
        .expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

    let any_report = search_vault(
        &paths,
        &SearchQuery {
            text: "task:write".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("task search should succeed");
    assert_eq!(
        any_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Tasks.md".to_string()]
    );
    assert!(any_report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "FILTER task:write"));

    let todo_report = search_vault(
        &paths,
        &SearchQuery {
            text: "task-todo:write".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("task-todo search should succeed");
    assert_eq!(
        todo_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Tasks.md".to_string()]
    );
    assert!(todo_report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "FILTER task-todo:write"));

    let done_report = search_vault(
        &paths,
        &SearchQuery {
            text: "task-done:ship".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("task-done search should succeed");
    assert_eq!(
        done_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Tasks.md".to_string()]
    );
    assert!(done_report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "FILTER task-done:ship"));
}

#[test]
fn search_bracket_property_filters_match_existing_filter_paths() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    copy_fixture_vault("mixed-properties", &vault_root);
    copy_fixture_vault("basic", &vault_root.join("basic"));

    let mixed_paths = VaultPaths::new(&vault_root);
    scan_vault(&mixed_paths, ScanMode::Full).expect("scan should succeed");

    let search_paths = |text: &str, filters: &[&str]| {
        search_vault(
            &mixed_paths,
            &SearchQuery {
                text: text.to_string(),
                filters: filters.iter().map(|filter| (*filter).to_string()).collect(),
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed")
        .hits
        .into_iter()
        .map(|hit| hit.document_path)
        .collect::<Vec<_>>()
    };
    let explained_search = |text: &str| {
        search_vault(
            &mixed_paths,
            &SearchQuery {
                text: text.to_string(),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("explained search should succeed")
    };

    assert_eq!(
        search_paths("release [status:done]", &[]),
        search_paths("release", &["status = done"])
    );
    assert_eq!(
        search_paths("release [notes:null]", &[]),
        search_paths("release", &["notes = null"])
    );

    let bracket_exists = explained_search("[aliases]");
    let mut bracket_exists_paths = bracket_exists
        .hits
        .iter()
        .map(|hit| hit.document_path.clone())
        .collect::<Vec<_>>();
    bracket_exists_paths.sort();
    assert_eq!(
        bracket_exists_paths,
        vec![
            "basic/Home.md".to_string(),
            "basic/People/Bob.md".to_string(),
        ]
    );
    assert!(bracket_exists
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "WHERE [aliases]"));

    let mut bracket_or_paths = search_paths("[status:done OR backlog]", &[]);
    bracket_or_paths.sort();
    assert_eq!(
        bracket_or_paths,
        vec!["Backlog.md".to_string(), "Done.md".to_string()]
    );
}

#[test]
fn search_filters_mean_their_expressions_and_precede_limits() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    for (path, contents) in [
        // The densest match ranks first but is filtered out.
        (
            "Done.md",
            "---\nstatus: done\n---\nrelease release release release\n",
        ),
        (
            "Open.md",
            "---\nstatus: open\ndue date: soon\n---\nrelease notes\n",
        ),
        ("None.md", "release plan\n"),
    ] {
        std::fs::write(vault_root.join(path), contents).expect("note should be written");
    }
    let paths = VaultPaths::new(&vault_root);
    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let search = |text: &str, filters: &[&str], limit: Option<usize>| {
        let mut found = search_vault(
            &paths,
            &SearchQuery {
                text: text.to_string(),
                filters: filters.iter().map(|filter| (*filter).to_string()).collect(),
                limit,
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed")
        .hits
        .into_iter()
        .map(|hit| hit.document_path)
        .collect::<Vec<_>>();
        found.sort();
        found.dedup();
        found
    };
    // A missing status is null, so `!=` keeps notes without one.
    assert_eq!(
        search("release", &["status != done"], None),
        ["None.md", "Open.md"]
    );
    // Limits apply to filtered hits, not to the ranked candidates.
    assert_eq!(search("release", &["status != done"], Some(1)).len(), 1);
    assert_eq!(search("release", &["status = done"], Some(1)), ["Done.md"]);
    // Bracket filters accept any key spelling.
    assert_eq!(search("release [due date]", &[], None), ["Open.md"]);
    assert_eq!(search("release [due date:soon]", &[], None), ["Open.md"]);
    assert_eq!(
        search("release", &["status = \"open\" || status = null"], None),
        ["None.md", "Open.md"]
    );
}

#[test]
fn search_inline_regex_filters_content_and_paths() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(vault_root.join("Journal")).expect("journal dir should exist");
    fs::write(vault_root.join("Notes.md"), "Meeting on 2026-03-26.").expect("note should write");
    fs::write(
        vault_root.join("Journal/2026-03-26.md"),
        "Daily notes without a date in body.",
    )
    .expect("note should write");
    fs::write(vault_root.join("Other.md"), "Nothing relevant here.").expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

    let content_report = search_vault(
        &paths,
        &SearchQuery {
            text: "/\\d{4}-\\d{2}-\\d{2}/".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("regex content search should succeed");
    assert_eq!(
        content_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Notes.md".to_string()]
    );
    assert!(content_report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "REGEX /\\d{4}-\\d{2}-\\d{2}/"));

    let path_report = search_vault(
        &paths,
        &SearchQuery {
            text: "path:/2026-03-\\d{2}/".to_string(),
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("regex path search should succeed");
    assert_eq!(
        path_report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Journal/2026-03-26.md".to_string()]
    );
    assert!(path_report
        .plan
        .expect("plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "FILTER path:/2026-03-\\d{2}/"));
}

#[test]
fn search_fuzzy_fallback_matches_nearby_terms() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    copy_fixture_vault("basic", &vault_root);
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let report = search_vault(
        &paths,
        &SearchQuery {
            text: "dashbord".to_string(),
            fuzzy: true,
            explain: true,
            ..SearchQuery::default()
        },
    )
    .expect("fuzzy search should succeed");

    assert_eq!(
        report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>(),
        vec!["Home.md".to_string()]
    );
    let plan = report.plan.expect("plan should be present");
    assert!(plan.fuzzy_fallback_used);
    assert!(plan
        .fuzzy_expansions
        .iter()
        .any(|expansion| expansion.term == "dashbord"));
}

#[test]
fn search_sort_orders_results_and_explain_plan() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(&vault_root).expect("vault root should exist");
    fs::write(vault_root.join("Alpha.md"), "# Alpha\n\ndashboard").expect("note should write");
    fs::write(vault_root.join("Beta.md"), "# Beta\n\ndashboard").expect("note should write");
    fs::write(vault_root.join("Gamma.md"), "# Gamma\n\ndashboard").expect("note should write");
    let paths = VaultPaths::new(&vault_root);

    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let database = CacheDatabase::open(&paths).expect("database should open");
    let set_mtime = |path: &str, mtime: i64| {
        database
            .connection()
            .execute(
                "UPDATE documents SET file_mtime = ? WHERE path = ?",
                rusqlite::params![mtime, path],
            )
            .expect("document mtime should update");
    };
    let hit_paths = |report: &SearchReport| {
        report
            .hits
            .iter()
            .map(|hit| hit.document_path.clone())
            .collect::<Vec<_>>()
    };
    set_mtime("Alpha.md", 300);
    set_mtime("Beta.md", 100);
    set_mtime("Gamma.md", 200);

    let sorted_search = |sort| {
        search_vault(
            &paths,
            &SearchQuery {
                text: "dashboard".to_string(),
                sort: Some(sort),
                explain: true,
                ..SearchQuery::default()
            },
        )
        .expect("sorted search should succeed")
    };

    let path_desc = sorted_search(SearchSort::PathDesc);
    assert_eq!(
        hit_paths(&path_desc),
        vec![
            "Gamma.md".to_string(),
            "Beta.md".to_string(),
            "Alpha.md".to_string(),
        ]
    );
    assert!(path_desc
        .plan
        .expect("path-desc plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "SORT path-desc"));

    let modified_newest = sorted_search(SearchSort::ModifiedNewest);
    assert_eq!(
        hit_paths(&modified_newest),
        vec![
            "Alpha.md".to_string(),
            "Gamma.md".to_string(),
            "Beta.md".to_string(),
        ]
    );
    assert!(modified_newest
        .plan
        .expect("modified plan should exist")
        .parsed_query_explanation
        .iter()
        .any(|line| line == "SORT modified-newest"));

    let created_oldest = search_vault(
        &paths,
        &SearchQuery {
            text: "dashboard".to_string(),
            sort: Some(SearchSort::CreatedOldest),
            ..SearchQuery::default()
        },
    )
    .expect("created-oldest search should succeed");
    assert_eq!(
        hit_paths(&created_oldest),
        vec![
            "Beta.md".to_string(),
            "Gamma.md".to_string(),
            "Alpha.md".to_string(),
        ]
    );
}

fn copy_fixture_vault(name: &str, destination: &Path) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/vaults")
        .join(name);

    copy_dir_recursive(&source, destination);
    fs::create_dir_all(destination.join(".vulcan")).expect(".vulcan dir should be created");
}

fn write_attachment_extraction_config(vault_root: &Path) {
    fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[extraction]\ncommand = \"sh\"\nargs = [\"-c\", \"cat \\\"$1.txt\\\"\", \"sh\", \"{path}\"]\nextensions = [\"pdf\", \"png\"]\nmax_output_bytes = 4096\n",
    )
    .expect("config should write");
}

fn write_attachment_sidecar(vault_root: &Path, relative_path: &str, contents: &str) {
    let path = vault_root.join(relative_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("sidecar parent should exist");
    }
    fs::write(path, contents).expect("sidecar should write");
}

fn copy_dir_recursive(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("destination directory should be created");

    for entry in fs::read_dir(source).expect("source directory should be readable") {
        let entry = entry.expect("directory entry should be readable");
        let file_type = entry.file_type().expect("file type should be readable");
        let target = destination.join(entry.file_name());

        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if file_type.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).expect("parent directory should exist");
            }
            fs::copy(entry.path(), target).expect("file should be copied");
        }
    }
}

fn filter_vault() -> (TempDir, VaultPaths) {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    copy_fixture_vault("search-conformance", &vault_root);
    let paths = VaultPaths::new(&vault_root);
    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    (temp_dir, paths)
}

fn found(
    paths: &VaultPaths,
    text: &str,
    filter: Option<&PermissionFilter>,
    scope: Option<&BTreeSet<String>>,
) -> Vec<String> {
    let mut found = search_vault_scoped(
        paths,
        &SearchQuery {
            text: text.to_string(),
            ..SearchQuery::default()
        },
        filter,
        scope,
    )
    .expect("search should succeed")
    .hits
    .into_iter()
    .map(|hit| hit.document_path)
    .collect::<Vec<_>>();
    found.sort();
    found
}

#[test]
fn negated_and_filter_only_queries_stay_within_readable_notes() {
    let (_temp, paths) = filter_vault();
    let filter = PermissionFilter::new(PathPermission {
        allow: vec![ResourceSpecifier::Folder("wiki/**".to_string())],
        deny: Vec::new(),
    });
    // Exclusions and filter-only queries draw from the readable notes.
    assert_eq!(
        found(&paths, "-path:Architecture", Some(&filter), None),
        ["wiki/Home.md"]
    );
    assert_eq!(
        found(&paths, "-sync", Some(&filter), None),
        ["wiki/Architecture/Search Design.md"]
    );
    assert_eq!(
        found(&paths, "-[status]", Some(&filter), None),
        ["wiki/Home.md"]
    );
    assert!(found(&paths, "tag:draft", Some(&filter), None).is_empty());
    assert!(found(&paths, "flour OR tag:draft", Some(&filter), None).is_empty());
}

#[test]
fn a_scope_narrows_after_parsing_and_filters_hit_each_note_once() {
    let (_temp, paths) = filter_vault();
    let scope = ["wiki/Home.md", "wiki/Architecture/Overview.md"]
        .map(str::to_string)
        .into_iter()
        .collect::<BTreeSet<_>>();
    // The query's own `path:` cannot widen the scope.
    assert_eq!(
        found(&paths, "path:journal", None, Some(&scope)),
        Vec::<String>::new()
    );
    assert_eq!(
        found(&paths, "-path:Home", None, Some(&scope)),
        ["wiki/Architecture/Overview.md"]
    );
    // Overview has two sections; a filter-only query lists it once.
    let hits = found(&paths, "tag:project", None, None);
    assert_eq!(
        hits,
        ["archive/Old Notes.md", "wiki/Architecture/Overview.md"]
    );
}

#[test]
fn filters_inside_or_and_negated_groups_are_checked_per_note() {
    let (_temp, paths) = filter_vault();
    assert_eq!(
        found(&paths, "sync -(engine tag:project)", None, None),
        ["wiki/Home.md"]
    );
    assert_eq!(
        found(&paths, "flour (path:journal OR tag:nothing)", None, None),
        ["journal/2026-03-26.md"]
    );
    // A pure-text exclusion beside a filter applies to the whole note.
    assert_eq!(
        found(&paths, "path:wiki -sync", None, None),
        ["wiki/Architecture/Search Design.md"]
    );
}

#[test]
fn parse_errors_reach_callers_with_suggestions() {
    let (_temp, paths) = filter_vault();
    let error = search_vault(
        &paths,
        &SearchQuery {
            text: "(sync".to_string(),
            ..SearchQuery::default()
        },
    )
    .expect_err("unbalanced");
    let SearchError::Parse(parse) = &error else {
        panic!("expected a parse error, got {error:?}");
    };
    assert_eq!(parse.suggestions, ["add a closing `)`"]);
    assert_eq!(
        error.to_string(),
        "missing closing `)` in search query (try: add a closing `)`)"
    );
}

#[test]
fn type_filters_select_canvases_or_notes() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    copy_fixture_vault("canvas", &vault_root);
    fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::write(
        vault_root.join("Quokkas.md"),
        "# Quokkas\n\nquokkas in a note\n",
    )
    .unwrap();
    let paths = VaultPaths::new(&vault_root);
    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let hit_paths = |text: &str| {
        let mut paths = search_vault(
            &paths,
            &SearchQuery {
                text: text.to_string(),
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed")
        .hits
        .into_iter()
        .map(|hit| hit.document_path)
        .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        paths
    };
    assert_eq!(hit_paths("quokkas"), ["Boards/Plan.canvas", "Quokkas.md"]);
    assert_eq!(hit_paths("quokkas type:canvas"), ["Boards/Plan.canvas"]);
    assert_eq!(hit_paths("quokkas type:Note"), ["Quokkas.md"]);
    assert_eq!(hit_paths("quokkas -type:canvas"), ["Quokkas.md"]);
    // Path filters see canvases too.
    assert_eq!(hit_paths("quokkas path:Boards"), ["Boards/Plan.canvas"]);
    let error = search_vault(
        &paths,
        &SearchQuery {
            text: "type:image".to_string(),
            ..SearchQuery::default()
        },
    )
    .expect_err("unknown type");
    assert!(
        error
            .to_string()
            .contains("`note`, `canvas`, or `excalidraw`"),
        "{error}"
    );
}

#[test]
fn search_filters_select_excalidraw_drawings_by_type() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    copy_fixture_vault("excalidraw", &vault_root);
    fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::write(
        vault_root.join("Wombats.md"),
        "# Wombats\n\nwombat kangaroo quokka\n",
    )
    .unwrap();
    let paths = VaultPaths::new(&vault_root);
    scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
    let hit_paths = |text: &str| {
        let mut paths = search_vault(
            &paths,
            &SearchQuery {
                text: text.to_string(),
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed")
        .hits
        .into_iter()
        .map(|hit| hit.document_path)
        .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        paths
    };
    assert_eq!(
        hit_paths("kangaroo type:excalidraw"),
        ["Drawings/Sketch.excalidraw"]
    );
    assert_eq!(
        hit_paths("quokka type:excalidraw"),
        ["Drawings/Map.excalidraw.md"]
    );
    assert_eq!(hit_paths("kangaroo -type:excalidraw"), ["Wombats.md"]);
    assert_eq!(
        hit_paths("kangaroo path:Drawings"),
        ["Drawings/Sketch.excalidraw"]
    );
    // Drawing notes are notes too.
    assert_eq!(
        hit_paths("wombat type:note"),
        ["Drawings/Hidden.excalidraw.md", "Wombats.md"]
    );
}

#[test]
fn hits_name_their_document_type_by_path() {
    for (path, expected) in [
        ("Notes/Plan.md", SearchDocumentType::Note),
        ("Boards/Plan.CANVAS", SearchDocumentType::Canvas),
        ("Drawings/Sketch.excalidraw", SearchDocumentType::Excalidraw),
        ("Drawings/Map.excalidraw.md", SearchDocumentType::Excalidraw),
    ] {
        assert_eq!(SearchDocumentType::of_path(path), expected, "{path}");
    }
    let hit: SearchHit = serde_json::from_value(serde_json::json!({
        "document_path": "Old.md", "chunk_id": "c", "heading_path": [],
        "snippet": "", "rank": 0.0
    }))
    .expect("a hit written before document_type reads as a note");
    assert_eq!(hit.document_type, SearchDocumentType::Note);
}
