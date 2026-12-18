//! The search conformance corpus (`tests/fixtures/search-conformance.json`):
//! every query's expression, operators and note set on its fixture vault.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Deserialize;
use tempfile::TempDir;

use super::{parse_search_query, search_vault, SearchQuery};
use crate::{scan_vault, ScanMode, VaultPaths};

#[derive(Deserialize)]
struct Corpus {
    vault: String,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    query: String,
    ast: Option<String>,
    #[serde(default)]
    operators: Option<Vec<String>>,
    notes: Option<Vec<String>>,
    error: Option<String>,
    suggestion: Option<String>,
}

fn copy_dir(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn search_conformance_corpus_holds() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures");
    let corpus: Corpus = serde_json::from_str(
        &std::fs::read_to_string(root.join("search-conformance.json")).unwrap(),
    )
    .unwrap();
    let temp = TempDir::new().unwrap();
    let vault = temp.path().join("vault");
    copy_dir(&root.join("vaults").join(&corpus.vault), &vault);
    std::fs::create_dir_all(vault.join(".vulcan")).unwrap();
    let paths = VaultPaths::new(&vault);
    scan_vault(&paths, ScanMode::Full).unwrap();

    let mut failures = Vec::new();
    for case in &corpus.cases {
        let query = &case.query;
        match (parse_search_query(query), &case.error) {
            (Ok(parsed), None) => {
                if case.ast.as_deref() != Some(parsed.summary.as_str()) {
                    failures.push(format!("{query}: AST {}", parsed.summary));
                }
                if let Some(operators) = &case.operators {
                    if operators != &parsed.operators {
                        failures.push(format!("{query}: operators {:?}", parsed.operators));
                    }
                }
                let found = search_vault(
                    &paths,
                    &SearchQuery {
                        text: query.clone(),
                        ..SearchQuery::default()
                    },
                )
                .map(|report| {
                    report
                        .hits
                        .into_iter()
                        .map(|hit| hit.document_path)
                        .collect::<BTreeSet<_>>()
                });
                let expected = case
                    .notes
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .collect::<BTreeSet<_>>();
                match found {
                    Ok(found) if found == expected => {}
                    Ok(found) => failures.push(format!("{query}: notes {found:?}")),
                    Err(error) => failures.push(format!("{query}: search failed: {error}")),
                }
            }
            (Err(error), Some(message)) => {
                if !error.message.contains(message.as_str()) {
                    failures.push(format!("{query}: error {}", error.message));
                }
                if let Some(suggestion) = &case.suggestion {
                    if !error
                        .suggestions
                        .iter()
                        .any(|candidate| candidate.contains(suggestion.as_str()))
                    {
                        failures.push(format!("{query}: suggestions {:?}", error.suggestions));
                    }
                }
            }
            (Ok(parsed), Some(_)) => {
                failures.push(format!("{query}: parsed as {}", parsed.summary));
            }
            (Err(error), None) => failures.push(format!("{query}: {error:?}")),
        }
    }
    assert!(
        failures.is_empty(),
        "conformance failures:\n{}",
        failures.join("\n")
    );
}
