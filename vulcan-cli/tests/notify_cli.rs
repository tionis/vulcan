//! `vulcan notify test|status|unmute` against local SMTP and Home Assistant stand-ins: no real mail.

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

#[test]
fn notify_test_pushes_to_home_assistant_and_status_shows_it() {
    use vulcan_test_support::home_assistant::HomeAssistantStandIn;
    let token = ulid::Ulid::new().to_string();
    let ha = HomeAssistantStandIn::start(&token, &["mobile_app_pixel"]);
    let server = SmtpStandIn::start("vulcan", "s3cret");
    let setup = Setup::new(server.port);
    let root = setup.root();
    fs::write(
        root.join("vault/.vulcan/config.toml"),
        format!(
            "{VAULT_CONFIG}\n[notifications.people.bob]\nhome_assistant = [\"mobile_app_pixel\", \"mobile_app_gone\"]\n\
             home_assistant_users = [\"user-bob\"]\n[notifications.people.bob.routes]\nask = [\"home_assistant\"]\n"
        ),
    )
    .expect("vault config");
    let daemon = format!(
        "{}\n[notifications.home_assistant]\nurl = \"{}\"\ntoken_env = \"VULCAN_TEST_NOTIFY_CLI_HA\"\n",
        fs::read_to_string(root.join("config/vulcan/daemon.toml")).expect("toml"),
        ha.url()
    );
    fs::write(root.join("config/vulcan/daemon.toml"), daemon).expect("toml");
    let env = format!(
        "{}VULCAN_TEST_NOTIFY_CLI_HA={token}\n",
        fs::read_to_string(root.join("config/vulcan/daemon.env")).expect("env")
    );
    fs::write(root.join("config/vulcan/daemon.env"), env).expect("env");

    let dry = setup.json(&[
        "--output",
        "json",
        "notify",
        "test",
        "--person",
        "bob",
        "--channel",
        "home_assistant",
        "--kind",
        "ask",
        "--dry-run",
    ]);
    assert_eq!(dry["sent"], false);
    // Allow is not opted in, and without a web app link there is no Open.
    assert_eq!(dry["buttons"], serde_json::json!(["Deny"]), "{dry}");
    assert!(dry["text"].as_str().unwrap().contains("\"tag\""));
    assert!(ha.calls().is_empty());

    // One of the two services is unknown to HA: the sample fails.
    setup
        .run(&[
            "notify",
            "test",
            "--person",
            "bob",
            "--channel",
            "home_assistant",
        ])
        .failure();
    assert_eq!(ha.calls().len(), 1);
    assert_eq!(ha.calls()[0].service, "mobile_app_pixel");
    // Without a heard websocket, only Open would go out, and there is no
    // link to open.
    assert!(ha.calls()[0].body["data"].get("actions").is_none());

    let status = setup.json(&["--output", "json", "notify", "status", "--probe"]);
    let home_assistant = &status["channels"]["home_assistant"];
    assert_eq!(home_assistant["check"], "ok", "{status}");
    assert_eq!(
        home_assistant["probe"],
        "Home Assistant has no notify service mobile_app_gone"
    );
    assert_eq!(
        status["people"][1]["home_assistant"],
        serde_json::json!(["mobile_app_pixel", "mobile_app_gone"])
    );
    let text = setup.run(&["notify", "status"]).success();
    let text = String::from_utf8(text.get_output().stdout.clone()).expect("utf-8");
    assert!(text.contains("Home Assistant: http://127.0.0.1:"), "{text}");
    assert!(
        text.contains("Presses: the daemon has not connected yet."),
        "{text}"
    );
}

#[test]
fn status_lists_hub_mutes_and_unmute_ends_them() {
    use vulcan_app::notify::hub::{Mute, MuteKind};
    use vulcan_app::notify::outbox::Outbox;
    let server = SmtpStandIn::start("vulcan", "s3cret");
    let setup = Setup::new(server.port);
    let outbox = Outbox::open(&setup.root().join("state/vulcan")).expect("outbox");
    let until_ms = vulcan_core::current_utc_timestamp_ms() + 60 * 60 * 1_000;
    for (vault, kind, value, label) in [
        ("vault", MuteKind::Thread, "01THREAD", "Lunch"),
        ("vault", MuteKind::Sender, "agent@box", "agent@box"),
        ("other", MuteKind::Thread, "01ELSE", "Elsewhere"),
    ] {
        outbox
            .put_mute(&Mute {
                person: "eric".to_string(),
                vault: vault.to_string(),
                kind,
                value: value.to_string(),
                label: label.to_string(),
                until_ms,
            })
            .expect("mute");
    }
    drop(outbox);
    let status = setup.json(&["--output", "json", "notify", "status"]);
    let mutes = status["mutes"].as_array().expect("mutes");
    assert_eq!(mutes.len(), 2, "{status}");
    assert_eq!(mutes[0]["kind"], "thread");
    assert_eq!(mutes[0]["label"], "Lunch");

    setup
        .run(&["notify", "unmute", "--person", "eric"])
        .failure();
    let planned = setup.json(&[
        "--output",
        "json",
        "notify",
        "unmute",
        "--person",
        "eric",
        "--thread",
        "01THREAD",
        "--dry-run",
    ]);
    assert_eq!(planned["mutes"][0]["value"], "01THREAD");
    assert_eq!(planned["dry_run"], true);
    let status = setup.json(&["--output", "json", "notify", "status"]);
    assert_eq!(status["mutes"].as_array().expect("mutes").len(), 2);
    let ended = setup.json(&[
        "--output", "json", "notify", "unmute", "--person", "eric", "--all",
    ]);
    assert_eq!(ended["mutes"].as_array().expect("mutes").len(), 2);
    let status = setup.json(&["--output", "json", "notify", "status"]);
    assert!(status["mutes"].as_array().expect("mutes").is_empty());
    // Another vault's mute is untouched.
    let outbox = Outbox::open(&setup.root().join("state/vulcan")).expect("outbox");
    assert_eq!(
        outbox
            .mutes(Some("eric"), vulcan_core::current_utc_timestamp_ms())
            .expect("mutes")
            .len(),
        1
    );
}

#[test]
fn notify_devices_lists_forwarding_devices_and_forgets_them() {
    use vulcan_app::notify::devices::{
        record_heartbeat, CheckoutState, Heartbeat, HeartbeatCheckout,
    };
    use vulcan_app::notify::forward::ForwardSource;
    use vulcan_app::notify::outbox::Outbox;

    let setup = Setup::new(1);
    let empty = setup.json(&["--output", "json", "notify", "devices"]);
    assert_eq!(empty["devices"], serde_json::json!([]));
    assert!(empty["this_device"]["device"].is_string());

    let mut outbox = Outbox::open(&setup.root().join("state/vulcan")).expect("outbox");
    let person = vulcan_core::config::NotificationPersonConfig::default();
    let heartbeat = Heartbeat::new(
        "0.7.1",
        15,
        vec![HeartbeatCheckout {
            // A bidi control in a device-supplied name never reaches the
            // terminal.
            wiki: "grim\u{202E}oire".to_string(),
            state: CheckoutState::Failing,
            last_success_unix_seconds: Some(1_798_675_200),
            open_problems: vec!["01PROB".to_string()],
        }],
    );
    record_heartbeat(
        &mut outbox,
        Some(&person),
        "vault",
        &ForwardSource {
            device: "mako".to_string(),
            person: "eric".to_string(),
            may_alert: false,
        },
        &heartbeat,
        vulcan_core::current_utc_timestamp_ms(),
    )
    .expect("heartbeat");
    drop(outbox);

    let report = setup.json(&["--output", "json", "notify", "devices"]);
    let mako = &report["devices"][0];
    assert_eq!(mako["device"], "mako");
    assert_eq!(mako["daemon_version"], "0.7.1");
    assert_eq!(mako["checkouts"][0]["state"], "failing");
    assert_eq!(mako["stale"], false);
    assert_eq!(mako["token"], false);
    let human = setup.run(&["notify", "devices"]).success();
    let human = String::from_utf8_lossy(&human.get_output().stdout).to_string();
    assert!(human.contains("(this device)"), "{human}");
    let row = human
        .lines()
        .find(|line| line.starts_with("mako"))
        .unwrap_or_else(|| panic!("{human}"));
    assert!(row.contains("grimoire failing"), "{row}");
    assert!(!human.contains('\u{202E}'), "{human}");
    assert!(row.contains("no token"), "{row}");

    let dry = setup.json(&[
        "--output",
        "json",
        "notify",
        "devices",
        "forget",
        "mako",
        "--dry-run",
    ]);
    assert_eq!(dry["known"], true);
    assert_eq!(
        setup.json(&["--output", "json", "notify", "devices"])["devices"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let forgot = setup.json(&["--output", "json", "notify", "devices", "forget", "mako"]);
    assert_eq!(forgot["known"], true);
    assert_eq!(
        setup.json(&["--output", "json", "notify", "devices"])["devices"],
        serde_json::json!([])
    );
    let again = setup.json(&["--output", "json", "notify", "devices", "forget", "mako"]);
    assert_eq!(again["known"], false);
}

#[test]
fn notify_forward_test_needs_the_section_and_dry_runs_without_sending() {
    let setup = Setup::new(1);
    setup
        .run(&["notify", "forward", "test"])
        .failure()
        .stderr(predicates::str::contains("[notifications.forward]"));
    let daemon = setup.root().join("config/vulcan/daemon.toml");
    let mut config = fs::read_to_string(&daemon).expect("daemon.toml");
    config.push_str(
        "\n[notifications.forward]\nendpoint = \"https://collector.example.test\"\n\
         vault = \"grimoire\"\ntoken_env = \"VULCAN_TEST_FORWARD_CLI\"\n",
    );
    fs::write(&daemon, config).expect("daemon.toml");
    let dry = setup.json(&["--output", "json", "notify", "forward", "test", "--dry-run"]);
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["url"], "https://collector.example.test/notify/grimoire");
    assert_eq!(dry["heartbeat"]["type"], "heartbeat");
    assert_eq!(dry["heartbeat"]["heartbeat_minutes"], 15);
    assert!(dry.get("heartbeat_status").is_none());
}
