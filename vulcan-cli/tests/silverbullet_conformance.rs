//! Opt-in conformance run against a real SilverBullet 3.0 server.
//!
//! Skipped unless `VULCAN_SILVERBULLET_CONFORMANCE` is set: to `1` to use the
//! `silverbullet` binary on `PATH`, or to the path of a binary. It also needs
//! `curl` to issue the API token. The test provisions a fresh data folder
//! with `silverbullet setup`, starts the server on a free loopback port, logs
//! in through the dashboard API, issues a token, and drives pull, push, and
//! mirror routes through the `vulcan` binary against the live space.

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as StdCommand, Stdio};
use std::time::{Duration, Instant};

use assert_cmd::Command;
use tempfile::TempDir;

const ADMIN: &str = "admin";
const PASSWORD: &str = "conformance-pass-123";

fn silverbullet_binary() -> Option<PathBuf> {
    let setting = std::env::var("VULCAN_SILVERBULLET_CONFORMANCE").ok()?;
    match setting.trim() {
        "" | "0" => None,
        "1" => Some(PathBuf::from("silverbullet")),
        path => Some(PathBuf::from(path)),
    }
}

/// The running server; killed on drop.
struct Server {
    child: Child,
    base: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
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

/// Sets the server up, lets `seed` write into the space folder, and starts
/// it. Files written before the start are listed at once; the server only
/// learns about later ones through its file watcher.
fn start_server(binary: &Path, data: &Path, space: &Path, seed: impl FnOnce(&Path)) -> Server {
    let setup = StdCommand::new(binary)
        .args(["setup", "--admin", &format!("{ADMIN}:{PASSWORD}")])
        .args(["--space", "notes", "--at", "/notes/", "--space-folder"])
        .arg(space)
        .arg(data)
        .output()
        .expect("silverbullet setup runs");
    assert!(
        setup.status.success(),
        "setup failed: {}{}",
        String::from_utf8_lossy(&setup.stdout),
        String::from_utf8_lossy(&setup.stderr)
    );
    seed(space);
    let port = free_port();
    let child = StdCommand::new(binary)
        .env("SB_UPDATE_CHECK", "0")
        .args(["-L", "127.0.0.1", "-p", &port.to_string()])
        .arg(data)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("silverbullet starts");
    let server = Server {
        child,
        base: format!("http://127.0.0.1:{port}"),
    };
    let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(30));
    loop {
        let (code, _) = curl(&[&format!("{}/notes/.ping", server.base)]);
        if code == 200 {
            return server;
        }
        assert!(Instant::now() < deadline, "server did not come up");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Logs in through the dashboard API and issues an API token.
fn issue_token(base: &str, jar: &Path) -> String {
    let jar = jar.to_str().unwrap();
    let (code, body) = curl(&[
        "-c",
        jar,
        "-H",
        "Content-Type: application/json",
        "-H",
        &format!("Origin: {base}"),
        "--data",
        &format!(r#"{{"username":"{ADMIN}","password":"{PASSWORD}"}}"#),
        &format!("{base}/.dashboard/api/login"),
    ]);
    assert_eq!(code, 200, "login failed: {body}");
    let (code, body) = curl(&[
        "-b",
        jar,
        "-H",
        "Content-Type: application/json",
        "-H",
        &format!("Origin: {base}"),
        "--data",
        r#"{"name":"vulcan-conformance"}"#,
        &format!("{base}/.dashboard/api/admin/users/{ADMIN}/tokens"),
    ]);
    assert_eq!(code, 200, "token issue failed: {body}");
    let token = body
        .split("\"token\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("token in response")
        .to_string();
    assert!(token.starts_with("sbt_"), "{token}");
    token
}

fn write_config(vault: &Path, space_url: &str, route: &str) {
    fs::create_dir_all(vault.join(".vulcan")).unwrap();
    fs::write(
        vault.join(".vulcan/config.toml"),
        format!(
            r#"
[integrations.silverbullet.profiles.live]
space_url = "{space_url}"
token_env = "VULCAN_CONFORMANCE_SB_TOKEN"
max_retries = 0

{route}
"#
        ),
    )
    .unwrap();
}

fn run(vault: &Path, token: &str, route: &str) -> String {
    let output = Command::cargo_bin("vulcan")
        .unwrap()
        .env("VULCAN_CONFORMANCE_SB_TOKEN", token)
        .args([
            "--root",
            vault.to_str().unwrap(),
            "integration",
            "run",
            route,
        ])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{text}");
    text
}

/// A route run's JSON report, and whether the run succeeded.
fn run_json(vault: &Path, token: &str, route: &str) -> (bool, serde_json::Value) {
    vulcan_json(vault, token, &["integration", "run", route])
}

/// A `vulcan --output json` command's document, and whether it succeeded.
fn vulcan_json(vault: &Path, token: &str, args: &[&str]) -> (bool, serde_json::Value) {
    let output = Command::cargo_bin("vulcan")
        .unwrap()
        .env("VULCAN_CONFORMANCE_SB_TOKEN", token)
        .args(["--root", vault.to_str().unwrap(), "--output", "json"])
        .args(args)
        .output()
        .unwrap();
    let report = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.success(), report)
}

/// Writes one space file through the raw API, as a SilverBullet client
/// would.
fn space_put(base: &str, token: &str, path: &str, text: &str) {
    let (code, _) = curl(&[
        "-X",
        "PUT",
        "-H",
        &format!("Authorization: Bearer {token}"),
        "-H",
        "X-Sync-Mode: true",
        "--data-binary",
        text,
        &format!("{base}/notes/.fs/{path}"),
    ]);
    assert_eq!(code, 200, "PUT {path}");
}

/// One space file through the raw API: `(status, body)`.
fn space_get(base: &str, token: &str, path: &str) -> (u16, String) {
    curl(&[
        "-H",
        &format!("Authorization: Bearer {token}"),
        "-H",
        "X-Sync-Mode: true",
        &format!("{base}/notes/.fs/{path}"),
    ])
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_real_silverbullet_server_round_trips_through_routes() {
    let Some(binary) = silverbullet_binary() else {
        eprintln!("skipped: set VULCAN_SILVERBULLET_CONFORMANCE to run against a real server");
        return;
    };
    let temp = TempDir::new().unwrap();
    let space = temp.path().join("space");
    // The starter pages `setup` writes are the upstream fixture: a pull
    // materializes the content pages and leaves Library/ and the space's
    // own Git revisions behind.
    let server = start_server(&binary, &temp.path().join("data"), &space, |space| {
        fs::create_dir_all(space.join("Café Notes")).unwrap();
        fs::write(space.join("Café Notes/Über.md"), "Grüße aus dem Space\n").unwrap();
        fs::write(space.join("pixel.bin"), [0_u8, 159, 146, 150, 255]).unwrap();
    });
    let token = issue_token(&server.base, &temp.path().join("jar"));
    let space_url = format!("{}/notes/", server.base);
    let pulled = temp.path().join("pulled");
    write_config(
        &pulled,
        &space_url,
        r#"[integrations.routes.everything]
connector = "silverbullet"
profile = "live"
direction = "pull"
authority = "remote"
local_root = "Space"
"#,
    );
    run(&pulled, &token, "everything");
    let index = fs::read_to_string(pulled.join("Space/index.md")).unwrap();
    assert_eq!(index, fs::read_to_string(space.join("index.md")).unwrap());
    assert!(index.contains("${query[["), "{index}");
    assert_eq!(
        fs::read_to_string(pulled.join("Space/Café Notes/Über.md")).unwrap(),
        "Grüße aus dem Space\n"
    );
    assert_eq!(
        fs::read(pulled.join("Space/pixel.bin")).unwrap(),
        [0_u8, 159, 146, 150, 255]
    );
    assert!(!pulled.join("Space/Library").exists());
    assert!(!pulled.join("Space/.git").exists());
    // A repeat pull is a no-op.
    let again = run(&pulled, &token, "everything");
    assert!(again.contains("0 created, 0 updated"), "{again}");

    // A mirror route keeps a folder in step both ways, translating callouts.
    let vault = temp.path().join("vault");
    fs::create_dir_all(vault.join("Garden")).unwrap();
    fs::write(
        vault.join("Garden/Local.md"),
        "> [!note] From the vault\none\ntwo\nthree\n",
    )
    .unwrap();
    fs::create_dir_all(vault.join(".vulcan")).unwrap();
    fs::write(
        vault.join(".vulcan/config.toml"),
        format!(
            r#"
[integrations.silverbullet.profiles.live]
space_url = "{space_url}"
token_env = "VULCAN_CONFORMANCE_SB_TOKEN"
remote_root = "Garden"
max_retries = 0

[integrations.routes.garden]
connector = "silverbullet"
profile = "live"
direction = "mirror"
authority = "review"
local_root = "Garden"
missing_policy = "archive"
missing_archive = "Archive/Garden"
"#
        ),
    )
    .unwrap();
    run(&vault, &token, "garden");
    assert_eq!(
        fs::read_to_string(space.join("Garden/Local.md")).unwrap(),
        "> **note** From the vault\none\ntwo\nthree\n"
    );
    let (code, body) = space_get(&server.base, &token, "Garden/Local.md");
    assert_eq!(
        (code, body.as_str()),
        (200, "> **note** From the vault\none\ntwo\nthree\n")
    );

    // Separate edits on both sides merge; the space side is written through
    // the server, as a SilverBullet client would.
    let (code, _) = curl(&[
        "-X",
        "PUT",
        "-H",
        &format!("Authorization: Bearer {token}"),
        "-H",
        "X-Sync-Mode: true",
        "--data-binary",
        "> **note** From the vault\none\ntwo\nTHREE\n",
        &format!("{}/notes/.fs/Garden/Local.md", server.base),
    ]);
    assert_eq!(code, 200);
    fs::write(
        vault.join("Garden/Local.md"),
        "> [!note] From the vault\nONE\ntwo\nthree\n",
    )
    .unwrap();
    run(&vault, &token, "garden");
    assert_eq!(
        fs::read_to_string(vault.join("Garden/Local.md")).unwrap(),
        "> [!note] From the vault\nONE\ntwo\nTHREE\n"
    );
    assert_eq!(
        fs::read_to_string(space.join("Garden/Local.md")).unwrap(),
        "> **note** From the vault\nONE\ntwo\nTHREE\n"
    );

    // Overlapping edits are marked for review, held back from the space,
    // and pushed once resolved and continued.
    space_put(
        &server.base,
        &token,
        "Garden/Local.md",
        "> **note** From the vault\nONE\ntwo\nspace\n",
    );
    fs::write(
        vault.join("Garden/Local.md"),
        "> [!note] From the vault\nONE\ntwo\nvault\n",
    )
    .unwrap();
    let (ok, report) = vulcan_json(
        &vault,
        &token,
        &["integration", "run", "garden", "--conflict-markers"],
    );
    assert!(ok, "{report}");
    assert_eq!(report["folder_pull"]["conflict_markers"], 1, "{report}");
    assert!(fs::read_to_string(vault.join("Garden/Local.md"))
        .unwrap()
        .contains(">>>>>>> SILVERBULLET Garden/Local.md"));
    assert_eq!(
        space_get(&server.base, &token, "Garden/Local.md").1,
        "> **note** From the vault\nONE\ntwo\nspace\n"
    );
    fs::write(
        vault.join("Garden/Local.md"),
        "> [!note] From the vault\nONE\ntwo\nboth\n",
    )
    .unwrap();
    let (ok, report) = vulcan_json(
        &vault,
        &token,
        &["integration", "conflicts", "garden", "continue"],
    );
    assert!(ok, "{report}");
    run(&vault, &token, "garden");
    assert_eq!(
        space_get(&server.base, &token, "Garden/Local.md").1,
        "> **note** From the vault\nONE\ntwo\nboth\n"
    );

    // Deleting in the space archives the vault copy.
    let (code, _) = curl(&[
        "-X",
        "DELETE",
        "-H",
        &format!("Authorization: Bearer {token}"),
        "-H",
        "X-Sync-Mode: true",
        &format!("{}/notes/.fs/Garden/Local.md", server.base),
    ]);
    assert_eq!(code, 200);
    run(&vault, &token, "garden");
    assert!(!vault.join("Garden/Local.md").exists());
    assert!(vault.join("Archive/Garden/Local.md").exists());

    // A repeat changes nothing.
    let settled = run(&vault, &token, "garden");
    assert!(
        settled.contains("0 created, 0 updated, 0 merged"),
        "{settled}"
    );

    // A push route publishes notes: callouts become admonitions, links
    // between published notes are pinned to space paths, attachments are
    // uploaded, and pages it does not manage are left alone.
    space_put(
        &server.base,
        &token,
        "Published/Theirs.md",
        "someone else's\n",
    );
    let published = temp.path().join("published");
    fs::create_dir_all(published.join("Publish")).unwrap();
    fs::write(
        published.join("Publish/Harbor.md"),
        "# Harbor\n\n> [!tip] Tides\n> Mind them.\n\nSee [[Tavern]].\n\n![[map.png]]\n",
    )
    .unwrap();
    fs::write(published.join("Publish/Tavern.md"), "# Tavern\n").unwrap();
    fs::write(
        published.join("Publish/map.png"),
        [137_u8, 80, 78, 71, 0, 1],
    )
    .unwrap();
    fs::create_dir_all(published.join(".vulcan")).unwrap();
    fs::write(
        published.join(".vulcan/config.toml"),
        format!(
            r#"
[integrations.silverbullet.profiles.live]
space_url = "{space_url}"
token_env = "VULCAN_CONFORMANCE_SB_TOKEN"
remote_root = "Published"
max_retries = 0

[integrations.routes.public]
connector = "silverbullet"
profile = "live"
direction = "push"
authority = "local"
local_root = "Publish"
"#
        ),
    )
    .unwrap();
    let (ok, report) = run_json(&published, &token, "public");
    assert!(ok, "{report}");
    assert_eq!(report["folder_push"]["created"], 3, "{report}");
    let (code, harbor) = space_get(&server.base, &token, "Published/Harbor.md");
    assert_eq!(code, 200);
    assert!(
        harbor.contains("> **tip** Tides\n> Mind them.\n"),
        "{harbor}"
    );
    assert!(harbor.contains("[[Published/Tavern|Tavern]]"), "{harbor}");
    assert_eq!(
        fs::read(space.join("Published/map.png")).unwrap(),
        [137_u8, 80, 78, 71, 0, 1]
    );
    let (ok, report) = run_json(&published, &token, "public");
    assert!(ok, "{report}");
    assert_eq!(report["folder_push"]["unchanged"], 3, "{report}");

    // A page edited in SilverBullet since the last push is a conflict and
    // keeps its edit; the other changes still go out.
    space_put(
        &server.base,
        &token,
        "Published/Tavern.md",
        "# Tavern\n\nEdited in the space.\n",
    );
    fs::write(
        published.join("Publish/Tavern.md"),
        "# Tavern\n\nEdited in the vault.\n",
    )
    .unwrap();
    fs::write(
        published.join("Publish/Harbor.md"),
        "# Harbor\n\nSee [[Tavern]].\n\n![[map.png]]\n",
    )
    .unwrap();
    let (ok, report) = run_json(&published, &token, "public");
    assert!(!ok, "a push conflict fails the run: {report}");
    assert_eq!(report["folder_push"]["conflicts"], 1, "{report}");
    assert_eq!(report["folder_push"]["updated"], 1, "{report}");
    assert_eq!(
        space_get(&server.base, &token, "Published/Tavern.md").1,
        "# Tavern\n\nEdited in the space.\n"
    );
    assert_eq!(
        space_get(&server.base, &token, "Published/Harbor.md").1,
        "# Harbor\n\nSee [[Published/Tavern|Tavern]].\n\n![[map.png]]\n"
    );

    // A note removed from the vault archives its page in the space.
    fs::remove_file(published.join("Publish/Harbor.md")).unwrap();
    fs::write(
        published.join("Publish/Tavern.md"),
        "# Tavern\n\nEdited in the space.\n",
    )
    .unwrap();
    let (ok, report) = run_json(&published, &token, "public");
    assert!(ok, "{report}");
    // Its attachment, now embedded nowhere, goes with it; the Tavern note
    // made to match the space's edit agrees with it again.
    assert_eq!(report["folder_push"]["archived"], 2, "{report}");
    assert_eq!(report["folder_push"]["conflicts"], 0, "{report}");
    assert!(space.join("Published/_archive/map.png").exists());
    assert_eq!(
        space_get(&server.base, &token, "Published/Harbor.md").0,
        404
    );
    assert_eq!(
        space_get(&server.base, &token, "Published/_archive/Harbor.md").1,
        "# Harbor\n\nSee [[Published/Tavern|Tavern]].\n\n![[map.png]]\n"
    );
    assert_eq!(
        space_get(&server.base, &token, "Published/Theirs.md").1,
        "someone else's\n"
    );
}
