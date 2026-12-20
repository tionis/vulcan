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
