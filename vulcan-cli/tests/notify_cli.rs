//! `vulcan notify test|status` against a local SMTP stand-in: no real mail.

use std::fs;
use std::path::Path;
use tempfile::TempDir;
use vulcan_test_support::smtp::SmtpStandIn;
use vulcan_test_support::vulcan_command;

const VAULT_CONFIG: &str = r#"[notifications]
sender = "citadel"

[notifications.people.eric]
email = "eric@example.org"

[notifications.people.eric.routes]
sync = ["email"]

[notifications.people.ada]
"#;

struct Setup {
    temp: TempDir,
}

impl Setup {
    fn new(port: u16) -> Self {
        let temp = TempDir::new().expect("temp dir");
        let vault = temp.path().join("vault");
        fs::create_dir_all(vault.join(".vulcan")).expect("vault");
        fs::write(vault.join(".vulcan/config.toml"), VAULT_CONFIG).expect("vault config");
        let config = temp.path().join("config/vulcan");
        fs::create_dir_all(&config).expect("config dir");
        fs::write(
            config.join("daemon.toml"),
            format!(
                "[notifications.email]\nhost = \"127.0.0.1\"\nport = {port}\nsecurity = \"none\"\n\
                 username = \"vulcan\"\npassword_env = \"VULCAN_TEST_NOTIFY_CLI_PASSWORD\"\n\
                 from = \"Vulcan <vulcan@notify.example.org>\"\ntimeout_seconds = 5\n"
            ),
        )
        .expect("daemon.toml");
        // The password comes from daemon.env, as on a server.
        fs::write(
            config.join("daemon.env"),
            "VULCAN_TEST_NOTIFY_CLI_PASSWORD=s3cret\n",
        )
        .expect("daemon.env");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(config.join("daemon.env"), fs::Permissions::from_mode(0o600))
                .expect("daemon.env mode");
        }
        Self { temp }
    }

    fn root(&self) -> &Path {
        self.temp.path()
    }

    fn run(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        vulcan_command()
            .current_dir(self.root().join("vault"))
            .env("XDG_CONFIG_HOME", self.root().join("config"))
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env_remove("VULCAN_TEST_NOTIFY_CLI_PASSWORD")
            .args(args)
            .assert()
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let output = self.run(args).success().get_output().stdout.clone();
        serde_json::from_slice(&output).expect("json output")
    }
}

#[test]
fn notify_test_sends_one_sample_and_status_shows_the_channel() {
    let server = SmtpStandIn::start("vulcan", "s3cret");
    let setup = Setup::new(server.port);

    let dry = setup.json(&[
        "--output",
        "json",
        "notify",
        "test",
        "--person",
        "eric",
        "--dry-run",
    ]);
    assert_eq!(dry["sent"], false);
    assert_eq!(dry["recipient"], "eric@example.org");
    assert!(dry["text"].as_str().unwrap().contains("vulcan notify test"));
    assert!(server.mails().is_empty());

    let sent = setup.json(&[
        "--output",
        "json",
        "notify",
        "test",
        "--person",
        "eric",
        "--kind",
        "validation",
    ]);
    assert_eq!(sent["sent"], true);
    assert_eq!(
        sent["subject"], "Validation: Test notification · vault",
        "{sent}"
    );
    let mails = server.mails();
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].to, ["eric@example.org"]);
    assert_eq!(mails[0].user.as_deref(), Some("vulcan"));
    assert!(mails[0].data.contains("X-Vulcan-Kind: validation"));

    let status = setup.json(&["--output", "json", "notify", "status", "--probe"]);
    assert_eq!(status["sender"], "citadel");
    assert_eq!(status["is_sender"], false);
    assert_eq!(status["channels"]["email"]["check"], "ok");
    assert_eq!(status["channels"]["email"]["probe"], "ok");
    assert_eq!(status["channels"]["email"]["security"], "none");
    assert_eq!(status["people"][1]["name"], "eric");
    assert_eq!(status["people"][1]["routes"]["sync"][0], "email");
    assert!(status["outbox"]["channels"][0]["last_success_ms"].is_i64());
    assert_eq!(status["outbox"]["pending"], 0);
}

#[test]
fn notify_test_refuses_unknown_people_and_people_without_an_address() {
    let server = SmtpStandIn::start("vulcan", "s3cret");
    let setup = Setup::new(server.port);
    let unknown = setup
        .run(&["notify", "test", "--person", "bob"])
        .failure()
        .get_output()
        .stderr
        .clone();
    assert!(String::from_utf8_lossy(&unknown).contains("not in `[notifications.people]`"));
    let no_address = setup
        .run(&["notify", "test", "--person", "ada"])
        .failure()
        .get_output()
        .stderr
        .clone();
    assert!(String::from_utf8_lossy(&no_address).contains("has no `email`"));
    let bad_kind = setup
        .run(&["notify", "test", "--person", "eric", "--kind", "gossip"])
        .failure()
        .get_output()
        .stderr
        .clone();
    assert!(String::from_utf8_lossy(&bad_kind).contains("not a notification kind"));
    assert!(server.mails().is_empty());
}

#[test]
fn a_failed_login_is_reported_and_recorded() {
    let server = SmtpStandIn::start("vulcan", "another password");
    let setup = Setup::new(server.port);
    let output = setup
        .run(&["notify", "test", "--person", "eric"])
        .failure()
        .get_output()
        .stderr
        .clone();
    assert!(
        String::from_utf8_lossy(&output).contains("sending failed"),
        "{}",
        String::from_utf8_lossy(&output)
    );
    let status = setup.json(&["--output", "json", "notify", "status"]);
    assert!(status["outbox"]["channels"][0]["last_error"]
        .as_str()
        .unwrap()
        .contains("535"));
}

#[test]
fn doctor_reports_notification_configuration_and_a_sender_without_a_channel() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path().join("vault");
    fs::create_dir_all(vault.join(".vulcan")).expect("vault");
    fs::write(
        vault.join(".vulcan/config.toml"),
        "[notifications]\nsender = \"citadel\"\n\n[notifications.people.eric]\n\
         email = \"eric@example.org\"\nquiet_hours = \"late\"\n\n\
         [notifications.people.eric.routes]\nsync = [\"email\"]\n",
    )
    .expect("vault config");
    let output = vulcan_command()
        .current_dir(&vault)
        .env("XDG_CONFIG_HOME", temp.path().join("config"))
        .env("XDG_STATE_HOME", temp.path().join("state"))
        .env("VULCAN_RUNNER", "citadel")
        .args(["--output", "json", "doctor"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&output).expect("json");
    let codes = report["config"]
        .as_array()
        .expect("config issues")
        .iter()
        .map(|issue| issue["code"].as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        codes,
        ["notification-config", "notify-no-channel"],
        "{report}"
    );
    assert!(report["config"][0]["message"]
        .as_str()
        .unwrap()
        .contains("notifications.people.eric.quiet_hours"));
}
