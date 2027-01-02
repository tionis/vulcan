//! `vulcan hub pair` and `[hub.remote] token_file` from the command line.
//! The request, poll and approval round trip is covered against a real
//! listener in `vulcan-daemon`'s `hub_pairing` tests and the client's own.

use std::fs;

use tempfile::TempDir;
use vulcan_test_support::vulcan_command;

fn vault(local: &str) -> TempDir {
    let temp = TempDir::new().expect("temp dir");
    fs::create_dir_all(temp.path().join("vault/.vulcan")).expect("vault");
    fs::write(temp.path().join("vault/.vulcan/config.local.toml"), local).expect("local config");
    temp
}

#[test]
fn a_dry_run_shows_the_request_with_the_vaults_remote_defaults() {
    let temp = vault(
        "[hub.remote]\nurl = \"https://vault.example.invalid/mcp\"\n\
         token_file = \"/tmp/never-written.token\"\nvault = \"grimoire\"\n",
    );
    let output = vulcan_command()
        .current_dir(temp.path().join("vault"))
        .args([
            "--output",
            "json",
            "hub",
            "pair",
            "--name",
            "sprite-a",
            "--profile",
            "agent",
            "--expires",
            "30d",
            "--host",
            "sprite-7",
            "--dry-run",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let plan: serde_json::Value = serde_json::from_slice(&output).expect("json");
    assert_eq!(plan["remote"], "https://vault.example.invalid/mcp");
    assert_eq!(plan["token_file"], "/tmp/never-written.token");
    assert_eq!(
        plan["request"],
        serde_json::json!({
            "name": "sprite-a", "profile": "agent", "vault": "grimoire",
            "expires": "30d", "host": "sprite-7",
        })
    );
}

#[test]
fn pairing_never_overwrites_a_token_file_and_needs_no_vault() {
    let temp = TempDir::new().expect("temp dir");
    let token = temp.path().join("hub.token");
    fs::write(&token, "vst_old\n").expect("token");
    let output = vulcan_command()
        .current_dir(temp.path())
        .args([
            "hub",
            "pair",
            "--remote",
            "https://vault.example.invalid/mcp",
        ])
        .args(["--name", "sprite-a", "--profile", "agent", "--token-file"])
        .arg(&token)
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8_lossy(&output);
    assert!(stderr.contains("exists already"), "{stderr}");
    assert_eq!(fs::read_to_string(&token).expect("token"), "vst_old\n");

    let output = vulcan_command()
        .current_dir(temp.path())
        .args(["hub", "pair", "--name", "sprite-a", "--profile", "agent"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    assert!(String::from_utf8_lossy(&output).contains("--remote"));
}

#[test]
fn hub_commands_read_the_token_from_token_file() {
    let temp = vault("");
    let missing = temp.path().join("missing.token");
    fs::write(
        temp.path().join("vault/.vulcan/config.local.toml"),
        format!(
            "[hub.remote]\nurl = \"https://vault.example.invalid/mcp\"\ntoken_file = {:?}\n",
            missing.display().to_string()
        ),
    )
    .expect("local config");
    let output = vulcan_command()
        .current_dir(temp.path().join("vault"))
        .args(["hub", "topics"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8_lossy(&output);
    assert!(stderr.contains("vulcan hub pair"), "{stderr}");
}

#[test]
fn another_remote_takes_nothing_from_the_vaults_hub_remote() {
    let temp = vault(
        "[hub.remote]\nurl = \"https://vault.example.invalid/mcp\"\n\
         token_file = \"/tmp/never-written.token\"\nvault = \"grimoire\"\n",
    );
    let output = vulcan_command()
        .current_dir(temp.path().join("vault"))
        .args([
            "--output",
            "json",
            "hub",
            "pair",
            "--remote",
            "https://other.example.invalid/mcp",
        ])
        .args([
            "--name",
            "sprite-a",
            "--profile",
            "agent",
            "--token-file",
            "/tmp/other.token",
            "--dry-run",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let plan: serde_json::Value = serde_json::from_slice(&output).expect("json");
    assert!(plan["request"].get("vault").is_none(), "{plan}");
    // Without --token-file, the other hub's file is not the vault's.
    let output = vulcan_command()
        .current_dir(temp.path().join("vault"))
        .args([
            "hub",
            "pair",
            "--remote",
            "https://other.example.invalid/mcp",
        ])
        .args(["--name", "sprite-a", "--profile", "agent", "--dry-run"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    assert!(String::from_utf8_lossy(&output).contains("--token-file"));
}

#[test]
fn an_unwritable_token_path_is_refused_before_anything_is_asked() {
    let temp = TempDir::new().expect("temp dir");
    let blocker = temp.path().join("not-a-dir");
    fs::write(&blocker, "x").expect("file");
    // The remote is unreachable: the command must fail on the path first.
    let output = vulcan_command()
        .current_dir(temp.path())
        .args(["hub", "pair", "--remote", "https://127.0.0.1:9/mcp"])
        .args(["--name", "sprite-a", "--profile", "agent", "--token-file"])
        .arg(blocker.join("hub.token"))
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8_lossy(&output);
    assert!(stderr.contains("cannot write the token file"), "{stderr}");
}
