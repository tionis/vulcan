//! `vulcan contact import-vcf|export-vcf|validate|query`: contact notes and
//! vCard interchange.

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use vulcan_test_support::vulcan_command;

fn vulcan(vault: &Path) -> Command {
    let mut command = vulcan_command();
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

fn fixture_vault(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/vaults")
        .join(name)
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

fn empty_vault() -> TempDir {
    let temp = TempDir::new().expect("temp dir");
    fs::create_dir_all(temp.path().join(".vulcan")).expect(".vulcan");
    temp
}

/// Several cards: an Apple vCard 3.0 person with a grouped label, an inline
/// photo and a yearless birthday; a vCard 4.0 organization; a group; and a
/// card without a UID.
const CARDS: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Apple Inc.//iPhone OS 17.0//EN\r\nN:Lovelace;Ada;;Countess;\r\nFN:Ada Lovelace\r\nORG:Analytical Engines Ltd;Research\r\nitem1.EMAIL;type=INTERNET;type=pref:ada@example.com\r\nitem1.X-ABLabel:_$!<Other>!$_\r\nTEL;type=CELL:+44 20 7946 0000\r\nBDAY;X-APPLE-OMIT-YEAR=1604:1604-12-10\r\nNOTE:First line\\nSecond\\, with comma\r\nPHOTO;ENCODING=b;TYPE=PNG:iVBORw0KGgo=\r\nX-SOCIALPROFILE;type=twitter:https://x.com/ada\r\nUID:ada-1\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nKIND:org\r\nFN:Zürich Instruments\r\nUID:urn:uuid:8d9b6f53-2d1e-4f0e-8a51-6d9c0e1f2a33\r\nADR;TYPE=work:;;Bahnhofstrasse 1;Zürich;;8001;Switzerland\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nKIND:group\r\nFN:Board\r\nUID:board-1\r\nMEMBER:urn:uuid:ada-1\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nFN:Kim Park\r\nN:Park;Kim;;;\r\nEMAIL:kim@example.com\r\nEND:VCARD\r\n";

#[test]
#[allow(clippy::too_many_lines)]
fn import_export_import_round_trips_through_native_notes() {
    let temp = empty_vault();
    let vault = temp.path();
    write(vault, "in/cards.vcf", CARDS);
    let vcf = vault.join("in/cards.vcf");

    let plan = json(
        &vulcan(vault)
            .args(["--output", "json", "contact", "import-vcf"])
            .arg(&vcf)
            .arg("--dry-run")
            .assert()
            .success(),
    );
    assert_eq!(plan["dry_run"], true);
    assert_eq!(plan["summary"]["created"], 4);
    assert_eq!(plan["summary"]["lossy"], 0, "{plan}");
    assert!(!vault.join("Contacts").exists());

    vulcan(vault)
        .args(["contacts", "import-vcf"])
        .arg(&vcf)
        .assert()
        .success();
    let ada = read(vault, "Contacts/Countess Ada Lovelace.md");
    assert!(ada.contains("given_name: Ada\n"), "{ada}");
    assert!(ada.contains("birthday: --12-10\n"), "{ada}");
    assert!(ada.contains("label: Other\n"), "{ada}");
    assert!(ada.contains("department: Research\n"), "{ada}");
    assert!(
        ada.contains("avatar: \"[[Contacts/Avatars/Countess Ada Lovelace.png]]\"\n"),
        "{ada}"
    );
    assert!(
        ada.contains("  - X-SOCIALPROFILE;TYPE=twitter:https://x.com/ada\n"),
        "{ada}"
    );
    assert!(ada.contains("tags:\n  - contact\n"), "{ada}");
    assert!(
        ada.ends_with("## Notes\n\nFirst line\nSecond, with comma\n"),
        "{ada}"
    );
    assert!(vault
        .join("Contacts/Avatars/Countess Ada Lovelace.png")
        .is_file());
    assert!(read(vault, "Contacts/Zürich Instruments.md").contains("postal_code: \"8001\"\n"));
    let kim = read(vault, "Contacts/Kim Park.md");
    assert!(kim.contains("uid: urn:uuid:"), "a derived UID: {kim}");

    // Contact notes are ordinary notes for the query engine.
    let rows = vulcan(vault)
        .args([
            "--output",
            "json",
            "query",
            "from notes where organization = \"Analytical Engines Ltd\"",
        ])
        .assert()
        .success();
    let rows = String::from_utf8_lossy(&rows.get_output().stdout).to_string();
    assert_eq!(rows.lines().count(), 1, "{rows}");
    assert!(rows.contains("\"document_path\":\"Contacts/Countess Ada Lovelace.md\""));

    let listed = json(
        &vulcan(vault)
            .args(["--output", "json", "contact", "query"])
            .assert()
            .success(),
    );
    let paths: Vec<&str> = listed["contacts"]
        .as_array()
        .expect("contacts")
        .iter()
        .map(|contact| contact["path"].as_str().expect("path"))
        .collect();
    assert_eq!(
        paths,
        [
            "Contacts/Board.md",
            "Contacts/Countess Ada Lovelace.md",
            "Contacts/Kim Park.md",
            "Contacts/Zürich Instruments.md"
        ]
    );

    let validation = json(
        &vulcan(vault)
            .args([
                "--output",
                "json",
                "contact",
                "validate",
                "--fail-on-issues",
            ])
            .assert()
            .success(),
    );
    assert_eq!(validation["errors"], 0, "{validation}");

    let out = vault.join("out.vcf");
    vulcan(vault)
        .args(["contact", "export-vcf", "--to"])
        .arg(&out)
        .assert()
        .success();
    let exported = fs::read_to_string(&out).expect("export");
    assert_eq!(exported.matches("BEGIN:VCARD").count(), 4);
    assert!(exported
        .contains("item1.EMAIL;TYPE=internet;PREF=1:ada@example.com\r\nitem1.X-ABLABEL:Other\r\n"));
    assert!(exported.contains("PHOTO:data:image/png;base64,iVBORw0KGgo=\r\n"));
    assert!(exported.contains("BDAY:--12-10\r\n"));
    assert!(exported.contains("NOTE:First line\\nSecond\\, with comma\r\n"));
    assert!(exported.lines().all(|line| line.len() <= 75));

    // Exporting again gives the same bytes, and importing the export
    // changes nothing.
    let again = vulcan(vault)
        .args(["contact", "export-vcf"])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&again.get_output().stdout),
        exported
    );
    let round = json(
        &vulcan(vault)
            .args(["--output", "json", "contact", "import-vcf"])
            .arg(&out)
            .assert()
            .success(),
    );
    assert_eq!(round["summary"]["unchanged"], 4, "{round}");
    assert_eq!(round["written"], serde_json::json!([]));
}

#[test]
fn the_vcf_contacts_fixture_validates_exports_and_reimports_unchanged() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path().join("vault");
    copy_dir(&fixture_vault("obsidian-plugins/vcf-contacts"), &vault);
    fs::create_dir_all(vault.join(".vulcan")).expect(".vulcan");
    let imported = json(
        &vulcan(&vault)
            .args([
                "--output",
                "json",
                "config",
                "import",
                "vcf-contacts",
                "--no-commit",
            ])
            .assert()
            .success(),
    );
    assert!(!imported.to_string().contains("fixture-secret-not-a-key"));

    let validation = json(
        &vulcan(&vault)
            .args(["--output", "json", "contact", "validate"])
            .assert()
            .success(),
    );
    assert_eq!(validation["contacts"], 2);
    assert_eq!(validation["errors"], 0, "{validation}");

    let export = json(
        &vulcan(&vault)
            .args(["--output", "json", "contact", "export-vcf"])
            .assert()
            .success(),
    );
    let vcf = export["vcf"].as_str().expect("vcf");
    assert!(vcf.contains("EMAIL;TYPE=work;PREF=1:countess@example.org\r\n"));
    assert!(vcf.contains("X-CUSTOM-FIELD:kept as written\r\n"));
    write(&vault, "../round.vcf", vcf);
    let before = read(&vault, "Contacts/Ada Lovelace.md");
    let round = json(
        &vulcan(&vault)
            .args(["--output", "json", "contact", "import-vcf"])
            .arg(temp.path().join("round.vcf"))
            .assert()
            .success(),
    );
    assert_eq!(round["summary"]["unchanged"], 2, "{round}");
    assert_eq!(read(&vault, "Contacts/Ada Lovelace.md"), before);

    // A new card is written in the plugin's format, which reports a label
    // it cannot hold and refuses to write until the loss is accepted.
    write(
        &vault,
        "../new.vcf",
        "BEGIN:VCARD\nVERSION:3.0\nN:Hopper;Grace;;;\nFN:Grace Hopper\nitem1.EMAIL:grace@example.com\nitem1.X-ABLabel:Navy\nTEL;TYPE=CELL:0301234\nTEL;TYPE=CELL:0305678\nEND:VCARD\n",
    );
    let new = temp.path().join("new.vcf");
    let refused = vulcan(&vault)
        .args(["contact", "import-vcf"])
        .arg(&new)
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains("--accept-loss"));
    assert!(!vault.join("Contacts/Grace Hopper.md").exists());
    vulcan(&vault)
        .args(["contact", "import-vcf", "--accept-loss", "--no-commit"])
        .arg(&new)
        .assert()
        .success();
    let grace = read(&vault, "Contacts/Grace Hopper.md");
    assert!(
        grace.contains("N.GN: Grace\nN.FN: Hopper\nFN: Grace Hopper\n"),
        "{grace}"
    );
    assert!(
        grace.contains("TEL[CELL]: \"0301234\"\nTEL[1:CELL]: \"0305678\"\n"),
        "{grace}"
    );
    assert!(grace.contains("VERSION: \"4.0\"\n"), "{grace}");
    assert!(grace.contains("#### Notes\n\n#Contact\n"), "{grace}");
}

#[test]
fn collisions_malformed_cards_and_updates() {
    let temp = empty_vault();
    let vault = temp.path();
    write(
        vault,
        "Contacts/Ada Lovelace.md",
        "Not a contact, just a note with this name.\n",
    );
    write(
        vault,
        "People/Grace.md",
        "---\nname: Grace Hopper\nemail: old@example.com\nuid: grace-1\ntags: [contact]\nstatus: friend\n---\n## Notes\n\nMet at the conference.\n\n## Log\n\n- 2026-12-01 called\n",
    );
    write(
        vault,
        "in.vcf",
        "BEGIN:VCARD\nVERSION:4.0\nUID:ada-1\nFN:Ada Lovelace\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nUID:grace-1\nFN:Grace Hopper\nEMAIL:grace@example.com\nNOTE:Met at the conference.\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nFN:Broken\nBDAY:not a date\nthis line is malformed\n",
    );
    let report = json(
        &vulcan(vault)
            .args([
                "--output",
                "json",
                "contact",
                "import-vcf",
                "in.vcf",
                "--on-conflict",
                "skip",
            ])
            .current_dir(vault)
            .assert()
            .success(),
    );
    let actions: Vec<&str> = report["cards"]
        .as_array()
        .expect("cards")
        .iter()
        .map(|card| card["action"].as_str().expect("action"))
        .collect();
    assert_eq!(actions, ["skip", "update", "create"], "{report}");
    assert!(report["diagnostics"]
        .as_array()
        .is_some_and(|diagnostics| !diagnostics.is_empty()));
    assert_eq!(
        read(vault, "Contacts/Ada Lovelace.md"),
        "Not a contact, just a note with this name.\n"
    );
    assert_eq!(
        read(vault, "People/Grace.md"),
        "---\nname: Grace Hopper\nemail: grace@example.com\nuid: grace-1\ntags: [contact]\nstatus: friend\n---\n## Notes\n\nMet at the conference.\n\n## Log\n\n- 2026-12-01 called\n"
    );

    let suffixed = json(
        &vulcan(vault)
            .args([
                "--output",
                "json",
                "contact",
                "import-vcf",
                "in.vcf",
                "--dry-run",
            ])
            .current_dir(vault)
            .assert()
            .success(),
    );
    assert_eq!(suffixed["cards"][0]["path"], "Contacts/Ada Lovelace 2.md");
    vulcan(vault)
        .args(["contact", "import-vcf", "in.vcf", "--on-conflict", "fail"])
        .current_dir(vault)
        .assert()
        .failure();

    // The broken card's note fails validation on its birthday.
    let validation = vulcan(vault)
        .args([
            "--output",
            "json",
            "contact",
            "validate",
            "--fail-on-issues",
        ])
        .assert()
        .code(2);
    let stdout = String::from_utf8_lossy(&validation.get_output().stdout).to_string();
    let validation: Value =
        serde_json::from_str(stdout.lines().next().expect("report line")).expect("json");
    assert!(
        validation.to_string().contains("invalid-date"),
        "{validation}"
    );
}

#[test]
fn imports_materialize_into_person_notes_found_by_email() {
    let temp = empty_vault();
    let vault = temp.path();
    write(
        vault,
        "People/Kim.md",
        "---\ntype: person\nemail: kim@example.com\n---\nMet at the conference.\n",
    );
    write(
        vault,
        "in.vcf",
        "BEGIN:VCARD\nVERSION:4.0\nUID:urn:uuid:kim\nFN:Kim Park\nEMAIL:kim@example.com\nTEL:+82 2 0000 0000\nEND:VCARD\n",
    );
    vulcan(vault).arg("scan").assert().success();
    let output = vulcan(vault)
        .args(["contact", "import-vcf", "in.vcf"])
        .current_dir(vault)
        .assert()
        .success();
    let text = String::from_utf8_lossy(&output.get_output().stdout).to_string();
    assert!(
        text.contains("updated People/Kim.md (Kim Park)\n  matched by email\n"),
        "{text}"
    );
    let kim = read(vault, "People/Kim.md");
    assert!(kim.contains("uid: urn:uuid:kim"), "{kim}");
    assert!(kim.contains("Met at the conference."), "{kim}");
    assert!(!vault.join("Contacts/Kim Park.md").exists());

    // The person note is a contact note: it exports, and matches by UID now.
    let export = json(
        &vulcan(vault)
            .args(["--output", "json", "contact", "export-vcf"])
            .assert()
            .success(),
    );
    assert!(
        export["vcf"]
            .as_str()
            .is_some_and(|vcf| vcf.contains("UID:urn:uuid:kim")),
        "{export}"
    );
    let again = json(
        &vulcan(vault)
            .args(["--output", "json", "contact", "import-vcf", "in.vcf"])
            .current_dir(vault)
            .assert()
            .success(),
    );
    assert_eq!(again["cards"][0]["action"], "unchanged", "{again}");
    assert!(again["cards"][0].get("matched_by").is_none(), "{again}");
}
