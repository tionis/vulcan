//! The co-editing service over a real vault: joins, limits, presence,
//! slow consumers, drains and recovery, moves, deletes and stops, with
//! simulated providers behind channel sinks.

use super::super::log::EpochState;
use super::super::tests::Client;
use super::*;
use std::fs;
use std::sync::mpsc::Receiver;
use vulcan_core::{scan_vault, ScanMode};

/// `editor` writes `Notes/`, `reader` only reads it, nobody but
/// `unrestricted` reads `Private/`.
fn vault(extra: &str) -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (path, content) in [
        ("Notes/Plan.md", "# Plan\n"),
        ("Notes/Other.md", "# Other\n"),
        ("Private/Secret.md", "# Secret\n"),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(
        root.join(".vulcan/config.toml"),
        format!(
            "[permissions.profiles.editor]\n\
             read = {{ allow = [\"folder:Notes/**\"] }}\n\
             write = {{ allow = [\"folder:Notes/**\"] }}\n\
             refactor = {{ allow = [\"folder:Notes/**\"] }}\n\n\
             [permissions.profiles.reader]\n\
             read = {{ allow = [\"folder:Notes/**\"] }}\n\
             {extra}"
        ),
    )
    .unwrap();
    let paths = VaultPaths::new(root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (temporary, paths)
}

fn principal(name: &str, profile: &str) -> Principal {
    Principal {
        key: format!("human:{name}"),
        name: name.to_string(),
        profile: Some(profile.to_string()),
        grant: None,
    }
}

enum Event {
    Frame(Vec<u8>),
    Close(CloseReason),
}

/// A sink over a channel; with `full` it refuses every frame after the
/// first `room`.
struct ChannelSink {
    events: mpsc::Sender<Event>,
    room: Option<Arc<AtomicUsize>>,
}

impl Sink for ChannelSink {
    fn send(&self, frame: Vec<u8>) -> bool {
        if let Some(room) = &self.room {
            if room.load(Ordering::SeqCst) == 0 {
                return false;
            }
            room.fetch_sub(1, Ordering::SeqCst);
        }
        self.events.send(Event::Frame(frame)).is_ok()
    }

    fn close(&self, reason: CloseReason) {
        let _ = self.events.send(Event::Close(reason));
    }
}

/// A simulated provider on a joined connection.
struct Tab {
    client: Client,
    connection: Option<Connection>,
    events: Receiver<Event>,
    closed: Option<CloseReason>,
}

impl Tab {
    fn join(
        service: &CollabService,
        paths: &VaultPaths,
        path: &str,
        who: Principal,
        client_id: u64,
    ) -> Result<Self, JoinRefusal> {
        Self::join_with(service, paths, path, who, client_id, None)
    }

    fn join_with(
        service: &CollabService,
        paths: &VaultPaths,
        path: &str,
        who: Principal,
        client_id: u64,
        room: Option<Arc<AtomicUsize>>,
    ) -> Result<Self, JoinRefusal> {
        let (sender, events) = mpsc::channel();
        let joined = service.join(
            &JoinRequest {
                paths,
                path,
                epoch: None,
                principal: who,
            },
            Box::new(ChannelSink {
                events: sender,
                room,
            }),
        )?;
        let mut tab = Self {
            client: Client::new(client_id),
            connection: None,
            events,
            closed: None,
        };
        match joined {
            Joined::Live { connection, .. } => tab.connection = Some(connection),
            Joined::Detached { hello } => {
                tab.client.receive(&hello);
            }
        }
        // Typing before the server's step 2 arrived would edit an empty
        // copy: the text would merge ahead of the note's, not after it.
        tab.pump_until("the initial sync", Self::settled);
        Ok(tab)
    }

    /// Closed, detached, or settled: either not syncing, or holding the
    /// server's text with sync step 1 answered.
    fn settled(&self) -> bool {
        self.connection.is_none()
            || self.client.settled.is_some()
                && (!self.client.syncs() || self.client.ready && self.client.synced)
    }

    /// Takes frames for `wait`, answering them.
    fn pump(&mut self, wait: Duration) {
        let deadline = Instant::now() + wait;
        while let Ok(event) = self
            .events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            match event {
                Event::Frame(frame) => {
                    for reply in self.client.receive(&frame) {
                        if let Some(connection) = &self.connection {
                            let _ = connection.frame(reply);
                        }
                    }
                }
                Event::Close(reason) => {
                    self.closed = Some(reason);
                    self.connection = None;
                }
            }
        }
    }

    /// Pumps until `done` holds, for at most fifteen seconds (scaled).
    fn pump_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(15));
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            self.pump(Duration::from_millis(20));
        }
    }

    fn type_text(&mut self, text: &str) {
        let frame = self.client.append(text).expect("the gate lets edits out");
        let _ = self.connection.as_ref().unwrap().frame(frame);
        // Acknowledged: durable in the log, whatever comes next.
        self.pump_until("the acknowledgment", |tab| tab.client.all_acked());
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(15));
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn file(paths: &VaultPaths, path: &str) -> Option<String> {
    fs::read_to_string(paths.vault_root().join(path)).ok()
}

#[test]
fn editors_and_readers_join_a_document_that_flushes_to_the_file() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    // Hidden and missing notes look the same.
    for path in ["Private/Secret.md", "Notes/Missing.md"] {
        assert_eq!(
            Tab::join(&service, &paths, path, principal("alice", "editor"), 1).err(),
            Some(JoinRefusal::NotFound)
        );
    }
    // A reader with no document open is not given one.
    let early = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("bob", "reader"),
        2,
    )
    .unwrap();
    assert!(early.connection.is_none());
    assert_eq!(early.client.reason.as_deref(), Some("not_open"));
    assert!(service.open_documents(&paths).is_empty());

    // Another spelling of the path reaches the same note.
    let mut alice = Tab::join(
        &service,
        &paths,
        "notes/plan",
        principal("alice", "editor"),
        3,
    )
    .unwrap();
    assert_eq!(alice.client.mode, Some(Mode::Edit));
    assert_eq!(alice.client.path.as_deref(), Some("Notes/Plan.md"));
    assert_eq!(service.open_documents(&paths), ["Notes/Plan.md"]);
    let mut bob = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("bob", "reader"),
        4,
    )
    .unwrap();
    assert_eq!(bob.client.mode, Some(Mode::Read));
    wait_for("the editor count", || {
        sessions::editors(&paths, "Notes/Plan.md") == 2
    });
    let (version, presence) = service.presence_since(0);
    assert_eq!(presence.len(), 1);
    assert_eq!(
        presence[0]
            .people
            .iter()
            .map(|person| (person.name.as_str(), person.mode))
            .collect::<Vec<_>>(),
        [("alice", Mode::Edit), ("bob", Mode::Read)]
    );

    alice.type_text("typed\n");
    bob.pump_until("alice's text", |bob| {
        bob.client.content() == "# Plan\ntyped\n"
    });
    wait_for("the flush", || {
        file(&paths, "Notes/Plan.md").as_deref() == Some("# Plan\ntyped\n")
    });
    drop(bob);
    wait_for("bob's leave", || {
        service
            .presence_since(version)
            .1
            .iter()
            .any(|change| change.people.len() == 1)
    });
}

#[test]
fn a_note_another_session_holds_opens_read_only_naming_only_the_holder() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("daemon", 16);
    let share = sessions::claim(
        &paths,
        &sessions::SessionRecord {
            path: "Notes/Plan.md".into(),
            connector: "hedgedoc".into(),
            remote_url: "https://md.example/secret-edit-link".into(),
            holder: "cli".into(),
            pid: std::process::id(),
            started_unix_ms: 0,
        },
    )
    .unwrap();
    let (sender, _events) = mpsc::channel();
    let joined = service
        .join(
            &JoinRequest {
                paths: &paths,
                path: "Notes/Plan.md",
                epoch: None,
                principal: principal("alice", "editor"),
            },
            Box::new(ChannelSink {
                events: sender,
                room: None,
            }),
        )
        .unwrap();
    let Joined::Detached { hello } = joined else {
        panic!("a held note gets no document");
    };
    let hello = String::from_utf8_lossy(&hello).into_owned();
    assert!(hello.contains(r#""reason":"held""#), "{hello}");
    assert!(hello.contains(r#""connector":"hedgedoc""#), "{hello}");
    assert!(!hello.contains("md.example"), "{hello}");
    drop(share);
}

#[test]
fn limits_refuse_documents_and_connections_past_their_caps() {
    let (_dir, paths) = vault("\n[web]\ncollab_max_documents = 1\n");
    let service = CollabService::new("app", 2);
    let alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    assert!(matches!(
        Tab::join(
            &service,
            &paths,
            "Notes/Other.md",
            principal("alice", "editor"),
            2
        )
        .err(),
        Some(JoinRefusal::Busy {
            code: "collab_busy",
            ..
        })
    ));
    let bob = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("bob", "reader"),
        3,
    )
    .unwrap();
    assert!(matches!(
        Tab::join(
            &service,
            &paths,
            "Notes/Plan.md",
            principal("carol", "reader"),
            4
        )
        .err(),
        Some(JoinRefusal::Busy {
            code: "collab_busy",
            ..
        })
    ));
    drop(bob);
    Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("carol", "reader"),
        5,
    )
    .unwrap();
    drop(alice);
}

#[test]
fn a_slow_consumer_is_closed_without_stalling_the_others() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    let room = Arc::new(AtomicUsize::new(64));
    let mut slow = Tab::join_with(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("bob", "reader"),
        2,
        Some(Arc::clone(&room)),
    )
    .unwrap();
    assert!(slow.connection.is_some());
    room.store(0, Ordering::SeqCst);
    alice.type_text("one\n");
    alice.type_text("two\n");
    slow.pump_until("the slow close", |slow| slow.closed.is_some());
    assert_eq!(slow.closed, Some(CloseReason::Overloaded));
    alice.pump(Duration::from_millis(100));
    assert!(alice.closed.is_none());
    alice.type_text("three\n");
    wait_for("the flush", || {
        file(&paths, "Notes/Plan.md").as_deref() == Some("# Plan\none\ntwo\nthree\n")
    });
}

#[test]
fn a_drain_flushes_and_parks_and_what_it_cuts_off_is_recovered_at_the_next_start() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("before shutdown\n");
    service.drain(Instant::now() + Duration::from_secs(10));
    alice.pump_until("the closing", |alice| alice.client.closing.is_some());
    assert_eq!(alice.client.closing, Some((CloseReason::Shutdown, true)));
    assert_eq!(
        file(&paths, "Notes/Plan.md").as_deref(),
        Some("# Plan\nbefore shutdown\n")
    );
    let store = CollabStore::open(&paths).unwrap();
    assert_eq!(
        store.index().unwrap().paths["Notes/Plan.md"].state,
        EpochState::Parked
    );
    assert!(!sessions::is_held(&paths, "Notes/Plan.md"));
    assert!(matches!(
        Tab::join(
            &service,
            &paths,
            "Notes/Plan.md",
            principal("alice", "editor"),
            1
        )
        .err(),
        Some(JoinRefusal::Busy {
            code: "unavailable",
            ..
        })
    ));

    // A drain that cannot flush in time (here: nobody may write the note
    // any more) leaves the log live; the next listener recovers and
    // flushes it before anyone joins.
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Other.md",
        principal("alice", "editor"),
        2,
    )
    .unwrap();
    alice.type_text("cut off\n");
    let config = paths.vault_root().join(".vulcan/config.toml");
    let writable = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        writable.replace(
            "write = { allow = [\"folder:Notes/**\"] }",
            "write = { allow = [\"folder:Elsewhere/**\"] }",
        ),
    )
    .unwrap();
    service.drain(Instant::now() + Duration::from_millis(500));
    assert_eq!(file(&paths, "Notes/Other.md").as_deref(), Some("# Other\n"));
    assert_eq!(
        store.index().unwrap().paths["Notes/Other.md"].state,
        EpochState::Live
    );
    // A drain gives up on actors a few ticks past its deadline; a stalled
    // one releases its claim when it gets to run, and the next listener's
    // recovery skips a note that is still held.
    wait_for("the released claim", || {
        !sessions::is_held(&paths, "Notes/Other.md")
    });
    fs::write(&config, writable).unwrap();
    let next = CollabService::new("app", 16);
    next.serve_vault(&paths);
    wait_for("the recovered flush", || {
        file(&paths, "Notes/Other.md").as_deref() == Some("# Other\ncut off\n")
    });
}

#[test]
fn a_move_flushes_and_the_document_follows_the_note() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("unsaved\n");
    let ticket = sessions::request_flush_rekey(
        &paths,
        "Notes/Plan.md",
        Some("Notes/Moved.md"),
        crate::collab::moves::READY_WAIT,
    )
    .unwrap()
    .expect("the holder gets ready");
    assert_eq!(
        file(&paths, "Notes/Plan.md").as_deref(),
        Some("# Plan\nunsaved\n"),
        "flushed before the move"
    );
    fs::rename(
        paths.vault_root().join("Notes/Plan.md"),
        paths.vault_root().join("Notes/Moved.md"),
    )
    .unwrap();
    ticket.finish(true);
    wait_for("the new path", || {
        alice.pump(Duration::from_millis(20));
        alice.client.path.as_deref() == Some("Notes/Moved.md")
    });
    assert_eq!(service.open_documents(&paths), ["Notes/Moved.md"]);
    assert!(!sessions::is_held(&paths, "Notes/Plan.md"));
    assert!(sessions::is_held(&paths, "Notes/Moved.md"));
    alice.type_text("after the move\n");
    wait_for("the flush at the new path", || {
        file(&paths, "Notes/Moved.md").as_deref() == Some("# Plan\nunsaved\nafter the move\n")
    });
    assert!(file(&paths, "Notes/Plan.md").is_none());
}

#[test]
fn a_document_follows_a_note_renamed_outside_vulcan() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("saved\n");
    wait_for("the flush", || {
        file(&paths, "Notes/Plan.md").as_deref() == Some("# Plan\nsaved\n")
    });
    let epoch = alice.client.epoch.clone().unwrap();
    // `mv`, as Git sync, Syncthing or a file manager would, while Alice
    // goes on typing.
    fs::create_dir_all(paths.vault_root().join("Notes/Done")).unwrap();
    fs::rename(
        paths.vault_root().join("Notes/Plan.md"),
        paths.vault_root().join("Notes/Done/Plan.md"),
    )
    .unwrap();
    service.file_changed(&paths, "Notes/Plan.md");
    alice.type_text("typed meanwhile\n");
    alice.pump_until("the new path", |alice| {
        alice.client.path.as_deref() == Some("Notes/Done/Plan.md")
    });
    assert_eq!(alice.client.mode, Some(Mode::Edit));
    assert_eq!(service.open_documents(&paths), ["Notes/Done/Plan.md"]);
    // The index has not seen the new file, yet a tab that reopens the
    // editor at the new path joins the document.
    let request = JoinRequest {
        paths: &paths,
        path: "Notes/Done/Plan.md",
        epoch: None,
        principal: principal("bob", "editor"),
    };
    assert_eq!(service.probe(&request), Ok(()));
    let bob = Tab::join(
        &service,
        &paths,
        "Notes/Done/Plan.md",
        principal("bob", "editor"),
        2,
    )
    .unwrap();
    assert!(bob.client.content().starts_with("# Plan\nsaved\n"));
    // A path the index does not know and nobody has open is still missing.
    fs::write(paths.vault_root().join("Notes/Done/Unscanned.md"), "x\n").unwrap();
    assert_eq!(
        Tab::join(
            &service,
            &paths,
            "Notes/Done/Unscanned.md",
            principal("bob", "editor"),
            3,
        )
        .err(),
        Some(JoinRefusal::NotFound)
    );
    assert!(!sessions::is_held(&paths, "Notes/Plan.md"));
    assert!(sessions::is_held(&paths, "Notes/Done/Plan.md"));
    let index = CollabStore::open(&paths).unwrap().index().unwrap();
    assert_eq!(
        index.find(&epoch).map(|(path, _)| path),
        Some("Notes/Done/Plan.md")
    );
    wait_for("the flush at the new path", || {
        file(&paths, "Notes/Done/Plan.md").as_deref() == Some("# Plan\nsaved\ntyped meanwhile\n")
    });
    assert!(
        file(&paths, "Notes/Plan.md").is_none(),
        "nothing is recreated"
    );
}

#[test]
fn a_note_renamed_and_copied_outside_vulcan_is_an_orphan_at_once() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    let root = paths.vault_root();
    fs::copy(root.join("Notes/Plan.md"), root.join("Notes/Copy.md")).unwrap();
    fs::rename(root.join("Notes/Plan.md"), root.join("Notes/Moved.md")).unwrap();
    let started = Instant::now();
    alice.pump_until("the orphan", |alice| {
        alice.client.reason.as_deref() == Some("orphaned")
    });
    assert!(
        started.elapsed() < CollabSettings::default().rename_grace,
        "two candidates end the search before the grace does"
    );
    assert_eq!(alice.client.path.as_deref(), Some("Notes/Plan.md"));
    assert_eq!(service.open_documents(&paths), ["Notes/Plan.md"]);
    assert_eq!(file(&paths, "Notes/Moved.md").as_deref(), Some("# Plan\n"));
}

#[test]
fn a_delete_flushes_closes_everyone_and_keeps_a_recovery_record() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("last words\n");
    let epoch = alice.client.epoch.clone().unwrap();
    assert!(sessions::request_flush_rekey(
        &paths,
        "Notes/Plan.md",
        None,
        crate::collab::moves::READY_WAIT
    )
    .unwrap()
    .is_none());
    alice.pump_until("the closing", |alice| alice.client.closing.is_some());
    assert_eq!(alice.client.closing, Some((CloseReason::Deleted, false)));
    assert!(!sessions::is_held(&paths, "Notes/Plan.md"));
    let store = CollabStore::open(&paths).unwrap();
    assert_eq!(store.index().unwrap().flushed(&epoch), Some(true));
    let records = recovery::list_recoveries(&store).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].reason, "deleted");
    assert_eq!(
        file(&paths, "Notes/Plan.md").as_deref(),
        Some("# Plan\nlast words\n")
    );
    wait_for("the actor to leave", || {
        service.open_documents(&paths).is_empty()
    });
}

#[test]
fn a_delete_whose_flush_is_refused_keeps_the_text_and_goes_ahead() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("unsaved\n");
    // Nobody may write the note any more: the holder's flush is refused
    // until its wait ends, and it answers then with a recovery record,
    // before the delete stops waiting.
    let config = paths.vault_root().join(".vulcan/config.toml");
    let writable = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        writable.replace(
            "write = { allow = [\"folder:Notes/**\"] }",
            "write = { allow = [\"folder:Elsewhere/**\"] }",
        ),
    )
    .unwrap();
    crate::collab::moves::before_delete(&paths, "Notes/Plan.md").unwrap();
    assert!(!sessions::is_held(&paths, "Notes/Plan.md"));
    alice.pump_until("the closing", |alice| alice.client.closing.is_some());
    assert_eq!(alice.client.closing, Some((CloseReason::Deleted, false)));
    let store = CollabStore::open(&paths).unwrap();
    let records = recovery::list_recoveries(&store).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].reason, "deleted");
    assert!(records[0].text.contains("unsaved"));
}

#[test]
fn a_stop_request_revokes_flushes_and_parks() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("stopped\n");
    assert!(sessions::request_stop(&paths, "Notes/Plan.md", Duration::from_secs(10)).unwrap());
    alice.pump_until("the closing", |alice| alice.client.closing.is_some());
    assert_eq!(alice.client.closing, Some((CloseReason::Revoked, false)));
    assert_eq!(
        file(&paths, "Notes/Plan.md").as_deref(),
        Some("# Plan\nstopped\n")
    );
    let store = CollabStore::open(&paths).unwrap();
    assert_eq!(
        store.index().unwrap().paths["Notes/Plan.md"].state,
        EpochState::Parked
    );
}

/// Nobody may write the notes in `Notes/` for a moment, as when another
/// program holds a file open (Windows refuses to replace it): every flush
/// is refused for 1.5 s, past the first retry, and then goes through. Join
/// the handle to know the refusal is over.
fn refuse_writes_for_a_moment(paths: &VaultPaths) -> std::thread::JoinHandle<()> {
    let config = paths.vault_root().join(".vulcan/config.toml");
    let writable = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        writable.replace(
            "write = { allow = [\"folder:Notes/**\"] }",
            "write = { allow = [\"folder:Elsewhere/**\"] }",
        ),
    )
    .unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        fs::write(config, writable).unwrap();
    })
}

#[test]
fn a_stop_outlasts_a_flush_refused_for_a_moment() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("stopped\n");
    // The stop's flush is refused, and retried well within the stop's wait
    // rather than after a minute.
    let restore = refuse_writes_for_a_moment(&paths);
    let stopped = sessions::request_stop(&paths, "Notes/Plan.md", Duration::from_secs(10)).unwrap();
    restore.join().unwrap();
    assert!(stopped, "the holder still holds the note");
    alice.pump_until("the closing", |alice| alice.client.closing.is_some());
    assert_eq!(alice.client.closing, Some((CloseReason::Revoked, false)));
    assert_eq!(
        file(&paths, "Notes/Plan.md").as_deref(),
        Some("# Plan\nstopped\n")
    );
}

#[test]
fn a_move_outlasts_a_flush_refused_for_a_moment() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("unsaved\n");
    // The move's flush is refused, and retried well within the holder's
    // wait rather than after a minute, so the move goes ahead.
    let restore = refuse_writes_for_a_moment(&paths);
    let guard = crate::collab::moves::before_move(&paths, "Notes/Plan.md", "Notes/Moved.md")
        .expect("the holder gets ready");
    restore.join().unwrap();
    assert_eq!(
        file(&paths, "Notes/Plan.md").as_deref(),
        Some("# Plan\nunsaved\n"),
        "flushed before the move"
    );
    fs::rename(
        paths.vault_root().join("Notes/Plan.md"),
        paths.vault_root().join("Notes/Moved.md"),
    )
    .unwrap();
    guard.finish(true);
    wait_for("the new path", || {
        alice.pump(Duration::from_millis(20));
        alice.client.path.as_deref() == Some("Notes/Moved.md")
    });
}

#[test]
fn a_delete_outlasts_a_flush_refused_for_a_moment() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("last words\n");
    let restore = refuse_writes_for_a_moment(&paths);
    crate::collab::moves::before_delete(&paths, "Notes/Plan.md").unwrap();
    restore.join().unwrap();
    assert_eq!(
        file(&paths, "Notes/Plan.md").as_deref(),
        Some("# Plan\nlast words\n"),
        "flushed before the delete"
    );
    assert!(!sessions::is_held(&paths, "Notes/Plan.md"));
    alice.pump_until("the closing", |alice| alice.client.closing.is_some());
    assert_eq!(alice.client.closing, Some((CloseReason::Deleted, false)));
}

#[test]
fn a_hold_outlasts_a_flush_refused_for_a_moment() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("unsaved\n");
    let restore = refuse_writes_for_a_moment(&paths);
    let guard = crate::collab::moves::hold(&paths, "Notes/Plan.md")
        .unwrap()
        .expect("the holder holds the note");
    restore.join().unwrap();
    assert_eq!(
        file(&paths, "Notes/Plan.md").as_deref(),
        Some("# Plan\nunsaved\n"),
        "flushed before the hold"
    );
    guard.release();
}

#[test]
fn a_move_whose_flush_stays_refused_fails_busy() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("unsaved\n");
    // Nobody may write the note any more: the retries do not help, and the
    // move fails as before once the holder's wait is used up.
    let config = paths.vault_root().join(".vulcan/config.toml");
    let writable = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        writable.replace(
            "write = { allow = [\"folder:Notes/**\"] }",
            "write = { allow = [\"folder:Elsewhere/**\"] }",
        ),
    )
    .unwrap();
    let error = crate::collab::moves::before_move(&paths, "Notes/Plan.md", "Notes/Moved.md")
        .expect_err("the flush never comes");
    assert_eq!(error.code(), Some("live_session_busy"));
    assert!(error.to_string().contains("could not be saved"), "{error}");
    assert!(file(&paths, "Notes/Moved.md").is_none());
}

#[test]
fn the_move_and_delete_workflows_carry_open_editors_along() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(
        &service,
        &paths,
        "Notes/Plan.md",
        principal("alice", "editor"),
        1,
    )
    .unwrap();
    alice.type_text("typed before the rename\n");
    wait_for("the editor count", || {
        sessions::editors(&paths, "Notes/Plan.md") == 1
    });
    crate::browse::move_note_with_profile(&paths, "Notes/Plan.md", "Notes/Renamed.md", false, None)
        .unwrap();
    alice.pump_until("the new path", |alice| {
        alice.client.path.as_deref() == Some("Notes/Renamed.md")
    });
    assert_eq!(
        file(&paths, "Notes/Renamed.md").as_deref(),
        Some("# Plan\ntyped before the rename\n")
    );
    vulcan_core::scan_vault(&paths, ScanMode::Incremental).unwrap();
    wait_for("the editor count at the new path", || {
        sessions::editors(&paths, "Notes/Renamed.md") == 1
    });

    let request = crate::notes::NoteDeleteRequest {
        note: "Notes/Renamed.md".into(),
        dry_run: true,
    };
    let preview = crate::notes::apply_note_delete_expecting(
        &paths,
        &request,
        None,
        None,
        vulcan_core::Verbosity::Quiet,
    )
    .unwrap();
    assert_eq!(preview.live_editors, 1);
    assert!(serde_json::to_string(&preview)
        .unwrap()
        .contains(r#""live_editors":1"#));
    alice.type_text("typed before the delete\n");
    let deleted = crate::notes::apply_note_delete_expecting(
        &paths,
        &crate::notes::NoteDeleteRequest {
            dry_run: false,
            ..request
        },
        None,
        None,
        vulcan_core::Verbosity::Quiet,
    )
    .unwrap_or_else(|error| {
        alice.pump(Duration::from_millis(200));
        panic!(
            "{error:?}; the editor's statuses: {:?}",
            alice.client.statuses
        )
    });
    assert!(deleted.deleted);
    alice.pump_until("the closing", |alice| alice.client.closing.is_some());
    assert_eq!(alice.client.closing, Some((CloseReason::Deleted, false)));
    assert!(file(&paths, "Notes/Renamed.md").is_none());
    let store = CollabStore::open(&paths).unwrap();
    let records = recovery::list_recoveries(&store).unwrap();
    assert_eq!(records.len(), 1);
    assert!(records[0].text.contains("typed before the delete"));
}

/// Someone with no permission profile, who may read and write everywhere.
fn anyone(name: &str) -> Principal {
    Principal {
        profile: None,
        ..principal(name, "editor")
    }
}

#[test]
fn a_silverbullet_pull_saves_an_open_note_first_and_its_editors_follow_the_rename() {
    use crate::silverbullet::{
        pull_space, MemorySpace, SpaceMissingPolicy, SpacePullAuthority, SpacePullRequest,
    };
    let (_dir, paths) = vault("");
    let space = MemorySpace::default();
    space.put("Garden/Old.md", "content\n");
    let excluded = Vec::new();
    let request = |dry_run| SpacePullRequest {
        route: "garden",
        space_url: "https://sb.example/notes/",
        remote_root: Some("Garden"),
        local_root: "Notes/Garden",
        excluded: &excluded,
        authority: SpacePullAuthority::Review,
        missing: SpaceMissingPolicy::Retain,
        apply_remote_moves: true,
        conflict_markers: false,
        link_transforms: false,
        max_files: 100,
        max_content_bytes: 1_000_000,
        dry_run,
    };
    pull_space(&paths, &space, &request(false), &|_| Ok(())).unwrap();
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(&service, &paths, "Notes/Garden/Old.md", anyone("alice"), 1).unwrap();
    wait_for("the editor count", || {
        sessions::editors(&paths, "Notes/Garden/Old.md") == 1
    });
    space.remove("Garden/Old.md");
    space.put("Garden/New.md", "content\n");
    let plan = pull_space(&paths, &space, &request(true), &|_| Ok(())).unwrap();
    assert_eq!(plan.live_editors["Notes/Garden/Old.md"], 1);

    let moved = pull_space(&paths, &space, &request(false), &|_| Ok(())).unwrap();
    assert_eq!(moved.moved, 1);
    alice.pump_until("the new path", |alice| {
        alice.client.path.as_deref() == Some("Notes/Garden/New.md")
    });
    assert!(sessions::is_held(&paths, "Notes/Garden/New.md"));
    assert!(!sessions::is_held(&paths, "Notes/Garden/Old.md"));
    wait_for("the editor count at the new path", || {
        sessions::editors(&paths, "Notes/Garden/New.md") == 1
    });

    // Unsaved text is saved before the pull takes the write lock (the save
    // needs it), and the pull, planned before, stops as at any local edit.
    alice.type_text("unsaved\n");
    space.remove("Garden/New.md");
    space.put("Garden/Newer.md", "content\n");
    let stopped = pull_space(&paths, &space, &request(false), &|_| Ok(())).unwrap_err();
    assert_eq!(stopped.code(), Some("local_changed"));
    assert_eq!(
        file(&paths, "Notes/Garden/New.md").as_deref(),
        Some("content\nunsaved\n")
    );
    alice.pump(Duration::from_millis(200));
    assert_eq!(alice.client.path.as_deref(), Some("Notes/Garden/New.md"));
    assert!(sessions::is_held(&paths, "Notes/Garden/New.md"));
}

#[test]
fn an_rpgengine_pull_carries_the_editors_of_a_retitled_page_along() {
    use crate::rpgengine::pull::tests::{engine, event, page, request};
    use crate::rpgengine::{pull_rpgengine, RpgPullRequest};
    let (_dir, paths) = vault("");
    let engine = engine();
    let request = |dry_run| RpgPullRequest {
        local_root: "Notes/Review",
        ..request(dry_run)
    };
    pull_rpgengine(&paths, &engine, &request(false), &|_| Ok(())).unwrap();
    let old = "Notes/Review/People & places/Redmond Barrens.md";
    let new = "Notes/Review/People & places/The Barrens.md";
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(&service, &paths, old, anyone("alice"), 1).unwrap();
    wait_for("the editor count", || sessions::editors(&paths, old) == 1);
    let renamed = page(
        "p1",
        "s-people",
        "The Barrens",
        "all",
        "## Gangs\n\nThe Ancients ride here.\n",
    );
    let mut retitled = event("update", "p1");
    retitled.parts = vec!["title".to_string()];
    retitled.entry = Some(renamed.entry.clone());
    engine.put(renamed);
    engine.push_event(retitled);
    let plan = pull_rpgengine(&paths, &engine, &request(true), &|_| Ok(())).unwrap();
    assert_eq!(plan.live_editors[old], 1);

    let report = pull_rpgengine(&paths, &engine, &request(false), &|_| Ok(())).unwrap();
    assert_eq!(report.moved, 2);
    alice.pump_until("the new path", |alice| {
        alice.client.path.as_deref() == Some(new)
    });
    assert!(sessions::is_held(&paths, new));
    alice.type_text("after the move\n");
    wait_for("the flush at the new path", || {
        file(&paths, new).is_some_and(|text| text.ends_with("after the move\n"))
    });
    assert!(file(&paths, old).is_none());
}

#[test]
fn an_outline_pull_carries_editors_through_a_move_and_keeps_a_deleted_note_s_text() {
    use crate::pull::outline::tests::{api, document};
    use crate::pull::outline::{
        pull_outline, pull_outline_with_options_and_write_authorizer, OutlinePullConflictPolicy,
        OutlinePullMissingPolicy, OutlinePullOptions,
    };
    let (_dir, paths) = vault("");
    pull_outline(
        &paths,
        &api(vec![
            document("home", "Home", "home\n", None),
            document("other", "Other", "other\n", None),
        ]),
        "wiki",
        "collection",
        "Notes/Wiki",
        false,
        &OutlinePullConflictPolicy::abort(),
    )
    .unwrap();
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(&service, &paths, "Notes/Wiki/Home.md", anyone("alice"), 1).unwrap();
    let mut bob = Tab::join(&service, &paths, "Notes/Wiki/Other.md", anyone("bob"), 2).unwrap();
    wait_for("the editor counts", || {
        sessions::editors(&paths, "Notes/Wiki/Home.md") == 1
            && sessions::editors(&paths, "Notes/Wiki/Other.md") == 1
    });
    // Home is retitled, Other is gone and its deletion confirmed.
    let changed = api(vec![document("home", "Start", "home\n", None)]);
    let options = OutlinePullOptions {
        missing_policy: OutlinePullMissingPolicy::delete_all(),
        confirmed_delete_count: Some(1),
        apply_remote_moves: true,
        ..OutlinePullOptions::default()
    };
    let pull = |dry_run| {
        pull_outline_with_options_and_write_authorizer(
            &paths,
            &changed,
            "wiki",
            "collection",
            "Notes/Wiki",
            dry_run,
            &OutlinePullConflictPolicy::abort(),
            &options,
            &|_| Ok(()),
        )
        .unwrap()
    };
    let plan = pull(true);
    assert_eq!(plan.live_editors["Notes/Wiki/Home.md"], 1);
    assert_eq!(plan.live_editors["Notes/Wiki/Other.md"], 1);

    alice.type_text("typed before the move\n");
    bob.type_text("typed before the delete\n");
    let report = pull(false);
    assert_eq!((report.moved, report.deleted_missing), (1, 1));
    alice.pump_until("the new path", |alice| {
        alice.client.path.as_deref() == Some("Notes/Wiki/Start.md")
    });
    assert!(sessions::is_held(&paths, "Notes/Wiki/Start.md"));
    // Saved before the move, and kept: Outline changed only the title.
    assert_eq!(
        file(&paths, "Notes/Wiki/Start.md").as_deref(),
        Some("home\ntyped before the move\n")
    );
    bob.pump_until("the closing", |bob| bob.client.closing.is_some());
    assert_eq!(bob.client.closing, Some((CloseReason::Deleted, false)));
    assert!(file(&paths, "Notes/Wiki/Other.md").is_none());
    let store = CollabStore::open(&paths).unwrap();
    let records = recovery::list_recoveries(&store).unwrap();
    assert_eq!(records.len(), 1);
    assert!(records[0].text.contains("typed before the delete"));
}

fn run_js(
    paths: &VaultPaths,
    source: &str,
    sandbox: vulcan_core::JsRuntimeSandbox,
    committed: bool,
) -> serde_json::Value {
    crate::collab::moves::install_js_host();
    vulcan_core::evaluate_dataview_js_with_options(
        paths,
        source,
        None,
        vulcan_core::DataviewJsEvalOptions {
            sandbox: Some(sandbox),
            mutation_committer: committed.then(|| {
                crate::mdbase::mdbase_js_mutation_committer(
                    paths,
                    None,
                    vulcan_core::Verbosity::Quiet,
                )
            }),
            // The one host command the transaction test runs.
            granted_host_commands: vec![vec!["rm".to_string(), "Notes/Plan.md".to_string()]],
            ..vulcan_core::DataviewJsEvalOptions::default()
        },
    )
    .unwrap()
    .value
    .unwrap_or_default()
}

#[test]
fn a_script_move_without_an_app_committer_carries_open_editors_along() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(&service, &paths, "Notes/Plan.md", anyone("alice"), 1).unwrap();
    alice.type_text("typed before the script\n");
    wait_for("the editor count", || {
        sessions::editors(&paths, "Notes/Plan.md") == 1
    });
    let report = run_js(
        &paths,
        r#"vault.refactor.move("Notes/Plan.md", "Notes/Scripted.md")"#,
        vulcan_core::JsRuntimeSandbox::Fs,
        false,
    );
    assert_eq!(report["destination_path"], "Notes/Scripted.md");
    assert_eq!(report["live_editors"], 1);
    alice.pump_until("the new path", |alice| {
        alice.client.path.as_deref() == Some("Notes/Scripted.md")
    });
    assert_eq!(
        file(&paths, "Notes/Scripted.md").as_deref(),
        Some("# Plan\ntyped before the script\n"),
        "the unsaved text moved with the note"
    );
    assert!(sessions::is_held(&paths, "Notes/Scripted.md"));
    alice.type_text("after the move\n");
    wait_for("the flush at the new path", || {
        file(&paths, "Notes/Scripted.md").as_deref()
            == Some("# Plan\ntyped before the script\nafter the move\n")
    });
    assert!(file(&paths, "Notes/Plan.md").is_none());

    // A note nobody has open reports no editors.
    let report = run_js(
        &paths,
        r#"vault.refactor.move("Notes/Other.md", "Notes/Elsewhere.md")"#,
        vulcan_core::JsRuntimeSandbox::Fs,
        true,
    );
    assert_eq!(report["live_editors"], 0);
}

#[test]
fn a_script_transaction_that_deletes_a_note_keeps_its_editors_text() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(&service, &paths, "Notes/Plan.md", anyone("alice"), 1).unwrap();
    alice.type_text("typed before the delete\n");
    // The script API deletes no notes; a transaction meets a delete when
    // something else removes a note it wrote.
    run_js(
        &paths,
        r##"vault.transaction(tx => {
          tx.set("Notes/Plan.md", "# Plan\nreplaced\n");
          host.exec(["rm", "Notes/Plan.md"]);
        })"##,
        vulcan_core::JsRuntimeSandbox::Fs,
        true,
    );
    alice.pump_until("the closing", |alice| alice.client.closing.is_some());
    assert_eq!(alice.client.closing, Some((CloseReason::Deleted, false)));
    assert!(file(&paths, "Notes/Plan.md").is_none());
    assert!(!sessions::is_held(&paths, "Notes/Plan.md"));
    let store = CollabStore::open(&paths).unwrap();
    let records = recovery::list_recoveries(&store).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].reason, "deleted");
    assert!(records[0].text.contains("typed before the delete"));
}

/// A transaction that sets `Notes/Plan.md` to `text` and then waits for
/// `go.txt` before it ends, by committing or, with `fail`, by throwing.
fn held_transaction(
    paths: &VaultPaths,
    text: &str,
    fail: bool,
) -> std::thread::JoinHandle<Result<serde_json::Value, String>> {
    let paths = paths.clone();
    let source = format!(
        r#"vault.transaction(tx => {{
          tx.set("Notes/Plan.md", {text:?});
          const until = Date.now() + 60000;
          while (__vulcan_load("go.txt", null) == null && Date.now() < until) {{}}
          if ({fail}) throw new Error("rolled back");
        }})"#
    );
    std::thread::spawn(move || {
        crate::collab::moves::install_js_host();
        vulcan_core::evaluate_dataview_js_with_options(
            &paths,
            &source,
            None,
            vulcan_core::DataviewJsEvalOptions {
                sandbox: Some(vulcan_core::JsRuntimeSandbox::Fs),
                mutation_committer: Some(crate::mdbase::mdbase_js_mutation_committer(
                    &paths,
                    None,
                    vulcan_core::Verbosity::Quiet,
                )),
                ..vulcan_core::DataviewJsEvalOptions::default()
            },
        )
        .map(|result| result.value.unwrap_or_default())
        .map_err(|error| error.to_string())
    })
}

#[test]
fn a_script_transaction_holds_a_co_edited_note_until_it_commits() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(&service, &paths, "Notes/Plan.md", anyone("alice"), 1).unwrap();
    alice.type_text("typed before the script\n");
    let script = held_transaction(&paths, "# Plan\ntyped before the script\nscripted\n", false);
    // The editors' unsaved text landed before the transaction read the note.
    wait_for("the transaction's write", || {
        file(&paths, "Notes/Plan.md").is_some_and(|text| text.contains("scripted"))
    });
    // A person types meanwhile: the held document neither takes up the
    // uncommitted text nor writes over it.
    alice.type_text("typed during the script\n");
    alice.pump(Duration::from_millis(400));
    assert!(!alice.client.content().contains("scripted"));
    assert_eq!(
        file(&paths, "Notes/Plan.md").as_deref(),
        Some("# Plan\ntyped before the script\nscripted\n")
    );
    fs::write(paths.vault_root().join("go.txt"), "go").unwrap();
    script.join().unwrap().unwrap();
    // The commit merges with what the person typed, and both reach the file.
    alice.pump_until("the commit", |alice| {
        alice.client.content().contains("scripted")
    });
    wait_for("the merged flush", || {
        file(&paths, "Notes/Plan.md").is_some_and(|text| {
            text.contains("typed before the script\n")
                && text.contains("scripted\n")
                && text.contains("typed during the script\n")
        })
    });
    alice.pump_until("the same text", |alice| {
        file(&paths, "Notes/Plan.md").as_deref() == Some(alice.client.content().as_str())
    });
}

#[test]
fn a_rolled_back_script_transaction_leaves_a_co_edited_note_as_its_editors_have_it() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(&service, &paths, "Notes/Plan.md", anyone("alice"), 1).unwrap();
    alice.type_text("typed before the script\n");
    let script = held_transaction(&paths, "# Plan\nscripted\n", true);
    wait_for("the transaction's write", || {
        file(&paths, "Notes/Plan.md").is_some_and(|text| text.contains("scripted"))
    });
    alice.type_text("typed during the script\n");
    fs::write(paths.vault_root().join("go.txt"), "go").unwrap();
    let error = script.join().unwrap().unwrap_err();
    assert!(error.contains("rolled back"), "{error}");
    wait_for("the flush after the hold", || {
        file(&paths, "Notes/Plan.md").as_deref()
            == Some("# Plan\ntyped before the script\ntyped during the script\n")
    });
    alice.pump(Duration::from_millis(200));
    assert_eq!(
        alice.client.content(),
        "# Plan\ntyped before the script\ntyped during the script\n",
        "the uncommitted text never reached the editors"
    );
}

#[test]
fn a_script_transaction_that_writes_and_deletes_co_edited_notes_holds_the_kept_one() {
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(&service, &paths, "Notes/Plan.md", anyone("alice"), 1).unwrap();
    let mut bob = Tab::join(&service, &paths, "Notes/Other.md", anyone("bob"), 2).unwrap();
    alice.type_text("typed before the delete\n");
    bob.type_text("typed before the write\n");
    run_js(
        &paths,
        r##"vault.transaction(tx => {
          tx.set("Notes/Other.md", "# Other\ntyped before the write\nscripted\n");
          tx.set("Notes/Plan.md", "# Plan\nreplaced\n");
          host.exec(["rm", "Notes/Plan.md"]);
        })"##,
        vulcan_core::JsRuntimeSandbox::Fs,
        true,
    );
    alice.pump_until("the closing", |alice| alice.client.closing.is_some());
    assert_eq!(alice.client.closing, Some((CloseReason::Deleted, false)));
    assert!(file(&paths, "Notes/Plan.md").is_none());
    let store = CollabStore::open(&paths).unwrap();
    let records = recovery::list_recoveries(&store).unwrap();
    assert_eq!(records.len(), 1);
    assert!(records[0].text.contains("typed before the delete"));
    // The kept note took the commit up as an outside write and stays open.
    bob.pump_until("the commit", |bob| {
        bob.client.content().contains("scripted")
    });
    assert_eq!(
        bob.client.content(),
        "# Other\ntyped before the write\nscripted\n"
    );
    assert!(bob.client.closing.is_none());
    bob.type_text("after the script\n");
    wait_for("the flush after the hold", || {
        file(&paths, "Notes/Other.md").as_deref()
            == Some("# Other\ntyped before the write\nscripted\nafter the script\n")
    });
}

#[test]
fn an_editor_s_own_rename_carries_open_co_editors_along() {
    use crate::editor::{EditorMove, EditorSession};
    let (_dir, paths) = vault("");
    let service = CollabService::new("app", 16);
    let mut alice = Tab::join(&service, &paths, "Notes/Plan.md", anyone("alice"), 1).unwrap();
    alice.type_text("typed before the editor's rename\n");
    let session = EditorSession::new(paths.clone(), vulcan_core::editor::PositionEncoding::Utf16);
    let renames = [
        EditorMove {
            from: "Notes/Plan.md".to_string(),
            to: "Notes/Renamed.md".to_string(),
        },
        EditorMove {
            from: "Notes/diagram.png".to_string(),
            to: "Notes/figure.png".to_string(),
        },
    ];
    // The note flushes before the rewrites are planned from disk.
    let guards = session.prepare_client_renames(&renames).unwrap();
    assert_eq!(guards.len(), 1, "one guard per Markdown rename");
    assert_eq!(
        file(&paths, "Notes/Plan.md").as_deref(),
        Some("# Plan\ntyped before the editor's rename\n")
    );
    assert_eq!(session.plan_client_renames(&renames).unwrap().len(), 1);
    // The editor renames the file; the server finishes the guard when it
    // reports the rename, or looks on disk when it never does.
    fs::rename(
        paths.vault_root().join("Notes/Plan.md"),
        paths.vault_root().join("Notes/Renamed.md"),
    )
    .unwrap();
    for guard in guards {
        guard.finish_as_found(&paths, "Notes/Plan.md", "Notes/Renamed.md");
    }
    alice.pump_until("the new path", |alice| {
        alice.client.path.as_deref() == Some("Notes/Renamed.md")
    });
    assert!(sessions::is_held(&paths, "Notes/Renamed.md"));
    alice.type_text("after the rename\n");
    wait_for("the flush at the new path", || {
        file(&paths, "Notes/Renamed.md").as_deref()
            == Some("# Plan\ntyped before the editor's rename\nafter the rename\n")
    });

    // A rename the editor did not carry out leaves the editors in place.
    let renames = [EditorMove {
        from: "Notes/Renamed.md".to_string(),
        to: "Notes/Abandoned.md".to_string(),
    }];
    for guard in session.prepare_client_renames(&renames).unwrap() {
        guard.finish_as_found(&paths, "Notes/Renamed.md", "Notes/Abandoned.md");
    }
    alice.type_text("still here\n");
    wait_for("the flush at the same path", || {
        file(&paths, "Notes/Renamed.md").is_some_and(|text| text.ends_with("still here\n"))
    });
    assert_eq!(alice.client.path.as_deref(), Some("Notes/Renamed.md"));
}

#[test]
fn a_note_removed_from_outside_orphans_its_document_and_keeps_the_text() {
    // Git sync, Syncthing or a shell: no workflow to ask the editors first.
    let (_dir, paths) = vault("");
    // The design's quiet and ten-second rename grace made the test slow,
    // and left its fifteen-second wait for the orphan tight under load.
    let service = CollabService::tuned("app", 16, |settings| {
        settings.quiet = Duration::from_millis(200);
        settings.rename_grace = Duration::from_millis(500);
        settings.rename_search_every = Duration::from_millis(100);
    });
    let mut alice = Tab::join(&service, &paths, "Notes/Plan.md", anyone("alice"), 1).unwrap();
    alice.type_text("typed before it went\n");
    wait_for("the flush", || {
        file(&paths, "Notes/Plan.md").as_deref() == Some("# Plan\ntyped before it went\n")
    });
    let epoch = alice.client.epoch.clone().unwrap();
    fs::remove_file(paths.vault_root().join("Notes/Plan.md")).unwrap();
    alice.pump_until("the orphan", |alice| {
        alice.client.reason.as_deref() == Some("orphaned")
    });
    assert_eq!(alice.client.mode, Some(Mode::Read));
    assert!(alice.closed.is_none(), "the editors stay, reading");
    assert!(alice.client.statuses.last().is_some_and(
        |(_, error)| error.as_deref() == Some("the note was moved or deleted outside Vulcan")
    ));
    // Nothing recreates the file; the epoch stays live with its log.
    alice.pump(Duration::from_millis(600));
    assert!(file(&paths, "Notes/Plan.md").is_none());
    let store = CollabStore::open(&paths).unwrap();
    let index = store.index().unwrap();
    assert_eq!(index.paths["Notes/Plan.md"].epoch, epoch);
    assert_eq!(index.paths["Notes/Plan.md"].state, EpochState::Live);
    assert!(store.log_path(&epoch).exists());
    assert!(recovery::list_recoveries(&store).unwrap().is_empty());
}
