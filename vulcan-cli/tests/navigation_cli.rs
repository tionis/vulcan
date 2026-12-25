//! `vulcan navigation`: generated folder-note navigation in Waypoint's format.

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn vulcan(vault: &Path) -> Command {
    let mut command = Command::cargo_bin("vulcan").expect("binary should build");
    command.arg("--root").arg(vault);
    command
}

fn json(assert: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&assert.get_output().stdout).expect("JSON output")
}

fn write(vault: &Path, path: &str, contents: &str) {
    let path = vault.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(path, contents).expect("write");
}

fn read(vault: &Path, path: &str) -> String {
    fs::read_to_string(vault.join(path)).expect("read")
}

fn scan(vault: &Path) {
    fs::create_dir_all(vault.join(".vulcan")).expect(".vulcan");
    vulcan(vault).args(["scan", "--full"]).assert().success();
}

/// A vault with a waypoint in `Projects`, a nested waypoint in
/// `Projects/Client`, and a landmark in `Projects/Ideas`.
fn fixture() -> TempDir {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    write(
        vault,
        "Projects/Projects.md",
        "---\ntags: [hub]\n---\n# Projects\n\nIntro text.  \n%% Waypoint %%\nAfter the list.\n",
    );
    write(vault, "Projects/Plan 10.md", "# Plan 10\n");
    write(vault, "Projects/Plan 2.md", "# Plan 2\n");
    write(vault, "Projects/Client/Client.md", "%% Waypoint %%\n");
    write(vault, "Projects/Client/Kickoff.md", "# Kickoff\n");
    write(vault, "Projects/Ideas/Ideas.md", "> %% Landmark %%\n");
    write(vault, "Projects/Ideas/Spark.md", "# Spark\n");
    write(vault, "Projects/Ideas/sketch.png", "png");
    scan(vault);
    temp
}

#[test]
fn plan_reconcile_and_dry_run_preserve_everything_outside_owned_regions() {
    let temp = fixture();
    let vault = temp.path();

    let plan = json(
        &vulcan(vault)
            .args(["--output", "json", "navigation", "plan"])
            .assert()
            .success(),
    );
    assert_eq!(plan["format"], "waypoint");
    assert_eq!(plan["summary"]["pending"], 3);
    let projects = plan["notes"]
        .as_array()
        .expect("notes")
        .iter()
        .find(|note| note["path"] == "Projects/Projects.md")
        .expect("projects plan");
    assert_eq!(projects["kind"], "waypoint");
    assert_eq!(
        projects["generated"],
        serde_json::json!([
            "- **[[Client]]**",
            "- **[[Ideas]]**",
            "\t- [[Spark]]",
            "- [[Plan 2]]",
            "- [[Plan 10]]"
        ])
    );

    let before = read(vault, "Projects/Projects.md");
    let dry_run = json(
        &vulcan(vault)
            .args([
                "--output",
                "json",
                "navigation",
                "reconcile",
                "--dry-run",
                "--no-commit",
            ])
            .assert()
            .success(),
    );
    assert_eq!(dry_run["dry_run"], true);
    assert_eq!(dry_run["updated"].as_array().expect("updated").len(), 3);
    assert_eq!(read(vault, "Projects/Projects.md"), before);

    vulcan(vault)
        .args(["navigation", "reconcile", "--no-commit"])
        .assert()
        .success();
    assert_eq!(
        read(vault, "Projects/Projects.md"),
        "---\ntags: [hub]\n---\n# Projects\n\nIntro text.  \n%% Begin Waypoint %%\n- **[[Client]]**\n- **[[Ideas]]**\n\t- [[Spark]]\n- [[Plan 2]]\n- [[Plan 10]]\n\n%% End Waypoint %%\nAfter the list.\n"
    );
    assert_eq!(
        read(vault, "Projects/Ideas/Ideas.md"),
        "> [!landmark]\n> %% Begin Landmark %%\n> - [[Spark]]\n>\n> %% End Landmark %%\n"
    );

    // Reconciling again changes nothing, and plan reports every region current.
    let again = json(
        &vulcan(vault)
            .args(["--output", "json", "navigation", "reconcile", "--no-commit"])
            .assert()
            .success(),
    );
    assert!(again.get("updated").is_none(), "{again}");
    assert_eq!(again["summary"]["current"], 3);

    // A new note makes the region stale; a query narrows reconciliation.
    write(vault, "Projects/Plan 3.md", "# Plan 3\n");
    scan(vault);
    let stale = json(
        &vulcan(vault)
            .args([
                "--output",
                "json",
                "navigation",
                "plan",
                "from notes where file.path = \"Projects/Projects.md\"",
            ])
            .assert()
            .success(),
    );
    assert_eq!(stale["summary"]["stale"], 1);
    assert_eq!(stale["notes"].as_array().expect("notes").len(), 1);
}

#[test]
fn reconcile_refuses_malformed_regions_without_writing_anything() {
    let temp = fixture();
    let vault = temp.path();
    write(
        vault,
        "Projects/Client/Client.md",
        "%% Begin Waypoint %%\n- [[Kickoff]]\nhand edit\n",
    );
    scan(vault);
    let projects = read(vault, "Projects/Projects.md");

    let assert = vulcan(vault)
        .args(["navigation", "reconcile", "--no-commit"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).to_string();
    assert!(stderr.contains("Projects/Client/Client.md"), "{stderr}");
    assert!(stderr.contains("End Waypoint"), "{stderr}");
    assert_eq!(read(vault, "Projects/Projects.md"), projects);

    let plan = json(
        &vulcan(vault)
            .args(["--output", "json", "navigation", "plan"])
            .assert()
            .success(),
    );
    assert_eq!(plan["summary"]["invalid"], 1);
}

#[test]
fn config_import_waypoint_seeds_navigation_and_folder_notes() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    fs::create_dir_all(vault.join(".vulcan")).expect(".vulcan");
    write(
        vault,
        ".obsidian/plugins/waypoint/data.json",
        r#"{"waypointFlag":"%% Contents %%","folderNoteType":"CUSTOM_FILENAME","folderNoteFilename":"index","useSpaces":true,"debugLogging":false}"#,
    );
    let report = json(
        &vulcan(vault)
            .args([
                "--output", "json", "config", "import", "waypoint", "--apply",
            ])
            .assert()
            .success(),
    );
    assert_eq!(report["plugin"], "waypoint");
    assert!(report["skipped"]
        .as_array()
        .expect("skipped")
        .iter()
        .any(|item| item["source"] == "debugLogging"));
    let config = read(vault, ".vulcan/config.toml");
    assert!(
        config.contains("waypoint_marker = \"%% Contents %%\""),
        "{config}"
    );
    assert!(config.contains("name = \"index\""), "{config}");

    write(vault, "Area/index.md", "%% Contents %%\n");
    write(vault, "Area/a.md", "# A\n");
    scan(vault);
    vulcan(vault)
        .args(["navigation", "reconcile", "--no-commit"])
        .assert()
        .success();
    assert_eq!(
        read(vault, "Area/index.md"),
        "%% Begin Waypoint %%\n- [[a]]\n\n%% End Waypoint %%\n"
    );
}

#[test]
fn doctor_reports_stale_and_invalid_generated_navigation() {
    let temp = fixture();
    let vault = temp.path();
    vulcan(vault)
        .args(["navigation", "reconcile", "--no-commit"])
        .assert()
        .success();
    write(vault, "Projects/Plan 3.md", "# Plan 3\n");
    write(vault, "Loose/note.md", "%% Waypoint %%\n");
    scan(vault);

    let report = json(
        &vulcan(vault)
            .args(["--output", "json", "doctor"])
            .assert()
            .success(),
    );
    assert_eq!(report["summary"]["navigation"], 2, "{report}");
    let messages = report["navigation"]
        .as_array()
        .expect("navigation issues")
        .iter()
        .map(|issue| {
            format!(
                "{} {}",
                issue["document_path"].as_str().unwrap_or_default(),
                issue["message"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>();
    assert!(
        messages[0].starts_with("Loose/note.md not_a_folder_note"),
        "{messages:?}"
    );
    assert!(
        messages[1].starts_with("Projects/Projects.md stale_region"),
        "{messages:?}"
    );
}

#[test]
fn moves_report_or_reconcile_the_navigation_they_make_stale() {
    let temp = fixture();
    let vault = temp.path();
    vulcan(vault)
        .args(["navigation", "reconcile", "--no-commit"])
        .assert()
        .success();
    write(vault, "Inbox/Draft.md", "# Draft\n");
    scan(vault);

    let preview = vulcan(vault)
        .args([
            "move",
            "Inbox/Draft.md",
            "Projects/Client/Draft.md",
            "--dry-run",
            "--no-commit",
        ])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&preview.get_output().stderr).to_string();
    assert!(
        stderr.contains("would become stale: Projects/Client/Client.md"),
        "{stderr}"
    );
    assert!(!vault.join("Projects/Client/Draft.md").exists());

    let moved = vulcan(vault)
        .args([
            "move",
            "Inbox/Draft.md",
            "Projects/Client/Draft.md",
            "--no-commit",
        ])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&moved.get_output().stderr).to_string();
    assert!(
        stderr.contains("is now stale: Projects/Client/Client.md"),
        "{stderr}"
    );
    assert!(!read(vault, "Projects/Client/Client.md").contains("Draft"));

    write(
        vault,
        ".vulcan/config.toml",
        "[navigation]\non_change = \"reconcile\"\n",
    );
    vulcan(vault)
        .args(["navigation", "reconcile", "--no-commit"])
        .assert()
        .success();
    let moved = vulcan(vault)
        .args([
            "move",
            "Projects/Client/Draft.md",
            "Projects/Ideas/Draft.md",
            "--no-commit",
        ])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&moved.get_output().stderr).to_string();
    assert!(
        stderr.contains("Reconciled generated navigation"),
        "{stderr}"
    );
    assert!(!read(vault, "Projects/Client/Client.md").contains("Draft"));
    assert!(read(vault, "Projects/Ideas/Ideas.md").contains("> - [[Draft]]"));
    assert!(read(vault, "Projects/Projects.md").contains("\t- [[Draft]]"));
}

#[test]
fn export_policy_publishes_regenerated_regions_or_refuses_stale_ones() {
    let temp = fixture();
    let vault = temp.path();
    vulcan(vault)
        .args(["navigation", "reconcile", "--no-commit"])
        .assert()
        .success();
    write(vault, "Projects/Plan 3.md", "# Plan 3\n");
    scan(vault);
    let stored = read(vault, "Projects/Projects.md");
    let query = r#"from notes where file.path = "Projects/Projects.md""#;

    let as_stored = vulcan(vault)
        .args(["export", "json", query])
        .assert()
        .success();
    assert!(!String::from_utf8_lossy(&as_stored.get_output().stdout).contains("Plan 3"));

    write(
        vault,
        ".vulcan/config.toml",
        "[navigation]\nexport = \"regenerate\"\n",
    );
    let regenerated = vulcan(vault)
        .args(["export", "json", query])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&regenerated.get_output().stdout).to_string();
    assert!(stdout.contains("[[Plan 3]]"), "{stdout}");
    assert_eq!(read(vault, "Projects/Projects.md"), stored);

    write(
        vault,
        ".vulcan/config.toml",
        "[navigation]\nexport = \"require_current\"\n",
    );
    let refused = vulcan(vault)
        .args(["export", "json", query])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(
        stderr.contains("stale generated waypoint region"),
        "{stderr}"
    );
    assert_eq!(read(vault, "Projects/Projects.md"), stored);

    write(
        vault,
        ".vulcan/config.toml",
        "[navigation]\nexport = \"warn\"\n",
    );
    let warned = vulcan(vault)
        .args(["export", "json", query])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&warned.get_output().stdout).to_string();
    let stderr = String::from_utf8_lossy(&warned.get_output().stderr).to_string();
    assert!(!stdout.contains("[[Plan 3]]"), "{stdout}");
    assert!(
        stderr.contains("warning: `Projects/Projects.md` has a stale generated waypoint region"),
        "{stderr}"
    );
    assert_eq!(read(vault, "Projects/Projects.md"), stored);
}

#[test]
fn outside_folder_notes_deletions_and_repeated_plans_are_deterministic() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    fs::create_dir_all(vault.join(".vulcan")).expect(".vulcan");
    write(
        vault,
        ".vulcan/config.toml",
        "[folder_notes]\nplacement = \"outside\"\nname = \"{{folder_name}}\"\n\n[navigation]\nlink_style = \"markdown\"\nlabel = \"alias\"\n",
    );
    write(vault, "Area.md", "# Area\n\n%% Waypoint %%\n");
    write(vault, "Area/b note.md", "---\naliases: [Bee]\n---\n");
    write(vault, "Area/a.md", "---\ntitle: Alpha\n---\n");
    write(vault, "Area/Sub.md", "# Sub folder note\n");
    write(vault, "Area/Sub/c.md", "c\n");
    scan(vault);

    let plan = |vault: &Path| {
        json(
            &vulcan(vault)
                .args(["--output", "json", "navigation", "plan"])
                .assert()
                .success(),
        )
    };
    let first = plan(vault);
    assert_eq!(first, plan(vault));
    assert_eq!(
        first["notes"][0]["generated"],
        serde_json::json!([
            "- **[Sub](./Area/Sub.md)**",
            "\t- [c](./Area/Sub/c.md)",
            "- [Alpha](./Area/a.md)",
            "- [Bee](./Area/b%20note.md)"
        ])
    );
    vulcan(vault)
        .args(["navigation", "reconcile", "--no-commit"])
        .assert()
        .success();

    fs::remove_file(vault.join("Area/Sub/c.md")).expect("delete");
    scan(vault);
    let after_delete = plan(vault);
    assert_eq!(after_delete["summary"]["stale"], 1);
    vulcan(vault)
        .args(["navigation", "reconcile", "--no-commit"])
        .assert()
        .success();
    let text = read(vault, "Area.md");
    assert!(!text.contains("Sub/c.md"), "{text}");
    assert!(
        text.starts_with("# Area\n\n%% Begin Waypoint %%\n"),
        "{text}"
    );
}
