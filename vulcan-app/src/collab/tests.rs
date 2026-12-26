//! `CollabHost` driven with a fake clock, a fake file and simulated clients
//! that behave like Vulcan's provider (design §13).

use super::doc::{denormalize, file_hash, normalize, FileStyle, ROOT};
use super::host::{
    Access, CollabAuthority, CollabHost, ConnId, FileStat, FlushJob, FlushRequest, HostParams,
    JoinError, NoteFile, Output, Principal,
};
use super::log::CollabStore;
use super::protocol::{self, CloseReason, Incoming, Mode, Settled, VulcanMessage};
use super::CollabSettings;
use crate::AppError;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use yrs::updates::decoder::Decode;
use yrs::{
    ClientID, Doc, GetString, OffsetKind, Options, ReadTxn, Text, TextRef, Transact, Update,
};

// ---------------------------------------------------------------- fakes

#[derive(Default)]
pub(super) struct FileState {
    pub(super) bytes: Option<Vec<u8>>,
    pub(super) mtime: u64,
    /// Appended by every write that lacks it, as an mdbase rule would.
    pub(super) stamp: Option<String>,
    pub(super) refuse: Option<String>,
    pub(super) after_error: Option<String>,
    /// Rewrites the file just before every flush writes (a writer that
    /// never stops).
    pub(super) interfere: bool,
    pub(super) writes: Vec<FlushRequest>,
    pub(super) after: Vec<bool>,
}

#[derive(Default)]
pub(super) struct FakeFile(pub(super) Mutex<FileState>);

impl FakeFile {
    pub(super) fn new(text: &str) -> Arc<Self> {
        let file = Self::default();
        file.0.lock().unwrap().bytes = Some(text.as_bytes().to_vec());
        Arc::new(file)
    }

    pub(super) fn state(&self) -> std::sync::MutexGuard<'_, FileState> {
        self.0.lock().unwrap()
    }

    pub(super) fn text(&self) -> String {
        String::from_utf8(self.state().bytes.clone().unwrap()).unwrap()
    }

    /// Someone else writes the file (a new mtime).
    pub(super) fn outside_write(&self, text: &str) {
        let mut state = self.state();
        state.bytes = Some(text.as_bytes().to_vec());
        state.mtime += 1;
    }

    /// A write that keeps size and mtime, as `rsync -t` can.
    pub(super) fn sneaky_write(&self, text: &str) {
        let mut state = self.state();
        assert_eq!(state.bytes.as_ref().unwrap().len(), text.len());
        state.bytes = Some(text.as_bytes().to_vec());
    }
}

impl NoteFile for FakeFile {
    fn stat(&self) -> std::io::Result<Option<FileStat>> {
        let state = self.state();
        Ok(state.bytes.as_ref().map(|bytes| FileStat {
            len: bytes.len() as u64,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(state.mtime)),
        }))
    }

    fn read(&self) -> std::io::Result<Option<Vec<u8>>> {
        Ok(self.state().bytes.clone())
    }

    fn write(&self, request: &FlushRequest) -> Result<String, AppError> {
        let mut state = self.state();
        state.writes.push(request.clone());
        if state.interfere {
            let mut bytes = state.bytes.clone().unwrap();
            bytes.extend_from_slice(b"x");
            state.bytes = Some(bytes);
            state.mtime += 1;
        }
        if let Some(reason) = &state.refuse {
            return Err(AppError::operation(reason.clone()));
        }
        let current = state
            .bytes
            .clone()
            .ok_or_else(|| AppError::operation("gone"))?;
        if file_hash(&current) != request.expected_hash {
            return Err(AppError::operation_with_code("stale_content", "changed"));
        }
        let mut written = request.text.clone().unwrap();
        if let Some(stamp) = &state.stamp {
            if !written.contains(stamp.as_str()) {
                written.push_str(stamp);
            }
        }
        state.bytes = Some(written.as_bytes().to_vec());
        state.mtime += 1;
        Ok(written)
    }

    fn after_write(&self, request: &FlushRequest) -> Option<String> {
        let mut state = self.state();
        state.after.push(request.commit);
        state.after_error.clone()
    }
}

#[derive(Clone, Default)]
pub(super) struct FakeAuthority {
    pub(super) access: Arc<Mutex<HashMap<String, Access>>>,
}

impl FakeAuthority {
    pub(super) fn set(&self, key: &str, access: Access) {
        self.access.lock().unwrap().insert(key.to_string(), access);
    }
}

impl CollabAuthority for FakeAuthority {
    /// `guest:*` principals may not see notes tagged `#private`.
    fn access(&self, principal: &Principal, _path: &str, text: &str) -> Access {
        let access = self
            .access
            .lock()
            .unwrap()
            .get(&principal.key)
            .copied()
            .unwrap_or(Access::Write);
        if self.depends_on_content(principal) && text.contains("#private") {
            return Access::None;
        }
        access
    }

    fn depends_on_content(&self, principal: &Principal) -> bool {
        principal.key.starts_with("guest:")
    }
}

pub(super) fn person(key: &str) -> Principal {
    Principal {
        key: key.to_string(),
        name: key.split(':').nth(1).unwrap_or(key).to_string(),
        profile: None,
        grant: None,
    }
}

// ------------------------------------------------------- simulated client

/// A browser tab running Vulcan's provider: `hello` first, the epoch gate,
/// sync, and local edits held back until it answered the server's sync
/// step 1 (before that, an edit could reach the server ahead of the offline
/// edits its step 2 carries, and the server refuses updates with gaps).
pub(super) struct Client {
    pub(super) doc: Doc,
    pub(super) text: TextRef,
    pub(super) epoch: Option<String>,
    pub(super) settled: Option<Settled>,
    /// Answered the server's sync step 1 on this connection.
    pub(super) ready: bool,
    /// Received the server's sync step 2 on this connection: the copy
    /// holds the server's text (the browser provider's `synced`).
    pub(super) synced: bool,
    pub(super) mode: Option<Mode>,
    pub(super) reason: Option<String>,
    pub(super) acks: BTreeMap<String, u32>,
    pub(super) statuses: Vec<(bool, Option<String>)>,
    pub(super) closing: Option<(CloseReason, bool)>,
    /// The last `hello`'s `flushed`.
    pub(super) flushed: Option<bool>,
    /// The last `hello`'s path.
    pub(super) path: Option<String>,
    /// Every frame kind received, in order (for ordering checks).
    pub(super) log: Vec<String>,
    pub(super) presence: usize,
}

impl Client {
    pub(super) fn new(client_id: u64) -> Self {
        let mut options = Options::with_client_id(ClientID::new(client_id));
        options.offset_kind = OffsetKind::Utf16;
        let doc = Doc::with_options(options);
        let text = doc.get_or_insert_text(ROOT);
        Self {
            doc,
            text,
            epoch: None,
            settled: None,
            ready: false,
            synced: false,
            mode: None,
            reason: None,
            acks: BTreeMap::new(),
            statuses: Vec::new(),
            closing: None,
            flushed: None,
            path: None,
            log: Vec::new(),
            presence: 0,
        }
    }

    pub(super) fn content(&self) -> String {
        self.text.get_string(&self.doc.transact())
    }

    pub(super) fn syncs(&self) -> bool {
        self.settled.is_some_and(Settled::syncs)
    }

    pub(super) fn may_send(&self) -> bool {
        self.ready && self.syncs() && self.mode == Some(Mode::Edit)
    }

    /// A new connection: the gate closes until its `hello`.
    pub(super) fn reconnecting(&mut self) {
        self.settled = None;
        self.ready = false;
        self.synced = false;
    }

    /// Handles a server frame; returns the frames it answers with.
    pub(super) fn receive(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        let mut replies = Vec::new();
        match protocol::decode(frame).expect("the server sends valid frames") {
            Incoming::Vulcan(VulcanMessage::Hello {
                epoch,
                mode,
                settled,
                reason,
                flushed,
                path,
                ..
            }) => {
                self.log.push("hello".into());
                self.flushed = flushed;
                self.path = Some(path);
                let first = self.settled.is_none();
                self.epoch = Some(epoch);
                self.settled = Some(settled);
                self.mode = Some(mode);
                self.reason = reason;
                if first && settled.syncs() {
                    replies.push(protocol::sync_step1(&self.doc.transact().state_vector()));
                    // y-codemirror publishes the local cursor on connect.
                    let own = self.doc.client_id().get();
                    replies.push(protocol::awareness_frame(&super::awareness::encode(&[
                        super::awareness::Entry {
                            client: own,
                            clock: 0,
                            json: r#"{"cursor":null}"#.into(),
                        },
                    ])));
                }
            }
            Incoming::SyncStep1(vector) if self.syncs() => {
                self.log.push("step1".into());
                if self.mode == Some(Mode::Edit) {
                    let diff = self.doc.transact().encode_diff_v1(&vector);
                    replies.push(protocol::sync_step2(&diff));
                }
                self.ready = true;
            }
            Incoming::SyncStep2(update) if self.syncs() => {
                self.log.push("update".into());
                self.apply(update);
                self.synced = true;
            }
            Incoming::Update(update) if self.syncs() => {
                self.log.push("update".into());
                self.apply(update);
            }
            Incoming::Awareness(_) => self.presence += 1,
            Incoming::Vulcan(VulcanMessage::Ack { clocks }) => self.acks = clocks,
            Incoming::Vulcan(VulcanMessage::Status { saved, error, .. }) => {
                self.statuses.push((saved, error));
            }
            Incoming::Vulcan(VulcanMessage::Ping) => {
                replies.push(protocol::vulcan_frame(&VulcanMessage::Pong));
            }
            Incoming::Vulcan(VulcanMessage::Closing { reason, retry }) => {
                self.log.push("closing".into());
                self.closing = Some((reason, retry));
            }
            other => panic!("unexpected frame for the client: {other:?}"),
        }
        replies
    }

    fn apply(&mut self, update: &[u8]) {
        self.doc
            .transact_mut()
            .apply_update(Update::decode_v1(update).unwrap())
            .unwrap();
    }

    /// Edits locally; returns the update frame when the gate lets it out.
    pub(super) fn edit(
        &mut self,
        change: impl FnOnce(&TextRef, &mut yrs::TransactionMut<'_>),
    ) -> Option<Vec<u8>> {
        let update = {
            let mut txn = self.doc.transact_mut();
            change(&self.text, &mut txn);
            txn.encode_update_v1()
        };
        self.may_send().then(|| protocol::sync_update(&update))
    }

    pub(super) fn insert(&mut self, position: u32, text: &str) -> Option<Vec<u8>> {
        self.edit(|root, txn| root.insert(txn, position, text))
    }

    pub(super) fn append(&mut self, text: &str) -> Option<Vec<u8>> {
        let length = u32::try_from(self.content().encode_utf16().count()).unwrap();
        self.insert(length, text)
    }

    /// Every local update acknowledged.
    pub(super) fn all_acked(&self) -> bool {
        let vector = self.doc.transact().state_vector();
        let own = self.doc.client_id();
        let clock = vector.get(&own);
        clock == 0 || self.acks.get(&own.get().to_string()) == Some(&clock)
    }
}

// --------------------------------------------------------------- harness

pub(super) struct Harness {
    pub(super) host: CollabHost,
    pub(super) file: Arc<FakeFile>,
    pub(super) authority: FakeAuthority,
    pub(super) start: Instant,
    pub(super) now: Instant,
    pub(super) clients: BTreeMap<ConnId, Client>,
    pub(super) to_client: VecDeque<(ConnId, Vec<u8>)>,
    pub(super) to_server: VecDeque<(ConnId, Vec<u8>)>,
    pub(super) jobs: VecDeque<FlushJob>,
    /// Run flushes as soon as they are handed out.
    pub(super) auto_flush: bool,
    pub(super) closed: Vec<(ConnId, CloseReason)>,
    pub(super) next_conn: ConnId,
    /// The settings the host runs with, for a restart.
    pub(super) host_settings: CollabSettings,
}

impl Harness {
    pub(super) fn new(text: &str) -> Self {
        Self::with_settings(text, CollabSettings::default())
    }

    pub(super) fn with_settings(text: &str, settings: CollabSettings) -> Self {
        Self::with_store(text, settings, None)
    }

    /// A harness whose host keeps its update log in `store`.
    pub(super) fn with_store(
        text: &str,
        settings: CollabSettings,
        store: Option<CollabStore>,
    ) -> Self {
        let file = FakeFile::new(text);
        let authority = FakeAuthority::default();
        let start = Instant::now();
        let mut params = params(&file, &authority, settings.clone(), start, store);
        params.bytes = text.as_bytes().to_vec();
        let host = CollabHost::new(params).unwrap();
        let mut harness = Self::around(host, file, authority, start);
        harness.host_settings = settings;
        harness
    }

    /// A harness around a host made elsewhere (a recovered one).
    pub(super) fn around(
        host: CollabHost,
        file: Arc<FakeFile>,
        authority: FakeAuthority,
        start: Instant,
    ) -> Self {
        Self {
            host,
            file,
            authority,
            start,
            now: start,
            clients: BTreeMap::new(),
            to_client: VecDeque::new(),
            to_server: VecDeque::new(),
            jobs: VecDeque::new(),
            auto_flush: true,
            closed: Vec::new(),
            next_conn: 1,
            host_settings: CollabSettings::default(),
        }
    }

    /// A client joining (or resuming) with its own document; returns the
    /// connection.
    pub(super) fn rejoin(&mut self, name: &str, mut client: Client) -> ConnId {
        let conn = self.next_conn;
        self.next_conn += 1;
        let epoch = client.epoch.clone();
        client.reconnecting();
        let outputs = self
            .host
            .join(
                conn,
                person(&format!("human:{name}")),
                epoch.as_deref(),
                self.now,
            )
            .unwrap();
        self.clients.insert(conn, client);
        self.take(outputs);
        self.pump();
        conn
    }

    pub(super) fn elapsed_ms(&self) -> u128 {
        self.now.duration_since(self.start).as_millis()
    }

    pub(super) fn take(&mut self, outputs: Vec<Output>) {
        for output in outputs {
            match output {
                Output::Send { to, frame } => self.to_client.push_back((to, frame)),
                Output::Close { to, reason } => self.closed.push((to, reason)),
                Output::Flush(job) => self.jobs.push_back(job),
            }
        }
    }

    /// Delivers everything both ways and runs flushes when automatic.
    pub(super) fn pump(&mut self) {
        loop {
            if let Some((to, frame)) = self.to_client.pop_front() {
                if let Some(client) = self.clients.get_mut(&to) {
                    for reply in client.receive(&frame) {
                        self.to_server.push_back((to, reply));
                    }
                }
                if self.closed.iter().any(|(id, _)| *id == to) {
                    self.drop_queues(to);
                }
                continue;
            }
            if let Some((from, frame)) = self.to_server.pop_front() {
                let outputs = self.host.on_frame(from, &frame, self.now);
                self.take(outputs);
                continue;
            }
            if self.auto_flush {
                if let Some(job) = self.jobs.pop_front() {
                    let outcome = job.run();
                    let outputs = self.host.on_flush_done(outcome, self.now);
                    self.take(outputs);
                    continue;
                }
            }
            break;
        }
    }

    pub(super) fn drop_queues(&mut self, conn: ConnId) {
        // A closed socket delivers nothing more either way.
        let closing_sent = self
            .clients
            .get(&conn)
            .is_some_and(|client| client.closing.is_some());
        if closing_sent || self.closed.iter().any(|(id, _)| *id == conn) {
            self.to_server.retain(|(id, _)| *id != conn);
        }
    }

    pub(super) fn join_as(
        &mut self,
        principal: Principal,
        client_id: u64,
        epoch: Option<&str>,
    ) -> Result<ConnId, JoinError> {
        let conn = self.next_conn;
        self.next_conn += 1;
        let outputs = self.host.join(conn, principal, epoch, self.now)?;
        self.clients.insert(conn, Client::new(client_id));
        self.take(outputs);
        self.pump();
        Ok(conn)
    }

    pub(super) fn join(&mut self, name: &str, client_id: u64) -> ConnId {
        self.join_as(person(&format!("human:{name}")), client_id, None)
            .unwrap()
    }

    pub(super) fn send(&mut self, conn: ConnId, frame: Option<Vec<u8>>) {
        if let Some(frame) = frame {
            self.to_server.push_back((conn, frame));
        }
        self.pump();
    }

    pub(super) fn type_text(&mut self, conn: ConnId, text: &str) {
        let frame = self.clients.get_mut(&conn).unwrap().append(text);
        self.send(conn, frame);
    }

    /// The socket closes; nothing else is delivered.
    pub(super) fn disconnect(&mut self, conn: ConnId) -> Client {
        let outputs = self.host.disconnect(conn, self.now);
        self.to_client.retain(|(id, _)| *id != conn);
        self.to_server.retain(|(id, _)| *id != conn);
        self.take(outputs);
        self.clients.remove(&conn).unwrap()
    }

    pub(super) fn leave(&mut self, conn: ConnId) -> Client {
        let client = self.disconnect(conn);
        self.pump();
        client
    }

    /// Advances the clock in ticks of `step` up to `ms` later.
    pub(super) fn advance_by(&mut self, ms: u64, step: u64) {
        let target = self.now + Duration::from_millis(ms);
        while self.now < target {
            self.now = (self.now + Duration::from_millis(step)).min(target);
            let outputs = self.host.tick(self.now);
            self.take(outputs);
            self.pump();
        }
    }

    pub(super) fn advance(&mut self, ms: u64) {
        self.advance_by(ms, 250);
    }

    pub(super) fn writes(&self) -> usize {
        self.file.state().writes.len()
    }

    pub(super) fn client(&self, conn: ConnId) -> &Client {
        &self.clients[&conn]
    }

    /// File, document and every open client hold the same text.
    pub(super) fn assert_converged(&self) {
        let file = normalize(self.file.text().as_bytes()).unwrap().text;
        assert_eq!(self.host.text(), file, "document and file");
        assert_eq!(self.host.base(), file, "base and file");
        for (conn, client) in &self.clients {
            if client.syncs() {
                assert_eq!(client.content(), file, "client {conn}");
            }
        }
    }
}

/// Host parameters over a fake file at `Plan.md`; `bytes` stays empty.
pub(super) fn params(
    file: &Arc<FakeFile>,
    authority: &FakeAuthority,
    settings: CollabSettings,
    now: Instant,
    store: Option<CollabStore>,
) -> HostParams {
    HostParams {
        path: "Plan.md".into(),
        bytes: Vec::new(),
        file: Arc::clone(file) as Arc<dyn NoteFile>,
        authority: Box::new(authority.clone()),
        settings,
        now,
        store,
    }
}

pub(super) fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

// ----------------------------------------------------------------- tests

#[test]
fn the_quiet_period_flushes_two_seconds_after_the_last_change() {
    let mut harness = Harness::new("# Plan\n");
    let alice = harness.join("alice", 101);
    assert_eq!(harness.client(alice).content(), "# Plan\n");
    harness.type_text(alice, "one\n");
    harness.advance(1750);
    assert_eq!(harness.writes(), 0, "not yet quiet");
    harness.advance(500);
    assert_eq!(harness.writes(), 1);
    assert_eq!(harness.file.text(), "# Plan\none\n");
    let request = harness.file.state().writes[0].clone();
    assert!(!request.commit, "an intermediate flush does not commit");
    assert_eq!(request.principal.key, "human:alice");
    assert_eq!(request.expected_hash, file_hash(b"# Plan\n"));
    assert!(harness.client(alice).statuses.last().unwrap().0, "saved");
    assert!(harness.client(alice).all_acked());
    harness.advance(10_000);
    assert_eq!(harness.writes(), 1, "nothing more to flush");
    harness.assert_converged();
}

#[test]
fn continuous_typing_flushes_at_most_thirty_seconds_after_the_first_change() {
    let mut harness = Harness::new("");
    let alice = harness.join("alice", 101);
    for second in 0..31 {
        harness.type_text(alice, &format!("{second} "));
        harness.advance(1000);
    }
    assert_eq!(harness.writes(), 1, "the 30 s flush while typing went on");
    assert!(harness.elapsed_ms() >= 30_000);
}

#[test]
fn the_last_leave_flushes_with_commit_after_the_grace() {
    // A long quiet period, so the leave is what makes the flush due.
    let settings = CollabSettings {
        quiet: Duration::from_secs(20),
        ..CollabSettings::default()
    };
    let mut harness = Harness::with_settings("a\n", settings);
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.leave(alice);
    harness.advance(4750);
    assert_eq!(harness.writes(), 0, "the grace absorbs a reconnect");
    harness.advance(500);
    assert_eq!(harness.writes(), 1);
    assert_eq!(
        harness.file.state().after,
        [true],
        "the commit-bearing flush"
    );
    assert_eq!(harness.file.text(), "a\nb\n");
    harness.advance(30_000);
    assert_eq!(harness.writes(), 1);
}

#[test]
fn a_reconnect_within_the_grace_cancels_the_last_leave_flush() {
    let settings = CollabSettings {
        quiet: Duration::from_secs(20),
        ..CollabSettings::default()
    };
    let mut harness = Harness::with_settings("a\n", settings);
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.leave(alice);
    harness.advance(3000);
    let _again = harness.join("alice", 101);
    harness.advance(5000);
    assert_eq!(harness.writes(), 0);
}

#[test]
fn leaving_after_an_intermediate_flush_commits_without_writing_again() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.advance(2250);
    harness.leave(alice);
    harness.advance(6000);
    assert_eq!(harness.writes(), 1, "nothing new to write");
    assert_eq!(harness.file.state().after, [false, true], "but a commit");
}

#[test]
fn the_hosts_own_flush_is_never_taken_for_an_outside_write() {
    // Review A1: the write lands while the flush has not reported back, and
    // detection keeps polling meanwhile.
    let mut harness = Harness::new("ab\n");
    harness.auto_flush = false;
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "X\n");
    harness.advance(2250);
    let job = harness.jobs.pop_front().expect("a flush is due");
    let outcome = job.run();
    assert_eq!(harness.file.text(), "ab\nX\n");
    // Ticks while the outcome is still on its way.
    harness.advance(5000);
    assert!(harness.jobs.is_empty(), "one flush at a time");
    assert_eq!(harness.host.text(), "ab\nX\n");
    let outputs = harness.host.on_flush_done(outcome, harness.now);
    harness.take(outputs);
    harness.pump();
    harness.advance(5000);
    assert_eq!(count(harness.host.text(), "X"), 1);
    assert!(harness.jobs.is_empty());
    harness.assert_converged();
}

#[test]
fn text_an_mdbase_rule_adds_flows_back_once() {
    // Review A3: `W != T`; a later reread must not merge it again.
    let mut harness = Harness::new("a\n");
    harness.file.state().stamp = Some("stamp: 1\n".into());
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.advance(2250);
    assert_eq!(harness.file.text(), "a\nb\nstamp: 1\n");
    assert_eq!(harness.host.text(), "a\nb\nstamp: 1\n");
    harness.advance(10_000);
    assert_eq!(count(harness.host.text(), "stamp"), 1);
    assert_eq!(harness.writes(), 1, "the stamped text is already on disk");
    harness.assert_converged();
}

#[test]
fn stale_flushes_merge_retry_and_back_off() {
    let mut harness = Harness::new("a\n");
    harness.file.state().interfere = true;
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.advance(2000);
    // The first attempt (at 2 s) and three immediate retries.
    assert_eq!(harness.writes(), 4);
    let error = harness.client(alice).statuses.last().unwrap().1.clone();
    assert_eq!(error.as_deref(), Some("the file keeps changing"));
    harness.advance(750);
    assert_eq!(harness.writes(), 4, "backing off");
    harness.advance(250);
    assert_eq!(harness.writes(), 5, "1 s later");
    harness.advance(1750);
    assert_eq!(harness.writes(), 5);
    harness.advance(250);
    assert_eq!(harness.writes(), 6, "2 s later");
    // Every interfering write was merged, none lost, none doubled.
    harness.file.state().interfere = false;
    harness.advance(5000);
    let text = harness.file.text();
    assert_eq!((count(&text, "x"), count(&text, "b")), (6, 1), "{text:?}");
    assert!(harness.client(alice).statuses.last().unwrap().1.is_none());
    harness.assert_converged();
}

#[test]
fn a_refused_flush_keeps_the_text_and_retries_on_change_or_after_a_minute() {
    let mut harness = Harness::new("a\n");
    harness.file.state().refuse = Some("mdbase: `status` is required".into());
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.advance(2250);
    assert_eq!(harness.writes(), 1);
    let (saved, error) = harness.client(alice).statuses.last().unwrap().clone();
    assert!(!saved);
    assert!(error.unwrap().contains("required"));
    assert_eq!(harness.host.text(), "a\nb\n");
    assert_eq!(harness.file.text(), "a\n");
    // Someone joining now is told at once, not at the next change.
    let bob = harness.join("bob", 102);
    let (saved, error) = harness.client(bob).statuses.first().unwrap().clone();
    assert!(!saved);
    assert!(error.unwrap().contains("required"));
    harness.leave(bob);
    harness.advance(30_000);
    assert_eq!(harness.writes(), 1, "no retry before a minute");
    harness.advance(30_000);
    assert_eq!(harness.writes(), 2, "retried after a minute");
    // The next change retries after the quiet period.
    harness.file.state().refuse = None;
    harness.type_text(alice, "c\n");
    harness.advance(2250);
    assert_eq!(harness.file.text(), "a\nb\nc\n");
    assert!(harness.client(alice).statuses.last().unwrap().0);
    harness.assert_converged();
}

#[test]
fn a_move_or_delete_retries_a_refused_flush_at_once() {
    let mut harness = Harness::new("a\n");
    harness.file.state().refuse = Some("Access is denied. (os error 5)".into());
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.advance(2250);
    assert_eq!(harness.writes(), 1);
    // What refused it went away; a move asks for a flush well before the
    // minute's retry, and gets one.
    harness.file.state().refuse = None;
    let outputs = harness.host.flush_now(harness.now);
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.file.text(), "a\nb\n");
    assert!(!harness.host.is_dirty());
    // So does a delete, winding the document down.
    harness.file.state().refuse = Some("Access is denied. (os error 5)".into());
    harness.type_text(alice, "c\n");
    harness.advance(2250);
    assert_eq!(harness.writes(), 3);
    harness.file.state().refuse = None;
    let outputs = harness
        .host
        .wind_down(CloseReason::Deleted, false, harness.now);
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.file.text(), "a\nb\nc\n");
    assert!(harness.host.settled());
}

#[test]
fn a_requested_flush_retries_a_refusal_from_a_second_until_the_requester_stops_waiting() {
    let mut harness = Harness::new("a\n");
    harness.file.state().refuse = Some("Access is denied. (os error 5)".into());
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.advance(2250);
    assert_eq!(harness.writes(), 1);
    // A move asks for a flush while the file is still refused: the retry
    // comes after a second, then two, four..., within the move's wait.
    let outputs = harness.host.flush_now(harness.now);
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.writes(), 2, "retried at once");
    for (wait, writes) in [(1000, 3), (2000, 4), (4000, 5)] {
        harness.advance_by(wait - 50, 50);
        assert_eq!(harness.writes(), writes - 1, "not before {wait} ms");
        harness.advance_by(50, 50);
        assert_eq!(harness.writes(), writes, "after {wait} ms");
    }
    // The move gave up: the next refusal waits a minute again.
    harness.host.release_flush();
    harness.advance(8000);
    assert_eq!(harness.writes(), 6, "the retry already due");
    harness.advance(59_000);
    assert_eq!(harness.writes(), 6, "a minute apart again");
    harness.advance(1000);
    assert_eq!(harness.writes(), 7);
    // A later request starts from a second again.
    let outputs = harness.host.flush_now(harness.now);
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.writes(), 8);
    harness.file.state().refuse = None;
    harness.advance(1000);
    assert_eq!(harness.file.text(), "a\nb\n");
    assert!(!harness.host.is_dirty());
}

#[test]
fn winding_down_retries_a_refused_flush_from_a_second_up_to_a_minute() {
    let mut harness = Harness::new("a\n");
    harness.file.state().refuse = Some("Access is denied. (os error 5)".into());
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.advance(2250);
    assert_eq!(harness.writes(), 1);
    // A stop winds the document down while the file is still refused: the
    // retry comes after a second, then two, four..., not after a minute.
    let outputs = harness
        .host
        .wind_down(CloseReason::Revoked, false, harness.now);
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.writes(), 2, "retried at once");
    for (wait, writes) in [(1000, 3), (2000, 4), (4000, 5), (8000, 6)] {
        harness.advance_by(wait - 50, 50);
        assert_eq!(harness.writes(), writes - 1, "not before {wait} ms");
        harness.advance_by(50, 50);
        assert_eq!(harness.writes(), writes, "after {wait} ms");
    }
    harness.advance(16_000 + 32_000);
    assert_eq!(harness.writes(), 8);
    harness.advance(59_000);
    assert_eq!(harness.writes(), 8, "at most a minute apart");
    harness.advance(1000);
    assert_eq!(harness.writes(), 9);
    // What refused it went away: the next retry writes.
    harness.file.state().refuse = None;
    harness.advance(60_000);
    assert_eq!(harness.file.text(), "a\nb\n");
    assert!(harness.host.settled());
}

#[test]
fn a_failed_commit_after_the_write_keeps_the_base_at_what_was_written() {
    // Review A2: the write is the commit point.
    let mut harness = Harness::new("a\n");
    harness.file.state().after_error = Some("the commit failed: git said no".into());
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.advance(2250);
    assert_eq!(harness.file.text(), "a\nb\n");
    assert_eq!(harness.host.base(), "a\nb\n");
    assert!(!harness.host.is_dirty());
    assert!(harness
        .client(alice)
        .statuses
        .iter()
        .any(|(_, error)| error.as_deref() == Some("the commit failed: git said no")));
    harness.advance(10_000);
    assert_eq!(harness.writes(), 1);
    assert_eq!(count(harness.host.text(), "b"), 1);
}

#[test]
fn losing_the_write_grant_turns_editing_into_reading() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    harness.authority.set("human:alice", Access::Read);
    harness.advance(5000);
    assert_eq!(harness.host.mode(alice), Some(Mode::Read));
    assert_eq!(harness.client(alice).mode, Some(Mode::Read));
    // Updates from a reader are not applied (its provider would not send
    // them; a client that does is ignored).
    let frame = harness
        .clients
        .get_mut(&alice)
        .unwrap()
        .edit(|root, txn| root.insert(txn, 0, "z"));
    assert!(frame.is_none());
    let update = {
        let client = harness.clients.get_mut(&alice).unwrap();
        let mut txn = client.doc.transact_mut();
        client.text.insert(&mut txn, 0, "y");
        protocol::sync_update(&txn.encode_update_v1())
    };
    harness.send(alice, Some(update));
    assert_eq!(harness.host.text(), "a\n");
    // Losing read access closes the connection.
    harness.authority.set("human:alice", Access::None);
    harness.advance(5000);
    assert_eq!(
        harness.client(alice).closing,
        Some((CloseReason::Revoked, false))
    );
    assert!(harness.closed.contains(&(alice, CloseReason::Revoked)));
}

#[test]
fn a_tag_typed_in_the_live_frontmatter_closes_a_guest_before_the_broadcast() {
    // Review B9.
    let mut harness = Harness::new("---\ntags: []\n---\nbody\n");
    let alice = harness.join("alice", 101);
    let guest = harness.join_as(person("guest:bob"), 202, None).unwrap();
    assert_eq!(harness.host.mode(guest), Some(Mode::Edit));
    let before = harness.client(guest).log.len();
    let frame = harness
        .clients
        .get_mut(&alice)
        .unwrap()
        .insert(4, "#private ");
    harness.send(alice, frame);
    let guest_client = harness.client(guest);
    assert_eq!(guest_client.closing, Some((CloseReason::Revoked, false)));
    assert!(
        !guest_client.log[before..]
            .iter()
            .any(|kind| kind == "update"),
        "the guest never received the text that carried the tag: {:?}",
        &guest_client.log[before..]
    );
    assert!(!guest_client.content().contains("#private"));
    // A guest cannot join while the live document carries the tag.
    assert_eq!(
        harness
            .join_as(person("guest:carol"), 303, None)
            .unwrap_err(),
        JoinError::NotFound
    );
}

#[test]
fn outside_writes_merge_between_editor_updates() {
    let mut harness = Harness::new("one\n");
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "[a1]\n");
    harness.file.outside_write("[f1]\none\n");
    harness.advance(250);
    harness.type_text(alice, "[a2]\n");
    harness.advance(5000);
    for marker in ["[a1]", "[a2]", "[f1]", "one"] {
        assert_eq!(count(harness.host.text(), marker), 1, "{marker}");
    }
    harness.assert_converged();
}

#[test]
fn an_outside_write_during_a_flush_is_merged_and_the_flush_retried() {
    let mut harness = Harness::new("one\n");
    harness.auto_flush = false;
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "[a1]\n");
    harness.advance(2250);
    let job = harness.jobs.pop_front().unwrap();
    harness.file.outside_write("[f1]\none\n");
    let outcome = job.run();
    assert!(outcome.result.is_err(), "stale");
    let outputs = harness.host.on_flush_done(outcome, harness.now);
    harness.take(outputs);
    harness.auto_flush = true;
    harness.pump();
    harness.advance(3000);
    assert_eq!(harness.file.text(), "[f1]\none\n[a1]\n");
    harness.assert_converged();
}

#[test]
fn two_outside_writes_in_one_tick_merge_the_latest() {
    let mut harness = Harness::new("one\n");
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "[a1]\n");
    harness.file.outside_write("[f1]\none\n");
    harness.file.outside_write("[f1]\n[f2]\none\n");
    harness.advance(5000);
    for marker in ["[a1]", "[f1]", "[f2]"] {
        assert_eq!(count(harness.host.text(), marker), 1, "{marker}");
    }
    harness.assert_converged();
}

#[test]
fn a_same_size_same_mtime_write_is_seen_by_the_unconditional_hash() {
    let mut harness = Harness::new("abc\n");
    let alice = harness.join("alice", 101);
    harness.file.sneaky_write("abd\n");
    harness.advance(1750);
    assert_eq!(harness.host.text(), "abc\n", "the stat saw nothing");
    harness.advance(500);
    assert_eq!(harness.host.text(), "abd\n");
    assert_eq!(harness.client(alice).content(), "abd\n");
    harness.advance(5000);
    assert_eq!(harness.writes(), 0, "an outside write needs no flush");
}

#[test]
fn a_watcher_event_merges_at_once() {
    let mut harness = Harness::new("abc\n");
    let alice = harness.join("alice", 101);
    harness.file.outside_write("abc\nmore\n");
    let outputs = harness.host.on_file_event(harness.now);
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.client(alice).content(), "abc\nmore\n");
}

#[test]
fn the_epoch_gate_keeps_a_stale_history_out() {
    let mut harness = Harness::new("shared\n");
    let epoch = harness.host.epoch();
    // A client of an older epoch holding the same text plus its own edit.
    let stale = harness
        .join_as(
            person("human:alice"),
            101,
            Some("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        )
        .unwrap();
    let client = harness.client(stale);
    assert_eq!(client.settled, Some(Settled::Stale));
    assert_eq!(client.content(), "", "no sync on a stale connection");
    // Even a client that ignores the gate cannot merge its history.
    let update = {
        let client = harness.clients.get_mut(&stale).unwrap();
        let mut txn = client.doc.transact_mut();
        client.text.insert(&mut txn, 0, "shared\nmine\n");
        protocol::sync_update(&txn.encode_update_v1())
    };
    harness.send(stale, Some(update));
    assert_eq!(harness.host.text(), "shared\n");
    // A resuming client syncs as usual.
    let resumed = harness
        .join_as(person("human:bob"), 202, Some(&epoch))
        .unwrap();
    assert_eq!(harness.client(resumed).settled, Some(Settled::Resume));
    assert_eq!(harness.client(resumed).content(), "shared\n");
}

#[test]
fn a_client_that_reconnects_resumes_without_duplication() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    let mut client = harness.leave(alice);
    // Offline edits, then a resume with the epoch.
    let length = u32::try_from(client.content().len()).unwrap();
    let _ = client.insert(length, "offline\n");
    let epoch = client.epoch.clone().unwrap();
    let conn = harness.next_conn;
    harness.next_conn += 1;
    let outputs = harness
        .host
        .join(conn, person("human:alice"), Some(&epoch), harness.now)
        .unwrap();
    client.reconnecting();
    harness.clients.insert(conn, client);
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.host.text(), "a\nb\noffline\n");
    assert_eq!(harness.client(conn).content(), "a\nb\noffline\n");
    assert!(harness.client(conn).all_acked());
}

#[test]
fn an_update_under_another_connections_id_closes_the_sender() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    // Mallory forges an update under Alice's client id.
    let mallory = harness.join("mallory", 202);
    let forged = Client::new(101);
    forged
        .doc
        .transact_mut()
        .apply_update(Update::decode_v1(&harness.host.document().encode_state()).unwrap())
        .unwrap();
    let update = {
        let mut txn = forged.doc.transact_mut();
        forged.text.insert(&mut txn, 0, "forged ");
        protocol::sync_update(&txn.encode_update_v1())
    };
    harness.send(mallory, Some(update));
    assert_eq!(
        harness.client(mallory).closing,
        Some((CloseReason::InvalidUpdate, false))
    );
    assert_eq!(harness.host.text(), "a\nb\n");
    // Even after Alice leaves, her id stays hers.
    harness.leave(alice);
    let mallory = harness.join("mallory", 202);
    let update = {
        let mut txn = forged.doc.transact_mut();
        forged.text.insert(&mut txn, 0, "again ");
        protocol::sync_update(&txn.encode_update_v1())
    };
    harness.send(mallory, Some(update));
    assert_eq!(
        harness.client(mallory).closing,
        Some((CloseReason::InvalidUpdate, false))
    );
    assert!(!harness.host.text().contains("forged"));
}

#[test]
fn limits_refuse_joins_and_close_offenders() {
    let settings = CollabSettings {
        max_connections_per_document: 2,
        max_connections_per_principal: 1,
        max_note_bytes: 64,
        max_message_bytes: 512,
        updates_per_second: 5.0,
        ..CollabSettings::default()
    };
    let mut harness = Harness::with_settings("a\n", settings);
    let alice = harness.join("alice", 101);
    assert_eq!(
        harness
            .join_as(person("human:alice"), 102, None)
            .unwrap_err(),
        JoinError::Busy,
        "per person"
    );
    let bob = harness.join("bob", 202);
    assert_eq!(
        harness
            .join_as(person("human:carol"), 303, None)
            .unwrap_err(),
        JoinError::Busy,
        "per document"
    );
    // A message over the cap.
    harness.send(bob, Some(vec![0; 600]));
    assert_eq!(
        harness.client(bob).closing,
        Some((CloseReason::Limit, false))
    );
    // Text past the note cap is refused before it is applied.
    let frame = harness
        .clients
        .get_mut(&alice)
        .unwrap()
        .append(&"x".repeat(100));
    harness.send(alice, frame);
    assert_eq!(
        harness.client(alice).closing,
        Some((CloseReason::Limit, false))
    );
    assert_eq!(harness.host.text(), "a\n");
    // More updates than the rate allows over its burst.
    let carol = harness.join("carol", 303);
    for _ in 0..12 {
        let frame = harness.clients.get_mut(&carol).unwrap().append("y");
        harness.send(carol, frame);
    }
    assert_eq!(
        harness.client(carol).closing,
        Some((CloseReason::Limit, true))
    );
}

#[test]
fn notes_that_cannot_be_co_edited_are_refused() {
    let settings = CollabSettings {
        max_note_bytes: 4,
        ..CollabSettings::default()
    };
    for bytes in [b"\xff\xfe".to_vec(), b"too long".to_vec()] {
        let result = CollabHost::new(HostParams {
            path: "Plan.md".into(),
            bytes: bytes.clone(),
            file: FakeFile::new("") as Arc<dyn NoteFile>,
            authority: Box::new(FakeAuthority::default()),
            settings: settings.clone(),
            now: Instant::now(),
            store: None,
        });
        assert!(result.is_err(), "{bytes:?}");
    }
}

#[test]
fn presence_is_rewritten_echoed_and_removed_on_leave() {
    use super::awareness::{self, Entry};
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    let bob = harness.join("bob", 202);
    let seen = |harness: &Harness| (harness.client(alice).presence, harness.client(bob).presence);
    let before = seen(&harness);
    let frame = protocol::awareness_frame(&awareness::encode(&[Entry {
        client: 101,
        clock: 1,
        json: r#"{"cursor":{"anchor":1},"user":{"name":"Eve"}}"#.into(),
    }]));
    harness.send(alice, Some(frame));
    assert_eq!(
        seen(&harness),
        (before.0 + 1, before.1 + 1),
        "echoed and passed on"
    );
    // Entries for an id bound to someone else are dropped.
    let before = seen(&harness);
    let spoof = protocol::awareness_frame(&awareness::encode(&[Entry {
        client: 101,
        clock: 2,
        json: "{}".into(),
    }]));
    harness.send(bob, Some(spoof));
    assert_eq!(seen(&harness), before);
    // The name is the server's, not the one sent.
    let states = super::awareness::decode(&{
        let mut presence = super::awareness::Presence::default();
        presence.apply(vec![Entry {
            client: 1,
            clock: 0,
            json: super::awareness::rewrite(r#"{"user":{"name":"Eve"}}"#, "alice").unwrap(),
        }]);
        awareness::encode(&presence.all())
    })
    .unwrap();
    assert!(states[0].json.contains("\"alice\""));
    // A leaver's entries are removed for everyone at once.
    let before = harness.client(bob).presence;
    harness.leave(alice);
    assert_eq!(harness.client(bob).presence, before + 1);
}

#[test]
fn a_note_deleted_outside_vulcan_stops_flushing_and_turns_editors_read_only() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.file.state().bytes = None;
    harness.advance(250);
    // The rename grace: nothing is flushed, editors keep typing.
    assert_eq!(harness.host.blocked(), None);
    assert!(harness.host.rename_probe().is_some());
    assert_eq!(harness.client(alice).mode, Some(Mode::Edit));
    harness.advance(9_500);
    assert_eq!(harness.host.blocked(), None);
    assert_eq!(harness.writes(), 0);
    harness.advance(500);
    assert_eq!(harness.host.blocked(), Some("orphaned"));
    assert_eq!(harness.host.rename_probe(), None, "the grace is over");
    assert_eq!(harness.client(alice).mode, Some(Mode::Read));
    assert_eq!(harness.client(alice).reason.as_deref(), Some("orphaned"));
    harness.advance(10_000);
    assert_eq!(harness.writes(), 0);
    assert_eq!(harness.host.text(), "a\nb\n", "the text is kept");
}

#[test]
fn an_orphan_recreated_with_its_text_is_the_note_again() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.file.state().bytes = None;
    harness.advance(10_500);
    assert_eq!(harness.host.blocked(), Some("orphaned"));
    // Someone else's note at the old path is not adopted.
    harness.file.outside_write("other\n");
    harness.advance(1_000);
    assert_eq!(harness.host.blocked(), Some("orphaned"));
    assert_eq!(harness.host.text(), "a\nb\n");
    // "Recreate here": the note comes back with the document's text.
    harness.file.outside_write("a\nb\n");
    harness.advance(250);
    assert_eq!(harness.host.blocked(), None);
    assert_eq!(harness.client(alice).mode, Some(Mode::Edit));
    assert_eq!(harness.client(alice).reason, None);
    assert_eq!(harness.host.base(), "a\nb\n");
    // Editing and flushing resume, from the recreated file.
    let writes = harness.writes();
    harness.type_text(alice, "c\n");
    harness.advance(3_000);
    assert_eq!(harness.writes(), writes + 1);
    assert_eq!(harness.file.text(), "a\nb\nc\n");
}

#[test]
fn a_file_gone_and_back_within_the_rename_grace_is_the_note_again() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    harness.file.state().bytes = None;
    harness.advance(250);
    harness.type_text(alice, "b\n");
    harness.advance(5_000);
    assert_eq!(
        harness.writes(),
        0,
        "nothing is written while the file is gone"
    );
    // An editor's delete-and-rewrite save: the new text is an outside write.
    harness.file.outside_write("a\nz\n");
    harness.advance(250);
    assert_eq!(harness.host.rename_probe(), None);
    harness.advance(10_000);
    assert_eq!(harness.host.blocked(), None);
    assert_eq!(harness.file.text(), "a\nz\nb\n");
}

#[test]
fn the_rename_probe_names_the_flushed_base_not_the_unflushed_text() {
    let style = FileStyle {
        bom: false,
        crlf: true,
    };
    let original = denormalize("a\nb\n", style);
    let mut harness = Harness::new(&original);
    let alice = harness.join("alice", 101);
    assert_eq!(harness.host.rename_probe(), None, "the file is there");
    harness.type_text(alice, "c\n");
    harness.file.state().bytes = None;
    harness.advance(250);
    let probe = harness.host.rename_probe().unwrap();
    assert_eq!(probe.from, "Plan.md");
    assert_eq!(probe.hash, file_hash(original.as_bytes()));
    assert_eq!(probe.len, original.len() as u64);
}

#[test]
fn an_empty_note_gone_is_not_searched_for() {
    let mut harness = Harness::new("");
    harness.join("alice", 101);
    harness.file.state().bytes = None;
    harness.advance(250);
    assert_eq!(
        harness.host.rename_probe(),
        None,
        "any empty note would match"
    );
    harness.advance(10_500);
    assert_eq!(harness.host.blocked(), Some("orphaned"));
}

#[test]
fn a_rename_that_cannot_be_followed_orphans_at_once() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    harness.file.state().bytes = None;
    harness.advance(250);
    let outputs = harness.host.give_up_rename(harness.now);
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.host.blocked(), Some("orphaned"));
    assert_eq!(harness.client(alice).reason.as_deref(), Some("orphaned"));
}

#[test]
fn a_document_follows_a_note_renamed_outside_vulcan_with_its_unflushed_text() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    harness.advance(2_500);
    assert_eq!(harness.file.text(), "a\nb\n");
    // `mv Note.md New.md`, while Alice goes on typing.
    let moved = FakeFile::new("a\nb\n");
    harness.file.state().bytes = None;
    harness.advance(250);
    harness.type_text(alice, "c\n");
    harness.advance(1_000);
    assert!(harness.host.rename_probe().is_some());
    let outputs = harness
        .host
        .rekey(
            "New.md",
            Arc::clone(&moved) as Arc<dyn NoteFile>,
            harness.now,
        )
        .unwrap();
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.host.path(), "New.md");
    assert_eq!(harness.client(alice).path.as_deref(), Some("New.md"));
    assert_eq!(harness.client(alice).mode, Some(Mode::Edit));
    assert_eq!(harness.host.rename_probe(), None);
    harness.advance(10_000);
    assert_eq!(harness.host.blocked(), None);
    assert_eq!(
        moved.text(),
        "a\nb\nc\n",
        "the text typed meanwhile is saved"
    );
}

#[test]
fn winding_down_closes_everyone_and_flushes_with_commit_at_once() {
    let settings = CollabSettings {
        quiet: Duration::from_secs(20),
        ..CollabSettings::default()
    };
    let mut harness = Harness::with_settings("a\n", settings);
    let alice = harness.join("alice", 101);
    harness.type_text(alice, "b\n");
    assert!(!harness.host.settled());
    let outputs = harness
        .host
        .wind_down(CloseReason::Shutdown, true, harness.now);
    harness.take(outputs);
    harness.pump();
    assert_eq!(
        harness.client(alice).closing,
        Some((CloseReason::Shutdown, true))
    );
    assert_eq!(harness.host.connection_count(), 0);
    assert_eq!(harness.writes(), 1, "no quiet period, no grace");
    assert_eq!(harness.file.state().after, [true], "and it commits");
    assert_eq!(harness.file.text(), "a\nb\n");
    assert!(harness.host.settled());
    assert!(harness.host.winding_down());
}

#[test]
fn a_paused_document_neither_flushes_nor_sees_its_file_go() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    harness.host.pause();
    harness.type_text(alice, "b\n");
    harness.file.state().bytes = None;
    harness.advance(5000);
    assert_eq!(harness.host.blocked(), None, "a move is not an orphan");
    assert_eq!(harness.writes(), 0, "nothing is written mid-move");
    // The move failed after all: the file is back and detection resumes.
    harness.file.outside_write("a\n");
    let outputs = harness.host.resume(harness.now);
    harness.take(outputs);
    harness.pump();
    harness.advance(2500);
    assert_eq!(harness.file.text(), "a\nb\n");
    harness.assert_converged();
}

#[test]
fn a_rekeyed_document_follows_its_note_and_rechecks_its_connections() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    let guest = harness.join("guest", 102);
    harness.type_text(alice, "b\n");
    let outputs = harness.host.flush_now(harness.now);
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.file.text(), "a\nb\n");
    harness.host.pause();
    // The move writes the note at its new path, rewriting a link inside it.
    let moved = FakeFile::new("a\nb\n[[New]]\n");
    harness.file.state().bytes = None;
    harness.authority.set("human:guest", Access::None);
    let outputs = harness
        .host
        .rekey(
            "New.md",
            Arc::clone(&moved) as Arc<dyn NoteFile>,
            harness.now,
        )
        .unwrap();
    harness.take(outputs);
    harness.pump();
    assert_eq!(harness.host.path(), "New.md");
    assert_eq!(harness.client(alice).path.as_deref(), Some("New.md"));
    assert_eq!(
        harness.client(guest).closing,
        Some((CloseReason::Deleted, false)),
        "the new path never reaches a connection that may not read it"
    );
    assert_ne!(harness.client(guest).path.as_deref(), Some("New.md"));
    assert_eq!(harness.host.blocked(), None);
    // The rewrite inside the note arrived as an outside write.
    assert_eq!(harness.host.text(), "a\nb\n[[New]]\n");
    assert_eq!(harness.client(alice).content(), "a\nb\n[[New]]\n");
    harness.type_text(alice, "c\n");
    harness.advance(2500);
    assert_eq!(moved.text(), "a\nb\n[[New]]\nc\n");
}

#[test]
fn crlf_and_bom_files_are_flushed_in_their_own_style() {
    let style = FileStyle {
        bom: true,
        crlf: true,
    };
    let original = denormalize("a\nb\n", style);
    let mut harness = Harness::new(&original);
    let alice = harness.join("alice", 101);
    assert_eq!(harness.client(alice).content(), "a\nb\n");
    harness.type_text(alice, "c\n");
    harness.advance(2250);
    assert_eq!(harness.file.text(), denormalize("a\nb\nc\n", style));
}

#[test]
fn the_server_pings_and_closes_silent_connections() {
    let mut harness = Harness::new("a\n");
    let alice = harness.join("alice", 101);
    // The client answers pings, so it stays.
    harness.advance(60_000);
    assert!(harness.client(alice).closing.is_none());
    assert!(harness.closed.is_empty());
    // A client that stops answering is closed after 45 s.
    harness.clients.remove(&alice);
    harness.advance(46_000);
    assert!(harness.closed.contains(&(alice, CloseReason::Timeout)));
}

// --------------------------------------------------------- property test

/// A small deterministic generator, so failures reproduce from the seed.
pub(super) struct Rng(u64);

impl Rng {
    pub(super) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub(super) fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % bound as u64).unwrap()
    }

    pub(super) fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

/// Inserts `marker` (a whole line) at a line start of `text`.
pub(super) fn insert_line(text: &str, marker: &str, rng: &mut Rng) -> String {
    let starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let at = starts[rng.below(starts.len())];
    format!("{}{marker}{}", &text[..at], &text[at..])
}

/// One simulated client in the property test, with its own connection.
pub(super) struct Peer {
    pub(super) client_id: u64,
    pub(super) name: String,
    pub(super) conn: Option<ConnId>,
}

/// Random interleavings of clients typing and deleting, disconnects and
/// resumes, outside writes and flushes that race them (design §13, without
/// process restarts): at quiescence every client, the document and the
/// file hold the same text, and every marker appears exactly once unless
/// a delete removed it.
#[test]
fn random_interleavings_converge_without_loss_or_duplication() {
    let seeds: u64 = std::env::var("VULCAN_COLLAB_SEEDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);
    for seed in 1..=seeds {
        run_interleaving(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, 400, false);
    }
}

/// Fault injection across frames (design §13): frames from clients to the
/// host are dropped, duplicated and reordered. The host refuses what would
/// leave a gap and closes the sender, which resumes; duplicates are
/// absorbed. Acknowledgments never cover an update the host has not
/// applied, and at quiescence every client, the document and the file hold
/// each typed line once.
#[test]
fn dropped_duplicated_and_reordered_frames_converge_and_acks_stay_honest() {
    let seeds: u64 = std::env::var("VULCAN_COLLAB_SEEDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(30);
    let mut resumed = 0;
    for seed in 1..=seeds {
        resumed += run_faulty_frames(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1, 200);
    }
    assert!(
        resumed as u64 > seeds,
        "the faults closed connections ({resumed})"
    );
}

/// Returns how often a fault made the host close a client.
fn run_faulty_frames(seed: u64, steps: usize) -> usize {
    let mut resumed = 0;
    let mut rng = Rng(seed);
    let settings = CollabSettings {
        silence_close: Duration::from_secs(3600),
        ..CollabSettings::default()
    };
    let mut harness = Harness::with_settings("# Note\n", settings);
    let names = ["human:a", "human:b"];
    let mut conns: Vec<ConnId> = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            harness
                .join_as(person(name), 500 + index as u64, None)
                .unwrap()
        })
        .collect();
    // Frames on their way to the host, per client, which faults reorder.
    let mut wire: Vec<Vec<Vec<u8>>> = vec![Vec::new(); names.len()];
    let mut markers = Vec::new();
    for step in 0..steps {
        let index = rng.below(names.len());
        let conn = conns[index];
        if rng.chance(60) {
            let marker = format!("<{seed}:{index}:{step}>\n");
            if let Some(frame) = harness.clients.get_mut(&conn).unwrap().append(&marker) {
                wire[index].push(frame);
            }
            markers.push(marker);
        }
        if !wire[index].is_empty() && rng.chance(50) {
            let fault = rng.below(100);
            let frames = std::mem::take(&mut wire[index]);
            let frames = match fault {
                // Dropped: the socket died with frames in flight.
                0..=14 => frames[..frames.len() - 1].to_vec(),
                // Duplicated.
                15..=29 => frames.iter().flat_map(|f| [f.clone(), f.clone()]).collect(),
                // Reordered.
                30..=44 => frames.into_iter().rev().collect(),
                _ => frames,
            };
            for frame in frames {
                harness.to_server.push_back((conn, frame));
            }
            harness.pump();
        }
        if rng.chance(20) {
            harness.advance(250);
        }
        // Acknowledgments cover only what the host holds.
        let applied = harness.host.document().state_vector();
        for client in harness.clients.values() {
            for (id, clock) in &client.acks {
                let id: u64 = id.parse().unwrap();
                assert!(
                    *clock <= applied.get(&yrs::ClientID::new(id)),
                    "seed {seed}: an ack covers an unapplied update"
                );
            }
        }
        // A closed client resumes with its own document.
        for (slot, name) in conns.iter_mut().zip(names) {
            let closed = harness.closed.iter().any(|(id, _)| id == slot)
                || harness.clients[slot].closing.is_some();
            if closed {
                resumed += 1;
                let client = harness.disconnect(*slot);
                *slot = harness.rejoin(&name[6..], client);
            }
        }
    }
    // Quiescence: what is still on the wire arrives, everyone resumes once
    // more (as after a reconnect), and the document flushes.
    for (index, frames) in wire.iter_mut().enumerate() {
        for frame in frames.drain(..) {
            harness.to_server.push_back((conns[index], frame));
        }
    }
    harness.pump();
    for (slot, name) in conns.iter_mut().zip(names) {
        let client = harness.disconnect(*slot);
        *slot = harness.rejoin(&name[6..], client);
    }
    harness.advance(3000);
    harness.assert_converged();
    let text = harness.file.text();
    for marker in &markers {
        assert_eq!(
            count(&text, marker),
            1,
            "seed {seed}: {marker:?} in {text:?}"
        );
    }
    resumed
}

/// The same with the update log, and process restarts in between: a crash
/// keeps every written record or, as a power loss, only the synced ones,
/// and a flush handed out may have written or not (design §13).
#[test]
fn random_interleavings_with_restarts_converge_without_loss_or_duplication() {
    let seeds: u64 = std::env::var("VULCAN_COLLAB_SEEDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);
    for seed in 1..=seeds {
        run_interleaving(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1, 400, true);
    }
}

/// Kills the host and recovers it from its log: clients lose their
/// connections and keep their documents, a flush in flight writes or not,
/// and a power loss cuts the log back to what was synced.
fn restart(
    harness: &mut Harness,
    store: &CollabStore,
    peers: &mut [Peer],
    offline: &mut HashMap<u64, Client>,
    rng: &mut Rng,
) {
    if let Some(job) = harness.jobs.pop_front() {
        if rng.chance(50) {
            let _ = job.run();
        }
    }
    harness.jobs.clear();
    for peer in peers.iter_mut() {
        if let Some(conn) = peer.conn.take() {
            offline.insert(peer.client_id, harness.clients.remove(&conn).unwrap());
        }
    }
    harness.to_client.clear();
    harness.to_server.clear();
    let epoch = harness.host.epoch();
    let synced = harness.host.log().unwrap().synced_len();
    let power_loss = rng.chance(50);
    let placeholder = CollabHost::new(HostParams {
        bytes: Vec::new(),
        ..params(
            &FakeFile::new(""),
            &harness.authority,
            CollabSettings::default(),
            harness.now,
            None,
        )
    })
    .unwrap();
    drop(std::mem::replace(&mut harness.host, placeholder));
    if power_loss {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(store.log_path(&epoch))
            .unwrap();
        file.set_len(synced).unwrap();
    }
    let settings = harness.host_settings.clone();
    let opened = super::recovery::recover(
        &epoch,
        params(
            &harness.file,
            &harness.authority,
            settings,
            harness.now,
            Some(store.clone()),
        ),
    )
    .unwrap();
    let super::recovery::Opened::Live { host, outputs, .. } = opened else {
        panic!("recovery did not go live: {opened:?}");
    };
    harness.host = *host;
    harness.take(outputs);
}

#[allow(clippy::too_many_lines)]
pub(super) fn run_interleaving(seed: u64, steps: usize, restarts: bool) {
    let mut rng = Rng(seed);
    let settings = CollabSettings {
        silence_close: Duration::from_secs(3600),
        ..CollabSettings::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let store = CollabStore::at(dir.path().join("collab"));
    let mut harness = Harness::with_store("# Note\n", settings, restarts.then(|| store.clone()));
    harness.auto_flush = false;
    let mut peers: Vec<Peer> = (0..3)
        .map(|index| Peer {
            client_id: 1000 + index,
            name: format!("human:p{index}"),
            conn: None,
        })
        .collect();
    // Clients that left keep their documents to resume with.
    let mut offline: HashMap<u64, Client> = HashMap::new();
    let mut markers: Vec<String> = Vec::new();
    let mut deleted: Vec<String> = Vec::new();
    let mut next_marker = 0_usize;
    // Each marker is a line unlike the others (a random body), so a diff
    // never takes one for an edit of another.
    let mut bodies = Rng(seed ^ 0x5DEE_CE66);
    let mut fresh_marker = |prefix: &str| {
        next_marker += 1;
        let body: String = (0..10)
            .map(|_| char::from(b'a' + u8::try_from(bodies.below(26)).unwrap()))
            .collect();
        format!("<{body}:{prefix}{next_marker}>\n")
    };
    for _ in 0..steps {
        match rng.below(100) {
            // A connected client types a marker line.
            0..=29 => {
                let index = rng.below(peers.len());
                if let Some(conn) = peers[index].conn {
                    let marker = fresh_marker(&format!("c{index}-"));
                    let client = harness.clients.get_mut(&conn).unwrap();
                    let text = client.content();
                    let updated = insert_line(&text, &marker, &mut rng);
                    let at = updated.find(&marker).unwrap();
                    let position = u32::try_from(text[..at].encode_utf16().count()).unwrap();
                    if let Some(frame) = client.insert(position, &marker) {
                        harness.to_server.push_back((conn, frame));
                    }
                    markers.push(marker);
                }
            }
            // A connected client deletes a marker line it sees.
            30..=37 => {
                let index = rng.below(peers.len());
                if let Some(conn) = peers[index].conn {
                    let client = harness.clients.get_mut(&conn).unwrap();
                    let text = client.content();
                    let visible: Vec<&String> = markers
                        .iter()
                        .filter(|marker| text.contains(marker.as_str()))
                        .collect();
                    if !visible.is_empty() {
                        let marker = visible[rng.below(visible.len())].clone();
                        let at = text.find(&marker).unwrap();
                        let position = u32::try_from(text[..at].encode_utf16().count()).unwrap();
                        let length = u32::try_from(marker.encode_utf16().count()).unwrap();
                        if let Some(frame) =
                            client.edit(|root, txn| root.remove_range(txn, position, length))
                        {
                            harness.to_server.push_back((conn, frame));
                        }
                        deleted.push(marker);
                    }
                }
            }
            // Someone else writes the file: adds or removes a marker line.
            38..=45 => {
                let text = harness.file.text();
                if rng.chance(70) || markers.is_empty() {
                    let marker = fresh_marker("f");
                    harness
                        .file
                        .outside_write(&insert_line(&text, &marker, &mut rng));
                    markers.push(marker);
                } else {
                    let visible: Vec<&String> = markers
                        .iter()
                        .filter(|marker| text.contains(marker.as_str()))
                        .collect();
                    if !visible.is_empty() {
                        let marker = visible[rng.below(visible.len())].clone();
                        harness.file.outside_write(&text.replacen(&marker, "", 1));
                        deleted.push(marker);
                    }
                }
            }
            // Connect, or disconnect and keep the document for a resume.
            46..=53 => {
                let index = rng.below(peers.len());
                if let Some(conn) = peers[index].conn.take() {
                    let client = harness.disconnect(conn);
                    offline.insert(peers[index].client_id, client);
                } else {
                    let conn = harness.next_conn;
                    harness.next_conn += 1;
                    let mut client = offline
                        .remove(&peers[index].client_id)
                        .unwrap_or_else(|| Client::new(peers[index].client_id));
                    let epoch = client.epoch.clone();
                    client.reconnecting();
                    let outputs = harness
                        .host
                        .join(
                            conn,
                            person(&peers[index].name),
                            epoch.as_deref(),
                            harness.now,
                        )
                        .unwrap();
                    harness.clients.insert(conn, client);
                    harness.take(outputs);
                    peers[index].conn = Some(conn);
                }
            }
            // Deliver some frames.
            54..=79 => {
                for _ in 0..=rng.below(6) {
                    if rng.chance(50) {
                        if let Some((to, frame)) = harness.to_client.pop_front() {
                            if let Some(client) = harness.clients.get_mut(&to) {
                                for reply in client.receive(&frame) {
                                    harness.to_server.push_back((to, reply));
                                }
                            }
                        }
                    } else if let Some((from, frame)) = harness.to_server.pop_front() {
                        let outputs = harness.host.on_frame(from, &frame, harness.now);
                        harness.take(outputs);
                    }
                }
            }
            // Run a pending flush, maybe reporting back later.
            80..=87 => {
                if let Some(job) = harness.jobs.pop_front() {
                    let outcome = job.run();
                    // Ticks may pass between the write and its report.
                    for _ in 0..rng.below(3) {
                        harness.now += Duration::from_millis(250);
                        let outputs = harness.host.tick(harness.now);
                        harness.take(outputs);
                    }
                    let outputs = harness.host.on_flush_done(outcome, harness.now);
                    harness.take(outputs);
                }
            }
            // The process dies and comes back.
            88..=89 if restarts => {
                restart(&mut harness, &store, &mut peers, &mut offline, &mut rng);
            }
            // Time passes.
            _ => {
                harness.now += Duration::from_millis(250 * (1 + rng.below(8) as u64));
                let outputs = harness.host.tick(harness.now);
                harness.take(outputs);
            }
        }
        assert!(
            harness.closed.is_empty(),
            "seed {seed}: nobody should be closed: {:?}",
            harness.closed
        );
    }
    // Quiescence: everyone reconnects, everything is delivered and flushed.
    for peer in &mut peers {
        if peer.conn.is_none() {
            let conn = harness.next_conn;
            harness.next_conn += 1;
            let mut client = offline
                .remove(&peer.client_id)
                .unwrap_or_else(|| Client::new(peer.client_id));
            let epoch = client.epoch.clone();
            client.reconnecting();
            let outputs = harness
                .host
                .join(conn, person(&peer.name), epoch.as_deref(), harness.now)
                .unwrap();
            harness.clients.insert(conn, client);
            harness.take(outputs);
            peer.conn = Some(conn);
        }
    }
    harness.auto_flush = true;
    harness.pump();
    harness.advance(40_000);
    harness.pump();
    harness.assert_converged();
    let text = harness.host.text().to_string();
    for marker in &markers {
        let expected = usize::from(!deleted.contains(marker));
        assert_eq!(
            count(&text, marker),
            expected,
            "seed {seed}: marker {marker:?} in {text:?}"
        );
    }
    for client in harness.clients.values() {
        assert!(client.all_acked(), "seed {seed}: every update acknowledged");
    }
}
