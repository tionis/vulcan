//! The Obsidian plugin boundaries OBS.1 confirms, each pinned by its fixture
//! vault in `tests/fixtures/vaults/obsidian-plugins/` (`docs/design/obsidian-plugins.md`).
//!
//! `QuickAdd` (the `quickadd` fixture): capture and template choices import and run
//! headlessly; Macro and Multi choices map to `vulcan run` or shell
//! workflows; choices and tokens that need an editor are refused or left as
//! written, never guessed.
//!
//! @ Symbol Linking (`at-symbol-linking`): what the plugin writes is ordinary
//! wikilinks and Markdown links whose display text starts with the trigger
//! symbol, and notes from core Templates templates; Vulcan reads them with no
//! parser mode and ignores the plugin's settings.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use vulcan_app::mcp_notes::note_append;
use vulcan_app::mcp_protocol::McpNoteAppendArgs;
use vulcan_app::quickadd::{quickadd_choices, run_quickadd_choice, QuickAddChoice};
use vulcan_app::templates::{apply_template_create, TemplateCreateRequest, TemplateEngineKind};
use vulcan_core::config::import_quickadd_plugin_config;
use vulcan_core::{
    doctor_vault, load_vault_config, move_note, query_links, resolve_permission_profile,
    scan_vault, ProfilePermissionGuard, ScanMode, VaultPaths,
};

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

/// A scanned copy of the fixture vault `name`.
fn fixture(name: &str) -> (TempDir, VaultPaths) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("vault");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults/obsidian-plugins")
            .join(name),
        &root,
    );
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    let paths = VaultPaths::new(&root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (dir, paths)
}

fn guard(paths: &VaultPaths) -> ProfilePermissionGuard {
    ProfilePermissionGuard::new(paths, resolve_permission_profile(paths, None).unwrap())
}

fn choice(paths: &VaultPaths, name: &str) -> QuickAddChoice {
    quickadd_choices(&load_vault_config(paths).config)
        .into_iter()
        .find(|choice| choice.name() == name)
        .unwrap_or_else(|| panic!("choice `{name}` should be imported"))
}

#[test]
fn quickadd_imports_capture_and_template_choices_and_reports_the_rest() {
    let (_dir, paths) = fixture("quickadd");
    let report = import_quickadd_plugin_config(&paths).unwrap();

    let config = load_vault_config(&paths).config;
    let names = |choices: Vec<&str>| choices.join(", ");
    assert_eq!(
        names(
            config
                .quickadd
                .capture_choices
                .iter()
                .map(|choice| choice.name.as_str())
                .collect()
        ),
        "Log, Selection"
    );
    assert_eq!(
        names(
            config
                .quickadd
                .template_choices
                .iter()
                .map(|choice| choice.name.as_str())
                .collect()
        ),
        "Person, Pick folder"
    );
    // The legacy single-folder key still imports.
    assert_eq!(
        config.quickadd.template_folder,
        Some(PathBuf::from("Templates"))
    );
    assert_eq!(
        config
            .quickadd
            .global_variables
            .get("project")
            .map(String::as_str),
        Some("Vulcan")
    );

    let skipped: BTreeMap<&str, &str> = report
        .skipped
        .iter()
        .map(|item| (item.source.as_str(), item.reason.as_str()))
        .collect();
    assert!(skipped["choices[4] (Weekly review)"].contains("vulcan run --script"));
    assert!(skipped["choices[5] (Inbox)"].contains("vulcan run --script"));
    assert!(skipped["choices[6] (Future kind)"].contains("`Conditional` is not supported"));
    assert!(skipped["ai.providers[0].apiKey"].contains("environment"));
    let written = fs::read_to_string(paths.config_file()).unwrap();
    assert!(
        !written.contains("sk-fixture-not-a-key"),
        "stored API keys never reach the shared config"
    );

    // Importing again changes nothing.
    let again = import_quickadd_plugin_config(&paths).unwrap();
    assert!(!again.updated);
}

#[test]
fn quickadd_choices_run_headlessly_and_refuse_what_needs_an_editor() {
    let (_dir, paths) = fixture("quickadd");
    import_quickadd_plugin_config(&paths).unwrap();
    let guard = guard(&paths);
    let root = paths.vault_root().to_path_buf();

    let log = run_quickadd_choice(
        &paths,
        &guard,
        "unrestricted",
        &choice(&paths, "Log"),
        "Wrote the boundary test",
    )
    .unwrap();
    assert_eq!(log.path, "Journal/Log.md");
    assert!(!log.created);
    let journal = fs::read_to_string(root.join("Journal/Log.md")).unwrap();
    let entries = journal.find("## Entries").unwrap();
    let captured = journal.find("- Wrote the boundary test (Vulcan)").unwrap();
    let later = journal.find("## Later").unwrap();
    assert!(
        entries < captured && captured < later,
        "captured under its heading, with the global variable expanded:\n{journal}"
    );

    let person = run_quickadd_choice(
        &paths,
        &guard,
        "unrestricted",
        &choice(&paths, "Person"),
        "Ada Lovelace",
    )
    .unwrap();
    assert_eq!(person.path, "People/Äußere Kreise/Ada Lovelace.md");
    assert!(person.created);
    let note = fs::read_to_string(root.join(&person.path)).unwrap();
    assert!(note.contains("# Ada Lovelace"), "{note}");
    assert!(
        note.contains("Name as asked: Ada Lovelace"),
        "the body reuses the file name's {{VALUE}} answer: {note}"
    );
    assert!(note.contains(" for Vulcan."), "{note}");
    assert!(!note.contains("{{"), "every token renders: {note}");

    for (name, reason) in [
        ("Selection", "active file"),
        ("Pick folder", "asks for a folder"),
    ] {
        let error = run_quickadd_choice(&paths, &guard, "unrestricted", &choice(&paths, name), "x")
            .unwrap_err()
            .to_string();
        assert!(error.contains(reason), "{name}: {error}");
    }
}

#[test]
fn quickadd_editor_and_macro_tokens_stay_as_written() {
    let (_dir, paths) = fixture("quickadd");
    let guard = guard(&paths);
    note_append(
        &paths,
        &guard,
        "unrestricted",
        McpNoteAppendArgs {
            note: Some("Journal/Log.md".to_string()),
            text: "{{SELECTED}} {{CLIPBOARD}} {{MACRO:Weekly review}} {{VALUE}}".to_string(),
            mode: Some("append".to_string()),
            heading: None,
            periodic: None,
            date: None,
            vars: BTreeMap::from([("value".to_string(), "kept".to_string())]),
            check: false,
            dry_run: false,
            no_commit: true,
            expected_hash: None,
            idempotency_key: None,
        },
    )
    .unwrap();
    let journal = fs::read_to_string(paths.vault_root().join("Journal/Log.md")).unwrap();
    assert!(
        journal.contains("{{SELECTED}} {{CLIPBOARD}} {{MACRO:Weekly review}} kept"),
        "{journal}"
    );
}

/// `(raw text, resolved path)` for each link in `note`, in order.
fn links_of(paths: &VaultPaths, note: &str) -> Vec<(String, Option<String>)> {
    query_links(paths, note)
        .unwrap()
        .links
        .into_iter()
        .map(|link| (link.raw_text, link.resolved_target_path))
        .collect()
}

const MEETING_LINKS: [(&str, &str); 9] = [
    ("[[Evan Bonsignori|@Evan]]", "People/Evan Bonsignori.md"),
    (
        "[[Evan Bonsignori|@Evan Bonsignori]]",
        "People/Evan Bonsignori.md",
    ),
    ("[[Zoë|@Zoë]]", "People/Team/Zoë.md"),
    ("[[People/Team/Zoë|@Zoë]]", "People/Team/Zoë.md"),
    (
        "[@Ünal Çelik](../People/%C3%9Cnal%20%C3%87elik.md)",
        "People/Ünal Çelik.md",
    ),
    ("[@Evan](<Evan Bonsignori.md>)", "People/Evan Bonsignori.md"),
    (
        "[$Paper 2024](../References/Paper%202024.md)",
        "References/Paper 2024.md",
    ),
    ("[[Evan Bonsignori|Evan]]", "People/Evan Bonsignori.md"),
    ("[[New Person|@New Person]]", "People/New Person.md"),
];

#[test]
fn at_symbol_links_are_ordinary_links() {
    let (_dir, paths) = fixture("at-symbol-linking");
    let expected = MEETING_LINKS
        .iter()
        .map(|(raw, path)| ((*raw).to_string(), Some((*path).to_string())))
        .collect::<Vec<_>>();
    // Typed `@Evan`, the e-mail address, and the link in code are not links.
    assert_eq!(links_of(&paths, "Notes/Meeting.md"), expected);

    let doctor = doctor_vault(&paths).unwrap();
    assert!(doctor.unresolved_links.is_empty(), "{doctor:?}");
    assert!(doctor.ambiguous_links.is_empty(), "{doctor:?}");
    assert!(doctor.unsupported_syntax.is_empty(), "{doctor:?}");
}

#[test]
fn at_symbol_links_keep_their_display_text_through_a_move_roundtrip() {
    let (_dir, paths) = fixture("at-symbol-linking");
    let meeting = paths.vault_root().join("Notes/Meeting.md");
    let original = fs::read_to_string(&meeting).unwrap();

    move_note(
        &paths,
        "People/Evan Bonsignori.md",
        "Archive/Evan Bonsignori.md",
        false,
    )
    .unwrap();
    let moved = fs::read_to_string(&meeting).unwrap();
    assert!(moved.contains("|@Evan]]"), "{moved}");
    assert!(moved.contains("[@Evan]("), "{moved}");
    assert!(links_of(&paths, "Notes/Meeting.md")
        .iter()
        .filter(|(raw, _)| raw.contains("Evan"))
        .all(|(_, path)| path.as_deref() == Some("Archive/Evan Bonsignori.md")));

    move_note(
        &paths,
        "Archive/Evan Bonsignori.md",
        "People/Evan Bonsignori.md",
        false,
    )
    .unwrap();
    assert_eq!(fs::read_to_string(&meeting).unwrap(), original);
}

#[test]
fn at_symbol_new_note_templates_render_with_core_template_variables() {
    let (_dir, paths) = fixture("at-symbol-linking");
    let report = apply_template_create(
        &paths,
        &TemplateCreateRequest {
            template: "Person".to_string(),
            output_path: Some("People/Grace Hopper".to_string()),
            engine: TemplateEngineKind::Auto,
            vars: std::collections::HashMap::new(),
        },
    )
    .unwrap();
    assert_eq!(report.path, "People/Grace Hopper.md");
    let note = fs::read_to_string(paths.vault_root().join(&report.path)).unwrap();
    assert!(note.starts_with("# Grace Hopper\n\nAdded "), "{note}");
    assert!(!note.contains("{{"), "{note}");
}
