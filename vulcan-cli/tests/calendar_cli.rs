//! `vulcan calendar`: stateless iCalendar commands and calendar sources.

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

const FEED: &str = "BEGIN:VCALENDAR\r
VERSION:2.0\r
PRODID:-//Example//Feed//EN\r
X-WR-CALNAME:Team\r
BEGIN:VEVENT\r
UID:standup@example.com\r
DTSTART;TZID=W. Europe Standard Time:20261201T090000\r
DTEND;TZID=W. Europe Standard Time:20261201T091500\r
RRULE:FREQ=WEEKLY;BYDAY=TU,TH;COUNT=4\r
EXDATE;TZID=W. Europe Standard Time:20261203T090000\r
SUMMARY:Standup\r
LOCATION:Room 1\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:standup@example.com\r
RECURRENCE-ID;TZID=W. Europe Standard Time:20261208T090000\r
DTSTART;TZID=W. Europe Standard Time:20261208T130000\r
DTEND;TZID=W. Europe Standard Time:20261208T131500\r
SUMMARY:Standup (moved)\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:holidays@example.com\r
DTSTART;VALUE=DATE:20261224\r
DTEND;VALUE=DATE:20261227\r
SUMMARY:Holidays\r
END:VEVENT\r
END:VCALENDAR\r
";

fn vulcan() -> Command {
    let mut command = Command::cargo_bin("vulcan").expect("binary should build");
    command
        .env("VULCAN_FIXED_NOW", "2026-12-01T10:00:00Z")
        .env("TZ", "UTC");
    command
}

fn feed_file(directory: &TempDir) -> String {
    let path = directory.path().join("team.ics");
    std::fs::write(&path, FEED).expect("write feed");
    path.to_str().expect("utf-8 path").to_string()
}

fn json(assert: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&assert.get_output().stdout).expect("JSON output")
}

#[test]
fn inspect_reports_events_zones_and_validity() {
    let directory = TempDir::new().expect("temp dir");
    let file = feed_file(&directory);
    let assert = vulcan()
        .args(["--output", "json", "calendar", "inspect", &file])
        .assert()
        .success();
    let report = json(&assert);
    assert_eq!(report["name"], "Team");
    assert_eq!(report["valid"], true);
    assert_eq!(report["events"].as_array().map(Vec::len), Some(3));
    assert_eq!(report["zones"][0]["source"], "windows");
    assert_eq!(report["zones"][0]["iana"], "Europe/Berlin");

    vulcan()
        .args(["calendar", "inspect", &file])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Events: 3 (1 recurring, 1 overrides)",
        ))
        .stdout(predicate::str::contains(
            "Zone: W. Europe Standard Time -> Europe/Berlin (Windows name)",
        ));
}

#[test]
fn expand_applies_exdates_and_overrides_in_the_window() {
    let directory = TempDir::new().expect("temp dir");
    let file = feed_file(&directory);
    let assert = vulcan()
        .args([
            "--output",
            "json",
            "calendar",
            "expand",
            &file,
            "--from",
            "2026-12-01",
            "--to",
            "2027-01-01",
            "--zone",
            "Europe/Berlin",
        ])
        .assert()
        .success();
    let report = json(&assert);
    let locals: Vec<&str> = report["occurrences"]
        .as_array()
        .expect("occurrences")
        .iter()
        .map(|occurrence| {
            occurrence["start"]["local"]
                .as_str()
                .or_else(|| occurrence["start"]["value"].as_str())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        locals,
        [
            "2026-12-01T09:00:00",
            "2026-12-08T13:00:00",
            "2026-12-10T09:00:00",
            "2026-12-24"
        ]
    );
    assert_eq!(report["occurrences"][1]["overridden"], true);
    assert_eq!(
        report["occurrences"][1]["recurrence_id"],
        "2026-12-08T09:00:00"
    );
    assert_eq!(report["window"]["zone"], "Europe/Berlin");

    vulcan()
        .args([
            "calendar",
            "expand",
            &file,
            "--from",
            "2026-12-01",
            "--to",
            "2027-01-01",
            "--zone",
            "Europe/Berlin",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "2026-12-08 13:00-13:15  Standup (moved) [changed]",
        ))
        .stdout(predicate::str::contains(
            "2026-12-24 to 2026-12-26 (all day)  Holidays",
        ));
}

#[test]
fn expand_reads_stdin_and_defaults_to_thirty_days_from_today() {
    let assert = vulcan()
        .args([
            "--output", "json", "calendar", "expand", "-", "--zone", "UTC",
        ])
        .write_stdin(FEED)
        .assert()
        .success();
    let report = json(&assert);
    assert_eq!(report["window"]["from"], "2026-12-01T00:00:00Z");
    assert_eq!(report["window"]["to"], "2026-12-31T00:00:00Z");
    assert_eq!(report["occurrences"].as_array().map(Vec::len), Some(4));
}

#[test]
fn expand_rejects_bad_arguments_and_input() {
    let directory = TempDir::new().expect("temp dir");
    let file = feed_file(&directory);
    vulcan()
        .args(["calendar", "expand", &file, "--zone", "Mars/Olympus"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown zone"));
    vulcan()
        .args([
            "calendar",
            "expand",
            &file,
            "--from",
            "2026-12-10",
            "--to",
            "2026-12-01",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--to must be after --from"));
    vulcan()
        .args(["calendar", "expand", &file, "--from", "next week"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not a date"));
    let binary = directory.path().join("binary.ics");
    std::fs::write(&binary, [0xff, 0xfe, 0x00]).expect("write binary");
    vulcan()
        .args(["calendar", "inspect", binary.to_str().expect("utf-8 path")])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not UTF-8"));
}

/// Serves one canned HTTP response per connection.
fn serve(responses: Vec<String>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    let address = listener.local_addr().expect("address");
    std::thread::spawn(move || {
        for response in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = Vec::new();
            let mut chunk = [0_u8; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                }
            }
            let _ = stream.write_all(response.as_bytes());
        }
    });
    format!("http://{address}")
}

fn source_vault() -> TempDir {
    let vault = TempDir::new().expect("temp dir");
    std::fs::create_dir_all(vault.path().join(".vulcan")).expect("vulcan dir");
    std::fs::write(
        vault.path().join(".vulcan/config.toml"),
        r#"
[integrations.profiles.team]
connector = "webcal"
url_env = "TEAM_FEED_URL"
max_retries = 0

[integrations.routes.team]
connector = "webcal"
profile = "team"
direction = "pull"
authority = "remote"
schedule = "every 1h"
"#,
    )
    .expect("config");
    vault
}

#[test]
fn sources_refresh_into_a_replica_outside_the_vault_content() {
    let base = serve(vec![
        format!(
            "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FEED}",
            FEED.len()
        ),
        "HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
    ]);
    let vault = source_vault();
    let root = vault.path().to_str().expect("utf-8 path");
    let url = format!("{base}/private-token/team.ics");
    let run = |args: &[&str]| {
        let mut command = vulcan();
        command
            .env("TEAM_FEED_URL", &url)
            .args(["--root", root, "--output", "json"])
            .args(args);
        command.assert()
    };

    let listed = json(&run(&["calendar", "list"]).success());
    assert_eq!(listed[0]["name"], "team");
    assert_eq!(listed[0]["replicated"], false);

    let planned = json(&run(&["integration", "run", "team", "--dry-run"]).success());
    assert_eq!(planned["action"], "refresh");

    let refreshed = json(&run(&["calendar", "refresh"]).success());
    assert_eq!(refreshed["refreshed"][0]["outcome"], "updated");
    assert_eq!(refreshed["refreshed"][0]["events"], 3);
    assert_eq!(refreshed["refreshed"][0]["generation"], 1);
    assert_eq!(refreshed["refreshed"][0]["delta"]["baseline"], true);
    assert_eq!(
        refreshed["refreshed"][0]["delta"]["added"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert!(vault.path().join(".vulcan/pim/team.sqlite").is_file());

    let again = json(&run(&["integration", "run", "team"]).success());
    assert_eq!(again["outcome"], "not_modified");

    let status = json(&run(&["integration", "status", "team"]).success());
    assert_eq!(status["source"]["events"], 3);
    assert_eq!(status["runtime"]["last_run"]["outcome"], "completed");
    // Refreshed just now, so a scheduled run has nothing due.
    let scheduled = json(&run(&["integration", "run", "--scheduled"]).success());
    assert_eq!(scheduled["due"], serde_json::json!([]));
}

#[test]
fn failed_refreshes_never_print_the_feed_url() {
    let base = serve(vec![
        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
    ]);
    let vault = source_vault();
    let root = vault.path().to_str().expect("utf-8 path");
    let assert = vulcan()
        .env("TEAM_FEED_URL", format!("{base}/private-token/team.ics"))
        .args(["--root", root, "calendar", "refresh", "team"])
        .assert()
        .failure();
    let output = String::from_utf8_lossy(&assert.get_output().stderr).into_owned()
        + &String::from_utf8_lossy(&assert.get_output().stdout);
    assert!(output.contains("HTTP 403"), "{output}");
    assert!(!output.contains("private-token"), "{output}");

    let missing = vulcan()
        .env_remove("TEAM_FEED_URL")
        .args(["--root", root, "calendar", "refresh", "team"])
        .assert()
        .failure();
    let output = String::from_utf8_lossy(&missing.get_output().stderr).into_owned();
    assert!(output.contains("`TEAM_FEED_URL`"), "{output}");
}

#[test]
#[allow(clippy::too_many_lines)] // One vault walks refresh, agenda and scopes.
fn agenda_reads_refreshed_sources_in_a_window() {
    let base = serve(vec![format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FEED}",
        FEED.len()
    )]);
    let vault = source_vault();
    let root = vault.path().to_str().expect("utf-8 path");
    let url = format!("{base}/team.ics");
    let run = |args: &[&str]| {
        let mut command = vulcan();
        command
            .env("TEAM_FEED_URL", &url)
            .args(["--root", root, "--output", "json"])
            .args(args);
        command.assert()
    };

    let before = json(
        &run(&[
            "calendar",
            "agenda",
            "--offline",
            "--from",
            "2026-12-01",
            "--zone",
            "Europe/Berlin",
        ])
        .success(),
    );
    assert_eq!(before["sources"][0]["refreshed_unix_seconds"], Value::Null);
    assert_eq!(before["occurrences"], serde_json::json!([]));

    run(&["calendar", "refresh"]).success();
    let agenda = json(
        &run(&[
            "calendar",
            "agenda",
            "--from",
            "2026-12-01",
            "--to",
            "2026-12-31",
            "--zone",
            "Europe/Berlin",
        ])
        .success(),
    );
    assert_eq!(agenda["reproducible"], false);
    let rows: Vec<(String, String)> = agenda["occurrences"]
        .as_array()
        .expect("occurrences")
        .iter()
        .map(|row| {
            (
                row["source"].as_str().unwrap_or_default().to_string(),
                row["summary"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("team".to_string(), "Standup".to_string()),
            ("team".to_string(), "Standup (moved)".to_string()),
            ("team".to_string(), "Standup".to_string()),
            ("team".to_string(), "Holidays".to_string()),
        ]
    );

    let free = json(
        &run(&[
            "calendar",
            "free",
            "--from",
            "2026-12-01",
            "--to",
            "2026-12-02",
            "--zone",
            "Europe/Berlin",
            "--minutes",
            "45",
            "--day-start",
            "08:00",
            "--day-end",
            "12:00",
        ])
        .success(),
    );
    assert_eq!(free["reproducible"], false);
    assert_eq!(free["sources"][0]["source"], "team");
    assert_eq!(
        free["slots"],
        serde_json::json!([
            {"start": "2026-12-01T08:00:00+01:00", "end": "2026-12-01T09:00:00+01:00", "minutes": 60},
            {"start": "2026-12-01T09:15:00+01:00", "end": "2026-12-01T12:00:00+01:00", "minutes": 165},
        ])
    );
    run(&["calendar", "free", "--day-start", "08:00"]).failure();

    let event = json(&run(&["calendar", "event", "standup@example.com"]).success());
    let summaries: Vec<&str> = event
        .as_array()
        .expect("events")
        .iter()
        .map(|row| row["summary"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(summaries, ["Standup", "Standup (moved)"]);
    assert_eq!(event[0]["source"], "team");

    // A profile that names no sources sees none of them.
    let restricted = json(
        &vulcan()
            .args([
                "--root",
                root,
                "--output",
                "json",
                "--permissions",
                "readonly",
            ])
            .args([
                "calendar",
                "agenda",
                "--from",
                "2026-12-01",
                "--to",
                "2026-12-31",
            ])
            .assert()
            .success(),
    );
    assert_eq!(restricted["occurrences"], serde_json::json!([]));
    assert_eq!(restricted["sources"], serde_json::json!([]));
    let denied = vulcan()
        .args(["--root", root, "--permissions", "readonly"])
        .args(["calendar", "agenda", "--source", "team"])
        .assert()
        .failure();
    let output = String::from_utf8_lossy(&denied.get_output().stderr).into_owned();
    assert!(output.contains("source `team`"), "{output}");

    let unknown = vulcan()
        .args(["--root", root, "calendar", "agenda", "--source", "nope"])
        .assert()
        .failure();
    let output = String::from_utf8_lossy(&unknown.get_output().stderr).into_owned();
    assert!(
        output.contains("no calendar source named `nope`"),
        "{output}"
    );
}

#[test]
fn contacts_are_searched_and_shown_from_contact_sources() {
    use vulcan_app::pim::replica::{replica_path, Replica, Resource};
    let vault = TempDir::new().expect("temp dir");
    std::fs::create_dir_all(vault.path().join(".vulcan")).expect("vulcan dir");
    std::fs::write(
        vault.path().join(".vulcan/config.toml"),
        "[integrations.routes.people]\nconnector = \"carddav\"\nprofile = \"people\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
    )
    .expect("config");
    let paths = vulcan_core::VaultPaths::new(vault.path());
    let mut replica = Replica::open(&replica_path(&paths, "people")).expect("replica");
    replica
        .replace_all(
            &[Resource {
                href: "/ab/kim.vcf".into(),
                etag: None,
                body: b"BEGIN:VCARD\r\nVERSION:4.0\r\nUID:kim\r\nFN:Kim Lee\r\nEMAIL;TYPE=work:kim@example.invalid\r\nTEL:+49 30 1234567\r\nBDAY:--0301\r\nEND:VCARD\r\n".to_vec(),
            }],
            &[],
        )
        .expect("store");
    let root = vault.path().to_str().expect("utf-8 path");

    let found = json(
        &vulcan()
            .args([
                "--root", root, "--output", "json", "contact", "search", "lee",
            ])
            .assert()
            .success(),
    );
    assert_eq!(found[0]["uid"], "kim");
    assert_eq!(found[0]["source"], "people");
    let mutt = vulcan()
        .args([
            "--root", root, "contact", "search", "kim@", "--format", "mutt",
        ])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&mutt.get_output().stdout),
        "vulcan: 1 addresses\nkim@example.invalid\tKim Lee\t\n"
    );
    let aerc = vulcan()
        .args([
            "--root", root, "contact", "search", "Lee", "--format", "aerc",
        ])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&aerc.get_output().stdout),
        "kim@example.invalid\tKim Lee\n"
    );
    let none = vulcan()
        .args([
            "--root", root, "contact", "search", "zz", "--format", "mutt",
        ])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&none.get_output().stdout),
        "vulcan: 0 addresses\n"
    );
    vulcan()
        .args(["--root", root, "contact", "show", "kim"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "email (work): kim@example.invalid",
        ))
        .stdout(predicate::str::contains("birthday: --03-01"));
    let hidden = json(
        &vulcan()
            .args([
                "--root",
                root,
                "--output",
                "json",
                "--permissions",
                "readonly",
            ])
            .args(["contact", "search", ""])
            .assert()
            .success(),
    );
    assert_eq!(hidden, serde_json::json!([]));
    vulcan()
        .args(["--root", root, "contact", "show", "nobody"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no contact with UID `nobody`"));
}

#[test]
fn replicas_survive_cache_rebuilds_and_refetch_after_deletion() {
    let ok = || {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FEED}",
            FEED.len()
        )
    };
    let base = serve(vec![ok(), ok()]);
    let vault = source_vault();
    let root = vault.path().to_str().expect("utf-8 path");
    let url = format!("{base}/team.ics");
    let run = |args: &[&str]| {
        let mut command = vulcan();
        command
            .env("TEAM_FEED_URL", &url)
            .args(["--root", root, "--output", "json"])
            .args(args);
        command.assert()
    };
    let agenda = || {
        json(
            &run(&[
                "calendar",
                "agenda",
                "--offline",
                "--from",
                "2026-12-01",
                "--to",
                "2026-12-31",
                "--zone",
                "Europe/Berlin",
            ])
            .success(),
        )["occurrences"]
            .clone()
    };

    run(&["calendar", "refresh"]).success();
    let before = agenda();
    assert_eq!(before.as_array().map(Vec::len), Some(4));

    // Rebuilding the cache never touches the replica.
    run(&["index", "scan", "--full"]).success();
    let cache = vault.path().join(".vulcan/cache.db");
    if cache.exists() {
        std::fs::remove_file(&cache).expect("remove cache");
    }
    assert_eq!(agenda(), before);

    // Deleting the replica is safe: the next refresh fetches the same data.
    let replica = vault.path().join(".vulcan/pim/team.sqlite");
    std::fs::remove_file(&replica).expect("remove replica");
    assert_eq!(agenda(), serde_json::json!([]));
    run(&["calendar", "refresh"]).success();
    assert_eq!(agenda(), before);
}

#[test]
fn notes_bind_to_source_events_and_show_as_backlinks() {
    let base = serve(vec![format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FEED}",
        FEED.len()
    )]);
    let vault = source_vault();
    std::fs::write(
        vault.path().join("Standup.md"),
        "---\ntitle: Standup\n---\nNotes.\n",
    )
    .expect("note");
    let root = vault.path().to_str().expect("utf-8 path");
    let url = format!("{base}/team.ics");
    let run = |args: &[&str]| {
        let mut command = vulcan();
        command
            .env("TEAM_FEED_URL", &url)
            .args(["--root", root, "--output", "json"])
            .args(args);
        command.assert()
    };
    run(&["calendar", "refresh"]).success();
    run(&["index", "scan"]).success();

    let add = [
        "integration",
        "binding",
        "add",
        "Standup.md",
        "team",
        "standup@example.com",
        "--no-commit",
    ];
    let mut preview = add.to_vec();
    preview.push("--dry-run");
    run(&preview).success();
    assert!(!std::fs::read_to_string(vault.path().join("Standup.md"))
        .expect("note")
        .contains("bindings"));
    run(&add).success();
    let text = std::fs::read_to_string(vault.path().join("Standup.md")).expect("note");
    assert!(text.contains("remote_type: event"), "{text}");

    let listed = json(&run(&["integration", "binding", "list", "team"]).success());
    assert_eq!(listed[0]["path"], "Standup.md");
    assert_eq!(listed[0]["bindings"][0]["relation"], "reference");
    let validated = json(&run(&["integration", "binding", "validate"]).success());
    assert_eq!(validated["valid"], true);
    let event = json(&run(&["calendar", "event", "standup@example.com"]).success());
    assert_eq!(event[0]["linked_notes"], serde_json::json!(["Standup.md"]));

    let unknown = vulcan()
        .args([
            "--root",
            root,
            "integration",
            "binding",
            "add",
            "Standup.md",
        ])
        .args(["team", "nope", "--no-commit"])
        .assert()
        .failure();
    let output = String::from_utf8_lossy(&unknown.get_output().stderr).into_owned();
    assert!(output.contains("no longer in source"), "{output}");

    run(&[
        "integration",
        "binding",
        "remove",
        "Standup.md",
        "team",
        "standup@example.com",
        "--no-commit",
    ])
    .success();
    assert_eq!(
        std::fs::read_to_string(vault.path().join("Standup.md")).expect("note"),
        "---\ntitle: Standup\n---\nNotes.\n"
    );
}

#[test]
fn meeting_notes_are_created_once_from_source_events() {
    let base = serve(vec![format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FEED}",
        FEED.len()
    )]);
    let vault = source_vault();
    let root = vault.path().to_str().expect("utf-8 path");
    let url = format!("{base}/team.ics");
    let run = |args: &[&str]| {
        let mut command = vulcan();
        command
            .env("TEAM_FEED_URL", &url)
            .args(["--root", root, "--output", "json"])
            .args(args);
        command.assert()
    };
    run(&["calendar", "refresh"]).success();
    run(&["index", "scan"]).success();

    let repeats = vulcan()
        .args([
            "--root",
            root,
            "calendar",
            "meeting-note",
            "standup@example.com",
        ])
        .assert()
        .failure();
    let output = String::from_utf8_lossy(&repeats.get_output().stderr).into_owned();
    assert!(output.contains("repeats"), "{output}");

    let note = [
        "calendar",
        "meeting-note",
        "standup@example.com",
        "--occurrence",
        "2026-12-08T09:00:00",
        "--no-commit",
    ];
    let mut preview = note.to_vec();
    preview.push("--dry-run");
    let planned = json(&run(&preview).success());
    let path = planned["plan"]["path"].as_str().expect("path").to_string();
    assert_eq!(path, "Meetings/2026-12-08 Standup (moved).md");
    assert!(!vault.path().join(&path).exists());

    run(&note).success();
    let text = std::fs::read_to_string(vault.path().join(&path)).expect("note");
    assert!(
        text.contains("recurrence_id: 2026-12-08T09:00:00"),
        "{text}"
    );
    assert!(text.contains("start: 2026-12-08T13:00:00"), "{text}");
    run(&note).failure();
}

#[test]
fn starter_event_and_person_types_validate_vault_records() {
    let vault = TempDir::new().expect("temp dir");
    let root_path = vault.path();
    std::fs::create_dir_all(root_path.join("Events")).expect("dir");
    std::fs::create_dir_all(root_path.join("People")).expect("dir");
    std::fs::write(root_path.join("mdbase.yaml"), "spec_version: '0.3.0'\n").expect("config");
    std::fs::write(
        root_path.join("Events/Offsite.md"),
        "---\ntype: event\ntitle: Offsite\ndate: 2026-12-10\nstart: 2026-12-10T09:00:00\nrrule: FREQ=WEEKLY;COUNT=3\n---\n",
    )
    .expect("event");
    std::fs::write(
        root_path.join("Events/Broken.md"),
        "---\ntype: event\ntitle: Broken\n---\n",
    )
    .expect("event");
    std::fs::write(
        root_path.join("People/Kim.md"),
        "---\ntype: person\nemail: kim@example.invalid\nbirthday: --03-01\n---\n",
    )
    .expect("person");
    let root = root_path.to_str().expect("utf-8 path");

    let installed = json(
        &vulcan()
            .args(["--root", root, "--output", "json"])
            .args(["calendar", "types", "install", "--no-commit"])
            .assert()
            .success(),
    );
    assert_eq!(
        installed["installed"],
        serde_json::json!(["_types/event.md", "_types/person.md"])
    );
    let validated = vulcan()
        .args(["--root", root, "--output", "json", "mdbase", "validate"])
        .assert()
        .success();
    let report = json(&validated);
    let invalid: Vec<&str> = report["result"]["records"]
        .as_array()
        .expect("records")
        .iter()
        .filter(|record| record["valid"] == false)
        .filter_map(|record| record["path"].as_str())
        .collect();
    assert_eq!(invalid, ["Events/Broken.md"]);

    let again = json(
        &vulcan()
            .args(["--root", root, "--output", "json"])
            .args(["calendar", "types", "install", "--no-commit"])
            .assert()
            .success(),
    );
    assert_eq!(again["installed"], serde_json::json!([]));
}

#[test]
fn full_calendar_notes_and_settings_are_adapted() {
    let vault = TempDir::new().expect("temp dir");
    let root_path = vault.path();
    std::fs::create_dir_all(root_path.join(".obsidian/plugins/full-calendar")).expect("dir");
    std::fs::create_dir_all(root_path.join(".vulcan")).expect("dir");
    std::fs::write(
        root_path.join(".obsidian/plugins/full-calendar/data.json"),
        r#"{"calendarSources":[{"type":"local","name":"Personal","directory":"Calendar"},{"type":"ical","name":"Holidays","url":"https://feeds.example.invalid/h.ics"}]}"#,
    )
    .expect("settings");
    std::fs::create_dir_all(root_path.join("Calendar")).expect("dir");
    std::fs::write(
        root_path.join("Calendar/(Every MON) Standup.md"),
        "---\ntitle: Standup\ntype: recurring\ndaysOfWeek: [M]\nstartRecur: 2026-12-07\nallDay: false\nstartTime: \"09:00\"\nendTime: \"09:15\"\nskipDates: [2026-12-14]\n---\n",
    )
    .expect("note");
    let root = root_path.to_str().expect("utf-8 path");
    let run = |args: &[&str]| {
        let mut command = vulcan();
        command
            .args(["--root", root, "--output", "json"])
            .args(args);
        command.assert()
    };
    run(&["index", "scan"]).success();

    let listed = json(&run(&["calendar", "full-calendar", "list"]).success());
    assert_eq!(listed[0]["native"]["set"]["rrule"], "FREQ=WEEKLY;BYDAY=MO");
    assert_eq!(
        listed[0]["native"]["set"]["exdates"],
        serde_json::json!(["2026-12-14"])
    );

    let imported = json(&run(&["calendar", "full-calendar", "import-settings"]).success());
    assert_eq!(imported["imported"][0]["route"], "holidays");
    run(&["integration", "validate"]).success();

    run(&["calendar", "full-calendar", "migrate", "--no-commit"]).success();
    let text =
        std::fs::read_to_string(root_path.join("Calendar/(Every MON) Standup.md")).expect("note");
    assert!(
        text.contains("type: event") && !text.contains("daysOfWeek"),
        "{text}"
    );
}

#[test]
fn reads_refresh_stale_sources_and_fall_back_to_the_replica() {
    let base = serve(vec![format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FEED}",
        FEED.len()
    )]);
    let vault = source_vault();
    let root = vault.path().to_str().expect("utf-8 path");
    let url = format!("{base}/team.ics");
    let agenda = |url: &str, extra: &[&str]| {
        let mut command = vulcan();
        command
            .env("TEAM_FEED_URL", url)
            .args(["--root", root, "--output", "json", "calendar", "agenda"])
            .args(extra)
            .args(["--from", "2026-12-01", "--to", "2026-12-31"])
            .args(["--zone", "Europe/Berlin"]);
        command.assert().success()
    };

    // The first read refreshes the never-refreshed source by itself.
    let first = agenda(&url, &[]);
    let rows = json(&first)["occurrences"].as_array().map(Vec::len);
    assert_eq!(rows, Some(4));
    assert!(json(&first)["sources"][0]["refreshed_unix_seconds"].is_u64());

    // Within `max_age_seconds` a read does not contact the server again (it
    // served exactly one response and is gone).
    let second = agenda(&url, &[]);
    assert_eq!(
        json(&second)["occurrences"].as_array().map(Vec::len),
        Some(4)
    );

    // A source that is old enough but unreachable answers from the replica and
    // says so, without printing the endpoint.
    let replica = vault.path().join(".vulcan/pim/team.sqlite");
    let connection = rusqlite::Connection::open(&replica).expect("replica");
    connection
        .execute(
            "UPDATE meta SET value = '1000' WHERE key = 'refreshed_unix_seconds'",
            [],
        )
        .expect("age the replica");
    drop(connection);
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        format!("http://127.0.0.1:{port}/secret-token/team.ics")
    };
    let stale = agenda(&closed, &[]);
    assert_eq!(
        json(&stale)["occurrences"].as_array().map(Vec::len),
        Some(4)
    );
    let stderr = String::from_utf8_lossy(&stale.get_output().stderr).to_string();
    assert!(stderr.contains("could not be refreshed"), "{stderr}");
    assert!(stderr.contains("showing data from"), "{stderr}");
    assert!(!stderr.contains("secret-token"), "{stderr}");
    assert!(json(&stale)["sources"][0]["last_error"].is_string());
}

#[test]
fn task_lists_show_in_tasks_and_the_agenda() {
    use vulcan_app::pim::replica::{meta, replica_path, Replica, Resource};
    let vault = TempDir::new().expect("temp dir");
    std::fs::create_dir_all(vault.path().join(".vulcan")).expect("vulcan dir");
    std::fs::write(
        vault.path().join(".vulcan/config.toml"),
        "[integrations.routes.home]\nconnector = \"caldav\"\nprofile = \"home\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
    )
    .expect("config");
    let paths = vulcan_core::VaultPaths::new(vault.path());
    Replica::open(&replica_path(&paths, "home"))
        .expect("replica")
        .replace_all(
            &[Resource {
                href: "/cal/home/list.ics".into(),
                etag: None,
                body: b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:bins\r\nSUMMARY:Bins\r\nDUE;VALUE=DATE:20261202\r\nRRULE:FREQ=WEEKLY\r\nPRIORITY:1\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:milk\r\nSUMMARY:Milk\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:taxes\r\nSUMMARY:Taxes\r\nSTATUS:COMPLETED\r\nEND:VTODO\r\nEND:VCALENDAR\r\n".to_vec(),
            }],
            &[(meta::REFRESHED, Some("1796083200"))],
        )
        .expect("store");
    let root = vault.path().to_str().expect("utf-8 path");

    let open = json(
        &vulcan()
            .args([
                "--root",
                root,
                "--output",
                "json",
                "calendar",
                "tasks",
                "--offline",
            ])
            .assert()
            .success(),
    );
    assert_eq!(open["reproducible"], false);
    let summaries: Vec<&str> = open["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .map(|task| task["summary"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(summaries, ["Bins", "Milk"]);
    assert_eq!(open["tasks"][0]["due"]["value"], "2026-12-02");
    assert_eq!(open["tasks"][0]["source"], "home");

    vulcan()
        .args([
            "--root",
            root,
            "calendar",
            "tasks",
            "--status",
            "done",
            "--offline",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("[x] Taxes\t[home]"));
    vulcan()
        .args(["--root", root, "calendar", "tasks", "--status", "later"])
        .assert()
        .failure();

    vulcan()
        .args([
            "--root",
            root,
            "calendar",
            "agenda",
            "--offline",
            "--from",
            "2026-12-01",
            "--to",
            "2026-12-10",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "[ ] Bins · due 2026-12-02 · priority 1\t[home]",
        ))
        .stdout(predicate::str::contains("due 2026-12-09"));
}

#[test]
fn doctor_reports_failing_sources_and_uids_read_twice() {
    use vulcan_app::pim::replica::{meta, replica_path, Replica, Resource};
    let vault = TempDir::new().expect("temp dir");
    std::fs::create_dir_all(vault.path().join(".vulcan")).expect("vulcan dir");
    let route = |name: &str, connector: &str| {
        format!("[integrations.routes.{name}]\nconnector = \"{connector}\"\nprofile = \"{name}\"\ndirection = \"pull\"\nauthority = \"remote\"\n")
    };
    std::fs::write(
        vault.path().join(".vulcan/config.toml"),
        route("team", "webcal") + &route("mirror", "caldav"),
    )
    .expect("config");
    let paths = vulcan_core::VaultPaths::new(vault.path());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        .to_string();
    for (name, href, error) in [
        ("team", "feed", Some("HTTP 403")),
        ("mirror", "/cal/talk.ics", None),
    ] {
        Replica::open(&replica_path(&paths, name))
            .expect("replica")
            .replace_all(
                &[Resource {
                    href: href.into(),
                    etag: None,
                    body: FEED.as_bytes().to_vec(),
                }],
                &[
                    (meta::REFRESHED, Some(now.as_str())),
                    (meta::LAST_ERROR, error),
                ],
            )
            .expect("store");
    }
    let root = vault.path().to_str().expect("utf-8 path");

    let report = json(
        &vulcan()
            .args(["--root", root, "--output", "json", "doctor"])
            .assert()
            .success(),
    );
    let codes: Vec<&str> = report["sources"]
        .as_array()
        .expect("sources section")
        .iter()
        .map(|issue| issue["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["source-refresh-failed", "duplicate-source-uid"]);
    assert_eq!(report["summary"]["sources"], 2);
    let shared = report["sources"][1]["message"].as_str().unwrap();
    assert!(
        shared.starts_with("sources `mirror` and `team` both hold"),
        "{shared}"
    );
    vulcan()
        .args(["--root", root, "doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Calendar and contact sources"))
        .stdout(predicate::str::contains("HTTP 403"));
    vulcan()
        .args(["--root", root, "doctor", "--fail-on-issues"])
        .assert()
        .failure();

    // A profile that reads no sources sees none of this.
    let hidden = json(
        &vulcan()
            .args([
                "--root",
                root,
                "--output",
                "json",
                "--permissions",
                "readonly",
                "doctor",
            ])
            .assert()
            .success(),
    );
    assert!(hidden.get("sources").is_none(), "{hidden}");
}

#[test]
fn the_task_inbox_plans_then_turns_server_tasks_into_task_notes_once() {
    use vulcan_app::pim::replica::{meta, replica_path, Replica, Resource};
    let base = serve(vec![
        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
    ]);
    let vault = TempDir::new().expect("temp dir");
    std::fs::create_dir_all(vault.path().join(".vulcan")).expect("vulcan dir");
    std::fs::write(
        vault.path().join(".vulcan/config.toml"),
        format!(
            r#"
[integrations.profiles.home]
connector = "caldav"
url = "{base}/cal/home/"
max_retries = 0

[integrations.routes.shopping]
connector = "caldav"
profile = "home"
direction = "pull"
authority = "remote"
owner_device = "hub"
task_inbox = {{ folder = "Inbox", after = "delete" }}
"#
        ),
    )
    .expect("config");
    let paths = vulcan_core::VaultPaths::new(vault.path());
    let collection = format!("{base}/cal/home/");
    Replica::open(&replica_path(&paths, "shopping"))
        .expect("replica")
        .replace_all(
            &[Resource {
                href: "/cal/home/milk.ics".into(),
                etag: Some("\"1\"".into()),
                body: b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:milk\r\nSUMMARY:Milk\r\nDUE;VALUE=DATE:20261228\r\nEND:VTODO\r\nEND:VCALENDAR\r\n".to_vec(),
            }],
            &[
                (meta::REFRESHED, Some("1796083200")),
                (meta::COLLECTION, Some(collection.as_str())),
            ],
        )
        .expect("store");
    let root = vault.path().to_str().expect("utf-8 path");
    vulcan().args(["--root", root, "scan"]).assert().success();
    let inbox = |extra: &[&str]| {
        let mut command = vulcan();
        command
            .env("VULCAN_RUNNER", "hub")
            .args(["--root", root, "--output", "json", "calendar", "inbox"])
            .args(extra);
        command
    };

    let planned = json(&inbox(&["--dry-run", "--offline"]).assert().success());
    let item = &planned["inboxes"][0]["items"][0];
    assert_eq!(item["uid"], "milk");
    assert_eq!(item["note"], "Inbox/Milk.md");
    assert_eq!(item["note_action"], "created");
    assert_eq!(item["server"], "planned");
    assert_eq!(planned["inboxes"][0]["after"], "delete");
    assert!(!vault.path().join("Inbox").exists());

    // Another device refuses live runs.
    vulcan()
        .env("VULCAN_RUNNER", "laptop")
        .args(["--root", root, "calendar", "inbox", "shopping", "--offline"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("owner_device"));

    let ran = json(&inbox(&["--offline"]).assert().success());
    let item = &ran["inboxes"][0]["items"][0];
    assert_eq!(item["note_action"], "created");
    assert_eq!(item["server"], "deleted");
    let note = std::fs::read_to_string(vault.path().join("Inbox/Milk.md")).expect("note");
    assert!(note.contains("due: 2026-12-28"), "{note}");
    assert!(note.contains("remote_id: milk"), "{note}");

    // The replica still lists the task until the next refresh; nothing happens twice.
    let again = json(&inbox(&["--offline"]).assert().success());
    assert_eq!(again["inboxes"][0]["items"], serde_json::json!([]));
    assert_eq!(
        std::fs::read_dir(vault.path().join("Inbox"))
            .expect("inbox")
            .count(),
        1
    );
}
