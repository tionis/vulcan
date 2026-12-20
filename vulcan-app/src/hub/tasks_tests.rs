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
hub = { access = "post", topics = "all", address = "all" }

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
        "function policy_hook(input) { return input.profile === 'hooked' && input.resource === 'TaskNotes/Tasks/Secret plan.md' ? 'deny' : 'pass'; }",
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
        read_profiles: vec![(name.to_string(), profile)],
        read_hooked: false,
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
    // A restricted caller may not name a slug no note has, and is refused
    // in the same words as for a note it may not read.
    let restricted = agent(&paths, "01R", "pathdeny");
    let missing = hub
        .post(&restricted, &start("no-such-plan", "x"), now())
        .unwrap_err();
    let hidden = hub
        .post(&restricted, &start("secret-plan", "x"), now())
        .unwrap_err();
    assert_eq!(missing.code(), "invalid_argument");
    assert_eq!(
        missing.to_string().replace("no-such-plan", "SLUG"),
        hidden.to_string().replace("secret-plan", "SLUG")
    );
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
    // A reader who sees one of them is not told the other exists: the
    // slug is refused as any slug of a note it may not read is.
    let reader = agent(&paths, "01TAG", "tagdeny");
    let refused = hub
        .post(&reader, &start("twin", "The twin"), now())
        .unwrap_err()
        .to_string();
    assert!(refused.contains("no task note you may read"), "{refused}");
    assert!(!refused.contains("Twin two"), "{refused}");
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
            note: Some(note_fingerprint("TaskNotes/Tasks/Secret plan.md")),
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

/// A hub over the same stream as `hub` but without the vault, as a hub
/// before task references wrote: it never migrates.
fn old_hub(paths: &VaultPaths, hub: &Hub, index: &std::path::Path) -> Hub {
    Hub::with_store(
        vulcan_core::load_vault_config(paths).config.hub,
        hub.store_arc(),
        super::super::HubIndex::at(index.to_path_buf()),
    )
}

#[test]
fn threads_titled_after_a_task_get_its_reference_once() {
    let (temporary, paths) = vault();
    let hub = hub(&paths);
    let old = old_hub(&paths, &hub, &temporary.path().join("old.sqlite"));
    let owner = agent(&paths, "01OWNER", "everything");
    let titled = |title: &str| PostRequest {
        to: Some("topic:coordination".parse().unwrap()),
        body: "Old style".to_string(),
        title: Some(title.to_string()),
        ..PostRequest::default()
    };
    // Threads from before task references.
    let matched = old.post(&owner, &titled("Task open-task"), now()).unwrap();
    let twin = old.post(&owner, &titled("Task twin"), now()).unwrap();
    let prose = old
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
    // The migration's reference is not a reader's: no log posts go there.
    let listed = hub.task_threads(&owner, "open-task", now()).unwrap();
    assert_eq!(listed.threads.len(), 1);
    assert!(!listed.threads[0].loggable);
    // A reader of the note who may set the reference vets it in place by
    // naming the slug it already has.
    hub.set_thread_task(&owner, &matched.thread.id, Some("open-task"), now())
        .unwrap();
    let listed = hub.task_threads(&owner, "open-task", now()).unwrap();
    assert!(listed.threads[0].loggable && listed.threads[0].mine);
    hub.rebuild(now()).unwrap();
    let listed = hub.task_threads(&owner, "open-task", now()).unwrap();
    assert!(listed.threads[0].loggable, "the fold keeps it vetted");

    // Threads titled so after the migration ran get no reference, from
    // this hub or an old one, whether a note has the slug or not: the
    // title is no way to point a thread at a note.
    let restricted = agent(&paths, "01R", "pathdeny");
    let later = hub
        .post(&restricted, &titled("Task secret-plan"), now())
        .unwrap();
    let missing = hub
        .post(&restricted, &titled("Task no-such-plan"), now())
        .unwrap();
    let from_old = old.post(&owner, &titled("Task open-task"), now()).unwrap();
    for id in [&later.thread.id, &missing.thread.id, &from_old.thread.id] {
        assert_eq!(read(id), None);
        let seen = hub.thread(&restricted, id, None, 50, now()).unwrap().thread;
        assert!(seen.task.is_none(), "{seen:?}");
    }
    // A record forged as the migration does not apply either: not its id,
    // or a thread after the marker.
    for (id, thread) in [
        ("forged".to_string(), &prose.thread.id),
        (format!("{}.task", later.thread.id), &later.thread.id),
    ] {
        let mut forged = HubRecord::new(
            TYPE_THREAD_TASK_SET,
            Some(thread.clone()),
            &ThreadTaskSetData {
                thread: thread.clone(),
                task: Some("open-task".to_string()),
                by: "hub".to_string(),
                note: Some(note_fingerprint("Public/Open task.md")),
            },
            now(),
        )
        .unwrap();
        forged.id = id;
        hub.append(&[forged], now()).unwrap();
        assert_eq!(read(thread), None);
    }

    // A rebuild folds the same: the marker is in the stream.
    hub.rebuild(now()).unwrap();
    assert_eq!(read(&matched.thread.id).as_deref(), Some("open-task"));
    assert_eq!(read(&later.thread.id), None);
    assert_eq!(read(&from_old.thread.id), None);
    let markers = hub
        .store()
        .read(0, 1000)
        .unwrap()
        .records
        .into_iter()
        .filter(|(_, record)| record.kind == super::super::record::TYPE_HUB_MIGRATION)
        .count();
    assert_eq!(markers, 1);
}

#[test]
fn a_log_post_goes_only_where_a_reader_of_the_note_pointed() {
    let (temporary, paths) = vault();
    let hub = hub(&paths);
    let old = old_hub(&paths, &hub, &temporary.path().join("old.sqlite"));
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let everything_profile = profile(&paths, "everything");
    let eric = HubCaller::for_person(
        &config,
        "eric",
        "web",
        &[("everything", &everything_profile)],
    )
    .unwrap();
    let outsider = agent(&paths, "01OUT", "pathdeny");
    // A migrated thread on the secret note, which an outsider could have
    // titled before task references.
    let migrated = old
        .post(
            &outsider,
            &PostRequest {
                to: Some("topic:coordination".parse().unwrap()),
                body: "Old".to_string(),
                title: Some("Task secret-plan".to_string()),
                ..PostRequest::default()
            },
            now(),
        )
        .unwrap()
        .thread;
    // The outsider cannot point a thread at the note it may not read.
    let refused = hub
        .post(&outsider, &start("secret-plan", "Plan the launch"), now())
        .unwrap_err();
    assert_eq!(refused.code(), "invalid_argument");
    let private = hub
        .post(
            &eric,
            &PostRequest {
                to: Some("human:eric".parse().unwrap()),
                body: "My notes".to_string(),
                task: Some("secret-plan".to_string()),
                ..PostRequest::default()
            },
            now(),
        )
        .unwrap()
        .thread;
    let request = |text: &str| crate::tasks::TaskLogRequest {
        task: "secret-plan".to_string(),
        text: text.to_string(),
        dry_run: false,
    };
    let outcome = hub
        .task_log(
            &eric,
            &request("Budget approved: 40k"),
            TaskLogPost::To(None),
            now(),
        )
        .unwrap();
    let posted = outcome.post.unwrap();
    assert_eq!(posted.thread.id, private.id, "never the migrated thread");
    assert_eq!(outcome.audience, Some(vec!["human:eric".to_string()]));
    let migrated_posts = hub.thread(&eric, &migrated.id, None, 50, now()).unwrap();
    assert!(migrated_posts
        .posts
        .iter()
        .all(|post| !post.body.contains("Budget")));
    // Naming the migrated thread is refused.
    let error = hub
        .task_log(
            &eric,
            &request("x"),
            TaskLogPost::To(Some(&migrated.id)),
            now(),
        )
        .unwrap_err();
    assert_eq!(error.code(), "invalid_argument");

    // The API log write is in the index at once.
    let size = vulcan_core::open_cache_connection(&paths)
        .unwrap()
        .query_row(
            "SELECT file_size FROM documents WHERE path = ?1",
            ["TaskNotes/Tasks/Secret plan.md"],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    let on_disk = fs::metadata(paths.vault_root().join("TaskNotes/Tasks/Secret plan.md"))
        .unwrap()
        .len();
    assert_eq!(u64::try_from(size).unwrap(), on_disk);
}

#[test]
fn a_log_post_with_several_threads_names_one_or_writes_nothing() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let everything_profile = profile(&paths, "everything");
    let eric = HubCaller::for_person(
        &config,
        "eric",
        "web",
        &[("everything", &everything_profile)],
    )
    .unwrap();
    let request = |text: &str| crate::tasks::TaskLogRequest {
        task: "secret-plan".to_string(),
        text: text.to_string(),
        dry_run: false,
    };
    hub.post(&eric, &start("secret-plan", "First thread"), now())
        .unwrap();
    let second = hub
        .post(&eric, &start("secret-plan", "Second thread"), now())
        .unwrap()
        .thread;
    let before =
        fs::read_to_string(paths.vault_root().join("TaskNotes/Tasks/Secret plan.md")).unwrap();
    let error = hub
        .task_log(&eric, &request("Which?"), TaskLogPost::To(None), now())
        .unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains(&second.id), "{error}");
    assert!(
        error
            .to_string()
            .contains("reaches topic:coordination, human:eric"),
        "{error}"
    );
    let after =
        fs::read_to_string(paths.vault_root().join("TaskNotes/Tasks/Secret plan.md")).unwrap();
    assert_eq!(before, after, "nothing written");
    let outcome = hub
        .task_log(
            &eric,
            &request("To the second"),
            TaskLogPost::To(Some(&second.id)),
            now(),
        )
        .unwrap();
    assert_eq!(outcome.post.unwrap().thread.id, second.id);
    assert_eq!(
        outcome.audience,
        Some(vec![
            "topic:coordination".to_string(),
            "human:eric".to_string()
        ])
    );
    // The CLI and MCP route picks the same way.
    assert_eq!(
        hub.task_post_target(&eric, "secret-plan", None, now())
            .unwrap_err()
            .code(),
        "invalid_argument"
    );
}

#[test]
fn a_reply_moves_a_reference_only_for_those_who_were_in_the_thread() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let everything_profile = profile(&paths, "everything");
    let eric = HubCaller::for_person(
        &config,
        "eric",
        "web",
        &[("everything", &everything_profile)],
    )
    .unwrap();
    let thread = hub
        .post(&eric, &start("secret-plan", "Plan"), now())
        .unwrap()
        .thread;
    let stranger = agent(&paths, "01STRANGER", "pathdeny");
    let reply = |task: Option<&str>| PostRequest {
        thread: Some(thread.id.clone()),
        body: "About this".to_string(),
        task: task.map(ToOwned::to_owned),
        ..PostRequest::default()
    };
    let error = hub
        .post(&stranger, &reply(Some("open-task")), now())
        .unwrap_err();
    assert_eq!(error.code(), "permission_denied");
    let read = || {
        hub.thread(&eric, &thread.id, None, 50, now())
            .unwrap()
            .thread
            .task
            .and_then(|task| task.slug)
    };
    assert_eq!(read().as_deref(), Some("secret-plan"));
    // Having posted before, it may.
    hub.post(&stranger, &reply(None), now()).unwrap();
    hub.post(&stranger, &reply(Some("open-task")), now())
        .unwrap();
    assert_eq!(read().as_deref(), Some("open-task"));
    hub.rebuild(now()).unwrap();
    assert_eq!(read().as_deref(), Some("open-task"));

    // A second session of the grant that started a thread sets its task,
    // and the fold agrees.
    let mut alpha = agent(&paths, "01GRANT", "everything");
    alpha.session = Some("alpha".to_string());
    let started = hub
        .post(
            &alpha,
            &PostRequest {
                to: Some("topic:coordination".parse().unwrap()),
                body: "Untasked".to_string(),
                ..PostRequest::default()
            },
            now(),
        )
        .unwrap()
        .thread;
    let mut beta = alpha.clone();
    beta.session = Some("beta".to_string());
    let set = hub
        .set_thread_task(&beta, &started.id, Some("open-task"), now())
        .unwrap();
    assert_eq!(
        set.task.and_then(|task| task.slug).as_deref(),
        Some("open-task")
    );
}

#[test]
fn an_escaped_log_line_adds_no_tag_link_or_field() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let everything_profile = profile(&paths, "everything");
    let eric = HubCaller::for_person(
        &config,
        "eric",
        "web",
        &[("everything", &everything_profile)],
    )
    .unwrap();
    // What the web app writes for an agent's ask titled
    // "Ship #public [[Open task]] [budget:: 40k] <b>x</b> `y` %%z%%".
    let text = r"Decision: Ship \#public \[\[Open task\]\] \[budget\:\: 40k\] \<b\>x\</b\> \`y\` \%\%z\%\%: yes";
    hub.task_log(
        &eric,
        &crate::tasks::TaskLogRequest {
            task: "secret-plan".to_string(),
            text: text.to_string(),
            dry_run: false,
        },
        TaskLogPost::No,
        now(),
    )
    .unwrap();
    let connection = vulcan_core::open_cache_connection(&paths).unwrap();
    let count = |sql: &str| {
        connection
            .query_row(sql, ["TaskNotes/Tasks/Secret plan.md"], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM tags t JOIN documents d ON d.id = t.document_id WHERE d.path = ?1 AND t.tag_text = 'public'"),
        0
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM links l JOIN documents d ON d.id = l.source_document_id WHERE d.path = ?1"),
        2,
        "only the frontmatter's project and owner links"
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM property_values pv JOIN documents d ON d.id = pv.document_id WHERE d.path = ?1 AND pv.key = 'budget'"),
        0,
        "no inline field"
    );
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
    let anna =
        HubCaller::for_person(&config, "anna", "web", &[("pathdeny", &anna_profile)]).unwrap();
    // Anna took no part in the owner's thread: it is posted to only when
    // she names it, and refused before anything is written otherwise.
    let error = hub
        .task_log(&anna, &request("Unnamed"), TaskLogPost::To(None), now())
        .unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains(&thread.id), "{error}");
    let note = fs::read_to_string(paths.vault_root().join("Public/Open task.md")).unwrap();
    assert!(!note.contains("Unnamed"), "{note}");
    let outcome = hub
        .task_log(
            &anna,
            &request("Decided: ship Friday"),
            TaskLogPost::To(Some(&thread.id)),
            now(),
        )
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
    let tag_reader =
        HubCaller::for_person(&config, "anna", "web", &[("tagdeny", &tagged)]).unwrap();
    let error = hub
        .task_log(
            &tag_reader,
            &crate::tasks::TaskLogRequest {
                task: "secret-plan".to_string(),
                text: "peek".to_string(),
                dry_run: false,
            },
            TaskLogPost::No,
            now(),
        )
        .unwrap_err();
    assert_eq!(error.code(), "not_found");
    let readonly = profile(&paths, "readonly");
    let reader = HubCaller::for_person(&config, "anna", "web", &[("readonly", &readonly)]).unwrap();
    let error = hub
        .task_log(&reader, &request("no"), TaskLogPost::No, now())
        .unwrap_err();
    assert_eq!(error.code(), "permission_denied");
    // Agents log through their own task tools, not the people's route.
    assert_eq!(
        hub.task_log(&owner, &request("no"), TaskLogPost::No, now())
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

/// Writes a note and brings it into the index.
fn write_note(paths: &VaultPaths, path: &str, content: &str) {
    let file = paths.vault_root().join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, content).unwrap();
    scan_vault(paths, ScanMode::Incremental).unwrap();
}

#[test]
fn a_reference_vetted_for_a_decoy_never_carries_a_later_note() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let everything_profile = profile(&paths, "everything");
    let eric = HubCaller::for_person(
        &config,
        "eric",
        "web",
        &[("everything", &everything_profile)],
    )
    .unwrap();
    // An outsider plants a note it may read under a slug, and points a
    // thread at it.
    let outsider = agent(&paths, "01OUT", "pathdeny");
    write_note(
        &paths,
        "Public/Decoy.md",
        "---\ntitle: Decoy\nstatus: open\ntags: [task]\nid: launch-codes\n---\n",
    );
    let planted = hub
        .post(&outsider, &start("launch-codes", "Watching"), now())
        .unwrap()
        .thread;
    let listed = hub.task_threads(&outsider, "launch-codes", now()).unwrap();
    assert!(listed.threads[0].loggable && listed.threads[0].mine);
    // The decoy goes, and a private note takes the slug.
    fs::remove_file(paths.vault_root().join("Public/Decoy.md")).unwrap();
    write_note(
        &paths,
        "TaskNotes/Tasks/Launch codes.md",
        "---\ntitle: Launch codes\nstatus: open\ntags: [task]\nid: launch-codes\n---\n\n## Log\n",
    );
    let listed = hub.task_threads(&eric, "launch-codes", now()).unwrap();
    assert_eq!(listed.threads.len(), 1);
    assert!(!listed.threads[0].loggable, "vetted for the decoy only");
    let request = crate::tasks::TaskLogRequest {
        task: "launch-codes".to_string(),
        text: "Code is 0000".to_string(),
        dry_run: false,
    };
    let named = hub
        .task_log(&eric, &request, TaskLogPost::To(Some(&planted.id)), now())
        .unwrap_err();
    assert_eq!(named.code(), "invalid_argument");
    let outcome = hub
        .task_log(&eric, &request, TaskLogPost::To(None), now())
        .unwrap();
    assert!(outcome.post.is_none());
    assert_eq!(outcome.post_skipped.as_deref(), Some(NO_LOG_THREAD));
    assert!(hub
        .task_log_post(&eric, "launch-codes", "Code is 0000", None, now())
        .unwrap()
        .is_none());
    let posts = hub.thread(&outsider, &planted.id, None, 50, now()).unwrap();
    assert!(posts.posts.iter().all(|post| !post.body.contains("0000")));
}

#[test]
fn a_moved_note_needs_its_reference_set_again() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let everything_profile = profile(&paths, "everything");
    let eric = HubCaller::for_person(
        &config,
        "eric",
        "web",
        &[("everything", &everything_profile)],
    )
    .unwrap();
    let reader = agent(&paths, "01READER", "pathdeny");
    let thread = hub
        .post(&reader, &start("open-task", "Public work"), now())
        .unwrap()
        .thread;
    // The note moves somewhere the thread's starter may not read.
    fs::create_dir_all(paths.vault_root().join("TaskNotes/Tasks")).unwrap();
    fs::rename(
        paths.vault_root().join("Public/Open task.md"),
        paths.vault_root().join("TaskNotes/Tasks/Open task.md"),
    )
    .unwrap();
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    let listed = hub.task_threads(&eric, "open-task", now()).unwrap();
    assert!(!listed.threads[0].loggable && !listed.threads[0].mine);
    assert!(hub
        .task_post_target(&eric, "open-task", Some(&thread.id), now())
        .is_err());
    // A reply naming the slug moves nothing for one who was not in the
    // thread, and goes through.
    let reply = PostRequest {
        thread: Some(thread.id.clone()),
        body: "Moved it".to_string(),
        task: Some("open-task".to_string()),
        ..PostRequest::default()
    };
    hub.post(&eric, &reply, now()).unwrap();
    let listed = hub.task_threads(&eric, "open-task", now()).unwrap();
    assert!(!listed.threads[0].loggable && listed.threads[0].mine);
    // Having posted, a reader of the note at its new place vets it again.
    hub.post(&eric, &reply, now()).unwrap();
    let listed = hub.task_threads(&eric, "open-task", now()).unwrap();
    assert!(listed.threads[0].loggable);
    assert_eq!(
        hub.task_post_target(&eric, "open-task", None, now())
            .unwrap()
            .map(|thread| thread.id),
        Some(thread.id.clone())
    );
    // The starter no longer sees the note, nor that the thread is loggable.
    let seen = hub.task_threads(&reader, "open-task", now()).unwrap();
    assert!(seen.threads.is_empty());
}

#[test]
fn the_thread_migration_never_runs_again_on_a_trimmed_stream() {
    use super::super::store::HubStreamStore;
    use super::super::tests::TrimmingStore;
    let (temporary, paths) = vault();
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let directory = temporary.path().join("trimmed");
    let store = std::sync::Arc::new(TrimmingStore {
        inner: super::super::store::LocalLogStore::open(directory.join("local")).unwrap(),
        start: std::sync::atomic::AtomicU64::new(0),
    });
    let hub = Hub::with_store(
        config.clone(),
        store.clone(),
        super::super::HubIndex::at(directory.join("index.sqlite")),
    )
    .with_vault(&paths);
    let old = Hub::with_store(
        config,
        store.clone(),
        super::super::HubIndex::at(directory.join("old.sqlite")),
    );
    let owner = agent(&paths, "01OWNER", "everything");
    let titled = PostRequest {
        to: Some("topic:coordination".parse().unwrap()),
        body: "Old style".to_string(),
        title: Some("Task open-task".to_string()),
        ..PostRequest::default()
    };
    let read = |id: &str| {
        hub.thread(&owner, id, None, 50, now())
            .unwrap()
            .thread
            .task
            .and_then(|task| task.slug)
    };
    let legacy = old.post(&owner, &titled, now()).unwrap().thread;
    assert_eq!(read(&legacy.id).as_deref(), Some("open-task"));
    // Trimming takes the marker; a thread titled so comes after.
    store.trim_to(store.bounds().unwrap().next);
    let later = old.post(&owner, &titled, now()).unwrap().thread;
    hub.rebuild(now()).unwrap();
    assert_eq!(read(&later.id), None, "the migration did not run again");
    let index = super::super::HubIndex::at(directory.join("index.sqlite"))
        .connect()
        .unwrap();
    assert_eq!(
        super::super::index::meta(&index, "thread_tasks_migration_skipped")
            .unwrap()
            .as_deref(),
        Some("trimmed"),
        "the skip is remembered, not asked of the store each time"
    );
    let markers = store
        .inner
        .read(0, 1000)
        .unwrap()
        .records
        .into_iter()
        .filter(|(_, record)| record.kind == super::super::record::TYPE_HUB_MIGRATION)
        .count();
    assert_eq!(markers, 1);
}

#[test]
fn a_webhook_registered_under_a_policy_hook_reads_no_task_note() {
    let (_temporary, paths) = vault();
    let mut config = vulcan_core::load_vault_config(&paths).config.hub;
    config.webhooks.allowed_hosts = vec!["*.sprites.app".to_string()];
    let hub = Hub::open(&paths, &config).unwrap();
    let owner = agent(&paths, "01OWNER", "everything");
    let open = hub
        .post(&owner, &start("open-task", "Open"), now())
        .unwrap()
        .thread;
    let hooked = agent(&paths, "01HOOK", "hooked");
    hub.register_webhook(
        &hooked,
        &super::super::webhooks::WebhookRequest {
            url: "https://hub.sprites.app/bell".to_string(),
            secret: "0123456789abcdef0123".to_string(),
            ttl: None,
        },
        now(),
    )
    .unwrap();
    let doorbell = hub
        .active_webhooks(now())
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        .caller;
    assert!(doorbell.read_hooked);
    let seen = everything(&hub, &doorbell, &open.id, "open-task");
    assert!(!seen.contains("Open task"), "{seen}");
}

#[test]
fn a_thread_addressed_to_someone_is_theirs_only_once_they_post() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let everything_profile = profile(&paths, "everything");
    let eric = HubCaller::for_person(
        &config,
        "eric",
        "web",
        &[("everything", &everything_profile)],
    )
    .unwrap();
    let shared = |tags: &str| {
        format!("---\ntitle: Shared\nstatus: open\ntags: [{tags}]\nid: shared\n---\n\n## Log\n")
    };
    write_note(&paths, "TaskNotes/Tasks/Shared.md", &shared("task"));
    // An agent that may read the note now addresses a thread to Eric.
    let agent = agent(&paths, "01TAG", "tagdeny");
    let thread = hub
        .post(
            &agent,
            &PostRequest {
                to: Some("human:eric".parse().unwrap()),
                body: "About the shared task".to_string(),
                task: Some("shared".to_string()),
                ..PostRequest::default()
            },
            now(),
        )
        .unwrap()
        .thread;
    // The note becomes private by a tag, at the same path.
    write_note(&paths, "TaskNotes/Tasks/Shared.md", &shared("task, secret"));
    let listed = hub.task_threads(&eric, "shared", now()).unwrap();
    assert!(listed.threads[0].loggable && !listed.threads[0].mine);
    let request = crate::tasks::TaskLogRequest {
        task: "shared".to_string(),
        text: "Private figures".to_string(),
        dry_run: false,
    };
    let error = hub
        .task_log(&eric, &request, TaskLogPost::To(None), now())
        .unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    let message = error.to_string();
    assert!(message.contains(&thread.id), "{message}");
    assert!(
        message.contains("reaches grant:01TAG@host, human:eric"),
        "{message}"
    );
    let note = fs::read_to_string(paths.vault_root().join("TaskNotes/Tasks/Shared.md")).unwrap();
    assert!(!note.contains("Private figures"), "{note}");
    // Being addressed does not let Eric move the reference either.
    assert_eq!(
        hub.set_thread_task(&eric, &thread.id, None, now())
            .unwrap_err()
            .code(),
        "permission_denied"
    );
    // Once he has posted there, it is his.
    hub.post(
        &eric,
        &PostRequest {
            thread: Some(thread.id.clone()),
            body: "Looking".to_string(),
            ..PostRequest::default()
        },
        now(),
    )
    .unwrap();
    assert_eq!(
        hub.task_post_target(&eric, "shared", None, now())
            .unwrap()
            .map(|thread| thread.id),
        Some(thread.id.clone())
    );
}

#[test]
fn a_readable_task_shows_its_project_and_claimant_on_the_thread() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let owner = agent(&paths, "01OWNER", "everything");
    let posted = hub
        .post(
            &owner,
            &PostRequest {
                project: Some("Gemini".to_string()),
                ..start("secret-plan", "Plan the launch")
            },
            now(),
        )
        .unwrap();
    let id = posted.thread.id;
    // With no project list configured, a readable task's project wins
    // (decision Q7), and the thread waits on its owner.
    let thread = hub.thread(&owner, &id, None, 50, now()).unwrap().thread;
    assert_eq!(thread.project.as_deref(), Some("Apollo"));
    assert_eq!(thread.project_own.as_deref(), Some("Gemini"));
    assert_eq!(thread.shown_type, "task");
    assert_eq!(thread.waiting_on.as_deref(), Some("Eric"));
    assert_eq!(
        thread.task.as_ref().unwrap().claimant.as_deref(),
        Some("Eric")
    );

    // A reader who may not read the note sees the thread's own project
    // and no claimant.
    let reader = agent(&paths, "01PATHDENY", "pathdeny");
    let thread = hub.thread(&reader, &id, None, 50, now()).unwrap().thread;
    assert_eq!(thread.project.as_deref(), Some("Gemini"));
    assert_eq!(thread.waiting_on, None);
    let seen = everything(&hub, &reader, &id, "secret-plan");
    for secret in ["Apollo", "\"claimant\"", "\"waiting_on\""] {
        assert!(!seen.contains(secret), "saw {secret}: {seen}");
    }
}

#[test]
fn make_task_writes_a_task_note_from_the_thread_and_links_it() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let owner = agent(&paths, "01OWNER", "everything");
    let posted = hub
        .post(
            &owner,
            &PostRequest {
                to: Some("topic:coordination".parse().unwrap()),
                body: "# Disk full on the build host\nAgain.".to_string(),
                project: Some("Infra".to_string()),
                thread_type: Some("report".to_string()),
                ..PostRequest::default()
            },
            now(),
        )
        .unwrap();
    let id = posted.thread.id;
    let selection = vulcan_core::resolve_permission_profile(&paths, Some("everything")).unwrap();
    let guard = vulcan_core::ProfilePermissionGuard::new(&paths, selection);
    let made = hub
        .make_thread_task(&owner, &guard, "everything", &id, None, now())
        .unwrap();
    assert_eq!(made.task.title, "Disk full on the build host");
    let note = fs::read_to_string(paths.vault_root().join(&made.task.path)).unwrap();
    assert!(note.contains("project: Infra"), "{note}");
    // The thread points at it, though the index has not seen the note yet.
    assert_eq!(made.thread.task_slug.as_ref().unwrap().0, made.task.slug);
    assert!(made.thread.task.is_some());
    // A thread has one task.
    assert!(matches!(
        hub.make_thread_task(&owner, &guard, "everything", &id, None, now()),
        Err(HubError::Conflict(_))
    ));
    // A reader who may not write there makes none.
    let restricted = vulcan_core::resolve_permission_profile(&paths, Some("readonly")).unwrap();
    let readonly = vulcan_core::ProfilePermissionGuard::new(&paths, restricted);
    let other = hub
        .post(
            &owner,
            &PostRequest {
                to: Some("topic:coordination".parse().unwrap()),
                body: "Another".to_string(),
                ..PostRequest::default()
            },
            now(),
        )
        .unwrap();
    assert!(hub
        .make_thread_task(
            &owner,
            &readonly,
            "readonly",
            &other.thread.id,
            Some("Mine"),
            now()
        )
        .is_err());
}

/// Every Markdown file under the vault, for "nothing was written".
fn markdown_files(paths: &VaultPaths) -> Vec<std::path::PathBuf> {
    fn walk(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if !path.ends_with(".vulcan") {
                    walk(&path, found);
                }
            } else if path.extension().is_some_and(|ext| ext == "md") {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(paths.vault_root(), &mut found);
    found.sort();
    found
}

#[test]
fn make_task_is_refused_before_writing_to_those_who_may_not_set_the_task() {
    let (_temporary, paths) = vault();
    let hub = hub(&paths);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let owner = agent(&paths, "01OWNER", "everything");
    let thread = hub
        .post(
            &owner,
            &PostRequest {
                to: Some("topic:coordination".parse().unwrap()),
                body: "Cart total ignores the tax table".to_string(),
                thread_type: Some("report".to_string()),
                ..PostRequest::default()
            },
            now(),
        )
        .unwrap()
        .thread;
    let selection = vulcan_core::resolve_permission_profile(&paths, Some("everything")).unwrap();
    let guard = vulcan_core::ProfilePermissionGuard::new(&paths, selection);
    let before = markdown_files(&paths);
    // A person who reads the topic thread but never posted in it.
    let everything = profile(&paths, "everything");
    let anna =
        HubCaller::for_person(&config, "anna", "web", &[("everything", &everything)]).unwrap();
    // And a connection that sees it but never posted.
    let other = agent(&paths, "01OTHER", "everything");
    for caller in [&anna, &other] {
        let error = hub
            .make_thread_task(caller, &guard, "everything", &thread.id, None, now())
            .unwrap_err();
        assert_eq!(error.code(), "permission_denied", "{error}");
        assert_eq!(markdown_files(&paths), before, "no orphan note");
    }
}
