//! `vulcan wb check` over the worldbuilding pack and the Chronicles pilot
//! (`vulcan-core/tests/fixtures/wb_pack`).

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;
use vulcan_test_support::user_dir_env;

fn fixture() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../vulcan-core/tests/fixtures/wb_pack"
    ))
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn vault() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for folder in ["_types", "_schema", "_worldbuilding"] {
        copy_tree(&fixture().join(folder), &dir.path().join(folder));
    }
    copy_tree(&fixture().join("notes/pilot"), &dir.path().join("pilot"));
    fs::write(
        dir.path().join("mdbase.yaml"),
        "spec_version: \"0.3.0\"\nsettings:\n  types_folder: _types\n  explicit_type_keys: [type]\n  validation: error\n",
    )
    .unwrap();
    dir
}

fn check(root: &Path, args: &[&str]) -> (Option<i32>, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_vulcan"))
        .envs(user_dir_env())
        .arg("--root")
        .arg(root)
        .args(["--output", "json", "wb", "check"])
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let first = stdout.lines().next().unwrap_or_default();
    (
        output.status.code(),
        serde_json::from_str(first).unwrap_or(Value::Null),
    )
}

#[test]
fn the_pilot_passes_and_a_bad_note_fails() {
    let vault = vault();
    let (code, report) = check(vault.path(), &[]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["valid"], true);
    assert_eq!(report["notes"], 38);
    assert_eq!(report["pack"], "1.0.0-draft.2");

    fs::write(
        vault.path().join("pilot/Neu.md"),
        "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/players\nplot_hooks:\n  - x\n---\n",
    )
    .unwrap();
    let (code, report) = check(vault.path(), &["pilot/Neu.md"]);
    assert_eq!(code, Some(2), "{report}");
    assert_eq!(report["valid"], false);
    assert_eq!(report["notes"], 1);
    let diagnostics = report["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1, "{report}");
    assert_eq!(diagnostics[0]["code"], "audience.gmOnlyKey");
    assert_eq!(diagnostics[0]["at"], "plot_hooks");
}

#[test]
fn a_collection_without_the_pack_is_refused() {
    let vault = vault();
    fs::remove_dir_all(vault.path().join("_worldbuilding")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_vulcan"))
        .envs(user_dir_env())
        .arg("--root")
        .arg(vault.path())
        .args(["wb", "check"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not a worldbuilding collection"),
        "{stderr}"
    );
}

fn vulcan(root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_vulcan"))
        .envs(user_dir_env())
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    let mut text = String::from_utf8(output.stdout).unwrap();
    text.push_str(&String::from_utf8(output.stderr).unwrap());
    (output.status.code(), text)
}

#[test]
fn explain_answers_with_its_sources() {
    let dir = vault();
    let (code, out) = vulcan(
        dir.path(),
        &[
            "--output",
            "json",
            "wb",
            "explain",
            "Baalthasar",
            "--at",
            "500 n. A.",
        ],
    );
    assert_eq!(code, Some(0), "{out}");
    let json: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(json["path"], "pilot/Baalthasar.md");
    assert_eq!(json["timeline"], "Yggdrasil – Zeitlinie");
    assert_eq!(json["view"]["audience"], "gm");
    assert_eq!(json["result"]["answer"]["status"], "yes");
    assert_eq!(json["result"]["sources"][0]["note"], "Baalthasar");

    let (code, out) = vulcan(
        dir.path(),
        &[
            "wb",
            "explain",
            "Jolrog der Befreier",
            "--op",
            "position",
            "--at",
            "700",
            "--players",
            "--lang",
            "en",
        ],
    );
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("players view"), "{out}");
    assert!(out.contains("main: within Midgard, Yggdrasil"), "{out}");
    // Layer, canon and stance as the pack's labels (labels.yaml, C44).
    assert!(
        out.contains("Jolrog der Befreier [j1] (public, table canon, truth)"),
        "{out}"
    );
    // The trace: one line per item, why it closed and its outcome.
    assert!(
        out.contains("trace:\n  ● main: Jolrog der Befreier [j1]"),
        "{out}"
    );
}

#[test]
fn explain_lists_claims_and_refuses_unknown_notes() {
    let dir = vault();
    fs::write(
        dir.path().join("pilot/Gerücht.md"),
        "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/players\nworld: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: exact, t: 600}\n  claims:\n    - from: {kind: exact, t: 550}\n      stance: claim\n      by: \"[[Odin]]\"\n      key: c1\n---\n",
    )
    .unwrap();
    let (code, out) = vulcan(dir.path(), &["wb", "explain", "Gerücht", "--at", "620"]);
    assert_eq!(code, Some(0), "{out}");
    // Labels in the universe's content_lang (the pilot's is `de`).
    assert!(out.starts_with("pilot/Gerücht.md exists at 620"), "{out}");
    assert!(out.contains("\n  ja\n"), "{out}");
    assert!(
        out.contains("from 550: Gerücht [c1] (Öffentlich, Tischkanon, Behauptung: Odin)"),
        "{out}"
    );
    assert!(out.contains("trace:\n  from: 600, Gerücht"), "{out}");
    let (code, out) = vulcan(dir.path(), &["wb", "explain", "Niemand", "--at", "620"]);
    assert_ne!(code, Some(0));
    assert!(out.contains("no note `Niemand` in the collection"), "{out}");
}

#[test]
fn a_profile_that_hides_gm_notes_gets_the_players_view() {
    let dir = vault();
    fs::write(
        dir.path().join("pilot/Baalthasar (SL).md"),
        "---\ntype: npc-sl\nschema: 1\ncanon: personal\ntags:\n  - audience/gm\nabout: \"[[Baalthasar]]\"\nstates:\n  - status: dead\n    from: {kind: exact, t: 900}\n    key: s1\n---\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join(".vulcan")).unwrap();
    fs::write(
        dir.path().join(".vulcan/config.local.toml"),
        "[permissions.profiles.table]\nread = { allow = [\"folder:**\"], deny = [\"tag:audience/gm\"] }\n",
    )
    .unwrap();
    let explain = |profile: &[&str]| {
        let mut args = profile.to_vec();
        args.extend([
            "--output",
            "json",
            "wb",
            "explain",
            "Baalthasar",
            "--op",
            "value",
            "--at",
            "950",
        ]);
        let (code, out) = vulcan(dir.path(), &args);
        assert_eq!(code, Some(0), "{out}");
        serde_json::from_str::<Value>(out.lines().next().unwrap()).unwrap()
    };
    let gm = explain(&[]);
    assert_eq!(gm["view"]["audience"], "gm");
    assert_eq!(gm["result"]["answer"]["value"], "dead", "{gm}");
    // The tag deny keeps the SL note out, and the view follows.
    let table = explain(&["--permissions", "table"]);
    assert_eq!(table["view"]["audience"], "players", "{table}");
    // SL notes are no player-visible notes: the players' view drops them.
    assert_eq!(table["sls"], serde_json::json!([]));
    assert_eq!(table["result"]["answer"]["value"], "active", "{table}");
}

const PEOPLE_BASE: &str = "filters:\n  and:\n    - file.inFolder(\"pilot\")\nviews:\n  - type: table\n    name: Personen\n    filters:\n      and:\n        - 'type == \"npc\"'\n    order:\n      - file.name\n      - status\n";

/// The pilot with a base over its people, one GM-only person and an index.
fn people_vault() -> tempfile::TempDir {
    let dir = vault();
    fs::write(dir.path().join("Leute.base"), PEOPLE_BASE).unwrap();
    fs::write(
        dir.path().join("pilot/Verborgen.md"),
        "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/gm\nworld: \"[[Yggdrasil]]\"\nstatus: active\n---\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("pilot/Vorbereitet.md"),
        "---\ntype: npc\nschema: 1\ncanon: table\ngm_status: prepared\nuniverse: Chronicles\ntags:\n  - audience/players\nworld: \"[[Yggdrasil]]\"\n---\n",
    )
    .unwrap();
    let (code, out) = vulcan(dir.path(), &["init"]);
    assert_eq!(code, Some(0), "{out}");
    dir
}

fn eval_json(root: &Path, args: &[&str]) -> Value {
    let mut all = vec!["--output", "json", "bases", "eval", "Leute.base"];
    all.extend(args);
    let (code, out) = vulcan(root, &all);
    assert_eq!(code, Some(0), "{out}");
    serde_json::from_str(out.lines().find(|line| line.starts_with('{')).unwrap()).unwrap()
}

fn row<'r>(report: &'r Value, path: &str) -> Option<&'r Value> {
    report["views"][0]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["document_path"] == path)
}

#[test]
fn bases_eval_adds_the_worldbuilding_answers() {
    let dir = people_vault();
    let timeline = ["--timeline", "Yggdrasil – Zeitlinie"];
    let report = eval_json(dir.path(), &timeline);
    assert_eq!(
        report["wb"]["timeline"], "Yggdrasil – Zeitlinie",
        "{report}"
    );
    assert_eq!(
        report["wb"]["at"],
        serde_json::json!({"kind": "approx", "t": 1000})
    );
    assert_eq!(report["wb"]["view"]["audience"], "gm");
    let baalthasar = &row(&report, "pilot/Baalthasar.md").unwrap()["wb"];
    assert_eq!(baalthasar["exists"]["status"], "yes", "{baalthasar}");
    assert_eq!(baalthasar["sort"]["value"]["core"], 280);
    assert_eq!(baalthasar["values"]["status"]["value"], "active");
    assert!(
        row(&report, "pilot/Verborgen.md").is_some(),
        "the GM sees it"
    );

    // The players' view leaves out what players may not see.
    let players = eval_json(
        dir.path(),
        &["--timeline", "Yggdrasil – Zeitlinie", "--players"],
    );
    assert_eq!(players["wb"]["view"]["audience"], "players");
    assert!(row(&players, "pilot/Verborgen.md").is_none(), "{players}");
    // Prepared for the table, though tagged for players (spec 8.4).
    assert!(row(&report, "pilot/Vorbereitet.md").is_some());
    assert!(row(&players, "pilot/Vorbereitet.md").is_none());
    assert!(row(&players, "pilot/Baalthasar.md").is_some());

    // Human output adds the flat columns.
    let (code, out) = vulcan(
        dir.path(),
        &[
            "bases",
            "eval",
            "Leute.base",
            "--timeline",
            "Yggdrasil – Zeitlinie",
            "--at",
            "700",
        ],
    );
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("| wb.exists | wb.within | wb.sort |"), "{out}");
    assert!(
        out.contains("| Thaulmar | active | yes | Laselion | 600 |"),
        "{out}"
    );

    // CSV carries the flat columns, JSONL the full object.
    let csv = dir.path().join("out.csv");
    let jsonl = dir.path().join("out.jsonl");
    for (format, path) in [("csv", &csv), ("jsonl", &jsonl)] {
        let (code, out) = vulcan(
            dir.path(),
            &[
                "bases",
                "eval",
                "Leute.base",
                "--timeline",
                "Yggdrasil – Zeitlinie",
                "--export",
                format,
                "--export-path",
                path.to_str().unwrap(),
            ],
        );
        assert_eq!(code, Some(0), "{out}");
    }
    let csv = fs::read_to_string(csv).unwrap();
    assert!(csv.lines().next().unwrap().contains("wb.exists"), "{csv}");
    assert!(!csv.lines().next().unwrap().contains(",wb,"), "{csv}");
    let first: Value =
        serde_json::from_str(fs::read_to_string(jsonl).unwrap().lines().next().unwrap()).unwrap();
    assert!(first["wb"]["exists"].is_object(), "{first}");

    // Without options a missing present is a warning, not a failure.
    let (code, out) = vulcan(dir.path(), &["bases", "eval", "Leute.base"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("worldbuilding answers left out"), "{out}");
    assert!(!out.contains("wb.exists"), "{out}");
    // With one, it refuses.
    let (code, out) = vulcan(dir.path(), &["bases", "eval", "Leute.base", "--players"]);
    assert_ne!(code, Some(0));
    assert!(out.contains("has no `present`"), "{out}");
}

#[test]
fn bases_eval_follows_the_profile_and_leaves_other_vaults_alone() {
    let dir = people_vault();
    fs::write(
        dir.path().join(".vulcan/config.local.toml"),
        "[permissions.profiles.table]\nread = { allow = [\"folder:**\"], deny = [\"tag:audience/gm\"] }\n",
    )
    .unwrap();
    let report = eval_json(
        dir.path(),
        &[
            "--permissions",
            "table",
            "--timeline",
            "Yggdrasil – Zeitlinie",
        ],
    );
    assert_eq!(report["wb"]["view"]["audience"], "players", "{report}");
    assert!(row(&report, "pilot/Verborgen.md").is_none());

    // A vault without the model: rows unchanged, options refused.
    let plain = tempfile::tempdir().unwrap();
    fs::write(plain.path().join("A.md"), "---\nstatus: active\n---\n").unwrap();
    fs::write(
        plain.path().join("Leute.base"),
        "views:\n  - type: table\n    name: Alle\n    order:\n      - file.name\n",
    )
    .unwrap();
    let (code, out) = vulcan(plain.path(), &["init"]);
    assert_eq!(code, Some(0), "{out}");
    let report = eval_json(plain.path(), &[]);
    assert!(report.get("wb").is_none(), "{report}");
    assert!(row(&report, "A.md").unwrap().get("wb").is_none());
    let (code, out) = vulcan(plain.path(), &["bases", "eval", "Leute.base", "--at", "5"]);
    assert_ne!(code, Some(0));
    assert!(out.contains("need a worldbuilding collection"), "{out}");
}

#[test]
fn refresh_writes_missing_and_stale_sort_numbers() {
    let vault = vault();
    let stale = vault.path().join("pilot/ERA-70 – Kontaktzeitalter.md");
    let missing = vault.path().join("pilot/ERA-60 – Stabilitätszeitalter.md");
    let source = fs::read_to_string(&stale).unwrap();
    fs::write(
        &stale,
        source.replace("sort_derived: 1000", "sort_derived: 7"),
    )
    .unwrap();
    let source = fs::read_to_string(&missing).unwrap();
    fs::write(&missing, source.replace("    sort_derived: 1000\n", "")).unwrap();
    let stale_before = fs::read_to_string(&stale).unwrap();

    let (_, report) = check(vault.path(), &[]);
    let codes: Vec<&str> = report["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|diagnostic| diagnostic["code"].as_str())
        .collect();
    assert_eq!(codes, ["time.staleSortDerived"], "{report}");

    let (code, out) = vulcan(
        vault.path(),
        &["--output", "json", "wb", "refresh", "--dry-run"],
    );
    assert_eq!(code, Some(0), "{out}");
    let report: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(report["dry_run"], true);
    let changes = report["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2, "{report}");
    assert_eq!(changes[0]["path"], "pilot/ERA-60 – Stabilitätszeitalter.md");
    assert_eq!(changes[0]["at"], "span.to");
    assert_eq!(changes[0]["before"], Value::Null);
    assert_eq!(changes[0]["after"], 1000.0);
    assert_eq!(changes[1]["at"], "span.from");
    assert_eq!(changes[1]["before"], 7.0);
    assert_eq!(fs::read_to_string(&stale).unwrap(), stale_before);

    let (code, out) = vulcan(
        vault.path(),
        &["--output", "json", "wb", "refresh", "--no-commit"],
    );
    assert_eq!(code, Some(0), "{out}");
    let written = fs::read_to_string(&stale).unwrap();
    assert_eq!(
        written,
        stale_before.replace("sort_derived: 7", "sort_derived: 1000")
    );
    assert!(fs::read_to_string(&missing)
        .unwrap()
        .contains("    sort_derived: 1000\n"));
    let (code, report) = check(vault.path(), &[]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["warnings"], 0, "{report}");

    let (_, out) = vulcan(vault.path(), &["--output", "json", "wb", "refresh"]);
    let report: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(report["changes"], Value::Array(Vec::new()), "{report}");
}

#[test]
fn player_bases_that_read_gm_notes_are_linted() {
    let vault = vault();
    fs::write(
        vault.path().join("pilot/Verborgen.md"),
        "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/gm\nworld: \"[[Yggdrasil]]\"\nstatus: active\n---\n",
    )
    .unwrap();
    let bases = [
        (
            "Spieler.base",
            "filters:\n  and:\n    - file.hasTag(\"audience/players\")\nformulas:\n  secret: 'link(\"Verborgen\").asFile().properties.status'\n  count: 'file.backlinks.length'\n  own: 'file.name'\nviews:\n  - type: table\n    name: Alle\n",
        ),
        (
            "Gesperrt.base",
            "audience_mode_lock: players\nfilters:\n  and:\n    - file.inFolder(\"pilot\")\nviews:\n  - type: table\n    name: Alle\n",
        ),
        (
            "Ansichten.base",
            "formulas:\n  shown: 'file.inlinks.length'\n  hidden: 'file.inlinks.length'\nviews:\n  - type: table\n    name: Spieler\n    filters:\n      and:\n        - file.hasTag(\"audience/players\")\n        - '\"[[Verborgen]]\" != file.name'\n    order:\n      - formula.shown\n  - type: table\n    name: SL\n    order:\n      - formula.hidden\n",
        ),
        (
            "Oder.base",
            "filters:\n  or:\n    - file.hasTag(\"audience/players\")\n    - file.hasTag(\"audience/gm\")\nformulas:\n  count: 'file.backlinks.length'\nviews:\n  - type: table\n    name: Alle\n",
        ),
    ];
    for (name, source) in bases {
        fs::write(vault.path().join(name), source).unwrap();
    }
    let (code, report) = check(vault.path(), &[]);
    assert_eq!(code, Some(0), "{report}");
    let found: Vec<(String, String)> = report["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|diagnostic| diagnostic["code"] == "history.playerBase")
        .map(|diagnostic| {
            (
                diagnostic["path"].as_str().unwrap().to_string(),
                diagnostic["at"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let expected = [
        ("Ansichten.base", "formulas.shown"),
        ("Ansichten.base", "views[0].filters"),
        ("Gesperrt.base", "filters"),
        ("Spieler.base", "formulas.count"),
        ("Spieler.base", "formulas.secret"),
    ];
    assert_eq!(
        found,
        expected
            .iter()
            .map(|(path, at)| ((*path).to_string(), (*at).to_string()))
            .collect::<Vec<_>>(),
        "{report}"
    );
    let (_, one) = check(vault.path(), &["Spieler.base"]);
    assert_eq!(one["warnings"], 2, "{one}");
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

#[test]
fn since_reports_agent_writes_and_frozen_codes() {
    let vault = vault();
    let root = vault.path();
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(
        root.join(".vulcan/config.toml"),
        "[permissions.profiles.worldbuilder]\nagent = true\n\n[permissions.profiles.helper]\n",
    )
    .unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);

    // An agent creates a table note without cites.
    fs::write(
        root.join("pilot/Neu.md"),
        "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/gm\nworld: \"[[Yggdrasil]]\"\n---\n",
    )
    .unwrap();
    git(root, &["add", "-A"]);
    git(
        root,
        &[
            "commit",
            "-q",
            "-m",
            "note create\n\nVulcan-MCP-Profile: worldbuilder",
        ],
    );
    // A profile not marked as an agent's writes the same: not flagged.
    fs::write(
        root.join("pilot/Neu2.md"),
        "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/gm\nworld: \"[[Yggdrasil]]\"\n---\n",
    )
    .unwrap();
    git(root, &["add", "-A"]);
    git(
        root,
        &[
            "commit",
            "-q",
            "-m",
            "note create\n\nVulcan-MCP-Profile: helper",
        ],
    );
    // A frozen era code renamed in the working tree.
    let era = root.join("pilot/ERA-70 – Kontaktzeitalter.md");
    let source = fs::read_to_string(&era).unwrap();
    fs::write(&era, source.replace("code: ERA-70", "code: ERA-71")).unwrap();

    let (_, report) = check(root, &["--since", &base]);
    let found: Vec<(String, String, String)> = report["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|diagnostic| {
            diagnostic["code"]
                .as_str()
                .is_some_and(|code| code.starts_with("history."))
        })
        .map(|diagnostic| {
            (
                diagnostic["code"].as_str().unwrap().to_string(),
                diagnostic["path"].as_str().unwrap().to_string(),
                diagnostic["at"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let expected = [
        (
            "history.frozenCode",
            "pilot/ERA-70 – Kontaktzeitalter.md",
            "code",
        ),
        ("history.canonRaised", "pilot/Neu.md", "canon"),
        ("history.uncited", "pilot/Neu.md", "cites"),
    ];
    assert_eq!(
        found,
        expected
            .iter()
            .map(|(code, path, at)| ((*code).to_string(), (*path).to_string(), (*at).to_string()))
            .collect::<Vec<_>>(),
        "{report}"
    );
    // Without --since there is no history.
    let (_, plain) = check(root, &[]);
    assert!(
        !plain.to_string().contains("history.canonRaised"),
        "{plain}"
    );
    let (code, out) = vulcan(root, &["wb", "check", "--since", "nonsense"]);
    assert_ne!(code, Some(0), "{out}");
}

#[test]
fn vulcan_writes_refresh_sort_numbers_in_the_notes_they_write() {
    let vault = vault();
    let note = vault.path().join("pilot/ERA-70 – Kontaktzeitalter.md");
    let before = fs::read_to_string(&note).unwrap();
    let (code, out) = vulcan(
        vault.path(),
        &[
            "--output",
            "json",
            "note",
            "patch",
            "pilot/ERA-70 – Kontaktzeitalter.md",
            "--find",
            "sort_derived: 1000",
            "--replace",
            "sort_derived: 7",
            "--no-commit",
        ],
    );
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(fs::read_to_string(&note).unwrap(), before);
    let (code, report) = check(vault.path(), &[]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["warnings"], 0, "{report}");
}
