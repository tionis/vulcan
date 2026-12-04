use super::super::push::tests::{engine, id_of, lore, note, push, vault, write, WIKI};
use super::super::state::load_state;
use super::super::{
    canonical_hash, pull_rpgengine, MemoryRpgEngine, Page, PageEntry, RpgMissingPolicy,
    RpgPullAuthority, RpgPullRequest,
};
use super::*;
use vulcan_core::VaultPaths;

const BASE: &str = "https://rpg.example.invalid";

fn detach(
    paths: &VaultPaths,
    engine: &MemoryRpgEngine,
    path: &str,
    dry_run: bool,
) -> RpgBindReport {
    detach_rpgengine_page(paths, engine, BASE, WIKI, "lore", path, dry_run).expect("detach")
}

#[test]
fn a_detached_page_is_the_apps_and_never_pushed_again() {
    let (_dir, paths) = vault();
    lore(&paths);
    let engine = engine();
    push(&paths, &engine);
    let zeta = id_of(&paths, "Lore/Zeta.md");
    let planned = detach(&paths, &engine, "Lore/Zeta.md", true);
    assert!(planned.dry_run && planned.rev.is_empty());
    assert_eq!(
        engine.page_now(&zeta).expect("zeta").entry.mode.as_deref(),
        Some("vault"),
        "a dry run changes nothing"
    );
    let report = detach(&paths, &engine, "Lore/Zeta.md", false);
    assert_eq!(report.page, zeta);
    assert_eq!(engine.page_now(&zeta).expect("zeta").entry.mode, None);
    write(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "Changed.\n"),
    );
    let report = push(&paths, &engine);
    // Zeta is not pushed; Alpha's link to it is sent as text now.
    assert_eq!(
        engine.page_now(&zeta).expect("zeta").markdown,
        "Zeta is quiet.\n"
    );
    assert!(report
        .actions
        .iter()
        .all(|action| action.local_path != "Lore/Zeta.md"));
    assert!(report
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.kind == "detached"));
    let error = detach_rpgengine_page(&paths, &engine, BASE, WIKI, "lore", "Lore/Zeta.md", false)
        .expect_err("no longer pushed");
    assert!(error.message().contains("does not push"), "{error:?}");
}

fn app_page(engine: &MemoryRpgEngine) {
    engine.put(Page {
        entry: PageEntry {
            id: "p-app".to_string(),
            parent: "s-people".to_string(),
            title: "Harbor".to_string(),
            page_type: "article".to_string(),
            audience: "inherit".to_string(),
            readers: "all".to_string(),
            rev: "r-1".to_string(),
            hash: canonical_hash("Ships.\n"),
            ..PageEntry::default()
        },
        markdown: "Ships.\n".to_string(),
    });
}

fn pull_inbox(paths: &VaultPaths, engine: &MemoryRpgEngine) {
    let request = RpgPullRequest {
        route: "inbox",
        base_url: BASE,
        wiki: WIKI,
        local_root: "Review",
        excluded: &[],
        authority: RpgPullAuthority::Review,
        missing: RpgMissingPolicy::Retain,
        max_pages: 100,
        max_content_bytes: 1 << 20,
        dry_run: false,
    };
    pull_rpgengine(paths, engine, &request, &|_| Ok(())).expect("pull");
}

fn adopt(paths: &VaultPaths, engine: &MemoryRpgEngine) -> Result<RpgBindReport, AppError> {
    adopt_rpgengine_page(
        paths,
        engine,
        BASE,
        WIKI,
        "inbox",
        "lore",
        "Lore/Harbor.md",
        Some("p-app"),
        false,
    )
}

#[test]
fn an_adopted_page_moves_from_the_pull_route_to_the_push_route() {
    let (_dir, paths) = vault();
    let engine = engine();
    app_page(&engine);
    pull_inbox(&paths, &engine);
    write(
        &paths,
        "Lore/Harbor.md",
        &note("audience/players", "Ships and gulls.\n"),
    );
    let adopted = adopt(&paths, &engine).expect("adopt");
    assert_eq!(adopted.page, "p-app");
    assert_eq!(
        engine
            .page_now("p-app")
            .expect("page")
            .entry
            .mode
            .as_deref(),
        Some("vault")
    );
    let pull_state = load_state(&paths, "inbox").expect("state").expect("saved");
    assert!(pull_state.pages.is_empty() && pull_state.detached.contains("p-app"));
    let report = push(&paths, &engine);
    assert_eq!(report.updated, 1, "{report:#?}");
    assert_eq!(
        engine.page_now("p-app").expect("page").markdown,
        "Ships and gulls.\n"
    );
}

#[test]
fn a_page_changed_since_it_was_pulled_is_not_adopted() {
    let (_dir, paths) = vault();
    let engine = engine();
    app_page(&engine);
    pull_inbox(&paths, &engine);
    engine.edit_from_app("p-app", "Ships, edited.\n");
    let error = adopt(&paths, &engine).expect_err("stale");
    assert!(
        error.message().contains("since route `inbox` last pulled"),
        "{error:?}"
    );
    assert_eq!(engine.page_now("p-app").expect("page").entry.mode, None);
    assert!(load_state(&paths, "lore").expect("state").is_none());
}
