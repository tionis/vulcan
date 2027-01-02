use super::*;
use crate::alerts::{AlertSeverity, SyncNoticeFields};
use crate::registry::{AddWikiRequest, WikiId};
use vulcan_app::notify::email::EmailChannelConfig;
use vulcan_app::notify::outbox::{DELIVERED, FAILED, SETTLED};
use vulcan_sync::{SyncErrorCategory, SyncJobState};
use vulcan_test_support::smtp::SmtpStandIn;

const ROUTES: &str = r#"[notifications]
sender = "citadel"

[notifications.people.eric]
email = "eric@example.org"
time_zone = "UTC"
digest_time = "06:00"

[notifications.people.eric.routes]
sync = ["email"]
route = ["email"]
validation = ["email"]
digest = ["email"]

[notifications.people.ada]
email = "ada@example.org"
"#;

pub(super) struct Setup {
    _temporary: tempfile::TempDir,
    pub(super) vault: std::path::PathBuf,
    pub(super) state_root: std::path::PathBuf,
    pub(super) registry: WikiRegistry,
}

pub(super) fn setup(config: &str) -> Setup {
    let temporary = tempfile::tempdir().expect("temp");
    let vault = temporary.path().join("vault");
    std::fs::create_dir_all(vault.join(".vulcan")).expect("vault");
    std::fs::write(vault.join(".vulcan/config.toml"), config).expect("config");
    let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
    registry
        .add(
            &AddWikiRequest {
                source: None,
                profile: None,
                id: WikiId::parse("notes").expect("id"),
                path: vault.clone(),
                groups: vec![],
                git_dir: None,
                permissions_profile: Some("unrestricted".to_string()),
                sync_backend: Some("none".to_string()),
                platform_profile: None,
            },
            false,
        )
        .expect("register");
    let state_root = temporary.path().join("state");
    Setup {
        _temporary: temporary,
        vault,
        state_root,
        registry,
    }
}

pub(super) fn alert(event: &str, notice: &str, reason: Option<SyncAlertReason>) -> SyncAlert {
    SyncAlert {
        version: 1,
        event: event.to_string(),
        severity: AlertSeverity::Error,
        job_id: "job-1".to_string(),
        wiki_id: "notes".to_string(),
        state: SyncJobState::Failed,
        category: Some(SyncErrorCategory::Network),
        retryable: true,
        reason,
        branch_pause: None,
        detail: None,
        wikis: Vec::new(),
        notice: SyncNoticeFields {
            notice_id: Some(notice.to_string()),
            ..SyncNoticeFields::default()
        },
    }
}

pub(super) fn with_email(config: DaemonConfig, port: u16, password_env: &str) -> DaemonConfig {
    let mut config = config;
    config.notifications.email = Some(
        toml::from_str::<EmailChannelConfig>(&format!(
            "host = \"127.0.0.1\"\nport = {port}\nsecurity = \"none\"\nusername = \"vulcan\"\n\
             password_env = \"{password_env}\"\nfrom = \"Vulcan <vulcan@notify.example.org>\"\n\
             timeout_seconds = 5\n"
        ))
        .expect("email config"),
    );
    config
}

fn deliveries(outbox: &Outbox) -> Vec<(String, String, String)> {
    outbox
        .status(50)
        .expect("status")
        .recent
        .into_iter()
        .rev()
        .map(|row| (row.person, row.level, row.state))
        .collect()
}

#[test]
#[allow(clippy::too_many_lines)] // One story from opening to fix.
fn sync_notices_become_mails_and_a_fix_settles_what_was_not_sent() {
    let setup = setup(ROUTES);
    produce_sync(
        &setup.state_root,
        &setup.registry,
        &alert(
            "sync_failed",
            "p1:opened",
            Some(SyncAlertReason::BranchPaused),
        ),
    )
    .expect("opening");
    // The ledger may hand the same notice over twice.
    produce_sync(
        &setup.state_root,
        &setup.registry,
        &alert(
            "sync_failed",
            "p1:opened",
            Some(SyncAlertReason::BranchPaused),
        ),
    )
    .expect("again");
    let outbox = Outbox::open(&setup.state_root).expect("outbox");
    // Ada routes nothing.
    assert_eq!(
        deliveries(&outbox),
        [(
            "eric".to_string(),
            "alert".to_string(),
            "pending".to_string()
        )]
    );

    let server = SmtpStandIn::start("vulcan", "s3cret");
    std::env::set_var("VULCAN_TEST_NOTIFY_SYNC_PASSWORD", "s3cret");
    let config = with_email(
        setup.registry.load().expect("config"),
        server.port,
        "VULCAN_TEST_NOTIFY_SYNC_PASSWORD",
    );
    let now = vulcan_core::current_utc_timestamp_ms();
    assert_eq!(deliver_due(&outbox, &config, now, false), 1);
    let mails = server.mails();
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].to, ["eric@example.org"]);
    assert!(
        mails[0].data.contains("Subject: [urgent] Sync: "),
        "{}",
        mails[0].data
    );
    assert!(mails[0].data.contains("X-Vulcan-Vault: notes"));

    // A reminder waits (no channel run) and the fix settles it.
    produce_sync(
        &setup.state_root,
        &setup.registry,
        &alert(SYNC_REMINDER, "p1:reminder-1", None),
    )
    .expect("reminder");
    produce_sync(
        &setup.state_root,
        &setup.registry,
        &alert(SYNC_RECOVERED, "p1:fixed", None),
    )
    .expect("fixed");
    assert_eq!(
        deliveries(&outbox),
        [
            (
                "eric".to_string(),
                "alert".to_string(),
                DELIVERED.to_string()
            ),
            (
                "eric".to_string(),
                "notify".to_string(),
                SETTLED.to_string()
            ),
            (
                "eric".to_string(),
                "silent".to_string(),
                "pending".to_string()
            ),
        ]
    );
    assert_eq!(
        deliver_due(
            &outbox,
            &config,
            vulcan_core::current_utc_timestamp_ms(),
            false
        ),
        1
    );
    let mails = server.mails();
    let fixed = &mails[1].data;
    assert!(fixed.contains("Subject: [fyi] Sync: "), "{fixed}");
    // The fix replies to the opening's mail.
    let opening_id = mails[0]
        .data
        .lines()
        .find_map(|line| line.strip_prefix("Message-ID: "))
        .expect("message id");
    assert!(
        fixed.contains(&format!("In-Reply-To: {opening_id}")),
        "{fixed}"
    );
}

#[test]
fn route_failures_are_told_and_a_clean_run_settles_them() {
    let setup = setup(ROUTES);
    let event = |operation: &str, outcome: &str, conflicts: usize| RouteRunEvent {
        version: 1,
        event: "integration_route_failed".to_string(),
        wiki_id: "notes".to_string(),
        route: "wiki".to_string(),
        operation_id: operation.to_string(),
        outcome: outcome.to_string(),
        origin: Some("timer".to_string()),
        started_unix_seconds: 1,
        completed_unix_seconds: 2,
        counts: Some(vulcan_app::integrations::RouteRunCounts {
            conflicts,
            ..Default::default()
        }),
        message: None,
    };
    produce_route(
        &setup.state_root,
        &setup.registry,
        &event("op1", "failed", 0),
    )
    .expect("failed");
    produce_route(
        &setup.state_root,
        &setup.registry,
        &event("op2", "completed", 0),
    )
    .expect("clean");
    produce_route(
        &setup.state_root,
        &setup.registry,
        &event("op3", "completed", 2),
    )
    .expect("conflicts");
    let outbox = Outbox::open(&setup.state_root).expect("outbox");
    assert_eq!(
        deliveries(&outbox),
        [
            (
                "eric".to_string(),
                "notify".to_string(),
                SETTLED.to_string()
            ),
            (
                "eric".to_string(),
                "notify".to_string(),
                "pending".to_string()
            ),
        ]
    );
    let status = outbox.status(10).expect("status");
    assert_eq!(status.recent[0].subject, "wiki finished with 2 conflicts");
}

#[test]
fn validation_problems_are_told_once_and_only_by_the_sender() {
    let setup = setup(ROUTES);
    let task_type = "---\nkind: mdbase.type\nname: task\nmatch:\n  where:\n    type: task\nschema:\n  dialect: json-schema-2020-12\n  value: {type: object, properties: {due: {type: string, format: date}}}\n---\n";
    std::fs::write(setup.vault.join("mdbase.yaml"), "spec_version: '0.3.0'\n").expect("mdbase");
    std::fs::create_dir_all(setup.vault.join("_types")).expect("types");
    std::fs::write(setup.vault.join("_types/task.md"), task_type).expect("type");
    std::fs::write(
        setup.vault.join("bad.md"),
        "---\ntype: task\ndue: soon\n---\n",
    )
    .expect("note");
    let config = setup.registry.load().expect("config");
    let mut outbox = Outbox::open(&setup.state_root).expect("outbox");
    let now = vulcan_core::current_utc_timestamp_ms();
    produce_validation(&mut outbox, &config, now, &|owner| owner == "laptop");
    assert!(deliveries(&outbox).is_empty(), "not the sender");
    let citadel = |owner: &str| owner == "citadel";
    produce_validation(&mut outbox, &config, now, &citadel);
    produce_validation(&mut outbox, &config, now, &citadel);
    let status = outbox.status(10).expect("status");
    assert_eq!(status.recent.len(), 1, "{:?}", status.recent);
    assert_eq!(status.recent[0].subject, "1 note fails its mdbase schema");
    std::fs::write(
        setup.vault.join("worse.md"),
        "---\ntype: task\ndue: later\n---\n",
    )
    .expect("note");
    produce_validation(&mut outbox, &config, now, &citadel);
    let status = outbox.status(10).expect("status");
    assert_eq!(status.recent.len(), 2);
    assert_eq!(status.recent[0].subject, "1 note fails its mdbase schema");
}

#[test]
fn digests_go_once_a_day_after_their_time() {
    let setup = setup(ROUTES);
    let day = |hour: i8| {
        jiff::civil::date(2026, 12, 29)
            .at(hour, 0, 0, 0)
            .to_zoned(jiff::tz::TimeZone::UTC)
            .expect("zoned")
            .timestamp()
            .as_millisecond()
    };
    std::fs::write(
        setup.vault.join("Tasks.md"),
        "- [ ] Water plants 📅 2026-12-29\n",
    )
    .expect("tasks");
    std::fs::write(
        setup.vault.join(".vulcan/config.toml"),
        format!("{ROUTES}\n[tasks.reminders]\ntimezone = \"UTC\"\n"),
    )
    .expect("config");
    vulcan_core::scan_vault(&VaultPaths::new(&setup.vault), vulcan_core::ScanMode::Full)
        .expect("scan");
    let config = setup.registry.load().expect("config");
    let mut outbox = Outbox::open(&setup.state_root).expect("outbox");
    let citadel = |owner: &str| owner == "citadel";
    produce_digests(&mut outbox, &config, day(5), &citadel);
    assert!(deliveries(&outbox).is_empty(), "before digest_time");
    produce_digests(&mut outbox, &config, day(6), &citadel);
    produce_digests(&mut outbox, &config, day(7), &citadel);
    assert_eq!(
        deliveries(&outbox),
        [(
            "eric".to_string(),
            "silent".to_string(),
            "pending".to_string()
        )]
    );
}

#[test]
fn a_person_without_an_address_fails_as_configuration() {
    let setup = setup(ROUTES);
    produce_sync(
        &setup.state_root,
        &setup.registry,
        &alert("sync_failed", "p2:opened", None),
    )
    .expect("opening");
    std::fs::write(
        setup.vault.join(".vulcan/config.toml"),
        ROUTES.replace("email = \"eric@example.org\"\n", ""),
    )
    .expect("config");
    let server = SmtpStandIn::start("vulcan", "s3cret");
    std::env::set_var("VULCAN_TEST_NOTIFY_NOADDR_PASSWORD", "s3cret");
    let config = with_email(
        setup.registry.load().expect("config"),
        server.port,
        "VULCAN_TEST_NOTIFY_NOADDR_PASSWORD",
    );
    let outbox = Outbox::open(&setup.state_root).expect("outbox");
    assert_eq!(
        deliver_due(
            &outbox,
            &config,
            vulcan_core::current_utc_timestamp_ms(),
            false
        ),
        0
    );
    assert_eq!(deliveries(&outbox)[0].2, FAILED);
    assert!(server.mails().is_empty());
}

#[test]
fn doctor_reports_a_sender_without_a_channel_and_a_failing_channel() {
    let setup = setup(ROUTES);
    let config = setup.registry.load().expect("config");
    let vault = load_vault_config(&VaultPaths::new(&setup.vault)).config;
    let codes = |config: &DaemonConfig, local: &LocalOwner| {
        device_doctor_issues(config, &setup.state_root, &vault, local)
            .into_iter()
            .filter_map(|issue| issue.code)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        codes(&config, &|owner| owner == "citadel"),
        ["notify-no-channel"]
    );
    assert!(codes(&config, &|_| false).is_empty(), "not the sender");

    let server = SmtpStandIn::start("vulcan", "s3cret");
    std::env::set_var("VULCAN_TEST_NOTIFY_DOCTOR_PASSWORD", "wrong");
    let config = with_email(config, server.port, "VULCAN_TEST_NOTIFY_DOCTOR_PASSWORD");
    assert!(codes(&config, &|_| true).is_empty(), "no outbox yet");
    produce_sync(
        &setup.state_root,
        &setup.registry,
        &alert("sync_failed", "p3:opened", None),
    )
    .expect("opening");
    let outbox = Outbox::open(&setup.state_root).expect("outbox");
    deliver_due(
        &outbox,
        &config,
        vulcan_core::current_utc_timestamp_ms(),
        false,
    );
    assert_eq!(
        codes(&config, &|_| true),
        ["notify-channel-failing", "notify-failed-deliveries"]
    );
}

/// Writes `problems.json` with open network problems of `wikis`, each told
/// of by `notified`.
fn open_problems(state_root: &Path, wikis: &[(&str, &str)], notified: &str) {
    let problems = wikis
        .iter()
        .map(|(wiki, id)| {
            serde_json::json!({
                "id": id,
                "wiki_id": wiki,
                "cause": "network",
                "class": "persisting",
                "opened_unix_ms": 0,
                "last_failed_unix_ms": 0,
                "failing_cycles": 3,
                "notified": notified,
                "latest_job_id": "job-1",
                "state": "failed",
            })
        })
        .collect::<Vec<_>>();
    std::fs::create_dir_all(state_root.join("daemon")).expect("daemon dir");
    std::fs::write(
        state_root.join("daemon/problems.json"),
        serde_json::to_vec(&serde_json::json!({"version": 1, "problems": problems})).expect("json"),
    )
    .expect("problems.json");
}

#[test]
fn a_grouped_opening_settles_when_its_last_member_is_fixed() {
    let setup = setup(ROUTES);
    let first = "01MB0000000000000000000001";
    let second = "01MB0000000000000000000002";
    let mut opening = alert("sync_failed", &format!("{first}:opened"), None);
    opening.wikis = vec!["notes".to_string(), "other".to_string()];
    produce_sync(&setup.state_root, &setup.registry, &opening).expect("opening");
    let open = |outbox: &Outbox| {
        outbox
            .open_settle_keys("sync:")
            .expect("keys")
            .into_iter()
            .map(|(_, key)| key)
            .collect::<Vec<_>>()
    };
    let outbox = Outbox::open(&setup.state_root).expect("outbox");
    assert_eq!(open(&outbox), [format!("sync:{first}")]);

    // The second member is fixed first; its own id is not the group's, and
    // the first member is still open.
    open_problems(
        &setup.state_root,
        &[("notes", first)],
        &format!("{first}:opened"),
    );
    let mut fixed = alert(SYNC_RECOVERED, &format!("{second}:fixed"), None);
    fixed.notice.opened_by = vec![format!("{first}:opened")];
    produce_sync(&setup.state_root, &setup.registry, &fixed).expect("second fixed");
    assert_eq!(
        open(&outbox),
        [format!("sync:{first}")],
        "a group stays open while a member is"
    );

    // The last member is fixed: the group settles.
    open_problems(&setup.state_root, &[], "");
    let mut fixed = alert(SYNC_RECOVERED, &format!("{first}:fixed"), None);
    fixed.notice.opened_by = vec![format!("{first}:opened")];
    produce_sync(&setup.state_root, &setup.registry, &fixed).expect("first fixed");
    assert!(open(&outbox).is_empty());
}

#[test]
fn a_group_whose_first_member_is_fixed_first_stays_open() {
    let setup = setup(ROUTES);
    let first = "01MB0000000000000000000001";
    let second = "01MB0000000000000000000002";
    let mut opening = alert("sync_failed", &format!("{first}:opened"), None);
    opening.wikis = vec!["notes".to_string(), "other".to_string()];
    produce_sync(&setup.state_root, &setup.registry, &opening).expect("opening");
    open_problems(
        &setup.state_root,
        &[("other", second)],
        &format!("{first}:opened"),
    );
    let mut fixed = alert(SYNC_RECOVERED, &format!("{first}:fixed"), None);
    fixed.notice.opened_by = vec![format!("{first}:opened")];
    produce_sync(&setup.state_root, &setup.registry, &fixed).expect("first fixed");
    let outbox = Outbox::open(&setup.state_root).expect("outbox");
    assert_eq!(
        outbox.open_settle_keys("sync:").expect("keys").len(),
        1,
        "the second member still holds the group open"
    );
    open_problems(&setup.state_root, &[], "");
    let mut fixed = alert(SYNC_RECOVERED, &format!("{second}:fixed"), None);
    fixed.notice.opened_by = vec![format!("{first}:opened")];
    produce_sync(&setup.state_root, &setup.registry, &fixed).expect("second fixed");
    assert!(outbox.open_settle_keys("sync:").expect("keys").is_empty());
}
