#![allow(clippy::case_sensitive_file_extension_comparisons)]
//! Audience-safe publication (9.41) end to end over the mixed-audience
//! fixture vault: an Outline ZIP export, a dry-run Outline publication
//! against a mock server, a bound ZIP export profile, and an integration
//! route. Every secret below is something a player must never see.

#![allow(clippy::too_many_lines)]

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use zip::ZipArchive;

/// Text from GM-only, private, and explicit notes, and from aliases of
/// links to them.
const SECRETS: &[&str] = &[
    "GM Plot",
    "harmless alias",
    "Private Idea",
    "villain",
    "Twist",
    "twin",
    "Explicit",
    "Adult content",
];

fn fixture(temp: &TempDir) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults/audiences");
    let destination = temp.path().join("vault");
    copy_dir(&source, &destination);
    vulcan(&destination).arg("scan").assert().success();
    destination
}

fn copy_dir(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("destination dir");
    for entry in fs::read_dir(source).expect("fixture dir") {
        let entry = entry.expect("fixture entry");
        let target = destination.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy fixture file");
        }
    }
}

fn vulcan(vault: &Path) -> Command {
    let mut command = Command::cargo_bin("vulcan").expect("binary should build");
    command
        .env("XDG_CONFIG_HOME", vault.join("../config-home"))
        .env("VULCAN_TEST_OUTLINE_TOKEN", "test-outline-token")
        .args(["--root", vault.to_str().expect("utf-8 vault path")]);
    command
}

fn append_config(vault: &Path, text: &str) {
    let path = vault.join(".vulcan/config.toml");
    let mut config = fs::read_to_string(&path).expect("fixture config");
    config.push_str(text);
    fs::write(path, config).expect("write config");
}

fn outline_profile(base_url: &str) -> String {
    format!(
        r#"
[publish.outline.profiles.players]
base_url = "{base_url}"
collection_id = "11111111-1111-4111-8111-111111111111"
collection_title = "Players"
query = 'from notes where file.path starts_with "World/"'
token_env = "VULCAN_TEST_OUTLINE_TOKEN"
max_retries = 0
permissions = "player"
"#
    )
}

/// A mock Outline server that answers every request with an empty listing
/// and records the request paths.
fn mock_outline() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock Outline listener");
    let address = listener.local_addr().expect("mock Outline address");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                return;
            };
            let mut buffer = [0_u8; 16_384];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let path = request
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
            recorded.lock().expect("requests lock").push(path);
            let body = r#"{"data":[],"pagination":{"total":0}}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        }
    });
    (format!("http://{address}"), requests)
}

fn zip_entries(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut archive = ZipArchive::new(fs::File::open(path).expect("zip file")).expect("zip");
    (0..archive.len())
        .map(|index| {
            let mut file = archive.by_index(index).expect("zip entry");
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).expect("zip bytes");
            (file.name().expect("zip entry name").to_string(), bytes)
        })
        .collect()
}

fn assert_no_secrets(published: &str) {
    for secret in SECRETS {
        assert!(
            !published.contains(secret),
            "published content leaks `{secret}`:\n{published}"
        );
    }
}

#[test]
fn outline_zip_of_a_bound_profile_publishes_only_what_players_may_read() {
    let temp = TempDir::new().expect("temp dir");
    let vault = fixture(&temp);
    append_config(&vault, &outline_profile("http://127.0.0.1:9"));
    let archive = temp.path().join("players.zip");

    let output = vulcan(&vault)
        .args([
            "-v",
            "export",
            "outline-zip",
            "--profile",
            "players",
            "--path",
            archive.to_str().expect("utf-8 path"),
        ])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout).to_string();
    assert!(
        stdout.contains("Audience: permission profile player, bound to this publication."),
        "{stdout}"
    );
    assert!(
        stdout.contains("3 selected notes are hidden from this audience and never published:\n"),
        "{stdout}"
    );
    assert!(stdout.contains("\n  World/GM Plot.md\n"), "{stdout}");

    let entries = zip_entries(&archive);
    let names = entries
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    assert!(
        names.iter().any(|name| name.ends_with("Town.md")),
        "{names:?}"
    );
    assert!(names.iter().any(|name| name.ends_with("Tavern.md")));
    assert!(names.iter().any(|name| name.ends_with("map.png")));
    assert!(!names.iter().any(|name| name.contains("secret-villain")));
    assert!(!names.iter().any(|name| name.contains("unreferenced")));
    let published = entries
        .iter()
        .filter(|(name, _)| name.ends_with(".md") || name.ends_with(".json"))
        .map(|(name, bytes)| format!("{name}\n{}", String::from_utf8_lossy(bytes)))
        .collect::<Vec<_>>()
        .join("\n");
    assert_no_secrets(&published);
    let town = entries
        .iter()
        .find(|(name, _)| name.ends_with("Town.md"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).to_string())
        .expect("Town document");
    // The sentence stays, the redacted link leaves no trace.
    assert!(town.contains("The mayor knows  well."), "{town}");
    assert!(town.contains("Drinks are served at [Tavern]("), "{town}");
}

#[test]
fn outline_dry_run_names_the_bound_profile_and_reports_hidden_notes() {
    let temp = TempDir::new().expect("temp dir");
    let vault = fixture(&temp);
    let (base_url, _requests) = mock_outline();
    append_config(&vault, &outline_profile(&base_url));

    let output = vulcan(&vault)
        .args([
            "--output",
            "json",
            "publish",
            "outline",
            "players",
            "--dry-run",
        ])
        .assert()
        .success();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).expect("json report");
    assert_eq!(report["permissions"]["profile"], "player");
    assert_eq!(report["permissions"]["bound_profile"], "player");
    assert_eq!(report["permissions"]["gated"], true);
    let hidden = report["gate"]["hidden_by_permissions"]
        .as_array()
        .expect("hidden notes")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    assert_eq!(
        hidden,
        vec![
            "World/Explicit.md",
            "World/GM Plot.md",
            "World/Private Idea.md"
        ]
    );
    let projected = report["projections"]
        .as_array()
        .expect("projections")
        .iter()
        .filter_map(|projection| projection["source_path"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        projected,
        vec!["World/World.md", "World/Tavern.md", "World/Town.md"],
        "only the players' notes and their generated folder placeholder"
    );
    assert!(report["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .all(|diagnostic| diagnostic["source_path"] != "World/GM Plot.md"));
}

#[test]
fn the_gate_refuses_before_any_remote_request_and_skips_on_request() {
    let temp = TempDir::new().expect("temp dir");
    let vault = fixture(&temp);
    let (base_url, requests) = mock_outline();
    append_config(&vault, &outline_profile(&base_url));
    fs::write(
        vault.join("World/Sneaky.md"),
        "---\ntags: [audience/players]\n---\n# Sneaky\n\n> [!gm]- For the GM\n> secret\n\nText %%hidden%%\n",
    )
    .expect("violating note");
    fs::write(
        vault.join("World/Forbidden.md"),
        "---\ntags:\n  - audience/players\n---\nAlso #rating/explicit/mild\n",
    )
    .expect("note with a nested forbidden tag");

    // No scan: the gate must see edits made outside Vulcan.
    let refused = vulcan(&vault)
        .args(["publish", "outline", "players", "--dry-run"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(
        stderr.contains("World/Sneaky.md: line 6: a `[!gm]` callout"),
        "{stderr}"
    );
    assert!(stderr.contains("World/Sneaky.md: line 9: an Obsidian %%comment%%"));
    assert!(stderr.contains("--skip-violations"));
    // The explicit note is hidden by the profile's deny, never a violation.
    assert!(!stderr.contains("Forbidden"), "{stderr}");
    assert!(
        requests.lock().expect("requests").is_empty(),
        "the gate must refuse before any remote request"
    );

    let skipped = vulcan(&vault)
        .args([
            "--output",
            "json",
            "publish",
            "outline",
            "players",
            "--dry-run",
            "--skip-violations",
        ])
        .assert()
        .success();
    let report: Value = serde_json::from_slice(&skipped.get_output().stdout).expect("json");
    assert_eq!(
        report["gate"]["skipped"],
        serde_json::json!(["World/Sneaky.md"])
    );
    assert!(report["gate"]["hidden_by_permissions"]
        .as_array()
        .expect("hidden")
        .contains(&Value::from("World/Forbidden.md")));
    assert!(!report
        .to_string()
        .contains("\"World/Sneaky.md\",\"content_hash\""));
}

#[test]
fn permissions_may_narrow_a_bound_profile_but_never_widen_it() {
    let temp = TempDir::new().expect("temp dir");
    let vault = fixture(&temp);
    append_config(&vault, &outline_profile("http://127.0.0.1:9"));
    let archive = temp.path().join("players.zip");
    let export = |permissions: &str| {
        let mut command = vulcan(&vault);
        command.args([
            "--permissions",
            permissions,
            "export",
            "outline-zip",
            "--profile",
            "players",
            "--path",
            archive.to_str().expect("utf-8 path"),
        ]);
        command
    };

    // A wider selection (such as a scheduled job's ceiling) runs as the
    // bound profile: it cannot widen it.
    let wider = export("unrestricted").assert().success();
    let stdout = String::from_utf8_lossy(&wider.get_output().stdout).to_string();
    assert!(
        stdout.contains("Audience: permission profile player, bound to this publication."),
        "{stdout}"
    );
    let published = zip_entries(&archive)
        .into_iter()
        .map(|(name, bytes)| format!("{name}\n{}", String::from_utf8_lossy(&bytes)))
        .collect::<Vec<_>>()
        .join("\n");
    assert_no_secrets(&published);
    fs::remove_file(&archive).expect("remove archive");

    // A profile that neither narrows nor contains the bound one is refused.
    fs::write(
        vault.join(".vulcan/config.local.toml"),
        "[permissions.profiles.elsewhere]\nread = { allow = [\"folder:Elsewhere/**\"] }\n",
    )
    .expect("device-local profile");
    let refused = export("elsewhere").assert().failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(stderr.contains("would widen"), "{stderr}");
    assert!(!archive.exists());
}

#[test]
fn a_bound_zip_export_profile_redacts_links_and_evaluates_as_the_audience() {
    let temp = TempDir::new().expect("temp dir");
    let vault = fixture(&temp);

    let output = vulcan(&vault)
        .args([
            "--output",
            "json",
            "export",
            "profile",
            "run",
            "players-zip",
        ])
        .assert()
        .success();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).expect("json");
    assert_eq!(report["permissions"]["profile"], "player");

    let entries = zip_entries(&vault.join("exports/players.zip"));
    let names = entries
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"World/Town.md"), "{names:?}");
    assert!(names.contains(&"assets/map.png"));
    assert!(!names.contains(&"assets/secret-villain.png"));
    assert!(!names.contains(&"assets/unreferenced.png"));
    let published = entries
        .iter()
        .filter(|(name, _)| !name.ends_with(".png"))
        .map(|(name, bytes)| format!("{name}\n{}", String::from_utf8_lossy(bytes)))
        .collect::<Vec<_>>()
        .join("\n");
    assert_no_secrets(&published);
    let town = entries
        .iter()
        .find(|(name, _)| name == "World/Town.md")
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).to_string())
        .expect("Town note");
    // The Dataview list ran as the player profile.
    assert!(town.contains("Tavern"), "{town}");
}

#[test]
fn a_route_cannot_contradict_its_profile_binding() {
    let temp = TempDir::new().expect("temp dir");
    let vault = fixture(&temp);
    let (base_url, requests) = mock_outline();
    append_config(&vault, &outline_profile(&base_url));
    append_config(
        &vault,
        r#"
[integrations.routes.players]
profile = "players"
direction = "push"
authority = "local"
permissions = "unrestricted"
"#,
    );
    let refused = vulcan(&vault)
        .args(["integration", "run", "players", "--dry-run"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(stderr.contains("disagree"), "{stderr}");
    assert!(requests.lock().expect("requests").is_empty());
}

#[test]
fn doctor_reports_audience_problems_with_the_gate_rules() {
    let temp = TempDir::new().expect("temp dir");
    let vault = fixture(&temp);
    fs::write(
        vault.join("World/Sneaky.md"),
        "---\ntags: [audience/players]\n---\n> [!secret] gm only\n",
    )
    .expect("violating note");
    vulcan(&vault).arg("scan").assert().success();

    let output = vulcan(&vault)
        .args(["--output", "json", "doctor"])
        .assert()
        .success();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).expect("json");
    let issues = report["audience"].as_array().expect("audience issues");
    let found = issues
        .iter()
        .map(|issue| {
            format!(
                "{}|{}|{}",
                issue["profile"].as_str().unwrap_or_default(),
                issue["document_path"].as_str().unwrap_or_default(),
                issue["rule"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>();
    // An explicit note carrying the players' tag, and a GM callout in a
    // player note. GM and untagged notes are not judged by the players'
    // rules at all.
    assert_eq!(
        found,
        vec![
            "player|World/Explicit.md|not_readable",
            "player|World/Explicit.md|forbidden_tag",
            "player|World/Sneaky.md|forbidden_callout",
        ],
        "{report}"
    );
    assert_eq!(report["summary"]["audience"], 3);

    vulcan(&vault)
        .args(["doctor", "--fail-on-issues"])
        .assert()
        .failure();
}

#[test]
fn the_on_pre_publish_hook_can_refuse_a_publication() {
    let temp = TempDir::new().expect("temp dir");
    let vault = fixture(&temp);
    let (base_url, requests) = mock_outline();
    append_config(&vault, &outline_profile(&base_url));
    append_config(
        &vault,
        r#"
[plugins.audit]
enabled = true
events = ["on_pre_publish"]
sandbox = "strict"
"#,
    );
    fs::create_dir_all(vault.join(".vulcan/plugins")).expect("plugin dir");
    fs::write(
        vault.join(".vulcan/plugins/audit.js"),
        r#"
function on_pre_publish(event) {
  if (event.permissions !== "player" || event.target !== "outline") {
    throw new Error("unexpected event " + JSON.stringify(event));
  }
  if (event.notes.indexOf("World/Tavern.md") >= 0) {
    throw new Error("the tavern is closed");
  }
}
"#,
    )
    .expect("plugin source");
    vulcan(&vault).args(["trust", "add"]).assert().success();

    let refused = vulcan(&vault)
        .args(["publish", "outline", "players", "--dry-run"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(stderr.contains("the tavern is closed"), "{stderr}");
    assert!(requests.lock().expect("requests").is_empty());
}

#[test]
fn forbid_queries_refuse_matching_notes_with_their_reason() {
    let temp = TempDir::new().expect("temp dir");
    let vault = fixture(&temp);
    let config_path = vault.join(".vulcan/config.toml");
    let config = fs::read_to_string(&config_path).expect("fixture config");
    fs::write(
        &config_path,
        config.replacen(
            "forbid_comments = true\n",
            "forbid_comments = true\nforbid_queries = [\n  { query = 'from notes where canon = \"idea\"', reason = \"ideas are not canon yet\" },\n  'from notes where type matches \"-sl$\"',\n]\n",
            1,
        ),
    )
    .expect("write config");
    let (base_url, requests) = mock_outline();
    append_config(&vault, &outline_profile(&base_url));
    fs::write(
        vault.join("World/Idea.md"),
        "---\ntags: [audience/players]\ncanon: idea\n---\n# Idea\n",
    )
    .expect("idea note");
    fs::write(
        vault.join("World/Lead.md"),
        "---\ntags: [audience/players]\ntype: npc-sl\n---\n# Lead\n",
    )
    .expect("storyline note");
    fs::write(
        vault.join("World/Canon.md"),
        "---\ntags: [audience/players]\ncanon: true\ntype: npc\n---\n# Canon\n",
    )
    .expect("canon note");

    let refused = vulcan(&vault)
        .args(["publish", "outline", "players", "--dry-run"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(
        stderr.contains(
            "World/Idea.md: ideas are not canon yet (forbid_queries `from notes where canon = \"idea\"`)"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "World/Lead.md: matches forbid_queries `from notes where type matches \"-sl$\"`"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("World/Canon.md"), "{stderr}");
    assert!(requests.lock().expect("requests").is_empty());

    let skipped = vulcan(&vault)
        .args([
            "--output",
            "json",
            "publish",
            "outline",
            "players",
            "--dry-run",
            "--skip-violations",
        ])
        .assert()
        .success();
    let report: Value = serde_json::from_slice(&skipped.get_output().stdout).expect("json");
    assert_eq!(
        report["gate"]["skipped"],
        serde_json::json!(["World/Idea.md", "World/Lead.md"])
    );
    let rules = report["gate"]["violations"]
        .as_array()
        .expect("violations")
        .iter()
        .map(|violation| violation["rule"].as_str().expect("rule"))
        .collect::<Vec<_>>();
    assert_eq!(rules, vec!["forbidden_query", "forbidden_query"]);
}
