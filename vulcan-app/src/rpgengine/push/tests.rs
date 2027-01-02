use super::super::state::{load_state, save_state};
use super::super::{MemoryRpgEngine, Refusal, Shelf, Written};
use super::*;

pub(in crate::rpgengine) const WIKI: &str = "w1";
const ME: &str = "int_me";
static NOTHING_PULLED: BTreeSet<String> = BTreeSet::new();

pub(in crate::rpgengine) fn vault() -> (tempfile::TempDir, VaultPaths) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = VaultPaths::new(dir.path());
    std::fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
    (dir, paths)
}

pub(in crate::rpgengine) fn write(paths: &VaultPaths, path: &str, text: &str) {
    let full = paths.vault_root().join(path);
    std::fs::create_dir_all(full.parent().expect("parent")).expect("dirs");
    std::fs::write(full, text).expect("note");
}

pub(in crate::rpgengine) fn note(tag: &str, body: &str) -> String {
    format!("---\ntags: [{tag}]\n---\n{body}")
}

pub(in crate::rpgengine) fn engine() -> MemoryRpgEngine {
    MemoryRpgEngine::new(
        WIKI,
        ME,
        vec![
            Shelf {
                id: "s-people".to_string(),
                role: "people".to_string(),
                title: "People & places".to_string(),
                audience: "inherit".to_string(),
                readers: "all".to_string(),
                page_type: None,
                entity: None,
                start: None,
            },
            Shelf {
                id: "s-gm".to_string(),
                role: "gm".to_string(),
                title: "GMs only".to_string(),
                audience: "restricted".to_string(),
                readers: "restricted".to_string(),
                page_type: None,
                entity: None,
                start: None,
            },
        ],
    )
}

fn request(dry_run: bool) -> RpgPushRequest<'static> {
    RpgPushRequest {
        route: "lore",
        base_url: "https://rpg.example.invalid",
        wiki: WIKI,
        local_root: "Lore",
        shelf: "people",
        query: None,
        bound_permissions: None,
        selected_permissions: None,
        pulled: &NOTHING_PULLED,
        delete_missing: false,
        max_pages: 1000,
        max_content_bytes: 1 << 24,
        dry_run,
    }
}

pub(in crate::rpgengine) fn push(paths: &VaultPaths, engine: &MemoryRpgEngine) -> RpgPushReport {
    push_rpgengine(paths, engine, &request(false)).expect("push")
}

pub(in crate::rpgengine) fn id_of(paths: &VaultPaths, path: &str) -> String {
    load_state(paths, "lore")
        .expect("state")
        .expect("saved")
        .pushed
        .get(path)
        .unwrap_or_else(|| panic!("{path} is not mapped"))
        .id
        .clone()
}

/// Synthetic lore: a folder note, a forward link, a GMs' note.
pub(in crate::rpgengine) fn lore(paths: &VaultPaths) {
    write(
        paths,
        "Lore/Lore.md",
        &note("audience/players", "# Lore\n\nThe city.\n"),
    );
    write(
        paths,
        "Lore/Alpha.md",
        &note("audience/players", "Alpha borders [[Zeta]].\n"),
    );
    write(
        paths,
        "Lore/Zeta.md",
        &note("audience/players", "Zeta is quiet.\n"),
    );
    write(
        paths,
        "Lore/Hidden.md",
        &note("audience/gm", "Only GMs know.\n"),
    );
}

#[test]
fn a_first_push_creates_pages_under_folder_notes_and_links_in_a_second_pass() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    let report = push(&paths, &engine);
    assert_eq!((report.created, report.linked), (4, 1), "{report:#?}");
    assert!(report.applied);
    let root = id_of(&paths, "Lore/Lore.md");
    let alpha = engine
        .page_now(&id_of(&paths, "Lore/Alpha.md"))
        .expect("alpha");
    let zeta = id_of(&paths, "Lore/Zeta.md");
    let hidden = engine
        .page_now(&id_of(&paths, "Lore/Hidden.md"))
        .expect("hidden");
    assert_eq!(
        engine.page_now(&root).expect("root").entry.parent,
        "s-people"
    );
    assert_eq!(alpha.entry.parent, root);
    assert_eq!(alpha.entry.mode.as_deref(), Some("vault"));
    assert!(
        alpha.markdown.contains(&format!("rpg:page:{zeta}")),
        "{}",
        alpha.markdown
    );
    assert!(!alpha.markdown.contains("tags:"), "frontmatter is dropped");
    let root_page = engine.page_now(&root).expect("root");
    assert!(
        !root_page.markdown.contains("# Lore"),
        "the title heading is dropped"
    );
    assert_eq!(hidden.entry.audience, "restricted");
    assert_eq!(hidden.entry.readers, "restricted");
    assert_eq!(alpha.entry.audience, "inherit");
    // Ids are UUIDv7s.
    assert_eq!(zeta.len(), 36);
    assert_eq!(&zeta[14..15], "7");
}

#[test]
fn a_dry_run_writes_nothing_and_a_second_run_changes_nothing() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    let plan = push_rpgengine(&paths, &engine, &request(true)).expect("plan");
    assert_eq!(plan.created, 4);
    assert_eq!(engine.writes(), 0);
    assert!(load_state(&paths, "lore").expect("state").is_none());
    push(&paths, &engine);
    let writes = engine.writes();
    let again = push(&paths, &engine);
    assert_eq!(again.unchanged, 4, "{again:#?}");
    assert_eq!(again.changes(), 0);
    assert_eq!(engine.writes(), writes);
    assert!(again.echoes > 0, "its own creates come back as echoes");
}

/// Mappings and a waiting conflict live in route state, not in the
/// rebuildable cache: deleting `cache.db` between runs changes nothing.
#[test]
fn runs_without_the_cache_keep_mappings_and_conflicts() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta = id_of(&paths, "Lore/Zeta.md");
    let writes = engine.writes();
    std::fs::remove_file(paths.cache_db()).expect("cache to delete");
    let again = push(&paths, &engine);
    assert_eq!((again.unchanged, again.changes()), (4, 0), "{again:#?}");
    assert_eq!(engine.writes(), writes);
    assert_eq!(id_of(&paths, "Lore/Zeta.md"), zeta);

    engine.edit_from_app(&zeta, "A GM rewrote Zeta.\n");
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "The vault rewrote Zeta.\n"),
    );
    assert_eq!(push(&paths, &engine).conflicts, 1);
    let writes = engine.writes();
    std::fs::remove_file(paths.cache_db()).expect("cache to delete");
    let waiting = push(&paths, &engine);
    assert_eq!(waiting.conflicts, 1, "{waiting:#?}");
    assert_eq!(engine.writes(), writes);
    assert_eq!(
        engine.page_now(&zeta).expect("zeta").markdown,
        "A GM rewrote Zeta.\n"
    );
}

#[test]
fn an_edited_note_updates_its_page_against_the_agreed_revision() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "Zeta grew loud.\n"),
    );
    let report = push(&paths, &engine);
    assert_eq!(report.updated, 1, "{report:#?}");
    let zeta = engine
        .page_now(&id_of(&paths, "Lore/Zeta.md"))
        .expect("zeta");
    assert_eq!(zeta.markdown, "Zeta grew loud.\n");
}

#[test]
fn an_app_edit_is_a_conflict_that_is_never_overwritten() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta = id_of(&paths, "Lore/Zeta.md");
    engine.edit_from_app(&zeta, "A GM rewrote Zeta.\n");
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "The vault rewrote Zeta.\n"),
    );
    let report = push(&paths, &engine);
    assert_eq!(report.conflicts, 1, "{report:#?}");
    assert_eq!(
        engine.page_now(&zeta).expect("zeta").markdown,
        "A GM rewrote Zeta.\n"
    );
    // The conflict waits without another write.
    let writes = engine.writes();
    let waiting = push(&paths, &engine);
    assert_eq!(waiting.conflicts, 1);
    assert_eq!(engine.writes(), writes);
    // "Keep mine": the vault's version is declined until the note changes.
    let hash = engine.page_now(&zeta).expect("zeta").entry.hash;
    engine.settle_keep_mine(&zeta, &hash);
    let declined = push(&paths, &engine);
    assert_eq!(
        (declined.skipped, declined.conflicts),
        (1, 0),
        "{declined:#?}"
    );
    assert_eq!(engine.writes(), writes);
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "The vault tries again.\n"),
    );
    let again = push(&paths, &engine);
    assert_eq!(again.updated, 1, "{again:#?}");
    assert_eq!(
        engine.page_now(&zeta).expect("zeta").markdown,
        "The vault tries again.\n"
    );
}

#[test]
fn handing_a_conflicted_page_to_the_app_clears_its_conflict() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta = id_of(&paths, "Lore/Zeta.md");
    engine.edit_from_app(&zeta, "A GM rewrote Zeta.\n");
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "The vault rewrote Zeta.\n"),
    );
    assert_eq!(push(&paths, &engine).conflicts, 1);
    // App leads clears the conflict without a `settled` event.
    engine.set_mode_from_app(&zeta, "app");
    let handed = push(&paths, &engine);
    assert_eq!(handed.conflicts, 0, "{handed:#?}");
    // Back to Vault leads: the vault text is sent again rather than held
    // back as the old refusal, so the server records a fresh conflict in
    // place of the one App leads cleared. The GM's edit is still kept.
    engine.set_mode_from_app(&zeta, "vault");
    let writes = engine.writes();
    let again = push(&paths, &engine);
    assert_eq!(again.conflicts, 1, "{again:#?}");
    assert!(engine.writes() > writes, "the push was not sent again");
    assert_eq!(
        engine.page_now(&zeta).expect("zeta").markdown,
        "A GM rewrote Zeta.\n"
    );
}

#[test]
fn updates_the_server_made_are_agreed_and_do_not_conflict() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta = id_of(&paths, "Lore/Zeta.md");
    engine.server_update(&zeta, "readers", "Zeta is quiet, re-rendered.\n");
    let report = push(&paths, &engine);
    assert_eq!((report.rebased, report.conflicts), (1, 0), "{report:#?}");
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "Zeta changed.\n"),
    );
    let report = push(&paths, &engine);
    assert_eq!((report.updated, report.conflicts), (1, 0), "{report:#?}");
}

#[test]
fn a_page_the_server_retyped_is_not_an_app_edit_and_keeps_its_type() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let id = id_of(&paths, "Lore/Zeta.md");
    engine.retype(&id, "links");

    let report = push(&paths, &engine);
    assert_eq!((report.unchanged, report.conflicts), (4, 0), "{report:#?}");
    assert!(
        !report.diagnostics.iter().any(|d| d.kind == "remote-edited"),
        "{report:#?}"
    );

    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "Zeta is loud.\n"),
    );
    let report = push(&paths, &engine);
    assert_eq!((report.updated, report.conflicts), (1, 0), "{report:#?}");
    let page = engine.page_now(&id).expect("zeta");
    assert_eq!(page.entry.page_type, "links");
    assert!(page.markdown.contains("loud"), "{}", page.markdown);
}

#[test]
fn a_replaced_page_keeps_the_type_the_server_gave_it() {
    let (_dir, paths) = vault();
    lore(&paths);
    // Pulled before the retype, so the note still names the old type.
    write(
        &paths,
        "Lore/Hidden.md",
        "---\nkind: article\ntags: [audience/gm]\n---\nOnly GMs know.\n",
    );
    let engine = engine();
    push(&paths, &engine);
    let old = id_of(&paths, "Lore/Hidden.md");
    engine.retype(&old, "links");
    write(
        &paths,
        "Lore/Hidden.md",
        "---\nkind: article\ntags: [audience/players]\n---\nEveryone knows now.\n",
    );
    let report = push(&paths, &engine);
    assert_eq!(report.replaced, 1, "{report:#?}");
    let new = id_of(&paths, "Lore/Hidden.md");
    assert_ne!(new, old);
    assert_eq!(
        engine.page_now(&new).expect("new page").entry.page_type,
        "links"
    );
}

#[test]
fn a_links_note_makes_a_links_page_or_a_plain_one_where_the_type_is_refused() {
    let refuse_type = || Refusal {
        status: 400,
        code: "sync.invalid".to_string(),
        field: Some("type".to_string()),
        ..Refusal::default()
    };
    let links = "---\nkind: links\ntags: [audience/players]\n---\nSites.\n";
    let (_dir, paths) = vault();
    write(&paths, "Lore/Sites.md", links);
    let current = engine();
    push(&paths, &current);
    let id = id_of(&paths, "Lore/Sites.md");
    let page_type =
        |engine: &MemoryRpgEngine, id: &str| engine.page_now(id).expect("page").entry.page_type;
    assert_eq!(page_type(&current, &id), "links");

    // A server from before `links`: the page is made without the type.
    let (_dir, paths) = vault();
    write(&paths, "Lore/Sites.md", links);
    let older = engine();
    older.inject_refusal(refuse_type());
    let report = push(&paths, &older);
    assert_eq!((report.created, report.refused), (1, 0), "{report:#?}");
    assert!(report.diagnostics.iter().any(|d| d.kind == "type-refused"));
    let id = id_of(&paths, "Lore/Sites.md");
    assert_eq!(page_type(&older, &id), "article");
    assert_eq!(push(&paths, &older).unchanged, 1);

    // So with an update: a changed body still goes, and a type alone is
    // asked for once.
    write(
        &paths,
        "Lore/Sites.md",
        &note("audience/players", "More sites.\n"),
    );
    push(&paths, &older);
    write(
        &paths,
        "Lore/Sites.md",
        "---\nkind: links\ntags: [audience/players]\n---\nEven more.\n",
    );
    older.inject_refusal(refuse_type());
    let report = push(&paths, &older);
    assert_eq!((report.updated, report.refused), (1, 0), "{report:#?}");
    let page = older.page_now(&id).expect("page");
    assert!(page.markdown.contains("Even more"), "{}", page.markdown);
    write(
        &paths,
        "Lore/Sites.md",
        "---\nkind: recap\ntags: [audience/players]\n---\nEven more.\n",
    );
    older.inject_refusal(refuse_type());
    let report = push(&paths, &older);
    assert_eq!((report.unchanged, report.refused), (1, 0), "{report:#?}");
    let writes = older.writes();
    push(&paths, &older);
    assert_eq!(older.writes(), writes);
}

#[test]
fn a_page_shown_to_more_readers_is_replaced_under_a_new_id() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let old = id_of(&paths, "Lore/Hidden.md");
    write(
        &paths,
        "Lore/Hidden.md",
        &note("audience/players", "Everyone knows now.\n"),
    );
    let report = push(&paths, &engine);
    assert_eq!(report.replaced, 1, "{report:#?}");
    let new = id_of(&paths, "Lore/Hidden.md");
    assert_ne!(new, old);
    assert!(engine.trashed(&old));
    let page = engine.page_now(&new).expect("new page");
    assert_eq!(page.entry.readers, "all");
    assert_eq!(page.markdown, "Everyone knows now.\n");
    // The server's redirect follow-ups are agreed, not conflicts.
    let after = push(&paths, &engine);
    assert_eq!((after.conflicts, after.changes()), (0, 0), "{after:#?}");
}

#[test]
fn children_that_would_widen_are_tightened_then_replaced_with_their_parent() {
    let (_dir, paths) = vault();
    write(
        &paths,
        "Lore/Secrets/Secrets.md",
        &note("audience/gm", "The cult.\n"),
    );
    write(
        &paths,
        "Lore/Secrets/Cult.md",
        &note("audience/players", "Robes.\n"),
    );
    let engine = engine();
    push(&paths, &engine);
    let cult = engine
        .page_now(&id_of(&paths, "Lore/Secrets/Cult.md"))
        .expect("cult");
    assert_eq!(cult.entry.readers, "restricted", "it inherits its parent's");
    write(
        &paths,
        "Lore/Secrets/Secrets.md",
        &note("audience/players", "The cult.\n"),
    );
    let report = push(&paths, &engine);
    assert_eq!(report.replaced, 2, "{report:#?}");
    assert!(report
        .actions
        .iter()
        .any(|action| action.kind == RpgPushActionKind::Tighten));
    let parent = id_of(&paths, "Lore/Secrets/Secrets.md");
    let cult = engine
        .page_now(&id_of(&paths, "Lore/Secrets/Cult.md"))
        .expect("cult");
    assert_eq!(cult.entry.parent, parent);
    assert_eq!(cult.entry.readers, "all");
}

#[test]
fn a_players_token_refuses_gms_notes_before_anything_is_sent() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    engine.set_audiences(&["all"]);
    let error = push_rpgengine(&paths, &engine, &request(false)).expect_err("refused");
    assert!(error.to_string().contains("Lore/Hidden.md"), "{error}");
    assert!(error.to_string().contains("nothing was pushed"), "{error}");
    assert_eq!(engine.writes(), 0);
}

#[test]
fn a_note_without_an_audience_tag_fails_the_run_closed() {
    let (_dir, paths) = vault();
    lore(&paths);
    write(&paths, "Lore/Untagged.md", "Who reads this?\n");
    write(
        &paths,
        "Lore/Spicy.md",
        &note("rating/explicit", "Never.\n"),
    );
    let engine = engine();
    let error = push_rpgengine(&paths, &engine, &request(false)).expect_err("refused");
    let text = error.to_string();
    assert!(
        text.contains("Lore/Untagged.md") && text.contains("Lore/Spicy.md"),
        "{text}"
    );
    assert_eq!(engine.writes(), 0);
}

#[test]
fn notes_a_pull_route_maps_are_never_pushed() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    let pulled = BTreeSet::from(["Lore/Zeta.md".to_string()]);
    let report = push_rpgengine(
        &paths,
        &engine,
        &RpgPushRequest {
            pulled: &pulled,
            ..request(false)
        },
    )
    .expect("push");
    assert_eq!(report.created, 3);
    assert!(report
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.kind == "pulled-note" && diagnostic.path == "Lore/Zeta.md"));
}

#[test]
fn embedded_files_go_up_by_blake3_after_their_page_names_them() {
    let (_dir, paths) = vault();
    write(
        &paths,
        "Lore/Map.md",
        &note("audience/players", "The district:\n\n![[district.png]]\n"),
    );
    let bytes = b"\x89PNG synthetic".to_vec();
    std::fs::write(paths.vault_root().join("Lore/district.png"), &bytes).expect("file");
    let engine = engine();
    let report = push(&paths, &engine);
    assert_eq!((report.created, report.uploaded), (1, 1), "{report:#?}");
    let id = id_of(&paths, "Lore/Map.md");
    let page = engine.page_now(&id).expect("page");
    assert_eq!(page.entry.files.len(), 1);
    let hash = super::super::file_hash(&bytes);
    assert_eq!(page.entry.files[0].hash, hash);
    assert!(
        page.markdown.contains("![[district.png"),
        "{}",
        page.markdown
    );
    assert_eq!(engine.file_bytes(&id, &hash), Some(bytes));
    let again = push(&paths, &engine);
    assert_eq!((again.unchanged, again.uploaded), (1, 0));
}

#[test]
fn a_removed_note_keeps_its_page_unless_the_route_deletes() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta = id_of(&paths, "Lore/Zeta.md");
    let hidden = id_of(&paths, "Lore/Hidden.md");
    std::fs::remove_file(paths.vault_root().join("Lore/Zeta.md")).expect("rm");
    let report = push(&paths, &engine);
    assert_eq!(report.retained, 1, "{report:#?}");
    assert!(engine.page_now(&zeta).is_some());
    std::fs::remove_file(paths.vault_root().join("Lore/Hidden.md")).expect("rm");
    let report = push_rpgengine(
        &paths,
        &engine,
        &RpgPushRequest {
            delete_missing: true,
            ..request(false)
        },
    )
    .expect("push");
    assert_eq!(report.deleted, 1, "{report:#?}");
    assert!(engine.trashed(&hidden));
}

#[test]
fn app_leads_and_refused_writes_are_reported_per_page() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta = id_of(&paths, "Lore/Zeta.md");
    engine.set_mode_from_app(&zeta, "app");
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "Changed.\n"),
    );
    let report = push(&paths, &engine);
    assert_eq!((report.skipped, report.updated), (1, 0), "{report:#?}");
    // A strict refusal names the server's diagnostics.
    write(
        &paths,
        "Lore/Alpha.md",
        &note("audience/players", "Changed too.\n"),
    );
    engine.inject_refusal(Refusal {
        status: 422,
        code: "sync.diagnostics".to_string(),
        diagnostics: vec![super::super::WriteDiagnostic {
            code: "embed.note".to_string(),
            text: "notes are not embedded".to_string(),
            line: Some(1),
            fatal: true,
            severity: None,
            path: Vec::new(),
        }],
        ..Refusal::default()
    });
    let report = push(&paths, &engine);
    assert_eq!(report.refused, 1, "{report:#?}");
    let refused = report
        .actions
        .iter()
        .find(|action| action.kind == RpgPushActionKind::Refused)
        .expect("refused");
    assert_eq!(
        refused.diagnostics,
        ["line 1: embed.note notes are not embedded"]
    );
    // Sent again next run.
    let report = push(&paths, &engine);
    assert_eq!(report.updated, 1, "{report:#?}");
}

#[test]
fn a_partial_answer_rebaselines_from_the_page_it_returns() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta_id = id_of(&paths, "Lore/Zeta.md");
    let now = engine.page_now(&zeta_id).expect("zeta");
    let mut partial_page = now.entry.clone();
    partial_page.rev = "r-partial".to_string();
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "Changed.\n"),
    );
    engine.inject_refusal(Refusal {
        status: 422,
        code: "sync.diagnostics".to_string(),
        partial: Some(Box::new(Written {
            page: partial_page,
            markdown: now.markdown.clone(),
            diagnostics: Vec::new(),
            replayed: false,
            minted: std::collections::BTreeMap::new(),
        })),
        ..Refusal::default()
    });
    let report = push(&paths, &engine);
    assert_eq!(report.refused, 1, "{report:#?}");
    assert!(report
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.kind == "partial"));
    let state = load_state(&paths, "lore").expect("state").expect("saved");
    assert_eq!(state.pushed["Lore/Zeta.md"].rev, "r-partial");
    // The body agreed still stands, so the next run goes on from the
    // server's revision instead of reporting a conflict.
    let report = push(&paths, &engine);
    assert_eq!((report.updated, report.conflicts), (1, 0), "{report:#?}");
    assert_eq!(
        engine.page_now(&zeta_id).expect("zeta").markdown,
        "Changed.\n"
    );
}

/// A crash after a create but before the state was saved: the mapping
/// still says the page was never made.
fn forget_creation(paths: &VaultPaths, path: &str) {
    let mut state = load_state(paths, "lore").expect("state").expect("saved");
    state.pushed.get_mut(path).expect("mapped").created = false;
    save_state(paths, "lore", &state).expect("save");
}

#[test]
fn a_replayed_create_with_an_older_body_pushes_the_note_again() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta = id_of(&paths, "Lore/Zeta.md");
    forget_creation(&paths, "Lore/Zeta.md");
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "Zeta changed after the crash.\n"),
    );
    let report = push(&paths, &engine);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == "create-replayed"),
        "{report:#?}"
    );
    assert_eq!(
        engine.page_now(&zeta).expect("zeta").markdown,
        "Zeta changed after the crash.\n"
    );
    assert_eq!(push(&paths, &engine).unchanged, 4);
}

#[test]
fn a_replayed_create_never_overwrites_an_app_edit() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta = id_of(&paths, "Lore/Zeta.md");
    forget_creation(&paths, "Lore/Zeta.md");
    engine.edit_from_app(&zeta, "A GM rewrote Zeta.\n");
    let report = push(&paths, &engine);
    assert_eq!(report.conflicts, 1, "{report:#?}");
    assert_eq!(
        engine.page_now(&zeta).expect("zeta").markdown,
        "A GM rewrote Zeta.\n"
    );
}

#[test]
fn a_body_that_still_opens_with_a_rule_is_not_pushed() {
    let (_dir, paths) = vault();
    lore(&paths);
    write(
        &paths,
        "Lore/Doubled.md",
        "---\ntags: [audience/players]\n---\n---\ntype: npc\n---\nBody.\n",
    );
    let engine = engine();
    let report = push(&paths, &engine);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == "frontmatter-in-body"
                && diagnostic.path == "Lore/Doubled.md"),
        "{report:#?}"
    );
    assert!(engine
        .pages()
        .iter()
        .all(|page| !page.markdown.contains("type: npc")));
    assert_eq!(report.created, 4, "{report:#?}");
}

#[test]
fn moving_a_route_to_v2_relists_and_keeps_leading_its_pages() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta = id_of(&paths, "Lore/Zeta.md");
    // A GM edits another page in the app before the switch.
    let alpha = id_of(&paths, "Lore/Alpha.md");
    engine.edit_from_app(&alpha, "A GM rewrote Alpha.\n");
    // The v2 token succeeds the v1 integration: same integration, new
    // revisions, v1 cursors refused.
    engine.switch_to_v2();
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "Zeta grew loud.\n"),
    );
    write(
        &paths,
        "Lore/Alpha.md",
        &note(
            "audience/players",
            "The vault rewrote Alpha, borders [[Zeta]].\n",
        ),
    );
    let report = push(&paths, &engine);
    assert!(report.relisted, "{report:#?}");
    assert_eq!((report.updated, report.conflicts), (1, 1), "{report:#?}");
    assert_eq!(
        engine.page_now(&zeta).expect("zeta").markdown,
        "Zeta grew loud.\n"
    );
    // The app's edit stands.
    assert_eq!(
        engine.page_now(&alpha).expect("alpha").markdown,
        "A GM rewrote Alpha.\n"
    );
    let state = load_state(&paths, "lore").expect("state").expect("saved");
    assert_eq!(state.api, Some(2));
    assert!(
        state
            .cursor
            .as_deref()
            .is_some_and(|cursor| cursor.starts_with('v')),
        "{:?}",
        state.cursor
    );
    // The next run follows the v2 feed and changes nothing more.
    let writes = engine.writes();
    let again = push(&paths, &engine);
    assert!(!again.relisted, "{again:#?}");
    assert_eq!((again.updated, again.created), (0, 0), "{again:#?}");
    assert_eq!(engine.writes(), writes);
}

#[test]
fn moving_to_v2_with_a_token_of_another_integration_is_refused() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    engine.switch_to_v2();
    engine.set_integration("int_new");
    let error = push_rpgengine(&paths, &engine, &request(false)).unwrap_err();
    assert!(error.to_string().contains("succeed"), "{error}");
    // Nothing was written, and the route stays on v1.
    let state = load_state(&paths, "lore").expect("state").expect("saved");
    assert_eq!(state.api, None);
}
