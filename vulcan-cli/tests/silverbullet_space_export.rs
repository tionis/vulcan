//! `vulcan export silverbullet-space` (roadmap SB.3) end to end: a whole
//! vault into a folder, repeat and dry runs, refused plans, an
//! audience-bound export profile over the mixed-audience fixture, and an
//! opt-in run of `silverbullet publish` over the exported folder.

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as StdCommand, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn vulcan(vault: &Path) -> Command {
    let mut command = Command::cargo_bin("vulcan").expect("binary should build");
    command
        .env("XDG_CONFIG_HOME", vault.join("../config-home"))
        .args(["--root", vault.to_str().expect("utf-8 vault path")]);
    command
}

fn write_vault(temp: &TempDir, files: &[(&str, &str)]) -> PathBuf {
    let vault = temp.path().join("vault");
    fs::create_dir_all(vault.join(".vulcan")).expect("vault");
    for (path, content) in files {
        let absolute = vault.join(path);
        fs::create_dir_all(absolute.parent().expect("parent")).expect("parent");
        fs::write(absolute, content).expect("file");
    }
    vulcan(&vault).arg("scan").assert().success();
    vault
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

fn json(output: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&output.get_output().stdout).expect("json report")
}

const VAULT: &[(&str, &str)] = &[
    (
        "Home.md",
        "# Home\n\n[[Projects/Projects]] and [[Alpha#^intro]]\n\n> [!tip] Hint\n> text\n\n![[pic.png]]\n",
    ),
    ("Projects/Projects.md", "# Projects\n"),
    ("Projects/Alpha.md", "Intro ^intro\n"),
    ("pic.png", "png"),
    ("Library/Custom.md", "```space-lua\nprint(1)\n```\n"),
];

#[test]
fn whole_vault_exports_write_a_space_folder_and_repeat_without_changes() {
    let temp = TempDir::new().expect("temp dir");
    let vault = write_vault(&temp, VAULT);
    let site = temp.path().join("site");
    let site_arg = site.to_str().expect("utf-8");

    let dry = json(
        &vulcan(&vault)
            .args(["--output", "json", "export", "silverbullet-space"])
            .args(["--path", site_arg, "--dry-run"])
            .assert()
            .success(),
    );
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["applied"], false);
    assert!(!site.exists(), "a dry run writes nothing");

    let written = json(
        &vulcan(&vault)
            .args(["--output", "json", "export", "silverbullet-space"])
            .args(["--path", site_arg])
            .assert()
            .success(),
    );
    assert_eq!(written["applied"], true);
    assert_eq!(written["output_hash"], dry["output_hash"]);
    assert_eq!(written["pages"], 3);
    assert_eq!(written["attachments"], 1);
    let home = fs::read_to_string(site.join("Home.md")).expect("home page");
    assert!(
        home.contains("[[Projects|Projects/Projects]] and [[Projects/Alpha$intro|Alpha]]"),
        "{home}"
    );
    assert!(home.contains("> **tip** Hint"), "{home}");
    assert_eq!(
        fs::read_to_string(site.join("Projects/Alpha.md")).expect("alpha"),
        "Intro $intro\n"
    );
    assert!(site.join("Projects.md").is_file());
    assert!(site.join("pic.png").is_file());
    assert!(
        !site.join("Library").exists(),
        "Library/ needs an explicit query"
    );

    let again = json(
        &vulcan(&vault)
            .args(["--output", "json", "export", "silverbullet-space"])
            .args(["--path", site_arg])
            .assert()
            .success(),
    );
    assert_eq!(again["applied"], false);
    assert_eq!(again["output_hash"], written["output_hash"]);

    let library = json(
        &vulcan(&vault)
            .args(["--output", "json", "export", "silverbullet-space"])
            .arg("from notes where file.path starts_with \"Library/\"")
            .args(["--path", temp.path().join("lib").to_str().expect("utf-8")])
            .assert()
            .success(),
    );
    assert_eq!(library["required_runtime_capabilities"][0], "space-lua");
}

#[test]
fn refused_plans_report_their_errors_and_write_nothing() {
    let temp = TempDir::new().expect("temp dir");
    let vault = write_vault(&temp, VAULT);
    let site = temp.path().join("site");
    let refused = vulcan(&vault)
        .args(["--output", "json", "export", "silverbullet-space"])
        .arg("from notes where file.path = \"Home.md\"")
        .args(["--path", site.to_str().expect("utf-8")])
        .assert()
        .failure();
    let report = json(&refused);
    assert_eq!(report["ok"], false);
    assert_eq!(report["diagnostics"][0]["kind"], "excluded-target");
    assert!(!site.exists());

    vulcan(&vault)
        .args(["export", "silverbullet-space"])
        .arg("from notes where file.path = \"Home.md\"")
        .args([
            "--excluded-targets",
            "plain-text",
            "--space-runtime",
            "error",
        ])
        .args(["--path", site.to_str().expect("utf-8")])
        .assert()
        .success();
    let home = fs::read_to_string(site.join("Home.md")).expect("home");
    assert!(home.contains("Projects/Projects and Alpha"), "{home}");
}

#[test]
fn an_audience_bound_profile_publishes_only_what_the_audience_may_read() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path().join("vault");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults/audiences"),
        &vault,
    );
    let config = vault.join(".vulcan/config.toml");
    let mut text = fs::read_to_string(&config).expect("config");
    text.push_str(
        r#"
[export.profiles.players-space]
format = "silverbullet-space"
query = 'from notes where file.path starts_with "World/"'
path = ".exports/players-space"
permissions = "player"

[export.profiles.players-space.silverbullet]
queries = "evaluate"
excluded_targets = "plain-text"
"#,
    );
    fs::write(&config, text).expect("config");
    vulcan(&vault).arg("scan").assert().success();

    let report = json(
        &vulcan(&vault)
            .args([
                "--output",
                "json",
                "export",
                "profile",
                "run",
                "players-space",
            ])
            .assert()
            .success(),
    );
    assert_eq!(report["permissions"]["profile"], "player");
    assert_eq!(report["format"], "silverbullet-space");
    let site = vault.join(".exports/players-space");
    let mut published = String::new();
    for page in ["World/Town.md", "World/Tavern.md"] {
        published.push_str(&fs::read_to_string(site.join(page)).expect("page"));
    }
    for secret in [
        "GM Plot",
        "harmless alias",
        "Private Idea",
        "villain",
        "Explicit",
    ] {
        assert!(
            !published.contains(secret),
            "`{secret}` leaked:\n{published}"
        );
    }
    assert!(!site.join("World/GM Plot.md").exists());
    assert!(site.join("assets/map.png").is_file());
    assert!(!site.join("assets/secret-villain.png").exists());
    let town = fs::read_to_string(site.join("World/Town.md")).expect("town");
    // The Dataview list ran as the player and is marked as a projection.
    assert!(
        town.contains("<!-- vulcan:projection dataview -->"),
        "{town}"
    );
    assert!(town.contains("Tavern"), "{town}");
}

/// The running publish server; killed on drop.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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

/// Opt-in, like `silverbullet_conformance`: set
/// `VULCAN_SILVERBULLET_CONFORMANCE` to `1` (the `silverbullet` binary on
/// `PATH`) or to a binary's path. Serves the exported folder with
/// `silverbullet publish`, reads a page back, and checks the site is
/// read-only and hides the export manifest.
#[test]
fn silverbullet_publish_serves_the_exported_folder_read_only() {
    let binary = match std::env::var("VULCAN_SILVERBULLET_CONFORMANCE").ok() {
        Some(setting) if !matches!(setting.trim(), "" | "0") => match setting.trim() {
            "1" => PathBuf::from("silverbullet"),
            path => PathBuf::from(path),
        },
        _ => {
            eprintln!("skipped: set VULCAN_SILVERBULLET_CONFORMANCE to run `silverbullet publish`");
            return;
        }
    };
    let temp = TempDir::new().expect("temp dir");
    let vault = write_vault(&temp, VAULT);
    let site = temp.path().join("site");
    vulcan(&vault)
        .args(["export", "silverbullet-space", "--path"])
        .arg(&site)
        .assert()
        .success();
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("free port")
        .port();
    let _server = Server(
        StdCommand::new(binary)
            .env("SB_UPDATE_CHECK", "0")
            .args(["publish", "-L", "127.0.0.1", "-p", &port.to_string()])
            .arg(&site)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("silverbullet publish starts"),
    );
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(30));
    let home = loop {
        let (code, body) = curl(&[&format!("{base}/.fs/Home.md")]);
        if code == 200 {
            break body;
        }
        assert!(Instant::now() < deadline, "publish server did not come up");
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(
        home,
        fs::read_to_string(site.join("Home.md")).expect("home")
    );
    let (code, _) = curl(&[&format!("{base}/.fs/.vulcan-space-export.json")]);
    assert_ne!(code, 200, "hidden files are not served");
    let (code, _) = curl(&["-X", "PUT", "--data", "x", &format!("{base}/.fs/Home.md")]);
    assert!(
        !(200..300).contains(&code),
        "the site is read-only, got {code}"
    );
}
