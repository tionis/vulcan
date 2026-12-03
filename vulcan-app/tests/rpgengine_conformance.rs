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
//! The test writes synthetic pages through the app's own actions with the
//! seed's GM device token, then pulls them with the GM route's and the
//! players route's integration tokens.
#![cfg(feature = "web")]

use std::time::{SystemTime, UNIX_EPOCH};
use vulcan_app::rpgengine::{
    pull_rpgengine, HttpRpgEngineClient, RpgEngineApi, RpgEngineClientOptions, RpgMissingPolicy,
    RpgPullAuthority, RpgPullReport, RpgPullRequest,
};
use vulcan_core::VaultPaths;

struct Seed {
    url: String,
    wiki: String,
    campaign: String,
    people: String,
    gm_shelf: String,
    token: String,
    players_token: String,
    gm_token: String,
}

fn seed() -> Option<Seed> {
    let line = std::env::var("VULCAN_RPGENGINE_SEED").ok()?;
    let value: serde_json::Value = serde_json::from_str(&line).expect("the seed's JSON line");
    let field = |value: &serde_json::Value, name: &str| {
        value[name]
            .as_str()
            .unwrap_or_else(|| panic!("seed line lacks `{name}`"))
            .to_string()
    };
    Some(Seed {
        url: field(&value, "url"),
        wiki: field(&value, "wiki"),
        campaign: field(&value, "campaign"),
        people: field(&value["shelves"], "people"),
        gm_shelf: field(&value["shelves"], "gm"),
        token: field(&value, "token"),
        players_token: field(&value, "players_token"),
        gm_token: field(&value, "gm_token"),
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
        RpgEngineClientOptions::default(),
    )
    .expect("client")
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
