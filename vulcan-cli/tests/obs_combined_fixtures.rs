//! OBS.10 combined fixtures (`tests/fixtures/vaults/obsidian-plugins/combined/`):
//! folder notes plus Waypoints, typed relationships plus Dataview, Bases, and
//! mdbase, contacts plus avatars, and remote-image localization plus
//! web-archive annotations. Each vault is indexed twice and must leave the
//! cache identical, and the capabilities must keep each other's data intact.

use assert_cmd::Command;
use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::thread;
use tempfile::TempDir;
use vulcan_test_support::vulcan_command;

fn vulcan(vault: &Path) -> Command {
    let mut command = vulcan_command();
    command.arg("--root").arg(vault);
    command
}

fn json(vault: &Path, arguments: &[&str]) -> Value {
    let assert = vulcan(vault)
        .args(["--output", "json"])
        .args(arguments)
        .assert()
        .success();
    let output = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    // Streamed reports print one JSON value per line.
    serde_json::from_str(&output).unwrap_or_else(|_| {
        Value::Array(
            output
                .lines()
                .map(|line| serde_json::from_str(line).expect("JSON line"))
                .collect(),
        )
    })
}

fn stdout(vault: &Path, arguments: &[&str]) -> String {
    let assert = vulcan(vault).args(arguments).assert().success();
    String::from_utf8_lossy(&assert.get_output().stdout).into_owned()
}

fn read(vault: &Path, path: &str) -> String {
    fs::read_to_string(vault.join(path)).expect("read")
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

/// A copy of the combined fixture `name` with `config` as its
/// `.vulcan/config.toml`, scanned once.
fn fixture(name: &str, config: &str) -> (TempDir, PathBuf) {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path().join("vault");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults/obsidian-plugins/combined")
            .join(name),
        &vault,
    );
    fs::create_dir_all(vault.join(".vulcan")).expect(".vulcan");
    fs::write(vault.join(".vulcan/config.toml"), config).expect("config");
    vulcan(&vault)
        .args(["index", "scan", "--full"])
        .assert()
        .success();
    (temp, vault)
}

/// Every row of every cache table except SQLite's own, full-text index
/// internals, the scan checkpoint history, and scan bookkeeping (the change
/// log and the note store's version clock), and the mdbase record cache,
/// which mdbase reads fill on demand and a full scan resets, as text: columns recording
/// when something happened are left out, document IDs read as the
/// document's path, and other ULIDs, which a full scan reassigns, are
/// masked.
fn cache_state(vault: &Path) -> BTreeMap<String, Vec<String>> {
    let connection = Connection::open(vault.join(".vulcan/cache.db")).expect("cache");
    let documents = connection
        .prepare("SELECT id, path FROM documents")
        .expect("documents")
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .expect("documents")
        .map(Result::unwrap)
        .collect::<BTreeMap<_, _>>();
    let stable = |text: String| -> String {
        if let Some(path) = documents.get(&text) {
            format!("doc:{path}")
        } else if is_ulid(&text) {
            "<id>".to_string()
        } else {
            text
        }
    };
    let tables = connection
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table'
             AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '%fts%'
             AND name NOT LIKE 'checkpoint%' AND name NOT IN ('scan_change_log', 'note_store_clock')
             AND name NOT LIKE 'mdbase_record%'
             ORDER BY name",
        )
        .expect("tables")
        .query_map([], |row| row.get::<_, String>(0))
        .expect("tables")
        .map(Result::unwrap)
        .collect::<Vec<_>>();
    let mut state = BTreeMap::new();
    for table in tables {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM \"{table}\""))
            .expect("select");
        let columns = statement
            .column_names()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        let mut rows = statement
            .query_map([], |row| {
                let mut cells = Vec::new();
                for (index, column) in columns.iter().enumerate() {
                    if volatile(column) {
                        continue;
                    }
                    let cell = match row.get_ref(index)? {
                        ValueRef::Null => "null".to_string(),
                        // Integer row IDs are assigned anew by a full scan.
                        ValueRef::Integer(_) if column == "id" => "<rowid>".to_string(),
                        ValueRef::Integer(value) => value.to_string(),
                        ValueRef::Real(value) => value.to_string(),
                        ValueRef::Text(text) => stable(String::from_utf8_lossy(text).into_owned()),
                        ValueRef::Blob(blob) => format!("blob:{}", blob.len()),
                    };
                    cells.push(format!("{column}={cell}"));
                }
                Ok(cells.join("|"))
            })
            .expect("rows")
            .map(Result::unwrap)
            .collect::<Vec<_>>();
        // The checkpoint clock counts scans; `*_at` keys record times.
        rows.retain(|row| {
            !row.starts_with("key=checkpoint_clock|")
                && !row
                    .strip_prefix("key=")
                    .and_then(|row| row.split_once('|'))
                    .is_some_and(|(key, _)| key.ends_with("_at"))
        });
        rows.sort();
        state.insert(table, rows);
    }
    state
}

fn is_ulid(text: &str) -> bool {
    text.len() == 26
        && text.bytes().all(|byte| {
            byte.is_ascii_digit() || (byte.is_ascii_uppercase() && !b"ILOU".contains(&byte))
        })
}

fn volatile(column: &str) -> bool {
    column.ends_with("_at")
        || column.contains("time")
        || column == "duration_ms"
        || column == "row_version"
}

fn assert_same_cache(
    before: &BTreeMap<String, Vec<String>>,
    after: &BTreeMap<String, Vec<String>>,
    what: &str,
) {
    let changed = before
        .iter()
        .filter(|(table, rows)| after.get(*table) != Some(rows))
        .map(|(table, rows)| {
            let now = after.get(table).cloned().unwrap_or_default();
            let gone = rows
                .iter()
                .filter(|row| !now.contains(row))
                .collect::<Vec<_>>();
            let new = now
                .iter()
                .filter(|row| !rows.contains(row))
                .collect::<Vec<_>>();
            format!("{table}: -{gone:?} +{new:?}")
        })
        .collect::<Vec<_>>();
    assert!(
        changed.is_empty(),
        "{what} changed the cache:\n{}",
        changed.join("\n")
    );
}

/// A second full scan and an incremental scan leave the cache exactly as the
/// first full scan did; derived reports read the same after a rebuild.
fn assert_reindex_is_idempotent(vault: &Path, reports: &[&[&str]]) {
    let before = cache_state(vault);
    let derived = |vault: &Path| {
        reports
            .iter()
            .map(|arguments| json(vault, arguments))
            .collect::<Vec<_>>()
    };
    let reports_before = derived(vault);
    vulcan(vault)
        .args(["index", "scan", "--full"])
        .assert()
        .success();
    assert_same_cache(&before, &cache_state(vault), "a second full scan");
    vulcan(vault).args(["index", "scan"]).assert().success();
    assert_same_cache(&before, &cache_state(vault), "an incremental scan");
    vulcan(vault).args(["index", "rebuild"]).assert().success();
    assert_eq!(
        reports_before,
        derived(vault),
        "a rebuild changed derived reports"
    );
}

/// Doctor's link, embed, parse, navigation, and relationship sections are
/// empty.
fn assert_doctor_clean(vault: &Path) {
    let report = json(vault, &["doctor"]);
    for section in [
        "unresolved_links",
        "ambiguous_links",
        "broken_embeds",
        "broken_subpaths",
        "parse_failures",
        "unsupported_syntax",
        "navigation",
        "relationships",
    ] {
        let value = &report[section];
        assert!(
            value.is_null() || value.as_array().is_some_and(Vec::is_empty),
            "doctor `{section}`: {value}"
        );
    }
}

fn navigation_statuses(vault: &Path) -> Vec<(String, String)> {
    json(vault, &["navigation", "plan"])["notes"]
        .as_array()
        .expect("notes")
        .iter()
        .map(|note| {
            (
                note["path"].as_str().expect("path").to_string(),
                note["status"].as_str().expect("status").to_string(),
            )
        })
        .collect()
}

#[test]
fn folder_notes_and_waypoints_work_together() {
    let (_temp, vault) = fixture(
        "folder-notes-waypoints",
        "[navigation]\non_change = \"reconcile\"\n",
    );
    vulcan(&vault)
        .args(["config", "import", "waypoint"])
        .assert()
        .success();
    let current = |vault: &Path| {
        navigation_statuses(vault)
            .into_iter()
            .all(|(_, status)| status == "current")
    };
    assert_eq!(navigation_statuses(&vault).len(), 3);
    assert!(current(&vault), "{:?}", navigation_statuses(&vault));
    assert_doctor_clean(&vault);
    assert_reindex_is_idempotent(&vault, &[&["navigation", "plan"], &["doctor"]]);

    // A move into the landmark's folder updates both the waypoint and the
    // landmark in the same operation; moving back restores every byte.
    let originals = [
        "Garden/README.md",
        "Garden/Beds/README.md",
        "Garden/Roses.md",
    ]
    .map(|path| (path, read(&vault, path)));
    vulcan(&vault)
        .args(["move", "Garden/Roses.md", "Garden/Beds/Roses.md"])
        .assert()
        .success();
    assert!(read(&vault, "Garden/Beds/README.md").contains("- [[Roses]]\n"));
    assert!(read(&vault, "Garden/README.md").contains("\t- [[Roses]]\n"));
    // A vault-path link that still resolves keeps its form.
    assert!(read(&vault, "Garden/Beds/Roses.md").contains("[[Garden/Tools/README|tools]]"));
    assert!(current(&vault), "{:?}", navigation_statuses(&vault));
    vulcan(&vault)
        .args(["move", "Garden/Beds/Roses.md", "Garden/Roses.md"])
        .assert()
        .success();
    for (path, original) in &originals {
        assert_eq!(&read(&vault, path), original, "{path}");
    }

    // A folder-note conversion to another convention keeps the regions
    // current under the new names.
    vulcan(&vault)
        .args([
            "refactor",
            "folder-notes",
            "--to-placement",
            "inside",
            "--to-name",
            "{{folder_name}}",
        ])
        .assert()
        .success();
    assert!(vault.join("Garden/Garden.md").is_file());
    assert!(current(&vault), "{:?}", navigation_statuses(&vault));
    assert_doctor_clean(&vault);
}

#[test]
fn typed_relationships_work_with_dataview_bases_and_mdbase() {
    let (_temp, vault) = fixture("relationships-queries", "");
    vulcan(&vault)
        .args(["config", "import", "wikilink-types"])
        .assert()
        .success();
    let edges = |vault: &Path| json(vault, &["graph", "relationships"]);
    assert_eq!(edges(&vault).as_array().expect("edges").len(), 4);
    let table = stdout(&vault, &["dataview", "eval", "Queries.md"]);
    assert!(
        table.contains("| [[Decisions/ADR 2\\|ADR 2]] | 3 |"),
        "{table}"
    );
    let base = stdout(&vault, &["bases", "eval", "Decisions.base"]);
    assert!(base.contains("| ADR 3 | proposed | 1 |"), "{base}");
    let validation = stdout(&vault, &["mdbase", "validate"]);
    assert!(validation.starts_with("Valid: true"), "{validation}");
    assert_reindex_is_idempotent(&vault, &[&["graph", "relationships"]]);

    // Reconciling annotations into frontmatter writes mdbase records through
    // their validated route; the records stay valid and every surface sees
    // the new frontmatter edges once, beside the alias edges.
    let report = json(
        &vault,
        &[
            "refactor",
            "relationships",
            "reconcile",
            "--direction",
            "alias-to-frontmatter",
            "--format",
            "wikilink-types",
            "--no-commit",
        ],
    );
    assert_eq!(report["summary"]["additions"], 2, "{report}");
    assert!(read(&vault, "Decisions/ADR 3.md").contains("supersedes:\n  - \"[[ADR 2]]\"\n"));
    let validation = stdout(&vault, &["mdbase", "validate"]);
    assert!(validation.starts_with("Valid: true"), "{validation}");
    assert_eq!(edges(&vault).as_array().expect("edges").len(), 6);
    let base = stdout(&vault, &["bases", "eval", "Decisions.base"]);
    assert!(base.contains("| ADR 3 | proposed | 2 |"), "{base}");
    assert_doctor_clean(&vault);
    let again = json(
        &vault,
        &[
            "refactor",
            "relationships",
            "reconcile",
            "--direction",
            "alias-to-frontmatter",
            "--no-commit",
        ],
    );
    assert_eq!(again["summary"]["additions"], 0, "{again}");
    assert_reindex_is_idempotent(&vault, &[&["graph", "relationships"]]);
}

#[test]
fn contacts_and_avatars_work_together() {
    let (temp, vault) = fixture("contacts-avatars", "[contacts]\nfolder = \"Contacts\"\n");
    let validation = json(&vault, &["contact", "validate"]);
    assert_eq!(validation["errors"], 0, "{validation}");
    assert_eq!(
        navigation_statuses(&vault),
        [("Contacts/Contacts.md".to_string(), "current".to_string())]
    );
    assert_doctor_clean(&vault);
    assert_reindex_is_idempotent(&vault, &[&["contact", "query"], &["contact", "validate"]]);

    // The attachment avatar is embedded on export, and the export imports
    // back onto the same notes unchanged.
    let export = stdout(&vault, &["contact", "export-vcf"]);
    assert!(export.contains("PHOTO:data:image/png;base64,"), "{export}");
    let cards = temp.path().join("export.vcf");
    fs::write(&cards, &export).expect("export");
    let import = json(
        &vault,
        &[
            "contact",
            "import-vcf",
            cards.to_str().expect("path"),
            "--no-commit",
        ],
    );
    // Ada's attachment avatar reads back as the same file; Grace's inline
    // avatar is extracted into the avatar folder (`avatars = "extract"`).
    let actions = import["cards"]
        .as_array()
        .expect("cards")
        .iter()
        .map(|card| {
            (
                card["name"].as_str().expect("name"),
                card["action"].as_str().expect("action"),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actions,
        [
            ("Ada Lovelace", "unchanged"),
            ("Analytical Engines", "unchanged"),
            ("Grace Hopper", "update")
        ],
        "{import}"
    );
    assert!(read(&vault, "Contacts/Grace Hopper.md")
        .contains("avatar: \"[[Contacts/Avatars/Grace Hopper.png]]\""));

    // Moving the avatar rewrites the contact's link, so validation, export,
    // and the waypoint (which lists no attachments) stay correct.
    vulcan(&vault)
        .args([
            "move",
            "Contacts/Avatars/Ada Lovelace.png",
            "Contacts/Avatars/ada.png",
        ])
        .assert()
        .success();
    // The link is rewritten in the vault's shortest unambiguous form.
    let ada = read(&vault, "Contacts/Ada Lovelace.md");
    assert!(ada.contains("avatar: \"[[ada.png]]\""), "{ada}");
    let validation = json(&vault, &["contact", "validate"]);
    assert_eq!(validation["errors"], 0, "{validation}");
    assert_eq!(
        stdout(&vault, &["contact", "export-vcf"]),
        export,
        "the export embeds the same avatars"
    );
    assert_doctor_clean(&vault);
}

/// Serves `body` as `image/png` to every request until the process ends.
fn serve_png(body: &'static [u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0_u8; 4096];
            let _ = stream.read(&mut buffer);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    base
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0";

#[test]
fn image_localization_keeps_web_archive_annotations() {
    let base = serve_png(PNG);
    let (_temp, vault) = fixture(
        "assets-archives",
        "[assets.localize]\nfolder = \"_resources\"\n",
    );
    // Reaching the loopback server is a device-local setting.
    fs::write(
        vault.join(".vulcan/config.local.toml"),
        "[assets.localize]\nhttps_only = false\nallow_private_addresses = true\nretries = 0\n",
    )
    .expect("local config");
    // Point the remote image at the local server, keeping its annotation.
    let article = read(&vault, "Reading/Article.md").replace(
        "![diagram](https://img.example/diagram.png)",
        &format!("![diagram]({base}/diagram.png)"),
    );
    fs::write(vault.join("Reading/Article.md"), &article).expect("article");
    vulcan(&vault).args(["index", "scan"]).assert().success();
    let archive_before = json(&vault, &["web", "archive", "--dry-run"]);
    assert_reindex_is_idempotent(&vault, &[&["web", "archive", "--dry-run"]]);

    let report = json(&vault, &["assets", "localize", "--no-commit"]);
    assert_eq!(
        report["written"].as_array().expect("written").len(),
        2,
        "{report}"
    );
    let localized = read(&vault, "Reading/Article.md");
    // Only the image destinations changed; the annotations, the archived
    // link, and the unarchived link are as written.
    let annotation = "[(Archived on 2025-01-02)](https://web.archive.org/web/20250102030405/https://img.example/diagram.png)";
    assert!(localized.contains("](../_resources/"), "{localized}");
    assert!(!localized.contains("data:image"), "{localized}");
    assert!(!localized.contains(&base), "{localized}");
    for kept in [
        annotation,
        "- [The spec](https://spec.example/v2) [(Archived on 2025-01-02)](https://web.archive.org/web/20250102030405/https://spec.example/v2)",
        "- [Not yet archived](https://pending.example/)",
    ] {
        assert!(localized.contains(kept), "{kept} in {localized}");
    }
    assert_eq!(localized.matches("(Archived on").count(), 2);

    // Archiving afterwards plans the same as before: the spec is current, the
    // unarchived link is planned, and no annotation is doubled.
    let archive_after = json(&vault, &["web", "archive", "--dry-run"]);
    assert_eq!(
        archive_before["summary"], archive_after["summary"],
        "{archive_after}"
    );
    assert_eq!(archive_after["summary"]["current"], 1, "{archive_after}");
    assert_eq!(archive_after["summary"]["planned"], 1, "{archive_after}");
    let again = json(&vault, &["assets", "localize", "--no-commit"]);
    assert!(
        again["updated"].as_array().is_none_or(Vec::is_empty),
        "{again}"
    );
    assert_doctor_clean(&vault);
    assert_reindex_is_idempotent(&vault, &[&["web", "archive", "--dry-run"]]);
}
