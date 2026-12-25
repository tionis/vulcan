//! Opt-in conformance run against a real HedgeDoc 1 server.
//!
//! Skipped unless `VULCAN_HEDGEDOC_CONFORMANCE` holds the base URL of a
//! running HedgeDoc 1.10.4 or later that lets guests create and edit notes
//! (`CMD_ALLOW_ANONYMOUS=true`, `CMD_ALLOW_ANONYMOUS_EDITS=true`,
//! `CMD_DEFAULT_PERMISSION=freely`). `scripts/hedgedoc-conformance.sh` starts
//! a pinned release with SQLite and runs this test. It also needs `curl`.
//! Notes are created through `POST /new` and read through
//! `GET /<id>/download`; everything else goes through `vulcan`, including the
//! realtime writes.

use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;

use assert_cmd::Command;
use tempfile::TempDir;

fn server_url() -> Option<String> {
    let url = std::env::var("VULCAN_HEDGEDOC_CONFORMANCE").ok()?;
    let url = url.trim().trim_end_matches('/');
    (!url.is_empty() && url != "0").then(|| url.to_string())
}

fn curl(args: &[&str]) -> (u16, String) {
    let output = StdCommand::new("curl")
        .args(["-sS", "-o", "-", "-w", "\n%{http_code}"])
        .args(args)
        .output()
        .expect("curl runs");
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", "0"));
    (code.trim().parse().unwrap_or(0), body.to_string())
}

/// Creates a guest note holding `text`; its URL.
fn create_note(base: &str, text: &str) -> String {
    let output = StdCommand::new("curl")
        .args([
            "-sS",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code} %{redirect_url}",
        ])
        .args(["-X", "POST", "-H", "Content-Type: text/markdown"])
        .args(["--data-binary", text])
        .arg(format!("{base}/new"))
        .output()
        .expect("curl runs");
    let answer = String::from_utf8_lossy(&output.stdout).to_string();
    let (code, location) = answer.split_once(' ').unwrap_or((&answer, ""));
    assert_eq!(code, "302", "note creation failed: {answer}");
    assert!(location.starts_with(base), "{location}");
    location.to_string()
}

fn note_text(url: &str) -> String {
    let (code, body) = curl(&[&format!("{url}/download")]);
    assert_eq!(code, 200, "download failed: {body}");
    body
}

fn vault(temp: &Path, name: &str, base: &str) -> std::path::PathBuf {
    let root = temp.join(name);
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::create_dir_all(root.join("Pads")).unwrap();
    fs::write(
        root.join(".vulcan/config.toml"),
        format!(
            r#"
[integrations.hedgedoc.profiles.pad]
server_url = '{base}'
cookie_store = false

[integrations.routes.pad]
connector = "hedgedoc"
profile = "pad"
direction = "mirror"
authority = "review"
local_root = "Pads"
"#
        ),
    )
    .unwrap();
    root
}

fn run(temp: &Path, root: &Path) -> (bool, serde_json::Value) {
    let output = Command::cargo_bin("vulcan")
        .unwrap()
        .args(["--root", root.to_str().unwrap(), "--output", "json"])
        .args(["integration", "run", "pad"])
        .env("XDG_CONFIG_HOME", temp.join("config-home"))
        .output()
        .unwrap();
    let report = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "no JSON report: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.success(), report)
}

/// The HedgeDoc part of a route run report. `integration run` prints one
/// `RouteRunReport` per route with the per-step report under `hedgedoc`; an
/// early stop may print the bare step report, so fall back to the top level.
fn hedgedoc(report: &serde_json::Value) -> &serde_json::Value {
    match &report["hedgedoc"] {
        serde_json::Value::Null => report,
        inner => inner,
    }
}

#[test]
fn a_real_hedgedoc_server_round_trips_through_a_mirror_route() {
    let Some(base) = server_url() else {
        eprintln!("skipped: set VULCAN_HEDGEDOC_CONFORMANCE to a HedgeDoc URL to run");
        return;
    };
    let temp = TempDir::new().unwrap();
    let url = create_note(&base, "# Plan\n\nfrom HedgeDoc\n");
    let note = |body: &str| format!("---\ntags: [kept]\nhedgedoc: {url}\n---\n{body}");

    // A bound note with an empty body takes the HedgeDoc text.
    let first = vault(temp.path(), "first", &base);
    fs::write(first.join("Pads/Plan.md"), note("")).unwrap();
    let (ok, report) = run(temp.path(), &first);
    assert!(ok, "{report}");
    assert_eq!(hedgedoc(&report)["actions"][0]["kind"], "pull", "{report}");
    assert_eq!(
        fs::read_to_string(first.join("Pads/Plan.md")).unwrap(),
        note("# Plan\n\nfrom HedgeDoc\n")
    );

    // A vault edit is written through the realtime protocol; only the body
    // reaches HedgeDoc.
    fs::write(
        first.join("Pads/Plan.md"),
        note("# Plan\n\nfrom the vault, mit Umlauten: äöü\n"),
    )
    .unwrap();
    let (ok, report) = run(temp.path(), &first);
    assert!(ok, "{report}");
    assert_eq!(hedgedoc(&report)["actions"][0]["kind"], "push", "{report}");
    assert_eq!(
        note_text(&url),
        "# Plan\n\nfrom the vault, mit Umlauten: äöü\n"
    );
    let (ok, report) = run(temp.path(), &first);
    assert!(ok, "{report}");
    assert!(
        hedgedoc(&report)["actions"]
            .as_array()
            .is_none_or(|actions| actions.iter().all(|action| action["kind"] != "push")),
        "a repeat run writes nothing: {report}"
    );

    // A second vault bound to the same note edits it; the first vault's
    // edit to another line merges, one to the same line stops the run.
    let second = vault(temp.path(), "second", &base);
    fs::write(second.join("Pads/Plan.md"), note("")).unwrap();
    let (ok, report) = run(temp.path(), &second);
    assert!(ok, "{report}");
    fs::write(
        second.join("Pads/Plan.md"),
        note("# Plan\n\nfrom the vault, mit Umlauten: äöü\n\nsecond vault\n"),
    )
    .unwrap();
    let (ok, report) = run(temp.path(), &second);
    assert!(ok, "{report}");
    fs::write(
        first.join("Pads/Plan.md"),
        note("# Plan for real\n\nfrom the vault, mit Umlauten: äöü\n"),
    )
    .unwrap();
    let (ok, report) = run(temp.path(), &first);
    assert!(ok, "{report}");
    let merged = "# Plan for real\n\nfrom the vault, mit Umlauten: äöü\n\nsecond vault\n";
    assert_eq!(note_text(&url), merged);
    assert_eq!(
        fs::read_to_string(first.join("Pads/Plan.md")).unwrap(),
        note(merged)
    );

    let edited = "# Plan for real\n\nfrom the vault, mit Umlauten: äöü\n\nfirst vault\n";
    fs::write(first.join("Pads/Plan.md"), note(edited)).unwrap();
    let (ok, report) = run(temp.path(), &first);
    assert!(ok, "{report}");
    fs::write(
        second.join("Pads/Plan.md"),
        note("# Plan\n\nfrom the vault, mit Umlauten: äöü\n\nsecond vault, again\n"),
    )
    .unwrap();
    let (ok, report) = run(temp.path(), &second);
    assert!(!ok, "both sides changed the last line: {report}");
    assert_eq!(hedgedoc(&report)["conflicts"], 1, "{report}");
    assert_eq!(note_text(&url), edited, "a conflict writes nothing");
}
