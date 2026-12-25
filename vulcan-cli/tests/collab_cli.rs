//! `vulcan web collab recoveries` and the co-editing section of `vulcan
//! doctor`.

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;
use vulcan_app::collab::log::{CollabStore, EpochState, Unflushed};
use vulcan_app::collab::recovery::RecoveryRecord;

fn vulcan() -> Command {
    Command::cargo_bin("vulcan").expect("binary should build")
}

fn json(assert: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&assert.get_output().stdout).expect("JSON output")
}

fn vault(config: &str) -> (TempDir, CollabStore) {
    let vault = TempDir::new().expect("temp dir");
    std::fs::create_dir_all(vault.path().join(".vulcan")).expect("vulcan dir");
    std::fs::write(vault.path().join(".vulcan/config.toml"), config).expect("config");
    let store = CollabStore::open(&vulcan_core::VaultPaths::new(vault.path())).expect("store");
    (vault, store)
}

#[test]
#[allow(clippy::too_many_lines)]
fn recoveries_are_listed_restored_and_discarded() {
    let (vault, store) = vault("");
    let root = vault.path().to_str().expect("utf-8 path");
    vulcan()
        .args(["--root", root, "web", "collab", "recoveries"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No recovery records."));

    let orphan = RecoveryRecord::new(
        "Plan.md",
        "E1",
        "# Plan\nkept\n".into(),
        vec!["ada".into()],
        "orphaned",
    );
    orphan.save(&store).expect("save");
    let mut unflushed =
        RecoveryRecord::new("Other.md", "E2", "other\n".into(), Vec::new(), "unflushed");
    // Listings sort by creation time, then id; ULIDs made in the same millisecond
    // are not ordered, so keep the two records apart.
    unflushed.created_ms = orphan.created_ms + 1;
    unflushed.save(&store).expect("save");

    let listed = json(
        &vulcan()
            .args([
                "--root",
                root,
                "--output",
                "json",
                "web",
                "collab",
                "recoveries",
            ])
            .assert()
            .success(),
    );
    let ids: Vec<&str> = listed
        .as_array()
        .expect("a list")
        .iter()
        .map(|record| record["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [orphan.id.as_str(), unflushed.id.as_str()]);
    assert_eq!(listed[0]["path"], "Plan.md");
    assert_eq!(listed[0]["reason"], "orphaned");
    assert_eq!(listed[0]["bytes"], 12);
    assert!(listed[0].get("text").is_none(), "listings omit the text");

    let report = json(
        &vulcan()
            .args(["--root", root, "--output", "json", "doctor"])
            .assert()
            .success(),
    );
    assert_eq!(report["summary"]["collab"], 2);
    assert_eq!(report["collab"][0]["code"], "collab-recovery");
    vulcan()
        .args(["--root", root, "doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Web co-editing"))
        .stdout(predicate::str::contains(format!(
            "vulcan web collab recoveries --restore {}",
            orphan.id
        )));

    // A dry run writes nothing; then the text goes to its free path.
    let dry = json(
        &vulcan()
            .args([
                "--root",
                root,
                "--output",
                "json",
                "web",
                "collab",
                "recoveries",
                "--restore",
                &orphan.id,
                "--dry-run",
            ])
            .assert()
            .success(),
    );
    assert_eq!(dry["path"], "Plan.md");
    assert_eq!(dry["dry_run"], true);
    assert!(!vault.path().join("Plan.md").exists());
    vulcan()
        .args([
            "--root",
            root,
            "web",
            "collab",
            "recoveries",
            "--restore",
            &orphan.id,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Restored recovery record"));
    assert_eq!(
        std::fs::read_to_string(vault.path().join("Plan.md")).expect("restored"),
        "# Plan\nkept\n"
    );

    vulcan()
        .args([
            "--root",
            root,
            "web",
            "collab",
            "recoveries",
            "--discard",
            &unflushed.id,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Discarded recovery record"));
    vulcan()
        .args([
            "--root",
            root,
            "web",
            "collab",
            "recoveries",
            "--discard",
            &unflushed.id,
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no recovery record"));
    let report = json(
        &vulcan()
            .args(["--root", root, "--output", "json", "doctor"])
            .assert()
            .success(),
    );
    assert!(report.get("collab").is_none(), "{report}");
}

#[test]
fn a_profile_sees_and_touches_only_records_of_notes_it_may_read_and_write() {
    let (vault, store) = vault("");
    // Defined in the local configuration, so it may bound this device.
    std::fs::write(
        vault.path().join(".vulcan/config.local.toml"),
        "[permissions.profiles.guest]\nread = { allow = [\"folder:Public/**\"] }\nwrite = \"none\"\n",
    )
    .expect("local config");
    let root = vault.path().to_str().expect("utf-8 path");
    let public = RecoveryRecord::new("Public/A.md", "E1", "a\n".into(), Vec::new(), "orphaned");
    public.save(&store).expect("save");
    let private = RecoveryRecord::new("Secret.md", "E2", "s\n".into(), Vec::new(), "orphaned");
    private.save(&store).expect("save");
    let listed = json(
        &vulcan()
            .args([
                "--root",
                root,
                "--permissions",
                "guest",
                "--output",
                "json",
                "web",
                "collab",
                "recoveries",
            ])
            .assert()
            .success(),
    );
    assert_eq!(listed.as_array().expect("a list").len(), 1);
    assert_eq!(listed[0]["path"], "Public/A.md");
    vulcan()
        .args([
            "--root",
            root,
            "--permissions",
            "guest",
            "web",
            "collab",
            "recoveries",
            "--discard",
            &public.id,
        ])
        .assert()
        .failure();
    assert!(store
        .recovery_dir()
        .join(format!("{}.json", public.id))
        .exists());
}

#[test]
fn doctor_names_unsaved_documents_and_unreadable_logs() {
    let (vault, store) = vault("");
    let root = vault.path().to_str().expect("utf-8 path");
    store
        .update_index(|index| {
            index.set("Plan.md", "E1", EpochState::Live, 1);
            index.set_unflushed(
                "E1",
                Some(&Unflushed {
                    reason: "mdbase refused the write".into(),
                    since_ms: 1,
                }),
            );
        })
        .expect("index");
    std::fs::create_dir_all(store.broken_dir()).expect("broken dir");
    std::fs::write(store.broken_dir().join("E9.ylog"), b"junk").expect("broken log");
    let report = json(
        &vulcan()
            .args(["--root", root, "--output", "json", "doctor"])
            .assert()
            .success(),
    );
    let codes: Vec<&str> = report["collab"]
        .as_array()
        .expect("collab section")
        .iter()
        .map(|issue| issue["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["collab-unflushed", "collab-recovery-failed"]);
    assert_eq!(report["collab"][0]["document_path"], "Plan.md");
    assert!(report["collab"][0]["message"]
        .as_str()
        .unwrap()
        .contains("mdbase refused the write"));
    vulcan()
        .args(["--root", root, "doctor", "--fail-on-issues"])
        .assert()
        .failure();
}
