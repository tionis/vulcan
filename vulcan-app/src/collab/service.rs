//! The co-editing service a listener runs (design §2, §6, §7, §9.4, §10):
//! the open documents of every vault it serves, one actor thread per
//! document driving its [`CollabHost`], and the joins, recovery, parking,
//! moves, deletes, stop requests and shutdown drain around them.
//!
//! The transport stays outside: a connection is a [`Sink`] the actor sends
//! frames to, and a [`Connection`] the transport hands incoming frames to.
//! `vulcan-daemon::collab_ws` puts web sockets behind both; tests use
//! channels.

use super::awareness::color_for;
use super::host::{
    Access, CollabAuthority, CollabHost, ConnId, HostParams, JoinError, OpenError, Output,
    Principal,
};
use super::log::CollabStore;
use super::protocol::{self, CloseReason, Holder, Mode, Settled, VulcanMessage};
use super::recovery::{self, Opened};
use super::renames::{self, RenameMatch};
use super::vault::{ProfileAuthority, VaultNoteFile};
use super::CollabSettings;
use crate::integrations::sessions::{self, RekeyRequest, SessionClaim};
use crate::state_lock::STATE_LOCKED;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vulcan_core::VaultPaths;

/// How often an actor advances its host's clock when nothing arrives.
const TICK: Duration = Duration::from_millis(50);
/// Commands queued for one document before senders are told to wait.
const COMMAND_QUEUE: usize = 1024;
/// How long a move or delete waits for the document to flush before the
/// holder answers anyway (a delete keeps the text as a recovery record).
pub(super) const REKEY_FLUSH_WAIT: Duration = Duration::from_secs(10);
/// How long a holder waits for a move it got ready for to report.
const REKEY_MOVE_WAIT: Duration = Duration::from_secs(30);
/// How long a holder leaves the file to a script transaction that does not
/// end (its process died, or it runs that long): it then looks at the file
/// again and takes what it finds as an outside write.
const REKEY_HOLD_WAIT: Duration = Duration::from_secs(60);
/// How often parked epochs past their retention are expired.
const EXPIRE_EVERY: Duration = Duration::from_secs(600);

/// Where an actor's frames go: one connection's outgoing queue.
pub trait Sink: Send {
    /// Queues a frame; `false` when the queue is full or the socket gone,
    /// and the connection is then closed (design §10: the actor never
    /// waits for a slow socket).
    fn send(&self, frame: Vec<u8>) -> bool;
    /// Closes the connection after what was queued.
    fn close(&self, reason: CloseReason);
}

/// What became of a frame handed to [`Connection::frame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    /// The document's queue is full: try again shortly with the frame
    /// handed back.
    Full(Vec<u8>),
    /// The document is gone; close the socket.
    Gone,
}

/// A joined connection, as the transport holds it; dropping it tells the
/// document the socket closed.
pub struct Connection {
    id: ConnId,
    commands: mpsc::SyncSender<Command>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Connection")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Connection {
    #[must_use]
    pub fn id(&self) -> ConnId {
        self.id
    }

    /// Hands an incoming frame to the document.
    #[must_use]
    pub fn frame(&self, bytes: Vec<u8>) -> Delivery {
        match self.commands.try_send(Command::Frame {
            conn: self.id,
            bytes,
        }) {
            Ok(()) => Delivery::Sent,
            Err(mpsc::TrySendError::Full(Command::Frame { bytes, .. })) => Delivery::Full(bytes),
            Err(mpsc::TrySendError::Full(_)) => Delivery::Full(Vec::new()),
            Err(mpsc::TrySendError::Disconnected(_)) => Delivery::Gone,
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shared.connections.fetch_sub(1, Ordering::SeqCst);
        // A full queue still learns of the disconnect: the host closes
        // silent connections after `silence_close`.
        let _ = self
            .commands
            .try_send(Command::Disconnect { conn: self.id });
    }
}

/// A join to open.
pub struct JoinRequest<'a> {
    pub paths: &'a VaultPaths,
    /// The note path as the client sent it.
    pub path: &'a str,
    /// The epoch the client resumes, if any.
    pub epoch: Option<&'a str>,
    pub principal: Principal,
}

/// A join that went through.
#[derive(Debug)]
pub enum Joined {
    /// Attached to a live document.
    Live { connection: Connection, mode: Mode },
    /// No document for this connection (design §6.1): send `hello` and
    /// close. A reader with no document open, or a note another session
    /// holds.
    Detached { hello: Vec<u8> },
}

/// Why a join was refused before the upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinRefusal {
    /// 404: missing or not readable (the same answer).
    NotFound,
    /// 503 with `Retry-After`: a limit, the quota, or a draining listener.
    Busy { code: &'static str, message: String },
    /// 409: the note cannot be co-edited.
    NotCoeditable(String),
    /// 500.
    Failed(String),
}

/// Who is in one document, as `presence` on `/app/live` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceChange {
    pub root: PathBuf,
    pub path: String,
    pub people: Vec<Person>,
    /// The document's text when the people changed, for the readers' live
    /// rechecks (design §8.1).
    pub text: Arc<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub color: &'static str,
    pub mode: Mode,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct DocKey {
    root: PathBuf,
    path: String,
}

enum Command {
    Join {
        conn: ConnId,
        principal: Principal,
        epoch: Option<String>,
        sink: Box<dyn Sink>,
        reply: mpsc::Sender<Result<Mode, JoinError>>,
    },
    Frame {
        conn: ConnId,
        bytes: Vec<u8>,
    },
    Disconnect {
        conn: ConnId,
    },
    FlushDone(super::host::FlushOutcome),
    FileEvent,
    Drain {
        deadline: Instant,
    },
}

struct DocEntry {
    commands: mpsc::SyncSender<Command>,
    generation: u64,
}

#[derive(Default)]
struct Registry {
    docs: HashMap<DocKey, DocEntry>,
    threads: Vec<JoinHandle<()>>,
    /// Vaults whose pending logs were recovered, and when parked epochs
    /// were last expired.
    vaults: HashMap<PathBuf, Instant>,
}

#[derive(Default)]
struct Board {
    version: u64,
    entries: BTreeMap<DocKey, (u64, PresenceChange)>,
}

/// Where the service reports what went wrong off any request: the
/// listener's log.
pub type Reporter = Arc<dyn Fn(&str) + Send + Sync>;

struct Shared {
    holder: String,
    report: Reporter,
    max_connections: usize,
    registry: Mutex<Registry>,
    board: Mutex<Board>,
    connections: AtomicUsize,
    next_id: AtomicU64,
    draining: AtomicBool,
    /// Changes the vault's settings for every document this service opens,
    /// so a test need not wait out the design's timings.
    #[cfg(test)]
    tune: Option<fn(&mut CollabSettings)>,
}

impl Shared {
    fn warn(&self, message: &str) {
        (self.report)(message);
    }

    /// The numbers documents of the vault run by.
    #[cfg_attr(not(test), allow(clippy::unused_self, unused_mut))]
    fn settings(&self, paths: &VaultPaths) -> CollabSettings {
        let mut settings = CollabSettings::for_vault(paths);
        #[cfg(test)]
        if let Some(tune) = self.tune {
            tune(&mut settings);
        }
        settings
    }

    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn publish(&self, key: &DocKey, people: Vec<Person>, text: &str) {
        let mut board = self.board();
        board.version += 1;
        let version = board.version;
        board.entries.insert(
            key.clone(),
            (
                version,
                PresenceChange {
                    root: key.root.clone(),
                    path: key.path.clone(),
                    people,
                    text: Arc::new(text.to_string()),
                },
            ),
        );
    }

    fn unpublish(&self, key: &DocKey) {
        let mut board = self.board();
        if let Some((_, change)) = board.entries.get(key).cloned() {
            if change.people.is_empty() {
                board.entries.remove(key);
                return;
            }
            board.version += 1;
            let version = board.version;
            board.entries.insert(
                key.clone(),
                (
                    version,
                    PresenceChange {
                        people: Vec::new(),
                        ..change
                    },
                ),
            );
        }
    }
}

/// The co-editing service of one listener process.
#[derive(Clone)]
pub struct CollabService {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for CollabService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CollabService")
            .field("holder", &self.shared.holder)
            .finish_non_exhaustive()
    }
}

impl CollabService {
    /// `holder` names the process in session claims: `daemon` for the
    /// daemon's listener, `app` for `vulcan mcp --transport http`.
    /// `max_connections` bounds collab connections across vaults
    /// (`[web] collab_max_connections`).
    #[must_use]
    pub fn new(holder: &str, max_connections: usize) -> Self {
        Self::with_reporter(holder, max_connections, Arc::new(|_| {}))
    }

    /// [`Self::new`] reporting failures nobody waits for (a recovery, a
    /// park, keeping an expired document) through `report`.
    #[must_use]
    pub fn with_reporter(holder: &str, max_connections: usize, report: Reporter) -> Self {
        Self {
            shared: Arc::new(Shared {
                holder: holder.to_string(),
                report,
                max_connections,
                registry: Mutex::new(Registry::default()),
                board: Mutex::new(Board::default()),
                connections: AtomicUsize::new(0),
                next_id: AtomicU64::new(0),
                draining: AtomicBool::new(false),
                #[cfg(test)]
                tune: None,
            }),
        }
    }

    /// [`Self::new`] with `tune` changing the settings of every document it
    /// opens.
    #[cfg(test)]
    pub(crate) fn tuned(
        holder: &str,
        max_connections: usize,
        tune: fn(&mut CollabSettings),
    ) -> Self {
        let mut service = Self::new(holder, max_connections);
        Arc::get_mut(&mut service.shared)
            .expect("nothing shares a new service")
            .tune = Some(tune);
        service
    }

    /// Recovers the vault's logs that have no live host (design §6.6),
    /// once per vault, and expires parked epochs past their retention now
    /// and then. Joins call it; a listener calls it for every vault when it
    /// starts serving.
    pub fn serve_vault(&self, paths: &VaultPaths) {
        let root = paths.vault_root().to_path_buf();
        let first = {
            let mut registry = self.shared.registry();
            match registry.vaults.get(&root) {
                Some(at) if at.elapsed() < EXPIRE_EVERY => return,
                Some(_) => {
                    registry.vaults.insert(root.clone(), Instant::now());
                    false
                }
                None => {
                    registry.vaults.insert(root.clone(), Instant::now());
                    true
                }
            }
        };
        let Ok(store) = CollabStore::open(paths) else {
            return;
        };
        let settings = self.shared.settings(paths);
        let retention = u64::try_from(settings.park_retention.as_millis()).unwrap_or(u64::MAX);
        if let Err(error) = recovery::expire_parked(&store, retention) {
            self.shared
                .warn(&format!("could not expire parked documents: {error}"));
        }
        if !first {
            return;
        }
        let pending = match recovery::pending(&store) {
            Ok(pending) => pending,
            Err(error) => {
                self.shared
                    .warn(&format!("could not list logs to recover: {error}"));
                return;
            }
        };
        for log in pending {
            let key = DocKey {
                root: root.clone(),
                path: log.path.clone(),
            };
            let mut registry = self.shared.registry();
            if registry.docs.contains_key(&key) {
                continue;
            }
            let Ok(claim) = sessions::claim_app(paths, &log.path, &self.shared.holder) else {
                // Another process co-edits the note; it owns the log.
                continue;
            };
            let params = host_params(paths, &log.path, &store, &settings);
            match recovery::recover(&log.epoch, params) {
                Ok(Opened::Live { host, outputs, .. }) => {
                    self.spawn(&mut registry, key, paths, *host, claim, outputs);
                }
                Ok(_) => {}
                Err(error) => {
                    self.shared
                        .warn(&format!("could not recover `{}`: {error}", log.path));
                }
            }
        }
    }

    /// The note's path as [`resolve_path`] finds it, or the path of a live
    /// document the index does not know yet: one that followed a rename
    /// made outside Vulcan before a scan saw the new file (design §9.4),
    /// whose editors rejoin at the new path at once.
    fn resolve(
        &self,
        paths: &VaultPaths,
        raw: &str,
        epoch: Option<&str>,
    ) -> Result<String, JoinRefusal> {
        resolve_path(paths, raw, epoch).or_else(|refusal| {
            let input = vulcan_core::paths::normalize_relative_input_path(
                raw,
                vulcan_core::paths::RelativePathOptions {
                    expected_extension: Some("md"),
                    append_extension_if_missing: true,
                },
            )
            .map_err(|_| JoinRefusal::NotFound)?;
            let key = DocKey {
                root: paths.vault_root().to_path_buf(),
                path: input,
            };
            if self.shared.registry().docs.contains_key(&key) {
                Ok(key.path)
            } else {
                Err(refusal)
            }
        })
    }

    /// What a join for `request` would be refused with, without joining:
    /// the answer to a plain request for the endpoint, since a browser
    /// cannot read why an upgrade was refused. `Ok` when a join could
    /// succeed (a limit may still refuse it then).
    ///
    /// # Errors
    ///
    /// The refusal a join would answer with: the note hidden or missing,
    /// not co-editable, or the listener stopping.
    pub fn probe(&self, request: &JoinRequest<'_>) -> Result<(), JoinRefusal> {
        if self.shared.draining.load(Ordering::SeqCst) {
            return Err(JoinRefusal::Busy {
                code: "unavailable",
                message: "the listener is stopping".into(),
            });
        }
        let paths = request.paths;
        let path = self.resolve(paths, request.path, request.epoch)?;
        let key = DocKey {
            root: paths.vault_root().to_path_buf(),
            path: path.clone(),
        };
        if self.shared.registry().docs.contains_key(&key) {
            return Ok(());
        }
        let bytes = vulcan_core::paths::secure_read(paths.vault_root(), Path::new(&path))
            .map_err(|_| JoinRefusal::NotFound)?;
        let text = String::from_utf8_lossy(&bytes);
        let access = ProfileAuthority::new(paths).access(&request.principal, &path, &text);
        if matches!(access, Access::Gone | Access::None) {
            return Err(JoinRefusal::NotFound);
        }
        if access == Access::Write {
            let settings = self.shared.settings(paths);
            recovery::check_coeditable(&bytes, settings.max_note_bytes)
                .map_err(|error| JoinRefusal::NotCoeditable(error.to_string()))?;
        }
        Ok(())
    }

    /// Joins `request.principal` to the note (design §6.1, §8.1, §10):
    /// refused before the upgrade when the note is hidden or missing, at a
    /// limit, or not co-editable; detached when it gets no document; else
    /// attached to the live document, which it opens if it may write.
    /// Frames for the connection go to `sink`, the hello first.
    ///
    /// # Errors
    ///
    /// The refusal to answer instead of upgrading.
    pub fn join(
        &self,
        request: &JoinRequest<'_>,
        sink: Box<dyn Sink>,
    ) -> Result<Joined, JoinRefusal> {
        if self.shared.draining.load(Ordering::SeqCst) {
            return Err(JoinRefusal::Busy {
                code: "unavailable",
                message: "the listener is stopping".into(),
            });
        }
        self.serve_vault(request.paths);
        let paths = request.paths;
        let path = self.resolve(paths, request.path, request.epoch)?;
        let authority = ProfileAuthority::new(paths);
        let settings = self.shared.settings(paths);
        let key = DocKey {
            root: paths.vault_root().to_path_buf(),
            path: path.clone(),
        };
        if self.shared.connections.fetch_add(1, Ordering::SeqCst) >= self.shared.max_connections {
            self.shared.connections.fetch_sub(1, Ordering::SeqCst);
            return Err(JoinRefusal::Busy {
                code: "collab_busy",
                message: "too many co-editing connections".into(),
            });
        }
        // Until a `Connection` owns the slot, give it back on every return.
        let slot = Slot(&self.shared);
        let mut registry = self.shared.registry();
        if let Some(entry) = registry.docs.get(&key) {
            let commands = entry.commands.clone();
            drop(registry);
            return self.attach(slot, commands, request, sink);
        }
        let text = read_text(paths, &path);
        let access = authority.access(&request.principal, &path, text.as_deref().unwrap_or(""));
        match (access, text) {
            (Access::Gone | Access::None, _) | (_, None) => return Err(JoinRefusal::NotFound),
            (Access::Read, Some(_)) => {
                return Ok(Joined::Detached {
                    hello: detached_hello(&path, "not_open", None, &settings),
                })
            }
            (Access::Write, Some(_)) => {}
        }
        let open = registry
            .docs
            .keys()
            .filter(|open| open.root == key.root)
            .count();
        if open >= settings.max_documents {
            return Err(JoinRefusal::Busy {
                code: "collab_busy",
                message: "too many co-edited notes are open in this vault".into(),
            });
        }
        let claim = match sessions::claim_app(paths, &path, &self.shared.holder) {
            Ok(claim) => claim,
            Err(error) if error.code() == Some(STATE_LOCKED) => {
                return Ok(Joined::Detached {
                    hello: held_hello(paths, &path, &settings),
                })
            }
            Err(error) => return Err(JoinRefusal::Failed(error.to_string())),
        };
        let store = CollabStore::open(paths).map_err(|e| JoinRefusal::Failed(e.to_string()))?;
        let params = host_params(paths, &path, &store, &settings);
        let (host, outputs) = match recovery::open(params) {
            Ok(Opened::Live { host, outputs, .. }) => (*host, outputs),
            Ok(Opened::Locked { .. }) => {
                return Ok(Joined::Detached {
                    hello: held_hello(paths, &path, &settings),
                })
            }
            Ok(Opened::Broken { .. } | Opened::Orphaned { .. }) => {
                return Err(JoinRefusal::Failed(
                    "the note's co-editing history could not be opened; see `vulcan doctor`".into(),
                ))
            }
            Err(OpenError::NotCoeditable(error)) => {
                return Err(JoinRefusal::NotCoeditable(error.to_string()))
            }
            Err(OpenError::Store(error)) if error.code() == Some("collab_busy") => {
                return Err(JoinRefusal::Busy {
                    code: "collab_busy",
                    message: error.to_string(),
                })
            }
            Err(OpenError::Store(error)) if error.code() == Some("not_found") => {
                return Err(JoinRefusal::NotFound)
            }
            Err(OpenError::Store(error)) => return Err(JoinRefusal::Failed(error.to_string())),
        };
        let commands = self.spawn(&mut registry, key, paths, host, claim, outputs);
        drop(registry);
        self.attach(slot, commands, request, sink)
    }

    fn attach(
        &self,
        slot: Slot<'_>,
        commands: mpsc::SyncSender<Command>,
        request: &JoinRequest<'_>,
        sink: Box<dyn Sink>,
    ) -> Result<Joined, JoinRefusal> {
        let conn = self.shared.next();
        let (reply, answer) = mpsc::channel();
        commands
            .send(Command::Join {
                conn,
                principal: request.principal.clone(),
                epoch: request.epoch.map(str::to_string),
                sink,
                reply,
            })
            .map_err(|_| JoinRefusal::Busy {
                code: "unavailable",
                message: "the document is closing; try again".into(),
            })?;
        match answer.recv() {
            Ok(Ok(mode)) => {
                std::mem::forget(slot);
                Ok(Joined::Live {
                    connection: Connection {
                        id: conn,
                        commands,
                        shared: Arc::clone(&self.shared),
                    },
                    mode,
                })
            }
            Ok(Err(JoinError::NotFound)) => Err(JoinRefusal::NotFound),
            Ok(Err(JoinError::Busy)) => Err(JoinRefusal::Busy {
                code: "collab_busy",
                message: "too many connections to this note".into(),
            }),
            Err(_) => Err(JoinRefusal::Busy {
                code: "unavailable",
                message: "the document is closing; try again".into(),
            }),
        }
    }

    fn spawn(
        &self,
        registry: &mut Registry,
        key: DocKey,
        paths: &VaultPaths,
        host: CollabHost,
        claim: SessionClaim,
        outputs: Vec<Output>,
    ) -> mpsc::SyncSender<Command> {
        let (commands, receiver) = mpsc::sync_channel(COMMAND_QUEUE);
        let generation = self.shared.next();
        registry.docs.insert(
            key.clone(),
            DocEntry {
                commands: commands.clone(),
                generation,
            },
        );
        let mut actor = Actor {
            key,
            generation,
            paths: paths.clone(),
            host: Some(host),
            claim: Some(claim),
            sinks: HashMap::new(),
            commands: commands.clone(),
            shared: Arc::clone(&self.shared),
            rekey: None,
            drain: None,
            people: Vec::new(),
            rename_searched: None,
        };
        let thread = std::thread::Builder::new()
            .name("vulcan-collab".into())
            .spawn(move || {
                actor.dispatch(outputs);
                actor.run(&receiver);
            })
            .expect("the co-editing actor thread should start");
        registry.threads.retain(|thread| !thread.is_finished());
        registry.threads.push(thread);
        commands
    }

    /// The daemon's watcher saw `path` change: its document looks now.
    pub fn file_changed(&self, paths: &VaultPaths, path: &str) {
        let key = DocKey {
            root: paths.vault_root().to_path_buf(),
            path: path.to_string(),
        };
        if let Some(entry) = self.shared.registry().docs.get(&key) {
            let _ = entry.commands.try_send(Command::FileEvent);
        }
    }

    /// The paths with a live document in the vault at `paths`.
    #[must_use]
    pub fn open_documents(&self, paths: &VaultPaths) -> Vec<String> {
        let mut open: Vec<String> = self
            .shared
            .registry()
            .docs
            .keys()
            .filter(|key| key.root == paths.vault_root())
            .map(|key| key.path.clone())
            .collect();
        open.sort();
        open
    }

    /// Presence changes after `since` (0 for all current entries), with the
    /// version to ask from next.
    #[must_use]
    pub fn presence_since(&self, since: u64) -> (u64, Vec<PresenceChange>) {
        let board = self.shared.board();
        let changes = board
            .entries
            .values()
            .filter(|(version, change)| {
                *version > since && (since > 0 || !change.people.is_empty())
            })
            .map(|(_, change)| change.clone())
            .collect();
        (board.version, changes)
    }

    /// The listener stops (design §6.7): new joins are refused, every
    /// connection gets `closing {shutdown, retry: true}`, every document
    /// flushes with commit and parks, until `deadline`. What did not flush
    /// in time stays in its log for the next start's recovery.
    pub fn drain(&self, deadline: Instant) {
        self.shared.draining.store(true, Ordering::SeqCst);
        let (senders, threads) = {
            let mut registry = self.shared.registry();
            let senders: Vec<_> = registry
                .docs
                .values()
                .map(|entry| entry.commands.clone())
                .collect();
            (senders, std::mem::take(&mut registry.threads))
        };
        for sender in senders {
            let _ = sender.send(Command::Drain { deadline });
        }
        for thread in threads {
            while !thread.is_finished() && Instant::now() < deadline + TICK * 4 {
                std::thread::sleep(Duration::from_millis(10));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

/// A collab connection slot not yet owned by a [`Connection`].
struct Slot<'a>(&'a Shared);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

fn host_params(
    paths: &VaultPaths,
    path: &str,
    store: &CollabStore,
    settings: &CollabSettings,
) -> HostParams {
    HostParams {
        path: path.to_string(),
        bytes: Vec::new(),
        file: Arc::new(VaultNoteFile::new(paths, path)),
        authority: Box::new(ProfileAuthority::new(paths)),
        settings: settings.clone(),
        now: Instant::now(),
        store: Some(store.clone()),
    }
}

fn read_text(paths: &VaultPaths, path: &str) -> Option<String> {
    let bytes = vulcan_core::paths::secure_read(paths.vault_root(), Path::new(path)).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The note's indexed path (design §4): exact case and Unicode form, so two
/// spellings of one file never get two documents. A client resuming an
/// epoch whose note moved is sent to where the epoch lives now (§9.4).
fn resolve_path(paths: &VaultPaths, raw: &str, epoch: Option<&str>) -> Result<String, JoinRefusal> {
    if let Some(epoch) = epoch.filter(|epoch| !epoch.is_empty()) {
        if let Ok(store) = CollabStore::open(paths) {
            if let Ok(index) = store.index() {
                if let Some((path, _)) = index.find(epoch) {
                    return Ok(path.to_string());
                }
            }
        }
    }
    let input = vulcan_core::paths::normalize_relative_input_path(
        raw,
        vulcan_core::paths::RelativePathOptions {
            expected_extension: Some("md"),
            append_extension_if_missing: true,
        },
    )
    .map_err(|_| JoinRefusal::NotFound)?;
    let resolved =
        vulcan_core::resolve_note_reference(paths, &input).map_err(|_| JoinRefusal::NotFound)?;
    if resolved.path.to_lowercase() != input.to_lowercase() {
        return Err(JoinRefusal::NotFound);
    }
    Ok(resolved.path)
}

fn detached_hello(
    path: &str,
    reason: &str,
    holder: Option<Holder>,
    settings: &CollabSettings,
) -> Vec<u8> {
    protocol::vulcan_frame(&VulcanMessage::Hello {
        epoch: String::new(),
        mode: Mode::Read,
        reason: Some(reason.to_string()),
        holder,
        path: path.to_string(),
        max_bytes: settings.max_note_bytes,
        settled: Settled::Fresh,
        flushed: None,
    })
}

/// `hello {mode: "read", reason: "held"}` naming only the holder's
/// connector and kind, never its remote URL (review B13).
fn held_hello(paths: &VaultPaths, path: &str, settings: &CollabSettings) -> Vec<u8> {
    let holder = sessions::holder(paths, path).map_or_else(
        || Holder {
            connector: sessions::APP_CONNECTOR.into(),
            holder: "app".into(),
        },
        |record| Holder {
            connector: record.connector,
            holder: record.holder,
        },
    );
    detached_hello(path, "held", Some(holder), settings)
}

enum Rekey {
    /// Flushing before a move to `to`, or with `None` before a hold.
    Flushing {
        request: RekeyRequest,
        to: Option<String>,
        deadline: Instant,
    },
    /// Ready: the host paused while a script transaction changes the note.
    Holding {
        request: RekeyRequest,
        deadline: Instant,
    },
    /// Ready: the destination is claimed and the host paused while the
    /// requester moves the note.
    Moving {
        request: RekeyRequest,
        to: String,
        claim: SessionClaim,
        deadline: Instant,
    },
    /// Flushing before a delete, then giving the document up.
    Deleting {
        request: RekeyRequest,
        deadline: Instant,
    },
}

/// One document's actor: the host, its claim and its connections' sinks.
struct Actor {
    key: DocKey,
    generation: u64,
    paths: VaultPaths,
    /// `None` once parked or discarded.
    host: Option<CollabHost>,
    /// Released, under the registry lock, as the actor leaves.
    claim: Option<SessionClaim>,
    sinks: HashMap<ConnId, Box<dyn Sink>>,
    commands: mpsc::SyncSender<Command>,
    shared: Arc<Shared>,
    rekey: Option<Rekey>,
    drain: Option<Instant>,
    /// The people last published.
    people: Vec<Person>,
    /// When the vault was last searched for the note the file was renamed
    /// to outside Vulcan.
    rename_searched: Option<Instant>,
}

impl Actor {
    fn host(&mut self) -> &mut CollabHost {
        self.host.as_mut().expect("a running actor has a host")
    }

    fn claim(&self) -> &SessionClaim {
        self.claim
            .as_ref()
            .expect("a running actor holds its claim")
    }

    fn run(&mut self, receiver: &mpsc::Receiver<Command>) {
        while self.host.is_some() {
            match receiver.recv_timeout(TICK) {
                Ok(command) => {
                    self.command(command);
                    while let Ok(command) = receiver.try_recv() {
                        if self.host.is_none() {
                            break;
                        }
                        self.command(command);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if self.host.is_some() {
                self.step(Instant::now());
            }
        }
        self.leave();
        // Answer whoever is still waiting on a join.
        while let Ok(command) = receiver.try_recv() {
            if let Command::Join { reply, .. } = command {
                let _ = reply.send(Err(JoinError::Busy));
            }
        }
    }

    fn command(&mut self, command: Command) {
        let now = Instant::now();
        match command {
            Command::Join {
                conn,
                principal,
                epoch,
                sink,
                reply,
            } => {
                if self.drain.is_some() || self.rekey.is_some() || self.host().winding_down() {
                    let _ = reply.send(Err(JoinError::Busy));
                    return;
                }
                match self.host().join(conn, principal, epoch.as_deref(), now) {
                    Ok(outputs) => {
                        let mode = self.host().mode(conn).unwrap_or(Mode::Read);
                        self.sinks.insert(conn, sink);
                        let _ = reply.send(Ok(mode));
                        self.dispatch(outputs);
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Command::Frame { conn, bytes } => {
                if self.sinks.contains_key(&conn) {
                    let outputs = self.host().on_frame(conn, &bytes, now);
                    self.dispatch(outputs);
                }
            }
            Command::Disconnect { conn } => {
                if self.sinks.remove(&conn).is_some() {
                    let outputs = self.host().disconnect(conn, now);
                    self.dispatch(outputs);
                }
            }
            Command::FlushDone(outcome) => {
                let outputs = self.host().on_flush_done(outcome, now);
                self.dispatch(outputs);
            }
            Command::FileEvent => {
                let outputs = self.host().on_file_event(now);
                self.dispatch(outputs);
            }
            Command::Drain { deadline } => {
                self.drain = Some(deadline);
                let outputs = self.host().wind_down(CloseReason::Shutdown, true, now);
                self.dispatch(outputs);
            }
        }
    }

    fn dispatch(&mut self, outputs: Vec<Output>) {
        let mut overloaded = Vec::new();
        for output in outputs {
            match output {
                Output::Send { to, frame } => {
                    if let Some(sink) = self.sinks.get(&to) {
                        if !sink.send(frame) && !overloaded.contains(&to) {
                            overloaded.push(to);
                        }
                    }
                }
                Output::Close { to, reason } => {
                    if let Some(sink) = self.sinks.remove(&to) {
                        sink.close(reason);
                    }
                }
                Output::Flush(job) => {
                    let commands = self.commands.clone();
                    std::thread::Builder::new()
                        .name("vulcan-collab-flush".into())
                        .spawn(move || {
                            let outcome = job.run();
                            let _ = commands.send(Command::FlushDone(outcome));
                        })
                        .expect("the flush thread should start");
                }
            }
        }
        for conn in overloaded {
            // A slow consumer is closed; the others go on (design §10).
            if let Some(sink) = self.sinks.remove(&conn) {
                sink.close(CloseReason::Overloaded);
                let outputs = self.host().disconnect(conn, Instant::now());
                self.dispatch(outputs);
            }
        }
        self.publish();
    }

    /// Publishes who is here when it changed, for `presence` and previews.
    fn publish(&mut self) {
        let Some(host) = self.host.as_ref() else {
            return;
        };
        let mut people: Vec<Person> = host
            .people()
            .into_iter()
            .map(|(principal, mode)| Person {
                color: color_for(&principal.name),
                name: principal.name,
                mode,
            })
            .collect();
        people.sort_by(|left, right| left.name.cmp(&right.name));
        if people != self.people {
            self.claim().set_editors(people.len());
            self.shared.publish(&self.key, people.clone(), host.text());
            self.people = people;
        }
    }

    fn step(&mut self, now: Instant) {
        let outputs = self.host().tick(now);
        self.dispatch(outputs);
        if self.host.is_none() {
            return;
        }
        if self.drain.is_some() {
            return self.step_drain(now);
        }
        self.step_rekey(now);
        if self.host.is_none() || self.rekey.is_some() {
            return;
        }
        self.step_rename(now);
        if self.claim().stop_requested() && !self.host().winding_down() {
            // `vulcan hedgedoc stop` on an app claim (design §7).
            let outputs = self.host().wind_down(CloseReason::Revoked, false, now);
            self.dispatch(outputs);
        }
        if self.host().expired(now) {
            let host = self.host.take().expect("checked above");
            let (outputs, result) = host.discard(CloseReason::Revoked, "unflushed", false, now);
            self.dispatch(outputs);
            if let Err(error) = result {
                self.shared
                    .warn(&format!("could not keep `{}`: {error}", self.key.path));
            }
            return;
        }
        if self.host().parkable(now) {
            self.park(now);
        }
    }

    fn park(&mut self, now: Instant) {
        let host = self.host.take().expect("parking needs a host");
        match host.park(now) {
            Ok(_) => {}
            Err((host, error)) => {
                self.shared
                    .warn(&format!("could not park `{}`: {error}", self.key.path));
                self.host = Some(*host);
            }
        }
    }

    fn step_drain(&mut self, now: Instant) {
        let deadline = self.drain.expect("draining");
        if self.host().settled() && self.host().parkable(now) {
            self.park(now);
        }
        if self.host.is_some() && now >= deadline {
            // Not flushed in time: the log keeps it for the next start.
            drop(self.host.take());
        }
    }

    /// Takes up a new `flush_rekey` request: a delete winds the document
    /// down, a move or a hold flushes it first.
    fn start_rekey(&mut self, now: Instant) {
        let Some(request) = self.claim().rekey_requested() else {
            return;
        };
        self.rekey = Some(match request.to.clone() {
            None if !request.hold => {
                let outputs = self.host().wind_down(CloseReason::Deleted, false, now);
                self.dispatch(outputs);
                Rekey::Deleting {
                    request,
                    deadline: now + REKEY_FLUSH_WAIT,
                }
            }
            to => {
                let outputs = self.host().flush_now(now);
                self.dispatch(outputs);
                Rekey::Flushing {
                    request,
                    to,
                    deadline: now + REKEY_FLUSH_WAIT,
                }
            }
        });
    }

    fn step_rekey(&mut self, now: Instant) {
        if self.rekey.is_none() {
            self.start_rekey(now);
            if self.rekey.is_none() {
                return;
            }
        }
        match self.rekey.take().expect("checked above") {
            Rekey::Flushing {
                request,
                to,
                deadline,
            } => self.step_flushing(request, to, deadline, now),
            Rekey::Moving {
                request,
                to,
                claim,
                deadline,
            } => {
                let moved = match self.claim().rekey_done(&request.id) {
                    Some(moved) => moved,
                    None if now < deadline => {
                        self.rekey = Some(Rekey::Moving {
                            request,
                            to,
                            claim,
                            deadline,
                        });
                        return;
                    }
                    // The requester went away: look where the note is.
                    None => {
                        !self.paths.vault_root().join(&self.key.path).exists()
                            && self.paths.vault_root().join(&to).exists()
                    }
                };
                if moved {
                    self.follow(&to, claim, now);
                } else {
                    drop(claim);
                    let outputs = self.host().resume(now);
                    self.dispatch(outputs);
                }
            }
            Rekey::Holding { request, deadline } => {
                if self.claim().rekey_done(&request.id).is_none() && now < deadline {
                    self.rekey = Some(Rekey::Holding { request, deadline });
                    return;
                }
                // What the transaction left (its commit, or the note as it
                // was) merges as an outside write; edits made meanwhile
                // flush after it.
                let outputs = self.host().resume(now);
                self.dispatch(outputs);
            }
            Rekey::Deleting { request, deadline } => {
                let settled = self.host().settled();
                if !settled && now < deadline {
                    self.rekey = Some(Rekey::Deleting { request, deadline });
                    return;
                }
                let host = self.host.take().expect("a running actor has a host");
                let (outputs, result) = host.discard(CloseReason::Deleted, "deleted", settled, now);
                self.dispatch(outputs);
                let answer = result
                    .map(|_| ())
                    .map_err(|error| format!("the open note could not be kept: {error}"));
                self.answer(&request, answer);
            }
        }
    }

    /// Flushing before a move or a hold: once flushed, the host pauses
    /// and the requester is told it may go ahead.
    fn step_flushing(
        &mut self,
        request: RekeyRequest,
        to: Option<String>,
        deadline: Instant,
        now: Instant,
    ) {
        let host = self.host();
        if host.is_dirty() || host.flush_in_flight() {
            if now >= deadline {
                self.host().release_flush();
                self.answer(&request, Err("the open note could not be saved".into()));
            } else {
                self.rekey = Some(Rekey::Flushing {
                    request,
                    to,
                    deadline,
                });
            }
            return;
        }
        let Some(to) = to else {
            self.host().pause();
            if self.answer(&request, Ok(())) {
                self.rekey = Some(Rekey::Holding {
                    request,
                    deadline: now + REKEY_HOLD_WAIT,
                });
            } else {
                let outputs = self.host().resume(now);
                self.dispatch(outputs);
            }
            return;
        };
        match sessions::claim_app(&self.paths, &to, &self.shared.holder) {
            Ok(claim) => {
                self.host().pause();
                if self.answer(&request, Ok(())) {
                    self.rekey = Some(Rekey::Moving {
                        request,
                        to,
                        claim,
                        deadline: now + REKEY_MOVE_WAIT,
                    });
                } else {
                    let outputs = self.host().resume(now);
                    self.dispatch(outputs);
                }
            }
            Err(error) => {
                self.host().release_flush();
                self.answer(&request, Err(error.to_string()));
            }
        }
    }

    /// The file is gone: looks for the note it was renamed to outside Vulcan
    /// (design §9.4) and follows it like a move, or makes the document an
    /// orphan at once when several notes match or the one that does is
    /// another document's.
    fn step_rename(&mut self, now: Instant) {
        let Some(probe) = self.host().rename_probe() else {
            self.rename_searched = None;
            return;
        };
        let every = self.host().settings().rename_search_every;
        if self
            .rename_searched
            .is_some_and(|at| now.saturating_duration_since(at) < every)
        {
            return;
        }
        self.rename_searched = Some(now);
        let found = match renames::find_rename(&self.paths, &probe) {
            RenameMatch::Missing => return,
            RenameMatch::Found(to) => {
                let key = DocKey {
                    root: self.key.root.clone(),
                    path: to.clone(),
                };
                let open = self.shared.registry().docs.contains_key(&key);
                (!open)
                    .then(|| sessions::claim_app(&self.paths, &to, &self.shared.holder).ok())
                    .flatten()
                    .map(|claim| (to, claim))
            }
            RenameMatch::Ambiguous => None,
        };
        if let Some((to, claim)) = found {
            self.follow(&to, claim, now);
        } else {
            let outputs = self.host().give_up_rename(now);
            self.dispatch(outputs);
        }
    }

    /// The note moved to `to`: the document follows it under the
    /// destination's claim.
    fn follow(&mut self, to: &str, claim: SessionClaim, now: Instant) {
        let file = Arc::new(VaultNoteFile::new(&self.paths, to));
        match self.host().rekey(to, file, now) {
            Ok(outputs) => {
                let old = self.claim.replace(claim);
                drop(old);
                let new_key = DocKey {
                    root: self.key.root.clone(),
                    path: to.to_string(),
                };
                {
                    let mut registry = self.shared.registry();
                    if let Some(entry) = registry.docs.remove(&self.key) {
                        registry.docs.insert(new_key.clone(), entry);
                    }
                }
                self.shared.unpublish(&self.key);
                self.key = new_key;
                self.people.clear();
                self.dispatch(outputs);
            }
            Err(error) => {
                self.shared.warn(&format!(
                    "could not follow `{}` to `{to}`: {error}",
                    self.key.path
                ));
                drop(claim);
                let outputs = self.host().resume(now);
                self.dispatch(outputs);
            }
        }
    }

    fn answer(&self, request: &RekeyRequest, result: Result<(), String>) -> bool {
        self.claim().answer_rekey(&request.id, result).is_ok()
    }

    /// The actor ends: its sinks close, its presence goes, and its entry
    /// leaves the registry (unless a newer actor took the key).
    fn leave(&mut self) {
        for (_, sink) in self.sinks.drain() {
            sink.close(CloseReason::Shutdown);
        }
        self.shared.unpublish(&self.key);
        let mut registry = self.shared.registry();
        if registry
            .docs
            .get(&self.key)
            .is_some_and(|entry| entry.generation == self.generation)
        {
            registry.docs.remove(&self.key);
        }
        // Released before a join can see the key free.
        drop(self.claim.take());
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
