use std::cell::RefCell;
use std::fs;

use vulcan_core::pim::replica::Resource;
use vulcan_core::{load_vault_config, ProfilePermissionGuard, VaultPaths};

use super::*;

const CONFIG: &str = r#"
[integrations.profiles.dav]
connector = "caldav"
url = "https://dav.example.invalid/tasks/"

[integrations.routes.shopping]
connector = "caldav"
profile = "dav"
direction = "pull"
authority = "remote"
task_inbox = { folder = "Inbox/Tasks" }

[integrations.routes.chores]
connector = "caldav"
profile = "dav"
direction = "pull"
authority = "remote"
task_inbox = { after = "delete" }

[integrations.routes.elsewhere]
connector = "caldav"
profile = "dav"
direction = "pull"
authority = "remote"
owner_device = "another-device"
task_inbox = {}

[tasknotes]
tasks_folder = "Tasks"

[permissions.profiles.reader]
read = "all"
write = "all"
sources = { read = "all" }
"#;

fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("notes");
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(root.join(".vulcan/config.toml"), CONFIG).unwrap();
    let paths = VaultPaths::new(&root);
    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
    (temporary, paths)
}

fn todo(uid: &str, extra: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:{uid}\r\nDTSTAMP:20261201T000000Z\r\nSUMMARY:Buy {uid}\r\n{extra}END:VTODO\r\nEND:VCALENDAR\r\n"
    )
}

fn store(paths: &VaultPaths, source: &str, items: &[(&str, &str, String)]) {
    let mut replica = Replica::open(&replica_path(paths, source)).unwrap();
    let resources: Vec<Resource> = items
        .iter()
        .map(|(href, etag, body)| Resource {
            href: (*href).to_string(),
            etag: Some((*etag).to_string()),
            body: body.as_bytes().to_vec(),
        })
        .collect();
    replica.replace_all(&resources, &[]).unwrap();
}

/// One recorded write: kind, href, `If-Match`, body.
type Write = (String, String, Option<String>, Option<String>);

/// Records writes and answers them with `reply` (an error when `None`).
struct Fake {
    reply: RefCell<Option<ServerWrite>>,
    writes: RefCell<Vec<Write>>,
}

impl Fake {
    fn new(reply: Option<ServerWrite>) -> Self {
        Self {
            reply: RefCell::new(reply),
            writes: RefCell::new(Vec::new()),
        }
    }

    fn answer(&self) -> Result<ServerWrite, AppError> {
        (*self.reply.borrow()).ok_or_else(|| AppError::operation("connection reset"))
    }
}

impl TaskServer for Fake {
    fn complete(
        &self,
        href: &str,
        etag: Option<&str>,
        body: &str,
    ) -> Result<ServerWrite, AppError> {
        self.writes.borrow_mut().push((
            "complete".into(),
            href.into(),
            etag.map(str::to_string),
            Some(body.into()),
        ));
        self.answer()
    }

    fn delete(&self, href: &str, etag: Option<&str>) -> Result<ServerWrite, AppError> {
        self.writes.borrow_mut().push((
            "delete".into(),
            href.into(),
            etag.map(str::to_string),
            None,
        ));
        self.answer()
    }
}

fn guard(paths: &VaultPaths, profile: Option<&str>) -> ProfilePermissionGuard {
    ProfilePermissionGuard::new(
        paths,
        vulcan_core::resolve_permission_profile(paths, profile).unwrap(),
    )
}

fn run(
    paths: &VaultPaths,
    source: &str,
    server: &Fake,
    dry_run: bool,
) -> Result<TaskInboxReport, AppError> {
    let config = load_vault_config(paths).config;
    run_task_inbox(
        paths,
        &config,
        source,
        &guard(paths, None),
        None,
        server,
        InboxOptions {
            dry_run,
            no_commit: false,
        },
    )
}

fn notes_in(paths: &VaultPaths, folder: &str) -> Vec<String> {
    let Ok(entries) = fs::read_dir(paths.vault_root().join(folder)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn ledger_state(paths: &VaultPaths, source: &str, uid: &str) -> Option<State> {
    Ledger::open_read_only(paths, source)
        .unwrap()
        .and_then(|ledger| ledger.state(uid))
}

#[test]
fn new_tasks_become_bound_notes_once_and_are_then_completed() {
    let (_temporary, paths) = vault();
    store(
        &paths,
        "shopping",
        &[
            (
                "/tasks/milk.ics",
                "\"1\"",
                todo(
                    "milk",
                    "DUE;VALUE=DATE:20261228\r\nPRIORITY:1\r\nCATEGORIES:Dairy\r\nDESCRIPTION:Two litres\r\n",
                ),
            ),
            (
                "/tasks/bread.ics",
                "\"2\"",
                todo("bread", "STATUS:COMPLETED\r\n"),
            ),
            (
                "/tasks/bins.ics",
                "\"3\"",
                todo("bins", "DTSTART:20261201T080000Z\r\nRRULE:FREQ=WEEKLY\r\n"),
            ),
        ],
    );

    // A dry run plans the note and the completion and writes nothing.
    let server = Fake::new(Some(ServerWrite::Applied));
    let planned = run(&paths, "shopping", &server, true).unwrap();
    assert_eq!(planned.items.len(), 1);
    assert_eq!(planned.items[0].note_action, NoteAction::Created);
    assert_eq!(planned.items[0].server, ServerAction::Planned);
    assert_eq!(
        planned.items[0].note.as_deref(),
        Some("Inbox/Tasks/Buy milk.md")
    );
    assert!(planned.diagnostics[0].contains("`bins` recurs"));
    assert!(notes_in(&paths, "Inbox/Tasks").is_empty());
    assert!(server.writes.borrow().is_empty());
    assert!(ledger_state(&paths, "shopping", "milk").is_none());

    let report = run(&paths, "shopping", &server, false).unwrap();
    assert_eq!(report.items.len(), 1, "{:?}", report.items);
    let item = &report.items[0];
    assert_eq!(item.note_action, NoteAction::Created);
    assert_eq!(item.server, ServerAction::Completed);
    let note = fs::read_to_string(paths.vault_root().join("Inbox/Tasks/Buy milk.md")).unwrap();
    assert!(note.contains("title: Buy milk"), "{note}");
    assert!(note.contains("due: 2026-12-28"), "{note}");
    assert!(note.contains("priority: high"), "{note}");
    assert!(note.contains("Dairy"), "{note}");
    assert!(note.contains("route: shopping"), "{note}");
    assert!(note.contains("remote_id: milk"), "{note}");
    assert!(note.contains("relation: reference"), "{note}");
    assert!(note.contains("Two litres"), "{note}");
    {
        let writes = server.writes.borrow();
        assert_eq!(writes.len(), 1);
        let (kind, href, etag, body) = &writes[0];
        assert_eq!(kind, "complete");
        assert_eq!(href, "/tasks/milk.ics");
        assert_eq!(etag.as_deref(), Some("\"1\""));
        assert!(body.as_deref().unwrap().contains("STATUS:COMPLETED\r\n"));
    }
    assert_eq!(ledger_state(&paths, "shopping", "milk"), Some(State::Done));

    // The replica still shows the task open until the next refresh: nothing
    // happens twice.
    let again = run(&paths, "shopping", &server, false).unwrap();
    assert!(again.items.is_empty(), "{:?}", again.items);
    assert_eq!(notes_in(&paths, "Inbox/Tasks"), ["Buy milk.md"]);
    assert_eq!(server.writes.borrow().len(), 1);
}

#[test]
fn a_crash_between_note_and_server_write_resumes_without_a_second_note() {
    let (_temporary, paths) = vault();
    store(
        &paths,
        "chores",
        &[("/tasks/oil.ics", "\"7\"", todo("oil", ""))],
    );

    // The server write fails after the note is written.
    let server = Fake::new(None);
    let report = run(&paths, "chores", &server, false).unwrap();
    assert_eq!(report.items[0].note_action, NoteAction::Created);
    assert_eq!(report.items[0].server, ServerAction::Failed);
    assert!(report.has_failures());
    assert_eq!(notes_in(&paths, "Tasks"), ["Buy oil.md"]);
    assert_eq!(ledger_state(&paths, "chores", "oil"), Some(State::Noted));

    // The process stopped between writing the note and recording it.
    Ledger::open(&paths, "chores")
        .unwrap()
        .set("oil", "/tasks/oil.ics", "Tasks/Buy oil.md", State::Creating)
        .unwrap();
    server.reply.replace(Some(ServerWrite::Applied));
    let resumed = run(&paths, "chores", &server, false).unwrap();
    assert_eq!(resumed.items[0].note_action, NoteAction::Existing);
    assert_eq!(resumed.items[0].server, ServerAction::Deleted);
    assert_eq!(notes_in(&paths, "Tasks"), ["Buy oil.md"]);
    let writes = server.writes.borrow();
    assert_eq!(writes.len(), 2);
    assert!(writes.iter().all(|write| write.0 == "delete"));
    assert_eq!(ledger_state(&paths, "chores", "oil"), Some(State::Done));
}

#[test]
fn a_lost_ledger_adopts_the_bound_note_and_conflicts_wait_for_a_refresh() {
    let (_temporary, paths) = vault();
    store(
        &paths,
        "shopping",
        &[("/tasks/tea.ics", "\"1\"", todo("tea", ""))],
    );
    let server = Fake::new(Some(ServerWrite::Changed));
    let report = run(&paths, "shopping", &server, false).unwrap();
    assert_eq!(report.items[0].server, ServerAction::Changed);
    assert_eq!(ledger_state(&paths, "shopping", "tea"), Some(State::Noted));

    // Another device's ledger is not here, or this one was deleted: the
    // note's binding still says the task came in.
    fs::remove_file(ledger_path(&paths, "shopping").unwrap()).unwrap();
    server.reply.replace(Some(ServerWrite::Gone));
    let adopted = run(&paths, "shopping", &server, false).unwrap();
    assert_eq!(adopted.items[0].note_action, NoteAction::Adopted);
    assert_eq!(adopted.items[0].server, ServerAction::Gone);
    assert_eq!(notes_in(&paths, "Inbox/Tasks"), ["Buy tea.md"]);
    assert_eq!(ledger_state(&paths, "shopping", "tea"), Some(State::Done));
}

#[test]
fn server_writes_wait_until_the_note_is_committed() {
    let (_temporary, paths) = vault();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(paths.vault_root())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "commit.gpgsign", "false"]);
    fs::write(paths.vault_root().join(".gitignore"), ".vulcan/\n").unwrap();
    git(&["add", ".gitignore"]);
    git(&["commit", "-q", "-m", "init"]);
    store(
        &paths,
        "shopping",
        &[("/tasks/jam.ics", "\"1\"", todo("jam", ""))],
    );

    // Auto-commit is off: the note waits.
    let server = Fake::new(Some(ServerWrite::Applied));
    let report = run(&paths, "shopping", &server, false).unwrap();
    assert_eq!(report.items[0].server, ServerAction::WaitingForCommit);
    assert_eq!(
        report.commit.as_ref().map(|commit| commit.status),
        Some(crate::commit::CommitStatus::Uncommitted)
    );
    assert!(server.writes.borrow().is_empty());

    git(&["add", "Inbox"]);
    git(&["commit", "-q", "-m", "inbox"]);
    let report = run(&paths, "shopping", &server, false).unwrap();
    assert_eq!(report.items[0].note_action, NoteAction::Existing);
    assert_eq!(report.items[0].server, ServerAction::Completed);
    assert_eq!(server.writes.borrow().len(), 1);
}

#[test]
fn inboxes_need_their_owner_device_and_source_write_permission() {
    let (_temporary, paths) = vault();
    store(
        &paths,
        "elsewhere",
        &[("/tasks/soap.ics", "\"1\"", todo("soap", ""))],
    );
    let server = Fake::new(Some(ServerWrite::Applied));
    let error = run(&paths, "elsewhere", &server, false).unwrap_err();
    // The wording depends on whether this machine has a device identity.
    assert!(
        error.to_string().contains("is owned by another-device"),
        "{error}"
    );
    // Planning works anywhere.
    assert_eq!(
        run(&paths, "elsewhere", &server, true).unwrap().items.len(),
        1
    );

    let config = load_vault_config(&paths).config;
    let error = run_task_inbox(
        &paths,
        &config,
        "shopping",
        &guard(&paths, Some("reader")),
        Some("reader"),
        &server,
        InboxOptions::default(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("write"), "{error}");
    assert!(server.writes.borrow().is_empty());

    let error = run(&paths, "nothing", &server, false).unwrap_err();
    assert!(error.to_string().contains("no CalDAV source"), "{error}");
}
