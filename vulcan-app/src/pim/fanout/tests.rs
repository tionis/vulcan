use std::fs;

use vulcan_core::config::IntegrationConnectorConfig;
use vulcan_core::{load_vault_config, VaultPaths};

use super::*;
use crate::hub::{HubCaller, SubscribeRequest};
use crate::pim::delta::SourceDelta;
use crate::pim::sources::RefreshOutcome;
use crate::plugins::{list_plugins, PluginHookStatus};

const CONFIG: &str = r#"
[integrations.profiles.feeds]
url = "https://calendar.example/team.ics"

[integrations.routes.team]
connector = "webcal"
profile = "feeds"
direction = "pull"
authority = "remote"

[integrations.routes.elsewhere]
connector = "webcal"
profile = "feeds"
direction = "pull"
authority = "remote"
owner_device = "another-device"

[hub]
enabled = true

[permissions.profiles.team-reader]
execute = "allow"
sources = { read = ["team"] }

[permissions.profiles.no-sources]
read = "all"
execute = "allow"

[plugins.watcher]
enabled = true
events = ["on_source_change"]

[plugins.baseline]
enabled = true
events = ["on_source_change"]
source_change_baseline = true
permission_profile = "team-reader"

[plugins.blind]
enabled = true
events = ["on_source_change"]
permission_profile = "no-sources"
"#;

/// `watcher` throws the event it got, so the test reads it back from the
/// recorded failure; `baseline` runs quietly.
fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("notes");
    fs::create_dir_all(root.join(".vulcan/plugins")).unwrap();
    fs::write(root.join(".vulcan/config.toml"), CONFIG).unwrap();
    fs::write(
        root.join(".vulcan/plugins/watcher.js"),
        "function on_source_change(event) { throw new Error(JSON.stringify(event)); }",
    )
    .unwrap();
    for name in ["baseline", "blind"] {
        fs::write(
            root.join(format!(".vulcan/plugins/{name}.js")),
            "function on_source_change(event) { return event.source; }",
        )
        .unwrap();
    }
    let paths = VaultPaths::new(&root);
    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
    (temporary, paths)
}

fn key(uid: &str, recurrence_id: Option<&str>) -> ItemKey {
    ItemKey {
        uid: uid.to_string(),
        recurrence_id: recurrence_id.map(str::to_string),
    }
}

fn report(source: &str, baseline: bool, delta_keys: bool) -> RefreshReport {
    RefreshReport {
        source: source.to_string(),
        connector: IntegrationConnectorConfig::Webcal,
        outcome: RefreshOutcome::Updated,
        resources: 1,
        events: 2,
        contacts: 0,
        bytes: 10,
        refreshed_unix_seconds: 1,
        generation: 5,
        delta: SourceDelta {
            baseline,
            added: if delta_keys {
                vec![key("a@example", None)]
            } else {
                Vec::new()
            },
            changed: if delta_keys {
                vec![key("s@example", Some("20261224T100000Z"))]
            } else {
                Vec::new()
            },
            removed: Vec::new(),
        },
        fan_out: None,
        task_inbox: None,
    }
}

fn subscribe_to_team(paths: &VaultPaths) {
    let config = load_vault_config(paths).config;
    Hub::open(paths, &config.hub)
        .unwrap()
        .subscribe(
            &HubCaller::human("eric"),
            &SubscribeRequest {
                paths: vec!["source:team".to_string()],
                ..SubscribeRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .unwrap();
}

fn source_events(paths: &VaultPaths) -> Vec<SourceChangedData> {
    let config = load_vault_config(paths).config;
    Hub::open(paths, &config.hub)
        .unwrap()
        .inbox(&HubCaller::human("eric"), None, 20, jiff::Timestamp::now())
        .unwrap()
        .events
        .into_iter()
        .filter_map(|event| event.source)
        .collect()
}

fn status_of(fan_out: &SourceFanOut, plugin: &str) -> Option<PluginHookStatus> {
    fan_out
        .hooks
        .iter()
        .find(|hook| hook.plugin == plugin)
        .map(|hook| hook.status)
}

#[test]
fn a_change_reaches_the_hub_and_the_hooks_that_may_read_the_source() {
    let _trust = crate::trust::IsolatedTrust::new();
    let (_temporary, paths) = vault();
    crate::trust::add_trust(paths.vault_root()).unwrap();
    subscribe_to_team(&paths);
    let config = load_vault_config(&paths).config;

    let fan_out = fan_out_source_change(&paths, &config, "team", &report("team", false, true))
        .expect("the change fans out");
    assert!(fan_out.hub_recorded, "{fan_out:?}");
    assert!(fan_out.diagnostics.is_empty(), "{fan_out:?}");
    assert_eq!(
        source_events(&paths),
        [SourceChangedData {
            vault: "notes".to_string(),
            source: "team".to_string(),
            generation: 5,
            baseline: false,
            added: 1,
            changed: 1,
            removed: 0,
        }]
    );
    assert_eq!(
        status_of(&fan_out, "baseline"),
        Some(PluginHookStatus::Ran),
        "{fan_out:?}"
    );
    assert_eq!(
        status_of(&fan_out, "watcher"),
        Some(PluginHookStatus::Failed)
    );
    let blind = fan_out
        .hooks
        .iter()
        .find(|hook| hook.plugin == "blind")
        .unwrap();
    assert_eq!(blind.status, PluginHookStatus::Skipped);
    assert!(blind
        .message
        .as_deref()
        .unwrap()
        .contains("may not read source `team`"));

    // The thrown error is the plugin's last failure, carrying the payload.
    let watcher = list_plugins(&paths)
        .into_iter()
        .find(|plugin| plugin.name == "watcher")
        .unwrap();
    let failure = watcher.last_failure.expect("the failure is recorded");
    assert_eq!(failure.event, "on_source_change");
    let start = failure.message.find('{').unwrap();
    let end = failure.message.rfind('}').unwrap();
    let event: Value = serde_json::from_str(&failure.message[start..=end]).unwrap();
    assert_eq!(
        event,
        json!({
            "kind": "source_change",
            "source": "team",
            "connector": "webcal",
            "generation": 5,
            "baseline": false,
            "added": [{"uid": "a@example"}],
            "changed": [{"uid": "s@example", "recurrence_id": "20261224T100000Z"}],
            "removed": [],
        })
    );
}

#[test]
fn baseline_deltas_reach_only_hooks_that_opt_in() {
    let _trust = crate::trust::IsolatedTrust::new();
    let (_temporary, paths) = vault();
    crate::trust::add_trust(paths.vault_root()).unwrap();
    subscribe_to_team(&paths);
    let config = load_vault_config(&paths).config;

    let fan_out = fan_out_source_change(&paths, &config, "team", &report("team", true, true))
        .expect("a baseline still reaches opted-in hooks");
    assert!(!fan_out.hub_recorded);
    assert!(source_events(&paths).is_empty());
    let plugins: Vec<&str> = fan_out
        .hooks
        .iter()
        .map(|hook| hook.plugin.as_str())
        .collect();
    assert_eq!(plugins, ["baseline"]);
    assert_eq!(status_of(&fan_out, "baseline"), Some(PluginHookStatus::Ran));
}

#[test]
fn empty_deltas_and_other_devices_set_nothing_off() {
    let _trust = crate::trust::IsolatedTrust::new();
    let (_temporary, paths) = vault();
    crate::trust::add_trust(paths.vault_root()).unwrap();
    subscribe_to_team(&paths);
    let config = load_vault_config(&paths).config;

    assert_eq!(
        fan_out_source_change(&paths, &config, "team", &report("team", false, false)),
        None
    );
    // This device is not the route's owner: its replica refreshes silently.
    assert_eq!(
        fan_out_source_change(
            &paths,
            &config,
            "elsewhere",
            &report("elsewhere", false, true)
        ),
        None
    );
    assert!(source_events(&paths).is_empty());
    assert!(list_plugins(&paths)
        .iter()
        .all(|plugin| plugin.last_failure.is_none()));
}

/// A pinned source that covers nothing: enough to make a run trusted.
struct Nothing;

impl vulcan_core::pinned_files::PinnedFiles for Nothing {
    fn read(&self, _: &std::path::Path) -> Option<std::io::Result<Vec<u8>>> {
        None
    }
}

#[test]
fn hooks_need_a_trusted_vault_and_never_run_inside_trusted_runs() {
    let _trust = crate::trust::IsolatedTrust::new();
    let (_temporary, paths) = vault();
    let config = load_vault_config(&paths).config;
    let untrusted = fan_out_source_change(&paths, &config, "team", &report("team", false, true))
        .expect("the change fans out");
    assert!(untrusted
        .hooks
        .iter()
        .all(|hook| hook.status == PluginHookStatus::Skipped
            && hook.message.as_deref().unwrap().contains("trusted vault")));

    crate::trust::add_trust(paths.vault_root()).unwrap();
    let pinned = vulcan_core::pinned_files::with_pinned_files(std::rc::Rc::new(Nothing), || {
        fan_out_source_change(&paths, &config, "team", &report("team", false, true))
    })
    .expect("the change fans out");
    assert!(!pinned.hooks.is_empty());
    assert!(pinned
        .hooks
        .iter()
        .all(|hook| hook.status == PluginHookStatus::Skipped
            && hook
                .message
                .as_deref()
                .unwrap()
                .contains("trusted scheduled run")));
    assert!(list_plugins(&paths)
        .iter()
        .all(|plugin| plugin.last_failure.is_none()));
}

/// Serves the canned responses in order, one per connection.
#[cfg(feature = "web")]
fn feed_server(bodies: Vec<String>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for body in bodies {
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
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/calendar\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    format!("http://{address}/team.ics")
}

/// Real refreshes, end to end through `refresh_route` (as the source watcher,
/// refreshes on read and `calendar refresh` run them): the first load is a
/// baseline and sets nothing off but opted-in hooks, a later change reaches
/// the hub, and a route owned by another device refreshes silently. The
/// generations live views poll move either way.
#[cfg(feature = "web")]
#[test]
fn real_refreshes_set_off_side_effects_only_for_news_on_the_owner_device() {
    use crate::pim::sources::refresh_route;
    let _trust = crate::trust::IsolatedTrust::new();
    let (_temporary, paths) = vault();
    crate::trust::add_trust(paths.vault_root()).unwrap();
    let event = |uid: &str, summary: &str| {
        format!("BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:20261201T090000Z\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\n")
    };
    let feed = |events: &[String]| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}END:VCALENDAR\r\n",
            events.concat()
        )
    };
    let first = feed(&[event("a", "One")]);
    let second = feed(&[event("a", "One moved"), event("b", "Two")]);
    let url = feed_server(vec![first.clone(), second.clone(), first, second]);
    fs::write(
        paths.vulcan_dir().join("config.toml"),
        CONFIG.replace(
            "url = \"https://calendar.example/team.ics\"",
            &format!("connector = \"webcal\"\nurl = \"{url}\""),
        ),
    )
    .unwrap();
    subscribe_to_team(&paths);
    let config = load_vault_config(&paths).config;
    let env = |_: &str| None;
    let generations = || {
        let guard = vulcan_core::ProfilePermissionGuard::new(
            &paths,
            vulcan_core::resolve_permission_profile(&paths, None).unwrap(),
        );
        crate::pim::source_generations(&paths, &config, &guard)
            .unwrap()
            .into_iter()
            .map(|source| (source.source, source.generation))
            .collect::<Vec<_>>()
    };

    // The first load: a baseline. No hub record; only the opted-in hook.
    let baseline = refresh_route(&paths, &config, "team", &env).unwrap();
    assert!(baseline.delta.baseline);
    let fan_out = baseline.fan_out.expect("opted-in hooks still hear it");
    assert!(!fan_out.hub_recorded);
    let ran: Vec<&str> = fan_out
        .hooks
        .iter()
        .map(|hook| hook.plugin.as_str())
        .collect();
    assert_eq!(ran, ["baseline"]);
    assert!(source_events(&paths).is_empty());

    // A real change is news: the hub records it.
    let change = refresh_route(&paths, &config, "team", &env).unwrap();
    assert!(!change.delta.baseline);
    assert!(change.fan_out.expect("the change fans out").hub_recorded);
    let recorded = source_events(&paths);
    assert_eq!(recorded.len(), 1);
    assert_eq!((recorded[0].added, recorded[0].changed), (1, 1));

    // Another device owns `elsewhere`: its replica refreshes, nothing fires.
    for _ in 0..2 {
        let report = refresh_route(&paths, &config, "elsewhere", &env).unwrap();
        assert_eq!(report.fan_out, None);
    }
    assert_eq!(source_events(&paths).len(), 1);
    assert!(list_plugins(&paths)
        .iter()
        .filter(|plugin| plugin.name != "watcher")
        .all(|plugin| plugin.last_failure.is_none()));

    // Live views see every refresh through the generations.
    assert_eq!(
        generations(),
        [("elsewhere".to_string(), 2), ("team".to_string(), 2)]
    );
}
