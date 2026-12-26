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
        tab.pump(Duration::from_millis(300));
        Ok(tab)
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
        self.pump(Duration::from_millis(100));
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
    assert!(!sessions::is_held(&paths, "Notes/Other.md"));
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
        Duration::from_secs(10),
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
    assert!(
        sessions::request_flush_rekey(&paths, "Notes/Plan.md", None, Duration::from_secs(10))
            .unwrap()
            .is_none()
    );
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
    .unwrap();
    assert!(deleted.deleted);
    alice.pump_until("the closing", |alice| alice.client.closing.is_some());
    assert_eq!(alice.client.closing, Some((CloseReason::Deleted, false)));
    assert!(file(&paths, "Notes/Renamed.md").is_none());
    let store = CollabStore::open(&paths).unwrap();
    let records = recovery::list_recoveries(&store).unwrap();
    assert_eq!(records.len(), 1);
    assert!(records[0].text.contains("typed before the delete"));
}
