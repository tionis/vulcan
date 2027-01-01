//! `vulcan data-template render|check` and `note create --data-template`
//! (roadmap KNP.4, `docs/design/knap.md` §6).

use predicates::prelude::*;
use serde_json::Value;
use std::fs;
use tempfile::TempDir;
use vulcan_test_support::vulcan_command;

const BOOK: &str =
    "---\nauthor: {{ author }}\n---\n# {{ title }}\n{% for tag in tags %}- {{ tag }}\n{% endfor %}";
const DATA: &str =
    r#"{"title": "The Dispossessed", "author": "Le Guin", "tags": ["sf", "utopia"]}"#;

fn vault() -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    let root = dir.path();
    fs::create_dir_all(root.join(".vulcan")).expect("vulcan dir");
    fs::create_dir_all(root.join("Templates/Data")).expect("folder");
    fs::write(
        root.join(".vulcan/config.toml"),
        "[data_templates]\nfolder = \"Templates/Data\"\n",
    )
    .expect("config");
    fs::write(
        root.join(".vulcan/config.local.toml"),
        "[permissions.profiles.narrow]\nread = { allow = [\"folder:Notes/**\"] }\nwrite = { allow = [\"folder:Notes/**\"] }\n",
    )
    .expect("local config");
    fs::write(root.join("Templates/Data/book.knap.md"), BOOK).expect("template");
    fs::write(root.join("Broken.knap"), "{% if x %}open").expect("broken");
    fs::write(root.join("Note.md"), "# Note\n").expect("note");
    dir
}

fn root(dir: &TempDir) -> &str {
    dir.path().to_str().expect("utf-8 path")
}

fn json(output: &[u8]) -> Value {
    serde_json::from_slice(output).expect("json output")
}

#[test]
fn render_prints_markdown_and_reports_json() {
    let dir = vault();
    let data = dir.path().join("book.json");
    fs::write(&data, DATA).expect("data");

    vulcan_command()
        .args([
            "--root",
            root(&dir),
            "data-template",
            "render",
            "book",
            "--data",
        ])
        .arg(&data)
        .assert()
        .success()
        .stdout("---\nauthor: Le Guin\n---\n# The Dispossessed\n- sf\n- utopia\n");

    let output = vulcan_command()
        .args([
            "--root",
            root(&dir),
            "--output",
            "json",
            "data-template",
            "render",
            "Templates/Data/book.knap.md",
            "--data",
            "-",
        ])
        .write_stdin(DATA)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report = json(&output);
    assert_eq!(report["template"], "Templates/Data/book.knap.md");
    assert_eq!(report["language"], "knap");
    assert!(report["language_commit"]
        .as_str()
        .is_some_and(|commit| commit.len() == 40));
    assert!(report["output"]
        .as_str()
        .is_some_and(|output| output.contains("# The Dispossessed")));
    assert_eq!(report["errors"], serde_json::json!([]));
    assert_eq!(report["warnings"], serde_json::json!([]));
}

#[test]
fn render_and_check_report_errors_with_upstream_codes_and_exit_non_zero() {
    let dir = vault();
    let output = vulcan_command()
        .args([
            "--root",
            root(&dir),
            "--output",
            "json",
            "data-template",
            "render",
            "Broken.knap",
        ])
        .assert()
        .code(2)
        .get_output()
        .stdout
        .clone();
    let report = json(&output);
    assert_eq!(report["output"], "");
    assert_eq!(report["errors"][0]["code"], "PARSE_ERROR");
    assert_eq!(report["errors"][0]["line"], 1);
    assert!(report["errors"][0]["column"].as_u64().is_some());

    vulcan_command()
        .args([
            "--root",
            root(&dir),
            "data-template",
            "check",
            "Broken.knap",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("PARSE_ERROR"));
    vulcan_command()
        .args(["--root", root(&dir), "data-template", "check", "book"])
        .assert()
        .success()
        .stdout(predicate::str::contains("no errors"));
    vulcan_command()
        .args(["--root", root(&dir), "data-template", "render", "missing"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("data template not found"));
    vulcan_command()
        .args([
            "--root",
            root(&dir),
            "data-template",
            "render",
            "book",
            "--data",
            "-",
        ])
        .write_stdin("[1, 2]")
        .assert()
        .failure()
        .stderr(predicate::str::contains("JSON object"));
}

#[test]
fn note_create_renders_a_data_template_with_dry_run_and_frontmatter() {
    let dir = vault();
    let planned = vulcan_command()
        .args([
            "--root",
            root(&dir),
            "--output",
            "json",
            "note",
            "create",
            "Books/Dispossessed",
            "--data-template",
            "book",
            "--data",
            "-",
            "--frontmatter",
            "status=read",
            "--dry-run",
        ])
        .write_stdin(DATA)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let planned = json(&planned);
    assert_eq!(planned["path"], "Books/Dispossessed.md");
    assert_eq!(planned["created"], false);
    assert_eq!(planned["dry_run"], true);
    assert_eq!(planned["data_template"], "Templates/Data/book.knap.md");
    assert_eq!(planned["engine"], "knap");
    let content = planned["content"].as_str().expect("planned content");
    assert!(content.contains("author: Le Guin"));
    assert!(content.contains("status: read"));
    assert!(content.contains("# The Dispossessed"));
    assert!(!dir.path().join("Books/Dispossessed.md").exists());

    let created = vulcan_command()
        .args([
            "--root",
            root(&dir),
            "--output",
            "json",
            "note",
            "create",
            "Books/Dispossessed",
            "--data-template",
            "book",
            "--data",
            "-",
            "--frontmatter",
            "status=read",
        ])
        .write_stdin(DATA)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let created = json(&created);
    assert_eq!(created["created"], true);
    assert!(created.get("content").is_none());
    assert_eq!(
        fs::read_to_string(dir.path().join("Books/Dispossessed.md")).expect("note"),
        content
    );

    vulcan_command()
        .args([
            "--root",
            root(&dir),
            "note",
            "create",
            "Books/Broken",
            "--data-template",
            "Broken.knap",
        ])
        .write_stdin("")
        .assert()
        .failure()
        .stderr(predicate::str::contains("PARSE_ERROR"));
    assert!(!dir.path().join("Books/Broken.md").exists());
    vulcan_command()
        .args([
            "--root",
            root(&dir),
            "note",
            "create",
            "Books/Both",
            "--template",
            "brief",
            "--data-template",
            "book",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

#[test]
fn permission_profiles_gate_the_template_and_the_note() {
    let dir = vault();
    // The template folder is outside the profile's read scope.
    vulcan_command()
        .args([
            "--root",
            root(&dir),
            "--permissions",
            "narrow",
            "data-template",
            "render",
            "book",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "does not allow read `Templates/Data/book.knap.md`",
        ));
    fs::create_dir_all(dir.path().join("Notes")).expect("notes");
    fs::write(dir.path().join("Notes/t.knap.md"), "# {{ title }}").expect("template");
    vulcan_command()
        .args([
            "--root",
            root(&dir),
            "--permissions",
            "narrow",
            "note",
            "create",
            "Elsewhere/X",
            "--data-template",
            "Notes/t.knap.md",
        ])
        .write_stdin("")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "does not allow write `Elsewhere/X`",
        ));
    assert!(!dir.path().join("Elsewhere/X.md").exists());
    vulcan_command()
        .args([
            "--root",
            root(&dir),
            "--permissions",
            "narrow",
            "note",
            "create",
            "Notes/X",
            "--data-template",
            "Notes/t.knap.md",
            "--data",
            "-",
        ])
        .write_stdin(r#"{"title": "X"}"#)
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(dir.path().join("Notes/X.md")).expect("note"),
        "# X"
    );
}

#[test]
fn data_templates_are_not_indexed_as_notes() {
    let dir = vault();
    let output = vulcan_command()
        .args(["--root", root(&dir), "--output", "json", "ls"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listing = String::from_utf8(output).expect("utf-8");
    assert!(listing.contains("Note.md"), "{listing}");
    assert!(!listing.contains("knap"), "{listing}");
}
