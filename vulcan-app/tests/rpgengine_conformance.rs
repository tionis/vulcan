//! Conformance against a live rpg-engine started with its `sync:seed`
//! command. Skipped unless `VULCAN_RPGENGINE_SEED` holds the seed's JSON
//! line, for example:
//!
//! ```sh
//! mise -C ~/rpg-engine x node@24 pnpm@12.11.2 -- \
//!     pnpm -C ~/rpg-engine --filter @rpg/server sync:seed > /tmp/seed.json &
//! VULCAN_RPGENGINE_SEED="$(grep '"url"' /tmp/seed.json)" \
//!     cargo test -p vulcan-app --test rpgengine_conformance
//! ```
//!
//! The pull test writes synthetic pages through the app's own actions with the
//! seed's GM device token, then pulls them with the GM route's and the
//! players route's integration tokens. The push test publishes a synthetic
//! vault with the GM route's token: creates, a second pass for links, files,
//! an update, a stale write (412), a replace, and a delete.
//!
//! With `VULCAN_RPGENGINE_API=2` the same tests run over `/v2/sync`, with
//! the seed's v2 tokens: `v2_token` (the GM route's successor, so it acts as
//! that integration) and `v2_readers_token`.
//!
//! The conflict test also needs `VULCAN_RPGENGINE_DIR`, the rpg-engine
//! checkout, whose `sync:seed-edit` and `sync:seed-settle` helpers make an app
//! edit and settle the conflict as the seed's GM (run through `mise`).
#![cfg(feature = "web")]

use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};
use vulcan_app::rpgengine::{
    file_hash, pull_rpgengine, push_rpgengine, pushed_page_ids, HttpRpgEngineClient, Page,
    PageResult, RpgEngineApi, RpgEngineClientOptions, RpgMissingPolicy, RpgPullAuthority,
    RpgPullReport, RpgPullRequest, RpgPushReport, RpgPushRequest, UpdatePage, WriteResult,
};
use vulcan_core::VaultPaths;

struct Seed {
    /// The seed's JSON line, for rpg-engine's seed helpers.
    line: String,
    url: String,
    wiki: String,
    campaign: String,
    people: String,
    gm_shelf: String,
    token: String,
    players_token: String,
    gm_token: String,
    /// The API version the tests speak: 1, or 2 with `VULCAN_RPGENGINE_API`.
    api_version: u32,
    /// One live test at a time: a pull that expects a quiet wiki must not
    /// see another test's pushes.
    _live: std::sync::MutexGuard<'static, ()>,
}

static LIVE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn seed() -> Option<Seed> {
    let line = std::env::var("VULCAN_RPGENGINE_SEED").ok()?;
    let value: serde_json::Value = serde_json::from_str(&line).expect("the seed's JSON line");
    let v2 = std::env::var("VULCAN_RPGENGINE_API").is_ok_and(|api| api.trim() == "2");
    let field = |value: &serde_json::Value, name: &str| {
        value[name]
            .as_str()
            .unwrap_or_else(|| panic!("seed line lacks `{name}`"))
            .to_string()
    };
    Some(Seed {
        line: line.clone(),
        url: field(&value, "url"),
        wiki: field(&value, "wiki"),
        campaign: field(&value, "campaign"),
        people: field(&value["shelves"], "people"),
        gm_shelf: field(&value["shelves"], "gm"),
        token: field(&value, if v2 { "v2_token" } else { "token" }),
        players_token: field(
            &value,
            if v2 {
                "v2_readers_token"
            } else {
                "players_token"
            },
        ),
        gm_token: field(&value, "gm_token"),
        api_version: if v2 { 2 } else { 1 },
        _live: LIVE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    })
}

/// Runs an app action as the seed's GM.
fn act(seed: &Seed, kind: &str, body: &serde_json::Value) {
    let response = reqwest::blocking::Client::new()
        .post(format!("{}/v1/actions", seed.url))
        .bearer_auth(&seed.gm_token)
        .json(&serde_json::json!({ "kind": kind, "body": body }))
        .send()
        .expect("action");
    let status = response.status();
    assert!(
        status.is_success(),
        "{kind}: {status} {}",
        response.text().unwrap_or_default()
    );
}

fn client(seed: &Seed, token: &str) -> HttpRpgEngineClient {
    HttpRpgEngineClient::new(
        &seed.url,
        token.to_string(),
        RpgEngineClientOptions {
            api_version: seed.api_version,
            ..RpgEngineClientOptions::default()
        },
    )
    .expect("client")
}

fn announces(api: &HttpRpgEngineClient, feature: &str) -> bool {
    api.capabilities()
        .expect("capabilities")
        .features
        .iter()
        .any(|have| have == feature)
}

fn vault() -> (tempfile::TempDir, VaultPaths) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = VaultPaths::new(dir.path());
    std::fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
    (dir, paths)
}

fn pull(paths: &VaultPaths, api: &HttpRpgEngineClient, wiki: &str, dry_run: bool) -> RpgPullReport {
    let report = pull_rpgengine(
        paths,
        api,
        &RpgPullRequest {
            route: "seed",
            base_url: api.base_url(),
            wiki,
            local_root: "Review",
            excluded: &[],
            authority: RpgPullAuthority::Review,
            missing: RpgMissingPolicy::Retain,
            max_pages: 10_000,
            max_content_bytes: 64 * 1024 * 1024,
            dry_run,
        },
        &|_| Ok(()),
    )
    .expect("pull");
    assert_eq!(report.conflicts, 0, "{report:#?}");
    assert_eq!(report.applied, !dry_run);
    report
}

fn read(paths: &VaultPaths, path: &str) -> String {
    std::fs::read_to_string(paths.vault_root().join(path)).unwrap_or_else(|_| panic!("{path}"))
}

#[test]
fn a_seeded_wiki_is_pulled_listed_then_followed_per_audience() {
    let Some(seed) = seed() else {
        eprintln!("VULCAN_RPGENGINE_SEED is not set; skipping");
        return;
    };
    let run = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let place = format!("vulcan-conf-{run}-place");
    let gang = format!("vulcan-conf-{run}-gang");
    let secret = format!("vulcan-conf-{run}-secret");
    let place_title = format!("Barrens {run}");
    act(
        &seed,
        "page.make",
        &serde_json::json!({"campaign": seed.campaign, "parent": seed.people,
            "title": place_title, "audience": "inherit", "id": place}),
    );
    act(
        &seed,
        "page.write",
        &serde_json::json!({"campaign": seed.campaign, "page": place,
            "markdown": "## Gangs\n\nThe Ancients ride here."}),
    );
    act(
        &seed,
        "page.make",
        &serde_json::json!({"campaign": seed.campaign, "parent": place,
            "title": "Ancients", "audience": "inherit", "id": gang}),
    );
    act(
        &seed,
        "page.write",
        &serde_json::json!({"campaign": seed.campaign, "page": gang,
            "markdown": format!("A gang of the [Barrens](rpg:page:{place}#gangs).")}),
    );
    act(
        &seed,
        "page.make",
        &serde_json::json!({"campaign": seed.campaign, "parent": seed.gm_shelf,
            "title": "Secret plans", "id": secret}),
    );

    let place_path = format!("Review/People/{place_title}.md");
    let gang_path = format!("Review/People/{place_title}/Ancients.md");
    for (token, gm) in [(&seed.token, true), (&seed.players_token, false)] {
        let api = client(&seed, token);
        let capabilities = api.capabilities().expect("capabilities");
        assert_eq!(capabilities.api, "rpg-engine/wiki-sync");
        let shelves = api.wiki(&seed.wiki).expect("wiki").shelves;
        let people_title = shelves
            .iter()
            .find(|shelf| shelf.id == seed.people)
            .map(|shelf| shelf.title.clone())
            .expect("people shelf");
        let place_path = place_path.replace("People", &people_title);
        let gang_path = gang_path.replace("People", &people_title);

        let (_dir, paths) = vault();
        let planned = pull(&paths, &api, &seed.wiki, true);
        let first = pull(&paths, &api, &seed.wiki, false);
        assert!(first.relisted);
        assert_eq!(first.created, planned.created);
        assert!(read(&paths, &place_path).contains("- audience/players"));
        let gang_note = read(&paths, &gang_path);
        assert!(
            gang_note.contains("|Barrens]]") && !gang_note.contains(&place),
            "{gang_note}"
        );
        let saw_secret = first.actions.iter().any(|action| action.page == secret);
        assert_eq!(saw_secret, gm, "only the GM route reads GM pages");

        // The second run follows the feed and changes nothing.
        let second = pull(&paths, &api, &seed.wiki, false);
        assert!(!second.relisted);
        assert_eq!(second.changes(), 0, "{second:#?}");
    }

    // A page made later reaches a route through the feed alone, and is
    // the only page fetched. (Rewriting a page through the app's actions
    // needs the version of its last read, which only the app computes.)
    let api = client(&seed, &seed.players_token);
    let (_dir, paths) = vault();
    pull(&paths, &api, &seed.wiki, false);
    let later = format!("vulcan-conf-{run}-later");
    act(
        &seed,
        "page.make",
        &serde_json::json!({"campaign": seed.campaign, "parent": place,
            "title": "Halloweeners", "audience": "inherit", "id": later}),
    );
    act(
        &seed,
        "page.write",
        &serde_json::json!({"campaign": seed.campaign, "page": later,
            "markdown": format!("They ride in the [Barrens](rpg:page:{place}).")}),
    );
    let followed = pull(&paths, &api, &seed.wiki, false);
    assert!(!followed.relisted && followed.events > 0);
    assert_eq!(
        (followed.created, followed.fetched),
        (1, 1),
        "{followed:#?}"
    );
}

#[test]
fn a_token_for_another_wiki_is_refused() {
    let Some(seed) = seed() else {
        return;
    };
    let api = client(&seed, &seed.token);
    let (_dir, paths) = vault();
    let error = pull_rpgengine(
        &paths,
        &api,
        &RpgPullRequest {
            route: "seed",
            base_url: api.base_url(),
            wiki: "not-this-wiki",
            local_root: "Review",
            excluded: &[],
            authority: RpgPullAuthority::Review,
            missing: RpgMissingPolicy::Retain,
            max_pages: 10,
            max_content_bytes: 1024,
            dry_run: true,
        },
        &|_| Ok(()),
    )
    .unwrap_err();
    assert!(error.message().contains("wiki"), "{error:?}");
}

fn write_note(paths: &VaultPaths, path: &str, text: &str) {
    let full = paths.vault_root().join(path);
    std::fs::create_dir_all(full.parent().expect("parent")).expect("dirs");
    std::fs::write(full, text).expect("note");
}

fn push(
    paths: &VaultPaths,
    api: &HttpRpgEngineClient,
    seed: &Seed,
    dry_run: bool,
) -> Result<RpgPushReport, vulcan_app::AppError> {
    let nothing = BTreeSet::new();
    push_rpgengine(
        paths,
        api,
        &RpgPushRequest {
            route: "seed-push",
            base_url: api.base_url(),
            wiki: &seed.wiki,
            local_root: "Lore",
            shelf: &seed.people,
            query: None,
            bound_permissions: None,
            selected_permissions: None,
            pulled: &nothing,
            delete_missing: true,
            max_pages: 1000,
            max_content_bytes: 1 << 24,
            dry_run,
        },
    )
}

fn pushed_id(paths: &VaultPaths, path: &str) -> String {
    pushed_page_ids(paths, "seed-push")
        .expect("push state")
        .remove(path)
        .unwrap_or_else(|| panic!("{path} not pushed"))
}

fn found(api: &HttpRpgEngineClient, wiki: &str, id: &str) -> Page {
    match api.page(wiki, id).expect("page") {
        PageResult::Found(page) => *page,
        other => panic!("page {id}: {other:?}"),
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn notes_are_pushed_updated_refused_when_stale_replaced_and_their_files_uploaded() {
    let Some(seed) = seed() else {
        eprintln!("VULCAN_RPGENGINE_SEED is not set; skipping");
        return;
    };
    let run = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let (_dir, paths) = vault();
    let note = |tag: &str, body: &str| format!("---\ntags: [{tag}]\n---\n{body}");
    write_note(
        &paths,
        "Lore/Lore.md",
        &note(
            "audience/players",
            &format!("# Lore\n\nSynthetic lore {run}.\n"),
        ),
    );
    write_note(
        &paths,
        "Lore/Alpha.md",
        &note(
            "audience/players",
            "Alpha borders [[Zeta]].\n\n![[sketch.png]]\n",
        ),
    );
    write_note(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "Zeta is quiet.\n"),
    );
    write_note(
        &paths,
        "Lore/Hidden.md",
        &note("audience/gm", "Only GMs know.\n"),
    );
    let png = b"\x89PNG\r\n\x1a\n synthetic sketch".to_vec();
    std::fs::write(paths.vault_root().join("Lore/sketch.png"), &png).expect("file");

    // A players' token cannot write: the push fails closed.
    let players = client(&seed, &seed.players_token);
    let refused = push(&paths, &players, &seed, true).expect_err("players token");
    assert!(refused.message().contains("write"), "{refused:?}");

    let api = client(&seed, &seed.token);
    let plan = push(&paths, &api, &seed, true).expect("plan");
    assert_eq!(plan.created, 4, "{plan:#?}");
    let first = push(&paths, &api, &seed, false).expect("push");
    assert_eq!(
        (first.created, first.linked, first.uploaded, first.refused),
        (4, 1, 1, 0),
        "{first:#?}"
    );

    let root = pushed_id(&paths, "Lore/Lore.md");
    let alpha = pushed_id(&paths, "Lore/Alpha.md");
    let zeta = pushed_id(&paths, "Lore/Zeta.md");
    let hidden = pushed_id(&paths, "Lore/Hidden.md");
    let alpha_page = found(&api, &seed.wiki, &alpha);
    assert_eq!(alpha_page.entry.parent, root);
    assert_eq!(alpha_page.entry.mode.as_deref(), Some("vault"));
    assert!(
        alpha_page.markdown.contains(&format!("rpg:page:{zeta}")),
        "{}",
        alpha_page.markdown
    );
    let hash = file_hash(&png);
    // v2 serves a page's file bytes once it announces v1's `files` (being
    // built before switch-on); until then the upload is checked by
    // `files/missing`.
    if seed.api_version == 1 || announces(&api, "files") {
        assert_eq!(
            api.get_file(&seed.wiki, &alpha, &hash).expect("file"),
            Some(png)
        );
    } else {
        assert_eq!(
            api.files_missing(&seed.wiki, &alpha, std::slice::from_ref(&hash))
                .expect("files missing"),
            Vec::<String>::new()
        );
    }
    assert_eq!(found(&api, &seed.wiki, &hidden).entry.readers, "restricted");
    assert!(
        !matches!(
            players.page(&seed.wiki, &hidden).expect("players read"),
            PageResult::Found(_)
        ),
        "the players' token does not see the GMs' page"
    );

    // Nothing changed: nothing is written.
    let again = push(&paths, &api, &seed, false).expect("again");
    assert_eq!((again.changes(), again.conflicts), (0, 0), "{again:#?}");

    // An edited note updates against the agreed revision.
    write_note(
        &paths,
        "Lore/Zeta.md",
        &note("audience/players", "Zeta grew loud.\n"),
    );
    let updated = push(&paths, &api, &seed, false).expect("update");
    assert_eq!(updated.updated, 1, "{updated:#?}");
    let zeta_page = found(&api, &seed.wiki, &zeta);
    assert_eq!(zeta_page.markdown, "Zeta grew loud.\n");

    // A stale revision is a 412 naming the current one, never a write.
    let stale = api
        .update_page(
            &seed.wiki,
            &zeta,
            "stale-revision",
            &UpdatePage {
                markdown: Some("Overwritten?\n".to_string()),
                strict: true,
                ..UpdatePage::default()
            },
            false,
        )
        .expect("stale update");
    match stale {
        WriteResult::Stale { rev, hash, .. } => {
            assert_eq!(rev, zeta_page.entry.rev);
            assert_eq!(hash, zeta_page.entry.hash);
        }
        other => panic!("expected 412, got {other:?}"),
    }
    assert_eq!(found(&api, &seed.wiki, &zeta).markdown, "Zeta grew loud.\n");

    // Widening replaces the page under a new id the old one redirects to.
    write_note(
        &paths,
        "Lore/Hidden.md",
        &note("audience/players", "Everyone knows.\n"),
    );
    let replaced = push(&paths, &api, &seed, false).expect("replace");
    assert_eq!(
        (replaced.replaced, replaced.refused),
        (1, 0),
        "{replaced:#?}"
    );
    let new_hidden = pushed_id(&paths, "Lore/Hidden.md");
    assert_ne!(new_hidden, hidden);
    match api.page(&seed.wiki, &hidden).expect("old id") {
        PageResult::Replaced { replaced_by } => assert_eq!(replaced_by, new_hidden),
        other => panic!("expected a redirect, got {other:?}"),
    }
    assert_eq!(found(&api, &seed.wiki, &new_hidden).entry.readers, "all");
    let after = push(&paths, &api, &seed, false).expect("after");
    assert_eq!((after.changes(), after.conflicts), (0, 0), "{after:#?}");

    // A removed note's page goes to the trash.
    std::fs::remove_file(paths.vault_root().join("Lore/Zeta.md")).expect("rm");
    let removed = push(&paths, &api, &seed, false).expect("remove");
    assert_eq!(removed.deleted, 1, "{removed:#?}");
    assert!(!matches!(
        api.page(&seed.wiki, &zeta).expect("trashed"),
        PageResult::Found(_)
    ));
}

#[test]
fn a_gm_parent_made_public_is_replaced_with_its_children() {
    let Some(seed) = seed() else {
        return;
    };
    let (_dir, paths) = vault();
    let note = |tag: &str, body: &str| format!("---\ntags: [{tag}]\n---\n{body}");
    write_note(
        &paths,
        "Lore/Secrets/Secrets.md",
        &note("audience/gm", "The cult.\n"),
    );
    write_note(
        &paths,
        "Lore/Secrets/Cult.md",
        &note("audience/players", "Robes.\n"),
    );
    let api = client(&seed, &seed.token);
    let first = push(&paths, &api, &seed, false).expect("push");
    assert_eq!((first.created, first.refused), (2, 0), "{first:#?}");
    let cult = pushed_id(&paths, "Lore/Secrets/Cult.md");
    assert_eq!(
        found(&api, &seed.wiki, &cult).entry.readers,
        "restricted",
        "a child inherits its GMs-only parent's readers"
    );
    write_note(
        &paths,
        "Lore/Secrets/Secrets.md",
        &note("audience/players", "The cult.\n"),
    );
    let report = push(&paths, &api, &seed, false).expect("replace");
    assert_eq!(
        (report.replaced, report.refused, report.conflicts),
        (2, 0, 0),
        "{report:#?}"
    );
    let parent = pushed_id(&paths, "Lore/Secrets/Secrets.md");
    let new_cult = pushed_id(&paths, "Lore/Secrets/Cult.md");
    let cult_page = found(&api, &seed.wiki, &new_cult);
    assert_eq!(cult_page.entry.parent, parent);
    assert_eq!(cult_page.entry.readers, "all");
    let after = push(&paths, &api, &seed, false).expect("after");
    assert_eq!((after.changes(), after.conflicts), (0, 0), "{after:#?}");
}

/// Runs one of rpg-engine's local seed helpers (`sync:seed-edit` or
/// `sync:seed-settle`) as the seed's GM, or `None` when
/// `VULCAN_RPGENGINE_DIR` is not set.
fn seed_helper(seed: &Seed, script: &str, args: &[&str]) -> Option<()> {
    let dir = std::env::var("VULCAN_RPGENGINE_DIR").ok()?;
    let output = std::process::Command::new("mise")
        .current_dir(&dir)
        .args(["x", "node@24.22.1", "pnpm@12.11.2", "--", "pnpm"])
        .args(["--silent", "--filter", "@rpg/server", script])
        .args(args)
        .env("SYNC_SEED", &seed.line)
        .output()
        .expect("mise");
    assert!(
        output.status.success(),
        "{script} {args:?}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Some(())
}

#[test]
fn an_app_edit_conflicts_and_both_settles_are_followed() {
    let Some(seed) = seed() else {
        return;
    };
    if std::env::var("VULCAN_RPGENGINE_DIR").is_err() {
        eprintln!("VULCAN_RPGENGINE_DIR is not set; skipping");
        return;
    }
    let (_dir, paths) = vault();
    let note = |body: &str| format!("---\ntags: [audience/players]\n---\n{body}");
    write_note(&paths, "Lore/Duel.md", &note("The duel at dawn.\n"));
    let api = client(&seed, &seed.token);
    let first = push(&paths, &api, &seed, false).expect("push");
    assert_eq!(first.created, 1, "{first:#?}");
    let duel = pushed_id(&paths, "Lore/Duel.md");

    // An app edit, then a vault edit: a conflict, and the GM's text stays.
    seed_helper(
        &seed,
        "sync:seed-edit",
        &[&duel, "A GM rewrote the duel.\n"],
    )
    .expect("edit");
    write_note(
        &paths,
        "Lore/Duel.md",
        &note("The vault rewrote the duel.\n"),
    );
    let conflict = push(&paths, &api, &seed, false).expect("conflict");
    assert_eq!(conflict.conflicts, 1, "{conflict:#?}");
    assert_eq!(
        found(&api, &seed.wiki, &duel).markdown,
        "A GM rewrote the duel.\n"
    );
    let waiting = push(&paths, &api, &seed, false).expect("waiting");
    assert_eq!(waiting.conflicts, 1, "{waiting:#?}");

    // "Keep mine": the vault's version is declined until the note changes.
    seed_helper(&seed, "sync:seed-settle", &[&duel, "mine"]).expect("settle mine");
    let declined = push(&paths, &api, &seed, false).expect("declined");
    assert_eq!(
        (declined.skipped, declined.conflicts, declined.updated),
        (1, 0, 0),
        "{declined:#?}"
    );
    assert_eq!(
        found(&api, &seed.wiki, &duel).markdown,
        "A GM rewrote the duel.\n"
    );
    write_note(&paths, "Lore/Duel.md", &note("The vault tries again.\n"));
    let again = push(&paths, &api, &seed, false).expect("again");
    assert_eq!((again.updated, again.conflicts), (1, 0), "{again:#?}");
    assert_eq!(
        found(&api, &seed.wiki, &duel).markdown,
        "The vault tries again.\n"
    );

    // "Use the vault's": the next push goes through on the settled revision.
    seed_helper(&seed, "sync:seed-edit", &[&duel, "The GM again.\n"]).expect("edit");
    write_note(&paths, "Lore/Duel.md", &note("The vault's final word.\n"));
    let conflict = push(&paths, &api, &seed, false).expect("conflict");
    assert_eq!(conflict.conflicts, 1, "{conflict:#?}");
    seed_helper(&seed, "sync:seed-settle", &[&duel, "vault"]).expect("settle vault");
    let used = push(&paths, &api, &seed, false).expect("used");
    assert_eq!((used.updated, used.conflicts), (1, 0), "{used:#?}");
    assert_eq!(
        found(&api, &seed.wiki, &duel).markdown,
        "The vault's final word.\n"
    );
    let quiet = push(&paths, &api, &seed, false).expect("quiet");
    assert_eq!((quiet.changes(), quiet.conflicts), (0, 0), "{quiet:#?}");
}

#[test]
fn handing_a_conflicted_page_to_the_app_clears_its_conflict() {
    let Some(seed) = seed() else {
        return;
    };
    if std::env::var("VULCAN_RPGENGINE_DIR").is_err() {
        eprintln!("VULCAN_RPGENGINE_DIR is not set; skipping");
        return;
    }
    let (_dir, paths) = vault();
    let note = |body: &str| format!("---\ntags: [audience/players]\n---\n{body}");
    write_note(&paths, "Lore/Truce.md", &note("The truce holds.\n"));
    let api = client(&seed, &seed.token);
    let first = push(&paths, &api, &seed, false).expect("push");
    assert_eq!(first.created, 1, "{first:#?}");
    let truce = pushed_id(&paths, "Lore/Truce.md");
    seed_helper(
        &seed,
        "sync:seed-edit",
        &[&truce, "A GM broke the truce.\n"],
    )
    .expect("edit");
    write_note(
        &paths,
        "Lore/Truce.md",
        &note("The vault mends the truce.\n"),
    );
    let conflict = push(&paths, &api, &seed, false).expect("conflict");
    assert_eq!(conflict.conflicts, 1, "{conflict:#?}");

    // App leads clears the conflict (rpg-engine sends no `settled`): the
    // vault stops pushing the page and reports no conflict.
    seed_helper(&seed, "sync:seed-mode", &[&truce, "app"]).expect("mode app");
    let handed = push(&paths, &api, &seed, false).expect("handed");
    assert_eq!(
        (handed.conflicts, handed.updated, handed.skipped),
        (0, 0, 1),
        "{handed:#?}"
    );
    assert_eq!(
        found(&api, &seed.wiki, &truce).entry.mode.as_deref(),
        Some("app")
    );

    // Back to Vault leads: the note is sent again rather than held as the
    // old refusal, and the still differing app edit is a fresh conflict
    // that keeps the GM's text.
    seed_helper(&seed, "sync:seed-mode", &[&truce, "vault"]).expect("mode vault");
    let again = push(&paths, &api, &seed, false).expect("again");
    assert_eq!(again.conflicts, 1, "{again:#?}");
    assert_eq!(
        found(&api, &seed.wiki, &truce).markdown,
        "A GM broke the truce.\n"
    );
    // "Use the vault's" then settles it, and the vault's text lands.
    seed_helper(&seed, "sync:seed-settle", &[&truce, "vault"]).expect("settle vault");
    let used = push(&paths, &api, &seed, false).expect("used");
    assert_eq!((used.updated, used.conflicts), (1, 0), "{used:#?}");
    assert_eq!(
        found(&api, &seed.wiki, &truce).markdown,
        "The vault mends the truce.\n"
    );
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).expect("dir");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy");
        }
    }
}

/// A page's props as the token's class is served them.
fn served_props(seed: &Seed, token: &str, id: &str) -> serde_json::Value {
    let page: serde_json::Value = reqwest::blocking::Client::new()
        .get(format!(
            "{}/v2/sync/wikis/{}/pages/{id}",
            seed.url, seed.wiki
        ))
        .bearer_auth(token)
        .send()
        .expect("page")
        .json()
        .expect("page JSON");
    page["props"].clone()
}

#[test]
fn typed_notes_push_their_props_and_adopt_minted_ids() {
    let Some(seed) = seed() else {
        return;
    };
    let api = client(&seed, &seed.token);
    if seed.api_version != 2 || !announces(&api, "properties") {
        return;
    }
    let (dir, paths) = vault();
    let pack = std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../vulcan-core/tests/fixtures/wb_pack"
    ));
    for folder in ["_types", "_schema", "_worldbuilding"] {
        copy_tree(&pack.join(folder), &dir.path().join(folder));
    }
    write_note(
        &paths,
        "mdbase.yaml",
        "spec_version: \"0.3.0\"\nsettings:\n  types_folder: _types\n  explicit_type_keys: [type]\n  validation: warn\n",
    );
    let suffix = &vulcan_app::rpgengine::new_page_id()[24..];
    let provisional = format!("0193a000-0000-7000-8000-{suffix}");
    let name = format!("Hralf {suffix}");
    write_note(
        &paths,
        &format!("Lore/{name}.md"),
        &format!("---\nid: {provisional}\ntype: npc\nschema: 1\ncanon: table\nuniverse: aeth\nname: Hralf\ntags: [audience/players, lorebook/x]\nsummary: Ferryman\n---\nA ferryman.\n"),
    );
    let report = push(&paths, &api, &seed, false).expect("push");
    assert_eq!(report.created, 1, "{report:#?}");
    let path = format!("Lore/{name}.md");
    let id = pushed_id(&paths, &path);
    let props = served_props(&seed, &seed.token, &id);
    assert_eq!(props["summary"], "Ferryman", "{props}");
    assert_eq!(props["tags"], serde_json::json!(["audience/players"]));
    let held = props["id"].as_str().expect("entity id").to_string();
    let note = read(&paths, &path);
    assert!(note.contains(&format!("id: {held}")), "{note}");
    assert!(note.contains("lorebook/x"), "{note}");

    // Unchanged: nothing is sent. A changed summary goes against its hash.
    assert_eq!(push(&paths, &api, &seed, false).expect("push").unchanged, 1);
    write_note(&paths, &path, &note.replace("Ferryman", "Fährmann"));
    let report = push(&paths, &api, &seed, false).expect("push");
    assert_eq!(report.updated, 1, "{report:#?}");
    assert_eq!(served_props(&seed, &seed.token, &id)["summary"], "Fährmann");

    // A rename reaches rpg-engine as the note name.
    let renamed = format!("Lore/{name} (Fährmann).md");
    std::fs::rename(
        paths.vault_root().join(&path),
        paths.vault_root().join(&renamed),
    )
    .expect("rename");
    let report = push(&paths, &api, &seed, false).expect("push");
    assert_eq!(report.refused + report.conflicts, 0, "{report:#?}");
    let page: serde_json::Value = reqwest::blocking::Client::new()
        .get(format!(
            "{}/v2/sync/wikis/{}/pages/{id}",
            seed.url, seed.wiki
        ))
        .bearer_auth(&seed.token)
        .send()
        .expect("page")
        .json()
        .expect("page JSON");
    assert_eq!(page["note_name"], format!("{name} (Fährmann)"), "{page}");
}

#[test]
fn notes_pushed_with_props_are_pulled_back_byte_for_byte() {
    let Some(seed) = seed() else {
        return;
    };
    let api = client(&seed, &seed.token);
    if seed.api_version != 2 || !announces(&api, "properties") {
        return;
    }
    let (_dir, paths) = vault();
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos()
        % 1_000_000_007;
    let status = format!("Status {suffix}");
    let prep = format!("Prep {suffix}");
    let status_text = format!(
        "---\nkind: status\ncanon: table\nsee: \"[[{prep}]]\"\ntags:\n  - audience/players\n---\n\nWhere things stand.\n"
    );
    // A body-only audience tag is written (`allow: ["literal.tag"]`) and
    // kept escaped (`\#audience/gm`): pulled, the note keeps its audience in
    // frontmatter (RFC 0001 §4.5; IX-7 covers frontmatter).
    let prep_text = "---\nkind: prep\n---\n\nNext time. #audience/gm\n".to_string();
    let prep_pulled =
        "---\nkind: prep\ntags:\n  - audience/gm\n---\n\nNext time. \\#audience/gm\n".to_string();
    write_note(&paths, &format!("Lore/{status}.md"), &status_text);
    write_note(&paths, &format!("Lore/{prep}.md"), &prep_text);
    let report = push(&paths, &api, &seed, false).expect("push");
    assert_eq!((report.created, report.refused), (2, 0), "{report:#?}");
    let (_reader_dir, reader) = vault();
    let pulled = pull(&reader, &api, &seed.wiki, false);
    let ids = vulcan_app::rpgengine::pulled_page_paths(&reader, "seed").expect("pull state");
    for (name, text) in [(&status, &status_text), (&prep, &prep_pulled)] {
        let id = pushed_id(&paths, &format!("Lore/{name}.md"));
        let path = ids
            .get(&id)
            .unwrap_or_else(|| panic!("{name} not pulled: {pulled:#?}"));
        assert_eq!(&read(&reader, path), text, "{name}");
    }
}

#[test]
fn a_pull_reports_note_names_back_for_pages_the_app_leads() {
    let Some(seed) = seed() else {
        return;
    };
    let api = client(&seed, &seed.token);
    if seed.api_version != 2 || !announces(&api, "properties") {
        return;
    }
    if std::env::var("VULCAN_RPGENGINE_DIR").is_err() {
        eprintln!("VULCAN_RPGENGINE_DIR is not set; skipping");
        return;
    }
    let (_dir, paths) = vault();
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos()
        % 1_000_000_007;
    let ferryman = format!("Ferryman {suffix}");
    write_note(
        &paths,
        &format!("Lore/{ferryman}.md"),
        "---\ntags:\n  - audience/players\n---\n\nRows the ferry.\n",
    );
    let report = push(&paths, &api, &seed, false).expect("push");
    assert_eq!(report.created, 1, "{report:#?}");
    let id = pushed_id(&paths, &format!("Lore/{ferryman}.md"));
    // Handed to the app, the page keeps its props; a name no file can
    // carry stands in for one the app's side set.
    seed_helper(&seed, "sync:seed-mode", &[&id, "app"]).expect("mode app");
    let page = found(&api, &seed.wiki, &id);
    let odd = format!("Odd/Name {suffix}");
    let renamed = api
        .set_note_name(
            &seed.wiki,
            &id,
            &odd,
            page.entry.note_name.as_deref(),
            &page.entry.rev,
        )
        .expect("set note name");
    assert!(matches!(renamed, WriteResult::Written(_)), "{renamed:?}");

    let (_reader_dir, reader) = vault();
    let pulled = pull(&reader, &api, &seed.wiki, false);
    let ids = vulcan_app::rpgengine::pulled_page_paths(&reader, "seed").expect("pull state");
    let fixed = format!("Odd_Name {suffix}");
    assert!(
        ids.get(&id)
            .is_some_and(|path| path.ends_with(&format!("/{fixed}.md"))),
        "{:?} {pulled:#?}",
        ids.get(&id)
    );
    assert!(pulled.note_names >= 1, "{pulled:#?}");
    assert_eq!(
        found(&api, &seed.wiki, &id).entry.note_name.as_deref(),
        Some(fixed.as_str())
    );
    let again = pull(&reader, &api, &seed.wiki, false);
    assert!(
        !again
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.page == id),
        "{again:#?}"
    );
}
