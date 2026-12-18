//! Task references against a real vault: what each reader may learn of a
//! task note (§3.2, §6.1–§6.2), and the records that set references.

use std::fs;

use vulcan_core::{scan_vault, ScanMode, VaultPaths};

use super::super::{Hub, HubCaller, PostRequest};
use super::*;

const CONFIG: &str = r#"
[hub]
enabled = true
project_property = "project"

[hub.humans.eric]

[hub.humans.anna]

[hub.topics.coordination]
description = "Coordination."

[permissions.profiles.everything]
read = "all"
write = "all"

[permissions.profiles.pathdeny]
read = { allow = ["folder:Public/**"] }
write = { allow = ["folder:Public/**"] }
hub = { access = "post", topics = "all", address = "all" }

[permissions.profiles.tagdeny]
read = { allow = ["folder:**"], deny = ["tag:secret"] }
write = { allow = ["folder:**"], deny = ["tag:secret"] }
hub = { access = "post", topics = "all", address = "all" }

[permissions.profiles.readonly]
read = "all"
write = "none"
hub = { access = "post", topics = "all", address = "all" }

[permissions.profiles.hooked]
read = "all"
write = "all"
policy_hook = ".vulcan/guard.js"
"#;

fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (path, content) in [
        (
            "TaskNotes/Tasks/Secret plan.md",
            "---\ntitle: Secret plan\nstatus: open\ntags: [task, secret]\nid: secret-plan\nproject: \"[[Projects/Apollo|Apollo]]\"\nowner: \"[[People/Eric|Eric]]\"\n---\n",
        ),
        (
            "Public/Open task.md",
            "---\ntitle: Open task\nstatus: open\ntags: [task]\nid: open-task\n---\n\n## Log\n\n- 2026-12-01: started\n\n## Notes\n",
        ),
        (
            "Public/Twin one.md",
            "---\ntitle: Twin one\nstatus: open\ntags: [task]\nid: twin\n---\n",
        ),
        (
            "TaskNotes/Tasks/Twin two.md",
            "---\ntitle: Twin two\nstatus: done\ntags: [task, secret]\nid: twin\n---\n",
        ),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(root.join(".vulcan/config.toml"), CONFIG).unwrap();
    fs::write(
        root.join(".vulcan/guard.js"),
        "function policy_hook(input) { return input.resource === 'TaskNotes/Tasks/Secret plan.md' ? 'deny' : 'pass'; }",
    )
    .unwrap();
    let paths = VaultPaths::new(root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (temporary, paths)
}

fn hub(paths: &VaultPaths) -> Hub {
    Hub::open(paths, &vulcan_core::load_vault_config(paths).config.hub).unwrap()
}

fn profile(paths: &VaultPaths, name: &str) -> vulcan_core::PermissionProfile {
    vulcan_core::resolve_permission_profile(paths, Some(name))
        .unwrap()
        .profile
}

/// An agent bounded by profile `name`, as an MCP connection is.
fn agent(paths: &VaultPaths, key: &str, name: &str) -> HubCaller {
    let profile = profile(paths, name);
    HubCaller {
        grant_key: key.to_string(),
        grant_name: format!("{key}@host"),
        session: None,
        human: None,
        access: vulcan_core::HubGrant::from_config(&vulcan_core::HubPermissionConfig::post_all()),
        read_paths: Some(vulcan_core::PathPermission::from_config(&profile.read)),
        read_profiles: vec![profile],
    }
}

fn now() -> jiff::Timestamp {
    "2026-12-06T18:00:00Z".parse().unwrap()
}

fn days(count: i64) -> jiff::Timestamp {
    now()
        .checked_add(jiff::SignedDuration::from_hours(24 * count))
        .unwrap()
}

fn start(task: &str, body: &str) -> PostRequest {
    PostRequest {
        to: Some("topic:coordination".parse().unwrap()),
        body: body.to_string(),
        task: Some(task.to_string()),
        ..PostRequest::default()
    }
}

/// Everything `caller` could read about a thread: the thread, its tail,
/// the thread list, the inbox, Work and the task's threads, as JSON.
fn everything(hub: &Hub, caller: &HubCaller, thread: &str, slug: &str) -> String {
    let mut seen = vec![
        serde_json::to_string(&hub.thread(caller, thread, None, 50, now()).unwrap()).unwrap(),
        serde_json::to_string(&hub.thread_tail(caller, thread, 10, now()).unwrap()).unwrap(),
        serde_json::to_string(
            &hub.threads(
                caller,
                None,
                super::super::ThreadStateFilter::All,
                None,
                50,
                now(),
            )
            .unwrap(),
        )
        .unwrap(),
        serde_json::to_string(&hub.inbox(caller, None, 50, now()).unwrap()).unwrap(),
        serde_json::to_string(&hub.work_summary(caller, now()).unwrap()).unwrap(),
        serde_json::to_string(&hub.task_threads(caller, slug, now()).unwrap()).unwrap(),
        serde_json::to_string(&hub.feed(caller, 0, 50, now()).unwrap()).unwrap(),
    ];
    seen.push(serde_json::to_string(&hub.inbox_threads(caller, 20, now()).unwrap()).unwrap());
    seen.join("\n")
}

#[test]
fn a_task_reference_shows_the_note_only_to_readers_who_may_read_it() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let owner = agent(&paths, "01OWNER", "everything");
    let posted = hub
        .post(&owner, &start("secret-plan", "Plan the launch"), now())
        .unwrap();
    let linked = posted.thread.task.clone().unwrap();
    assert_eq!(linked.state, TaskRefState::Linked);
    assert_eq!(linked.title.as_deref(), Some("Secret plan"));
    assert_eq!(
        linked.path.as_deref(),
        Some("TaskNotes/Tasks/Secret plan.md")
    );
    assert_eq!(linked.project.as_deref(), Some("Apollo"));
    let work = hub.work_summary(&owner, now()).unwrap();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].slug, "secret-plan");

    for name in ["pathdeny", "tagdeny"] {
        let reader = agent(&paths, &format!("01{}", name.to_uppercase()), name);
        let thread = hub
            .thread(&reader, &posted.thread.id, None, 50, now())
            .unwrap()
            .thread;
        assert_eq!(thread.task, Some(TaskRefView::hidden()), "{name}");
        assert_eq!(thread.task.unwrap().label(), "a task note");
        let seen = everything(&hub, &reader, &posted.thread.id, "secret-plan");
        for secret in ["Secret plan", "TaskNotes/Tasks", "Apollo", "\"status\""] {
            assert!(!seen.contains(secret), "{name} saw {secret}: {seen}");
        }
        assert!(
            seen.contains(r#""task":{"state":"hidden"}"#),
            "{name}: {seen}"
        );
        let listed = hub.task_threads(&reader, "secret-plan", now()).unwrap();
        assert!(listed.threads.is_empty(), "{name}");
        assert!(
            hub.work_summary(&reader, now()).unwrap().is_empty(),
            "{name}"
        );
    }

    // The readable note shows to the path-bounded reader.
    let public = hub
        .post(&owner, &start("open-task", "Do the open task"), now())
        .unwrap();
    let reader = agent(&paths, "01PATHDENY", "pathdeny");
    let shown = hub
        .thread(&reader, &public.thread.id, None, 50, now())
        .unwrap()
        .thread
        .task
        .unwrap();
    assert_eq!(shown.state, TaskRefState::Linked);
    assert_eq!(shown.title.as_deref(), Some("Open task"));
    let listed = hub.task_threads(&reader, "open-task", now()).unwrap();
    assert_eq!(listed.threads.len(), 1);
}

#[test]
fn a_missing_note_is_unsynced_then_missing_and_hidden_from_restricted_readers() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let owner = agent(&paths, "01OWNER", "everything");
    let posted = hub
        .post(
            &owner,
            &start("not-yet", "For a note still on its way"),
            now(),
        )
        .unwrap();
    let task = posted.thread.task.unwrap();
    assert_eq!(task.state, TaskRefState::Unsynced);
    assert_eq!(task.label(), "not-yet (task note not yet synced)");
    let later = hub
        .thread(&owner, &posted.thread.id, None, 50, days(8))
        .unwrap()
        .thread
        .task
        .unwrap();
    assert_eq!(later.state, TaskRefState::Missing);
    // A restricted reader learns nothing, not even that no note has it.
    for name in ["pathdeny", "tagdeny"] {
        let reader = agent(&paths, "01R", name);
        let seen = hub
            .thread(&reader, &posted.thread.id, None, 50, days(8))
            .unwrap()
            .thread
            .task
            .unwrap();
        assert_eq!(seen, TaskRefView::hidden(), "{name}");
    }
}

#[test]
fn ambiguous_slugs_are_refused_to_those_who_see_the_ambiguity() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let owner = agent(&paths, "01OWNER", "everything");
    let error = hub
        .post(&owner, &start("twin", "Which twin?"), now())
        .unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("ambiguous"), "{error}");
    // A reader who sees one of them is not told the other exists.
    let reader = agent(&paths, "01TAG", "tagdeny");
    let posted = hub
        .post(&reader, &start("twin", "The twin"), now())
        .unwrap();
    let shown = posted.thread.task.unwrap();
    assert_ne!(shown.title.as_deref(), Some("Twin two"));
    assert!(!serde_json::to_string(&shown).unwrap().contains("Twin two"));
    // Malformed slugs are refused outright.
    for bad in ["", "a/b", "..", "line\nbreak"] {
        assert_eq!(
            hub.post(&owner, &start(bad, "x"), now())
                .unwrap_err()
                .code(),
            "invalid_argument",
            "{bad:?}"
        );
    }
}

#[test]
fn starters_participants_and_operators_set_a_thread_s_task_and_it_survives_a_rebuild() {
    let (_temporary, paths) = vault();
    let mut config = vulcan_core::load_vault_config(&paths).config.hub;
    config.roles.insert(
        "operator".to_string(),
        vec!["human:eric".to_string()].into(),
    );
    let hub = Hub::open(&paths, &config).unwrap();
    let starter = agent(&paths, "01START", "everything");
    let outsider = agent(&paths, "01OUT", "everything");
    let thread = hub
        .post(
            &starter,
            &PostRequest {
                to: Some("topic:coordination".parse().unwrap()),
                body: "Untasked".to_string(),
                ..PostRequest::default()
            },
            now(),
        )
        .unwrap()
        .thread;
    assert!(thread.task.is_none());
    let error = hub
        .set_thread_task(&outsider, &thread.id, Some("open-task"), now())
        .unwrap_err();
    assert_eq!(error.code(), "permission_denied");
    let set = hub
        .set_thread_task(&starter, &thread.id, Some("open-task"), now())
        .unwrap();
    assert_eq!(set.task.unwrap().title.as_deref(), Some("Open task"));
    // A reply naming another task moves the reference.
    let replied = hub
        .post(
            &starter,
            &PostRequest {
                thread: Some(thread.id.clone()),
                body: "Actually the secret one".to_string(),
                task: Some("secret-plan".to_string()),
                ..PostRequest::default()
            },
            now(),
        )
        .unwrap();
    assert_eq!(
        replied.thread.task.unwrap().title.as_deref(),
        Some("Secret plan")
    );
    let eric = HubCaller::human("eric");
    let cleared = hub.set_thread_task(&eric, &thread.id, None, now()).unwrap();
    assert!(cleared.task.is_none());
    hub.set_thread_task(&eric, &thread.id, Some("open-task"), now())
        .unwrap();
    hub.rebuild(now()).unwrap();
    let rebuilt = hub
        .thread(&starter, &thread.id, None, 50, now())
        .unwrap()
        .thread;
    assert_eq!(rebuilt.task.unwrap().slug.as_deref(), Some("open-task"));

    // A forged record from someone outside the thread is not applied.
    let forged = HubRecord::new(
        TYPE_THREAD_TASK_SET,
        Some(thread.id.clone()),
        &ThreadTaskSetData {
            thread: thread.id.clone(),
            task: Some("secret-plan".to_string()),
            by: "grant:01OUT".to_string(),
        },
        now(),
    )
    .unwrap();
    hub.append(&[forged], now()).unwrap();
    let after = hub
        .thread(&starter, &thread.id, None, 50, now())
        .unwrap()
        .thread;
    assert_eq!(after.task.unwrap().slug.as_deref(), Some("open-task"));
}

#[test]
fn threads_titled_after_a_task_get_its_reference() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let owner = agent(&paths, "01OWNER", "everything");
    let titled = |title: &str| PostRequest {
        to: Some("topic:coordination".parse().unwrap()),
        body: "Old style".to_string(),
        title: Some(title.to_string()),
        ..PostRequest::default()
    };
    let matched = hub.post(&owner, &titled("Task open-task"), now()).unwrap();
    let twin = hub.post(&owner, &titled("Task twin"), now()).unwrap();
    let prose = hub
        .post(&owner, &titled("Task list for the week"), now())
        .unwrap();
    let read = |id: &str| {
        hub.thread(&owner, id, None, 50, now())
            .unwrap()
            .thread
            .task
            .map(|task| task.slug.unwrap_or_default())
    };
    assert_eq!(read(&matched.thread.id).as_deref(), Some("open-task"));
    assert_eq!(read(&twin.thread.id), None);
    assert_eq!(read(&prose.thread.id), None);
    hub.rebuild(now()).unwrap();
    assert_eq!(read(&matched.thread.id).as_deref(), Some("open-task"));
}

#[test]
fn task_log_writes_for_people_whose_profiles_allow_it_and_posts_to_the_thread() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let owner = agent(&paths, "01OWNER", "everything");
    let thread = hub
        .post(&owner, &start("open-task", "Working on it"), now())
        .unwrap()
        .thread;
    let request = |text: &str| crate::tasks::TaskLogRequest {
        task: "open-task".to_string(),
        text: text.to_string(),
        dry_run: false,
    };
    let anna_profile = profile(&paths, "pathdeny");
    let anna = HubCaller::for_person(&config, "anna", "web", &[&anna_profile]).unwrap();
    let outcome = hub
        .task_log(&anna, &request("Decided: ship Friday"), true, now())
        .unwrap();
    assert_eq!(outcome.log.path, "Public/Open task.md");
    let note = fs::read_to_string(paths.vault_root().join("Public/Open task.md")).unwrap();
    let log = note.split("## Notes").next().unwrap();
    assert!(log.contains("- 2026-12-01: started"), "{note}");
    assert!(log.contains(": Decided: ship Friday"), "{note}");
    let posted = outcome.post.unwrap();
    assert_eq!(posted.thread.id, thread.id);
    assert_eq!(posted.post.body, "Log: Decided: ship Friday");

    // Nobody learns of, or writes, a note their profiles keep from them.
    let tagged = profile(&paths, "tagdeny");
    let tag_reader = HubCaller::for_person(&config, "anna", "web", &[&tagged]).unwrap();
    let error = hub
        .task_log(
            &tag_reader,
            &crate::tasks::TaskLogRequest {
                task: "secret-plan".to_string(),
                text: "peek".to_string(),
                dry_run: false,
            },
            false,
            now(),
        )
        .unwrap_err();
    assert_eq!(error.code(), "not_found");
    let readonly = profile(&paths, "readonly");
    let reader = HubCaller::for_person(&config, "anna", "web", &[&readonly]).unwrap();
    let error = hub
        .task_log(&reader, &request("no"), false, now())
        .unwrap_err();
    assert_eq!(error.code(), "permission_denied");
    // Agents log through their own task tools, not the people's route.
    assert_eq!(
        hub.task_log(&owner, &request("no"), false, now())
            .unwrap_err()
            .code(),
        "permission_denied"
    );
}

#[test]
fn a_policy_hook_hides_task_references_too() {
    const CHILD: &str = "VULCAN_HUB_TASK_HOOK_TEST_ROOT";
    let Some(home) = std::env::var_os(CHILD) else {
        // Trust lives in the user's configuration: run in a child process
        // with its own, so this process's environment stays untouched.
        let temporary = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "hub::tasks::vault_tests::a_policy_hook_hides_task_references_too",
                "--nocapture",
            ])
            .env(CHILD, temporary.path())
            .env("XDG_CONFIG_HOME", temporary.path().join("xdg"))
            .env("XDG_STATE_HOME", temporary.path().join("state"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "the child ran no test"
        );
        return;
    };
    assert!(std::path::Path::new(&home).exists());
    let (_temporary, paths) = vault();
    let trust = vulcan_core::paths::trusted_vaults_file().unwrap();
    fs::create_dir_all(trust.parent().unwrap()).unwrap();
    fs::write(
        &trust,
        serde_json::json!({ "vaults": [paths.vault_root().canonicalize().unwrap()] }).to_string(),
    )
    .unwrap();
    let hub = hub(&paths);
    let owner = agent(&paths, "01OWNER", "everything");
    let posted = hub
        .post(&owner, &start("secret-plan", "Plan"), now())
        .unwrap();
    let hooked = agent(&paths, "01HOOK", "hooked");
    let seen = everything(&hub, &hooked, &posted.thread.id, "secret-plan");
    assert!(!seen.contains("Secret plan"), "{seen}");
    assert!(seen.contains(r#""task":{"state":"hidden"}"#), "{seen}");
    // The hook admits the other note.
    let open = hub
        .post(&owner, &start("open-task", "Open"), now())
        .unwrap();
    let shown = hub
        .thread(&hooked, &open.thread.id, None, 50, now())
        .unwrap()
        .thread
        .task
        .unwrap();
    assert_eq!(shown.state, TaskRefState::Linked);
}
