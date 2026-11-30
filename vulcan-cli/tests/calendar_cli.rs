//! `vulcan calendar inspect|expand`: stateless iCalendar commands.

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
