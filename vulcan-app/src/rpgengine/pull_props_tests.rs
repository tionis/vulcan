//! Pulls of pages with v2 `properties`: props as frontmatter, references
//! the vault cannot name, hidden placeholders, and props-only changes.

use super::super::push::tests::{engine, push, vault, write};
use super::super::state::load_state;
use super::super::MemoryRpgEngine;
use super::*;

fn pull(paths: &VaultPaths, engine: &MemoryRpgEngine) -> RpgPullReport {
    pull_rpgengine(paths, engine, &tests::request(false), &|_| Ok(())).expect("pull")
}

/// The note the pull route wrote for the page pushed from `pushed_path`.
fn pulled(reader: &VaultPaths, writer: &VaultPaths, pushed_path: &str) -> (String, String) {
    let page = load_state(writer, "lore")
        .expect("push state")
        .expect("saved")
        .pushed[pushed_path]
        .id
        .clone();
    let state = load_state(reader, "wiki").expect("state").expect("saved");
    let path = state.pages[&page].local_path.clone();
    let text = std::fs::read_to_string(reader.vault_root().join(&path)).expect("note");
    (page, text)
}

fn read_note(paths: &VaultPaths, path: &str) -> String {
    std::fs::read_to_string(paths.vault_root().join(path)).expect("note")
}

const STATUS: &str = "---\nkind: status\ncanon: table\nsee: \"[[Prep]]\"\ntags:\n  - audience/players\n---\n\nWhere things stand.\n";
const PREP: &str = "---\nkind: prep\n---\n\nNext time. #audience/gm\n";

#[test]
fn notes_pushed_with_props_come_back_byte_for_byte() {
    let (_a, writer) = vault();
    write(&writer, "Lore/Status.md", STATUS);
    write(&writer, "Lore/Prep.md", PREP);
    let engine = engine();
    engine.enable_properties(true);
    let pushed = push(&writer, &engine);
    assert_eq!(pushed.created, 2, "{pushed:#?}");

    let (_b, reader) = vault();
    let report = pull(&reader, &engine);
    assert_eq!(report.created, 2, "{report:#?}");
    assert_eq!(pulled(&reader, &writer, "Lore/Status.md").1, STATUS);
    // rpg-engine keeps a body tag as an escaped literal (`\#`): the body
    // pulled no longer carries it, so the audience moves into frontmatter
    // and the note keeps it (RFC 0001 §4.5; IX-7 covers frontmatter).
    assert_eq!(
        pulled(&reader, &writer, "Lore/Prep.md").1,
        "---\nkind: prep\ntags:\n  - audience/gm\n---\n\nNext time. \\#audience/gm\n"
    );
    assert!(report.diagnostics.is_empty(), "{:#?}", report.diagnostics);
    // The pushing vault's notes are left as they were.
    assert_eq!(read_note(&writer, "Lore/Status.md"), STATUS);
    assert_eq!(read_note(&writer, "Lore/Prep.md"), PREP);

    // Nothing changed: the next pull reads nothing and writes nothing.
    let again = pull(&reader, &engine);
    assert_eq!(
        (again.fetched, again.created, again.updated, again.unchanged),
        (0, 0, 0, 2),
        "{again:#?}"
    );
}

#[test]
fn a_props_change_alone_reaches_the_note() {
    let (_a, writer) = vault();
    write(&writer, "Lore/Status.md", STATUS);
    let engine = engine();
    engine.enable_properties(true);
    push(&writer, &engine);
    let (_b, reader) = vault();
    pull(&reader, &engine);
    let (page, _) = pulled(&reader, &writer, "Lore/Status.md");
    engine.edit_props_from_app(
        &page,
        r#"{"kind":"status","canon":"personal","tags":["audience/players"]}"#,
    );
    let report = pull(&reader, &engine);
    assert_eq!(report.updated, 1, "{report:#?}");
    assert!(pulled(&reader, &writer, "Lore/Status.md")
        .1
        .contains("canon: personal"));
}

#[test]
fn references_the_vault_cannot_name_are_withheld_or_hidden() {
    let (_a, writer) = vault();
    write(&writer, "Lore/Status.md", STATUS);
    let engine = engine();
    engine.enable_properties(true);
    push(&writer, &engine);
    let (_b, reader) = vault();
    pull(&reader, &engine);
    let (page, _) = pulled(&reader, &writer, "Lore/Status.md");
    engine.edit_props_from_app(
        &page,
        r#"{"kind":"status","hub":{"$id":"0193ffff-0000-7000-8000-00000000dead","shown":"Geheimbund"},"cites":[{"$unresolved":true},{"$note":"Elsewhere"}],"tags":["audience/players"]}"#,
    );
    let report = pull(&reader, &engine);
    let (_, note) = pulled(&reader, &writer, "Lore/Status.md");
    assert_eq!(
        note,
        "---\nkind: status\ncites:\n  - \"[[Elsewhere]]\"\ntags:\n  - audience/players\n---\n\nWhere things stand.\n"
    );
    assert_eq!(report.hidden_references, 1);
    let elsewhere = report
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.kind == "pull.referenceElsewhere")
        .collect::<Vec<_>>();
    assert_eq!(elsewhere.len(), 1, "{:#?}", report.diagnostics);
    assert!(elsewhere[0].message.contains("`hub`"));
    assert!(!elsewhere[0].message.contains("Geheimbund"));
    // Nothing tells of the placeholder.
    assert!(!report
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("cites")));
    let state = load_state(&reader, "wiki").expect("state").expect("saved");
    assert_eq!(
        state.pages[&page].withheld.get("hub").map(String::as_str),
        Some(r#"{"$id":"0193ffff-0000-7000-8000-00000000dead","shown":"Geheimbund"}"#)
    );
}

#[test]
fn pages_without_props_keep_the_pulls_own_frontmatter() {
    let (_a, writer) = vault();
    write(&writer, "Lore/Status.md", STATUS);
    let engine = engine();
    engine.switch_to_v2();
    push(&writer, &engine);
    let (_b, reader) = vault();
    pull(&reader, &engine);
    let (_, note) = pulled(&reader, &writer, "Lore/Status.md");
    assert!(
        note.starts_with("---\nkind: article\ntags:\n  - audience/players\n---\n"),
        "{note}"
    );
}
