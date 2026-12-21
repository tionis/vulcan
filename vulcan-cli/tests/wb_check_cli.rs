//! `vulcan wb check` over the worldbuilding pack and the Chronicles pilot
//! (`vulcan-core/tests/fixtures/wb_pack`).

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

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
        ],
    );
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("players view"), "{out}");
    assert!(out.contains("main: within Midgard, Yggdrasil"), "{out}");
    assert!(
        out.contains("Jolrog der Befreier [j1] (subject, table, truth)"),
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
    assert!(
        out.contains("from 550: Gerücht [c1] (subject, table, claim, by Odin)"),
        "{out}"
    );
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
    assert_eq!(
        table["sls"],
        serde_json::json!(["pilot/Baalthasar (Ideen).md"])
    );
    assert_eq!(table["result"]["answer"]["value"], "active", "{table}");
}
