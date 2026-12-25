//! Durable, transport-independent synchronization job supervision.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(test)]
use std::time::Duration;
use ulid::Ulid;
use vulcan_app::keyed_state::KeyedStateStore;
use vulcan_sync::{
    SyncCancellationToken, SyncError, SyncJob, SyncJobState, SyncJobTrigger, SyncState, SyncStatus,
    SYNC_CONTRACT_VERSION,
};

pub const SYNC_SUPERVISOR_STATE_VERSION: u32 = 1;
/// Upper bound when reading a JSON ledger from earlier versions.
const MAX_LEGACY_STATE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_RETAINED_JOBS: usize = 256;
const MAX_WATCH_PATHS: usize = 256;
const MAX_WATCH_TRANSACTIONS: usize = 16;
const MAX_IDEMPOTENCY_RECORDS: usize = 256;
const MAX_RETAINED_AGGREGATES: usize = 64;
const MAX_AGGREGATE_CHILDREN: usize = 256;
const MAX_RETAINED_AGGREGATE_CHILDREN: usize = 256;
const MAX_IDEMPOTENCY_COMPONENT_BYTES: usize = 128;

#[cfg(test)]
type PersistenceGate = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

#[cfg(test)]
#[derive(Debug, Default)]
struct PersistenceProbe {
    writes: std::sync::atomic::AtomicUsize,
    fail: std::sync::atomic::AtomicBool,
    gate: Mutex<Option<PersistenceGate>>,
}

#[cfg(test)]
impl PersistenceProbe {
    fn before_write(&self) -> Result<(), SupervisorError> {
        use std::sync::atomic::Ordering;
        self.writes.fetch_add(1, Ordering::SeqCst);
        let gate = self.gate.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.send(()).unwrap();
            release.recv().unwrap();
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("injected persistence failure").into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncWatchMetadata {
    pub event_count: usize,
    pub untagged_events: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub self_generated_transactions: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub safety_rescan: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watcher_errors: Vec<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisedSyncJob {
    #[serde(flatten)]
    pub job: SyncJob,
    pub triggers: Vec<SyncJobTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<SyncWatchMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedSupervisorState {
    version: u32,
    jobs: Vec<SupervisedSyncJob>,
    #[serde(default)]
    idempotency: Vec<SyncIdempotencyRecord>,
    #[serde(default)]
    aggregates: Vec<PersistedAggregateSyncJob>,
    #[serde(default)]
    aggregate_idempotency: Vec<AggregateSyncIdempotencyRecord>,
}

impl Default for PersistedSupervisorState {
    fn default() -> Self {
        Self {
            version: SYNC_SUPERVISOR_STATE_VERSION,
            jobs: Vec::new(),
            idempotency: Vec::new(),
            aggregates: Vec::new(),
            aggregate_idempotency: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SyncIdempotencyRecord {
    scope: String,
    key: String,
    wiki_id: String,
    vault: PathBuf,
    trigger: SyncJobTrigger,
    job_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedAggregateSyncJob {
    version: u32,
    id: String,
    selection: String,
    trigger: SyncJobTrigger,
    #[serde(default)]
    cancelled: bool,
    children: Vec<AggregateSyncChild>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AggregateSyncIdempotencyRecord {
    scope: String,
    key: String,
    aggregate_id: String,
}

#[derive(Debug, Clone)]
struct SupervisorInner {
    state: PersistedSupervisorState,
    queue: VecDeque<String>,
    cancellations: BTreeMap<String, SyncCancellationToken>,
}

#[derive(Debug)]
pub struct SyncSupervisor {
    /// The logical ledger path (`jobs.json`); the rows live in a `SQLite` store
    /// beside it, and a JSON file at this path is only read for migration.
    #[cfg(test)]
    state_path: PathBuf,
    store: Mutex<LedgerStore>,
    inner: Mutex<SupervisorInner>,
    /// Serializes complete read/modify/persist/publish transactions. Readers
    /// only take `inner`; serialization and disk I/O never hold that lock.
    writer: Mutex<()>,
    #[cfg(test)]
    persistence_probe: PersistenceProbe,
    changes: tokio::sync::watch::Sender<u64>,
    /// The executor threads waiting for jobs; every change wakes them all.
    workers: Mutex<Vec<std::thread::Thread>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnqueueSyncReport {
    pub job: SupervisedSyncJob,
    pub coalesced: bool,
}

/// What an activity signal did for one wiki.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityOutcome {
    /// A new automatic sync was queued.
    Queued,
    /// A sync was already queued or running; the signal joined it.
    Pending,
    /// A sync started within the freshness window; nothing was queued.
    Fresh,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActivityEnqueueReport {
    pub outcome: ActivityOutcome,
    /// The queued, pending, or most recent job.
    pub job: SupervisedSyncJob,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdempotentEnqueueSyncReport {
    #[serde(flatten)]
    pub enqueue: EnqueueSyncReport,
    pub replay: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregateSyncChild {
    pub wiki_id: String,
    pub vault: PathBuf,
    pub job_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregateSyncJob {
    pub version: u32,
    pub id: String,
    pub selection: String,
    pub trigger: SyncJobTrigger,
    pub state: SyncJobState,
    pub cancellation_requested: bool,
    pub total: usize,
    pub queued: usize,
    pub running: usize,
    pub succeeded: usize,
    pub conflicted: usize,
    pub paused: usize,
    pub cancelled: usize,
    pub failed: usize,
    pub children: Vec<AggregateSyncChildReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregateSyncChildReport {
    pub wiki_id: String,
    pub vault: PathBuf,
    pub job: SupervisedSyncJob,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdempotentEnqueueAggregateSyncReport {
    pub aggregate: AggregateSyncJob,
    pub replay: bool,
}

#[derive(Debug, Clone)]
pub struct ClaimedSyncJob {
    pub job: SupervisedSyncJob,
    pub cancellation: SyncCancellationToken,
}

#[derive(Debug)]
pub enum SupervisorError {
    Io(std::io::Error),
    Json(serde_json::Error),
    InvalidState(String),
    UnknownJob(String),
    Poisoned,
}

impl Display for SupervisorError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => Display::fmt(error, formatter),
            Self::Json(error) => Display::fmt(error, formatter),
            Self::InvalidState(detail) => formatter.write_str(detail),
            Self::UnknownJob(id) => write!(formatter, "unknown synchronization job `{id}`"),
            Self::Poisoned => formatter.write_str("synchronization supervisor lock is poisoned"),
        }
    }
}

impl Error for SupervisorError {}

impl From<std::io::Error> for SupervisorError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for SupervisorError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl SyncSupervisor {
    pub(crate) fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub(crate) fn notify_change(&self) {
        self.changes
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        for worker in self
            .workers
            .lock()
            .expect("worker registration lock")
            .iter()
        {
            worker.unpark();
        }
    }

    pub(crate) fn register_worker(&self) {
        let current = std::thread::current();
        let mut workers = self.workers.lock().expect("worker registration lock");
        if !workers.iter().any(|worker| worker.id() == current.id()) {
            workers.push(current);
        }
    }

    // Caller holds `writer` throughout. Publish only after durable replacement:
    // failed writes leave the committed ledger and idempotency records intact.
    // No asynchronous writes are pending at return, including during shutdown.
    fn persist(&self, inner: &SupervisorInner) -> Result<(), SupervisorError> {
        #[cfg(test)]
        self.persistence_probe.before_write()?;
        let changes = {
            let committed = self.inner.lock().map_err(|_| SupervisorError::Poisoned)?;
            LedgerChanges::between(&committed.state, &inner.state)
        };
        if changes.only_pending_polls() {
            return self.publish_volatile(inner.clone());
        }
        let mut store = self.store.lock().map_err(|_| SupervisorError::Poisoned)?;
        changes.write(store.open()?)?;
        *self.inner.lock().map_err(|_| SupervisorError::Poisoned)? = inner.clone();
        self.notify_change();
        Ok(())
    }

    /// Publishes a change that a restart would discard anyway (progress of a
    /// running job) without rewriting the durable ledger. On startup every
    /// running job returns to the queue with fresh status, so persisting each
    /// progress step would only cost I/O. Live progress is read from the
    /// running daemon instead.
    fn publish_volatile(&self, inner: SupervisorInner) -> Result<(), SupervisorError> {
        *self.inner.lock().map_err(|_| SupervisorError::Poisoned)? = inner;
        self.notify_change();
        Ok(())
    }

    pub fn user_default() -> Result<Self, SupervisorError> {
        let sync_state = vulcan_app::sync_state::SyncStateStore::user_default()
            .map_err(|error| SupervisorError::InvalidState(error.to_string()))?;
        Self::at(sync_state.root().join("daemon/jobs.json"))
    }

    pub fn at(state_path: impl Into<PathBuf>) -> Result<Self, SupervisorError> {
        let state_path = state_path.into();
        let (store, mut state) = open_ledger(&state_path)?;
        let mut queue = VecDeque::new();
        let mut cancellations = BTreeMap::new();
        for supervised in &mut state.jobs {
            if supervised.job.state == SyncJobState::Running {
                supervised.job.state = SyncJobState::Queued;
                supervised.job.status = Some(status_for(
                    &supervised.job,
                    SyncState::CapturePending,
                    Some("recovered after daemon restart".to_string()),
                ));
                push_trigger(&mut supervised.triggers, SyncJobTrigger::Recovery);
            }
            if supervised.job.state == SyncJobState::Queued {
                queue.push_back(supervised.job.id.clone());
                cancellations.insert(supervised.job.id.clone(), SyncCancellationToken::default());
            }
        }
        Ok(Self {
            #[cfg(test)]
            state_path,
            store: Mutex::new(store),
            writer: Mutex::new(()),
            #[cfg(test)]
            persistence_probe: PersistenceProbe::default(),
            changes: tokio::sync::watch::channel(0).0,
            workers: Mutex::new(Vec::new()),
            inner: Mutex::new(SupervisorInner {
                state,
                queue,
                cancellations,
            }),
        })
    }

    /// Opens the durable ledger for status inspection without recovering or
    /// re-queueing jobs owned by a running daemon process.
    pub fn inspect_at(state_path: impl Into<PathBuf>) -> Result<Self, SupervisorError> {
        let state_path = state_path.into();
        let state = load_state(&state_path)?;
        Ok(Self {
            #[cfg(test)]
            state_path,
            store: Mutex::new(LedgerStore::ReadOnly),
            writer: Mutex::new(()),
            #[cfg(test)]
            persistence_probe: PersistenceProbe::default(),
            changes: tokio::sync::watch::channel(0).0,
            workers: Mutex::new(Vec::new()),
            inner: Mutex::new(SupervisorInner {
                state,
                queue: VecDeque::new(),
                cancellations: BTreeMap::new(),
            }),
        })
    }

    pub fn enqueue(
        &self,
        wiki_id: impl Into<String>,
        vault: impl Into<PathBuf>,
        trigger: SyncJobTrigger,
    ) -> Result<EnqueueSyncReport, SupervisorError> {
        self.enqueue_inner(wiki_id.into(), vault.into(), trigger, None)
    }

    /// Queues an activity sync unless one is queued or running, or one
    /// started less than `freshness` ago. Ledger ids are ULIDs, so a job's
    /// id carries when it was queued; a terminal job queued within the
    /// window checked the remote more recently than that.
    pub fn enqueue_activity(
        &self,
        wiki_id: impl Into<String>,
        vault: impl Into<PathBuf>,
        freshness: std::time::Duration,
    ) -> Result<ActivityEnqueueReport, SupervisorError> {
        let wiki_id = wiki_id.into();
        let _writer = self.writer.lock().map_err(|_| SupervisorError::Poisoned)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| SupervisorError::Poisoned)?
            .clone();
        let mut queued = false;
        let mut running: Option<SupervisedSyncJob> = None;
        let mut latest_terminal: Option<&SupervisedSyncJob> = None;
        for job in inner
            .state
            .jobs
            .iter()
            .filter(|job| job.job.wiki_id.as_deref() == Some(wiki_id.as_str()))
        {
            match job.job.state {
                SyncJobState::Queued => queued = true,
                SyncJobState::Running => running = Some(job.clone()),
                SyncJobState::Cancelled => {}
                _ => {
                    if latest_terminal.is_none_or(|latest| latest.job.id < job.job.id) {
                        latest_terminal = Some(job);
                    }
                }
            }
        }
        if !queued {
            if let Some(job) = running {
                return Ok(ActivityEnqueueReport {
                    outcome: ActivityOutcome::Pending,
                    job,
                });
            }
            if let Some(latest) = latest_terminal {
                if ledger_id_age(&latest.job.id).is_some_and(|age| age < freshness) {
                    return Ok(ActivityEnqueueReport {
                        outcome: ActivityOutcome::Fresh,
                        job: latest.clone(),
                    });
                }
            }
        }
        let report = enqueue_locked(
            &mut inner,
            wiki_id,
            vault.into(),
            SyncJobTrigger::Activity,
            None,
        );
        trim_supervisor_state(&mut inner.state);
        self.persist(&inner)?;
        Ok(ActivityEnqueueReport {
            outcome: if report.coalesced {
                ActivityOutcome::Pending
            } else {
                ActivityOutcome::Queued
            },
            job: report.job,
        })
    }

    pub fn enqueue_watch(
        &self,
        wiki_id: impl Into<String>,
        vault: impl Into<PathBuf>,
        metadata: SyncWatchMetadata,
    ) -> Result<EnqueueSyncReport, SupervisorError> {
        let trigger = if metadata.safety_rescan {
            SyncJobTrigger::Recovery
        } else {
            SyncJobTrigger::Watch
        };
        self.enqueue_inner(wiki_id.into(), vault.into(), trigger, Some(metadata))
    }

    pub fn enqueue_idempotent(
        &self,
        scope: &str,
        key: &str,
        wiki_id: impl Into<String>,
        vault: impl Into<PathBuf>,
        trigger: SyncJobTrigger,
    ) -> Result<IdempotentEnqueueSyncReport, SupervisorError> {
        validate_idempotency_component("scope", scope)?;
        validate_idempotency_component("key", key)?;
        let wiki_id = wiki_id.into();
        let vault = vault.into();
        let _writer = self.writer.lock().map_err(|_| SupervisorError::Poisoned)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| SupervisorError::Poisoned)?
            .clone();
        if inner
            .state
            .aggregate_idempotency
            .iter()
            .any(|record| record.scope == scope && record.key == key)
        {
            return Err(SupervisorError::InvalidState(format!(
                "idempotency key `{key}` was already used for an aggregate synchronization request"
            )));
        }
        if let Some(record) = inner
            .state
            .idempotency
            .iter()
            .find(|record| record.scope == scope && record.key == key)
        {
            if record.wiki_id != wiki_id || record.vault != vault || record.trigger != trigger {
                return Err(SupervisorError::InvalidState(format!(
                    "idempotency key `{key}` was already used for a different synchronization request"
                )));
            }
            if let Some(job) = inner
                .state
                .jobs
                .iter()
                .find(|job| job.job.id == record.job_id)
                .cloned()
            {
                return Ok(IdempotentEnqueueSyncReport {
                    enqueue: EnqueueSyncReport {
                        job,
                        coalesced: true,
                    },
                    replay: true,
                });
            }
        }
        inner
            .state
            .idempotency
            .retain(|record| !(record.scope == scope && record.key == key));
        let enqueue = enqueue_locked(&mut inner, wiki_id.clone(), vault.clone(), trigger, None);
        inner.state.idempotency.push(SyncIdempotencyRecord {
            scope: scope.to_string(),
            key: key.to_string(),
            wiki_id,
            vault,
            trigger,
            job_id: enqueue.job.job.id.clone(),
        });
        trim_supervisor_state(&mut inner.state);
        self.persist(&inner)?;
        Ok(IdempotentEnqueueSyncReport {
            enqueue,
            replay: false,
        })
    }

    pub fn enqueue_aggregate_idempotent(
        &self,
        scope: &str,
        key: &str,
        selection: impl Into<String>,
        children: Vec<(String, PathBuf)>,
        trigger: SyncJobTrigger,
    ) -> Result<IdempotentEnqueueAggregateSyncReport, SupervisorError> {
        validate_idempotency_component("scope", scope)?;
        validate_idempotency_component("key", key)?;
        let selection = selection.into();
        validate_idempotency_component("selection", &selection)?;
        let children = normalize_aggregate_children(children)?;
        let _writer = self.writer.lock().map_err(|_| SupervisorError::Poisoned)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| SupervisorError::Poisoned)?
            .clone();
        if inner
            .state
            .idempotency
            .iter()
            .any(|record| record.scope == scope && record.key == key)
        {
            return Err(SupervisorError::InvalidState(format!(
                "idempotency key `{key}` was already used for a single-wiki synchronization request"
            )));
        }
        if let Some(record) = inner
            .state
            .aggregate_idempotency
            .iter()
            .find(|record| record.scope == scope && record.key == key)
        {
            let persisted = inner
                .state
                .aggregates
                .iter()
                .find(|aggregate| aggregate.id == record.aggregate_id)
                .ok_or_else(|| {
                    SupervisorError::InvalidState(format!(
                        "aggregate idempotency key `{key}` refers to a missing job"
                    ))
                })?;
            if persisted.selection != selection
                || persisted.trigger != trigger
                || !aggregate_request_matches(persisted, &children)
            {
                return Err(SupervisorError::InvalidState(format!(
                    "idempotency key `{key}` was already used for a different aggregate synchronization request"
                )));
            }
            return Ok(IdempotentEnqueueAggregateSyncReport {
                aggregate: aggregate_report(&inner, persisted)?,
                replay: true,
            });
        }

        let mut child_records = Vec::with_capacity(children.len());
        for (wiki_id, vault) in children {
            let enqueue = enqueue_locked(&mut inner, wiki_id.clone(), vault.clone(), trigger, None);
            child_records.push(AggregateSyncChild {
                wiki_id,
                vault,
                job_id: enqueue.job.job.id,
            });
        }
        let id = new_ledger_id();
        let persisted = PersistedAggregateSyncJob {
            version: SYNC_CONTRACT_VERSION,
            id: id.clone(),
            selection,
            trigger,
            cancelled: false,
            children: child_records,
        };
        inner.state.aggregates.push(persisted);
        inner
            .state
            .aggregate_idempotency
            .push(AggregateSyncIdempotencyRecord {
                scope: scope.to_string(),
                key: key.to_string(),
                aggregate_id: id.clone(),
            });
        trim_supervisor_state(&mut inner.state);
        self.persist(&inner)?;
        let persisted = inner
            .state
            .aggregates
            .iter()
            .find(|aggregate| aggregate.id == id)
            .expect("new aggregate survives retention");
        Ok(IdempotentEnqueueAggregateSyncReport {
            aggregate: aggregate_report(&inner, persisted)?,
            replay: false,
        })
    }

    fn enqueue_inner(
        &self,
        wiki_id: String,
        vault: PathBuf,
        trigger: SyncJobTrigger,
        watch: Option<SyncWatchMetadata>,
    ) -> Result<EnqueueSyncReport, SupervisorError> {
        let _writer = self.writer.lock().map_err(|_| SupervisorError::Poisoned)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| SupervisorError::Poisoned)?
            .clone();
        let report = enqueue_locked(&mut inner, wiki_id, vault, trigger, watch);
        trim_supervisor_state(&mut inner.state);
        self.persist(&inner)?;
        Ok(report)
    }

    /// Waits without timers or disk I/O. Register before checking state so a
    /// concurrent enqueue/cancellation leaves an unpark token for this thread.
    pub(crate) fn wait_for_work(
        &self,
        stop: &crate::shutdown::ShutdownSignal,
    ) -> Result<(), SupervisorError> {
        self.register_worker();
        stop.register_current_thread();
        while !stop.is_cancelled() {
            let ready = {
                let inner = self.inner.lock().map_err(|_| SupervisorError::Poisoned)?;
                !inner.queue.is_empty()
                    && inner.state.jobs.iter().any(|job| {
                        job.job.state == SyncJobState::Queued
                            && !inner.state.jobs.iter().any(|other| {
                                other.job.wiki_id == job.job.wiki_id
                                    && other.job.state == SyncJobState::Running
                            })
                    })
            };
            if ready {
                break;
            }
            std::thread::park();
        }
        Ok(())
    }

    pub fn claim_next(&self) -> Result<Option<ClaimedSyncJob>, SupervisorError> {
        let _writer = self.writer.lock().map_err(|_| SupervisorError::Poisoned)?;
        let committed = self.inner.lock().map_err(|_| SupervisorError::Poisoned)?;
        if committed.queue.is_empty() {
            return Ok(None);
        }
        let mut inner = committed.clone();
        drop(committed);
        let mut deferred = VecDeque::new();
        let claimed = loop {
            let Some(id) = inner.queue.pop_front() else {
                break None;
            };
            let Some(index) = inner
                .state
                .jobs
                .iter()
                .position(|candidate| candidate.job.id == id)
            else {
                continue;
            };
            if inner.state.jobs[index].job.state != SyncJobState::Queued {
                continue;
            }
            let wiki_id = inner.state.jobs[index].job.wiki_id.clone();
            let wiki_running = inner.state.jobs.iter().any(|candidate| {
                candidate.job.wiki_id == wiki_id && candidate.job.state == SyncJobState::Running
            });
            if wiki_running {
                deferred.push_back(id);
                continue;
            }
            inner.state.jobs[index].job.state = SyncJobState::Running;
            let status = status_for(
                &inner.state.jobs[index].job,
                SyncState::CapturePending,
                None,
            );
            inner.state.jobs[index].job.status = Some(status);
            let job = inner.state.jobs[index].clone();
            let cancellation = inner.cancellations.entry(id).or_default().clone();
            break Some(ClaimedSyncJob { job, cancellation });
        };
        inner.queue.extend(deferred);
        // Removing stale queue entries or deferring blocked jobs only changes
        // the in-memory queue. An empty claim must not serialize and fsync the
        // entire retained history on every idle worker iteration.
        // A claim stays durable: a restart must know the job was interrupted
        // so it can requeue it with the `Recovery` trigger. Jobs only remote
        // polling asked for are the exception (see `persist`): the startup
        // sync of every vault replaces them.
        if claimed.is_some() {
            self.persist(&inner)?;
        } else {
            // Queue maintenance is not durable state. Keep stale-ID removal
            // and deferred ordering without rewriting the unchanged ledger.
            self.inner
                .lock()
                .map_err(|_| SupervisorError::Poisoned)?
                .queue = inner.queue;
        }
        Ok(claimed)
    }

    pub fn complete(
        &self,
        id: &str,
        state: SyncJobState,
        status: Option<SyncStatus>,
        error: Option<SyncError>,
    ) -> Result<SupervisedSyncJob, SupervisorError> {
        if matches!(state, SyncJobState::Queued | SyncJobState::Running) {
            return Err(SupervisorError::InvalidState(
                "completion requires a terminal job state".to_string(),
            ));
        }
        let _writer = self.writer.lock().map_err(|_| SupervisorError::Poisoned)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| SupervisorError::Poisoned)?
            .clone();
        let job = inner
            .state
            .jobs
            .iter_mut()
            .find(|candidate| candidate.job.id == id)
            .ok_or_else(|| SupervisorError::UnknownJob(id.to_string()))?;
        job.job.state = state;
        job.job.status = status;
        job.job.error = error;
        let completed = job.clone();
        inner.cancellations.remove(id);
        self.persist(&inner)?;
        Ok(completed)
    }

    pub fn update_running_status(
        &self,
        id: &str,
        status: SyncStatus,
    ) -> Result<SupervisedSyncJob, SupervisorError> {
        let _writer = self.writer.lock().map_err(|_| SupervisorError::Poisoned)?;
        let committed = self.inner.lock().map_err(|_| SupervisorError::Poisoned)?;
        let job = committed
            .state
            .jobs
            .iter()
            .find(|candidate| candidate.job.id == id)
            .ok_or_else(|| SupervisorError::UnknownJob(id.to_string()))?;
        if job.job.state != SyncJobState::Running {
            return Err(SupervisorError::InvalidState(format!(
                "synchronization job `{id}` is not running"
            )));
        }
        if job.job.status.as_ref() == Some(&status) {
            return Ok(job.clone());
        }
        let mut inner = committed.clone();
        drop(committed);
        let job = inner
            .state
            .jobs
            .iter_mut()
            .find(|job| job.job.id == id)
            .expect("validated job in cloned transaction");
        job.job.status = Some(status);
        let updated = job.clone();
        self.publish_volatile(inner)?;
        Ok(updated)
    }

    pub fn cancel(&self, id: &str) -> Result<SupervisedSyncJob, SupervisorError> {
        let _writer = self.writer.lock().map_err(|_| SupervisorError::Poisoned)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| SupervisorError::Poisoned)?
            .clone();
        let (job, cancellation) = cancel_locked(&mut inner, id)?;
        self.persist(&inner)?;
        if let Some(cancellation) = cancellation {
            cancellation.cancel();
        }
        Ok(job)
    }

    pub fn get(&self, id: &str) -> Result<Option<SupervisedSyncJob>, SupervisorError> {
        let inner = self.inner.lock().map_err(|_| SupervisorError::Poisoned)?;
        Ok(inner
            .state
            .jobs
            .iter()
            .find(|candidate| candidate.job.id == id)
            .cloned())
    }

    pub fn list(&self) -> Result<Vec<SupervisedSyncJob>, SupervisorError> {
        let inner = self.inner.lock().map_err(|_| SupervisorError::Poisoned)?;
        Ok(inner.state.jobs.clone())
    }

    pub fn aggregate(&self, id: &str) -> Result<Option<AggregateSyncJob>, SupervisorError> {
        let inner = self.inner.lock().map_err(|_| SupervisorError::Poisoned)?;
        inner
            .state
            .aggregates
            .iter()
            .find(|aggregate| aggregate.id == id)
            .map(|aggregate| aggregate_report(&inner, aggregate))
            .transpose()
    }

    pub fn list_aggregates(&self) -> Result<Vec<AggregateSyncJob>, SupervisorError> {
        let inner = self.inner.lock().map_err(|_| SupervisorError::Poisoned)?;
        inner
            .state
            .aggregates
            .iter()
            .map(|aggregate| aggregate_report(&inner, aggregate))
            .collect()
    }

    pub fn cancel_aggregate(&self, id: &str) -> Result<AggregateSyncJob, SupervisorError> {
        let _writer = self.writer.lock().map_err(|_| SupervisorError::Poisoned)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| SupervisorError::Poisoned)?
            .clone();
        let index = inner
            .state
            .aggregates
            .iter()
            .position(|aggregate| aggregate.id == id)
            .ok_or_else(|| SupervisorError::UnknownJob(id.to_string()))?;
        inner.state.aggregates[index].cancelled = true;
        let children = inner.state.aggregates[index].children.clone();
        let mut cancellations = Vec::new();
        for child in children {
            let requested_elsewhere = inner.state.aggregates.iter().any(|aggregate| {
                aggregate.id != id
                    && !aggregate.cancelled
                    && aggregate
                        .children
                        .iter()
                        .any(|candidate| candidate.job_id == child.job_id)
            });
            if !requested_elsewhere {
                let (_, cancellation) = cancel_locked(&mut inner, &child.job_id)?;
                cancellations.extend(cancellation);
            }
        }
        self.persist(&inner)?;
        for cancellation in cancellations {
            cancellation.cancel();
        }
        let aggregate = inner
            .state
            .aggregates
            .iter()
            .find(|aggregate| aggregate.id == id)
            .expect("aggregate remains while locked");
        aggregate_report(&inner, aggregate)
    }
}

fn cancel_locked(
    inner: &mut SupervisorInner,
    id: &str,
) -> Result<(SupervisedSyncJob, Option<SyncCancellationToken>), SupervisorError> {
    let index = inner
        .state
        .jobs
        .iter()
        .position(|candidate| candidate.job.id == id)
        .ok_or_else(|| SupervisorError::UnknownJob(id.to_string()))?;
    let cancellation = match inner.state.jobs[index].job.state {
        SyncJobState::Queued => {
            inner.state.jobs[index].job.state = SyncJobState::Cancelled;
            inner.cancellations.remove(id);
            None
        }
        SyncJobState::Running => inner.cancellations.get(id).cloned(),
        _ => None,
    };
    Ok((inner.state.jobs[index].clone(), cancellation))
}

fn normalize_aggregate_children(
    mut children: Vec<(String, PathBuf)>,
) -> Result<Vec<(String, PathBuf)>, SupervisorError> {
    if children.is_empty() || children.len() > MAX_AGGREGATE_CHILDREN {
        return Err(SupervisorError::InvalidState(format!(
            "aggregate synchronization requires 1-{MAX_AGGREGATE_CHILDREN} child wikis"
        )));
    }
    children.sort_by(|left, right| left.0.cmp(&right.0));
    if children
        .windows(2)
        .any(|pair| pair[0].0.as_str() == pair[1].0.as_str())
    {
        return Err(SupervisorError::InvalidState(
            "aggregate synchronization contains a duplicate wiki ID".to_string(),
        ));
    }
    Ok(children)
}

fn aggregate_request_matches(
    aggregate: &PersistedAggregateSyncJob,
    requested: &[(String, PathBuf)],
) -> bool {
    aggregate.children.len() == requested.len()
        && aggregate
            .children
            .iter()
            .zip(requested)
            .all(|(child, (wiki_id, vault))| &child.wiki_id == wiki_id && &child.vault == vault)
}

fn aggregate_report(
    inner: &SupervisorInner,
    aggregate: &PersistedAggregateSyncJob,
) -> Result<AggregateSyncJob, SupervisorError> {
    let children = aggregate
        .children
        .iter()
        .map(|child| {
            let job = inner
                .state
                .jobs
                .iter()
                .find(|job| job.job.id == child.job_id)
                .cloned()
                .ok_or_else(|| {
                    SupervisorError::InvalidState(format!(
                        "aggregate synchronization job `{}` refers to missing child `{}`",
                        aggregate.id, child.job_id
                    ))
                })?;
            Ok(AggregateSyncChildReport {
                wiki_id: child.wiki_id.clone(),
                vault: child.vault.clone(),
                job,
            })
        })
        .collect::<Result<Vec<_>, SupervisorError>>()?;
    let count = |state| {
        children
            .iter()
            .filter(|child| child.job.job.state == state)
            .count()
    };
    let queued = count(SyncJobState::Queued);
    let running = count(SyncJobState::Running);
    let succeeded = count(SyncJobState::Succeeded);
    let conflicted = count(SyncJobState::Conflicted);
    let paused = count(SyncJobState::Paused);
    let cancelled = count(SyncJobState::Cancelled);
    let failed = count(SyncJobState::Failed);
    let state = if aggregate.cancelled {
        SyncJobState::Cancelled
    } else if running > 0 {
        SyncJobState::Running
    } else if queued > 0 {
        SyncJobState::Queued
    } else if failed > 0 {
        SyncJobState::Failed
    } else if conflicted > 0 {
        SyncJobState::Conflicted
    } else if paused > 0 {
        SyncJobState::Paused
    } else if cancelled > 0 {
        SyncJobState::Cancelled
    } else {
        SyncJobState::Succeeded
    };
    Ok(AggregateSyncJob {
        version: aggregate.version,
        id: aggregate.id.clone(),
        selection: aggregate.selection.clone(),
        trigger: aggregate.trigger,
        state,
        cancellation_requested: aggregate.cancelled,
        total: children.len(),
        queued,
        running,
        succeeded,
        conflicted,
        paused,
        cancelled,
        failed,
        children,
    })
}

fn status_for(job: &SyncJob, state: SyncState, detail: Option<String>) -> SyncStatus {
    SyncStatus {
        pause: None,
        state,
        backend: job.backend.clone(),
        vault: job.vault.clone(),
        local_revision: None,
        remote_revision: None,
        accepted_revision: None,
        unresolved_conflicts: 0,
        detail,
    }
}

fn push_trigger(triggers: &mut Vec<SyncJobTrigger>, trigger: SyncJobTrigger) {
    if !triggers.contains(&trigger) {
        triggers.push(trigger);
    }
}

fn merge_watch_metadata(
    current: &mut Option<SyncWatchMetadata>,
    incoming: Option<SyncWatchMetadata>,
) {
    let Some(incoming) = incoming else {
        return;
    };
    let current = current.get_or_insert_with(SyncWatchMetadata::default);
    current.event_count = current.event_count.saturating_add(incoming.event_count);
    current.untagged_events = current
        .untagged_events
        .saturating_add(incoming.untagged_events);
    current.safety_rescan |= incoming.safety_rescan;
    merge_bounded(&mut current.paths, incoming.paths, MAX_WATCH_PATHS);
    merge_bounded(
        &mut current.self_generated_transactions,
        incoming.self_generated_transactions,
        MAX_WATCH_TRANSACTIONS,
    );
    merge_bounded(
        &mut current.watcher_errors,
        incoming.watcher_errors,
        MAX_WATCH_TRANSACTIONS,
    );
}

fn merge_bounded(current: &mut Vec<String>, incoming: Vec<String>, limit: usize) {
    current.extend(incoming);
    current.sort();
    current.dedup();
    current.truncate(limit);
}

fn enqueue_locked(
    inner: &mut SupervisorInner,
    wiki_id: String,
    vault: PathBuf,
    trigger: SyncJobTrigger,
    watch: Option<SyncWatchMetadata>,
) -> EnqueueSyncReport {
    if let Some(existing) = inner.state.jobs.iter_mut().find(|candidate| {
        candidate.job.wiki_id.as_deref() == Some(wiki_id.as_str())
            && candidate.job.state == SyncJobState::Queued
    }) {
        push_trigger(&mut existing.triggers, trigger);
        merge_watch_metadata(&mut existing.watch, watch);
        return EnqueueSyncReport {
            job: existing.clone(),
            coalesced: true,
        };
    }
    let id = new_ledger_id();
    let job = SyncJob {
        version: SYNC_CONTRACT_VERSION,
        id: id.clone(),
        wiki_id: Some(wiki_id),
        backend: "git".to_string(),
        vault,
        trigger,
        state: SyncJobState::Queued,
        status: None,
        error: None,
    };
    let supervised = SupervisedSyncJob {
        job,
        triggers: vec![trigger],
        watch,
    };
    inner.state.jobs.push(supervised.clone());
    inner.queue.push_back(id.clone());
    inner
        .cancellations
        .insert(id, SyncCancellationToken::default());
    EnqueueSyncReport {
        job: supervised,
        coalesced: false,
    }
}

fn validate_idempotency_component(label: &str, value: &str) -> Result<(), SupervisorError> {
    if value.is_empty()
        || value.len() > MAX_IDEMPOTENCY_COMPONENT_BYTES
        || value.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(SupervisorError::InvalidState(format!(
            "idempotency {label} must contain 1-{MAX_IDEMPOTENCY_COMPONENT_BYTES} non-control bytes"
        )));
    }
    Ok(())
}

fn trim_supervisor_state(state: &mut PersistedSupervisorState) {
    trim_terminal_aggregates(state);
    let protected_children = state
        .aggregates
        .iter()
        .flat_map(|aggregate| aggregate.children.iter().map(|child| child.job_id.clone()))
        .collect::<std::collections::BTreeSet<_>>();
    trim_terminal_jobs(&mut state.jobs, &protected_children);
    state
        .idempotency
        .retain(|record| state.jobs.iter().any(|job| job.job.id == record.job_id));
    if state.idempotency.len() > MAX_IDEMPOTENCY_RECORDS {
        state
            .idempotency
            .drain(..state.idempotency.len() - MAX_IDEMPOTENCY_RECORDS);
    }
    state.aggregate_idempotency.retain(|record| {
        state
            .aggregates
            .iter()
            .any(|aggregate| aggregate.id == record.aggregate_id)
    });
    if state.aggregate_idempotency.len() > MAX_IDEMPOTENCY_RECORDS {
        state
            .aggregate_idempotency
            .drain(..state.aggregate_idempotency.len() - MAX_IDEMPOTENCY_RECORDS);
    }
}

fn trim_terminal_aggregates(state: &mut PersistedSupervisorState) {
    let mut terminal = state
        .aggregates
        .iter()
        .filter(|aggregate| {
            aggregate.cancelled
                || aggregate.children.iter().all(|child| {
                    state.jobs.iter().any(|job| {
                        job.job.id == child.job_id
                            && !matches!(
                                job.job.state,
                                SyncJobState::Queued | SyncJobState::Running
                            )
                    })
                })
        })
        .count();
    let mut retained_children = state
        .aggregates
        .iter()
        .map(|aggregate| aggregate.children.len())
        .sum::<usize>();
    while terminal > MAX_RETAINED_AGGREGATES || retained_children > MAX_RETAINED_AGGREGATE_CHILDREN
    {
        let Some(index) = state.aggregates.iter().position(|aggregate| {
            aggregate.cancelled
                || aggregate.children.iter().all(|child| {
                    state.jobs.iter().any(|job| {
                        job.job.id == child.job_id
                            && !matches!(
                                job.job.state,
                                SyncJobState::Queued | SyncJobState::Running
                            )
                    })
                })
        }) else {
            break;
        };
        retained_children -= state.aggregates[index].children.len();
        state.aggregates.remove(index);
        terminal -= 1;
    }
}

fn trim_terminal_jobs(
    jobs: &mut Vec<SupervisedSyncJob>,
    protected: &std::collections::BTreeSet<String>,
) {
    let mut terminal = jobs
        .iter()
        .filter(|job| !matches!(job.job.state, SyncJobState::Queued | SyncJobState::Running))
        .count();
    while terminal > MAX_RETAINED_JOBS {
        let Some(index) = jobs.iter().position(|job| {
            !matches!(job.job.state, SyncJobState::Queued | SyncJobState::Running)
                && !protected.contains(&job.job.id)
        }) else {
            break;
        };
        jobs.remove(index);
        terminal -= 1;
    }
}

/// Rows of each collection are keyed so that key order is creation order:
/// ledger IDs are monotonic ULIDs, and idempotency rows lead with the ID of
/// the job or aggregate they map to.
const LEDGER_JOBS: &str = "jobs";
const LEDGER_IDEMPOTENCY: &str = "idempotency";
const LEDGER_AGGREGATES: &str = "aggregates";
const LEDGER_AGGREGATE_IDEMPOTENCY: &str = "aggregate_idempotency";
const LEDGER_KEY_SEPARATOR: char = '\u{1f}';

/// A new job or aggregate ID. IDs are monotonic within the process, so a
/// ledger loaded in key order keeps creation order even within a millisecond.
// `Ulid::default()` is the nil ID, so the suggested `unwrap_or_default` would
// hand out a constant ID whenever the monotonic generator is unavailable.
#[allow(clippy::unwrap_or_default)]
fn new_ledger_id() -> String {
    static GENERATOR: Mutex<ulid::Generator> = Mutex::new(ulid::Generator::new());
    GENERATOR
        .lock()
        .ok()
        .and_then(|mut generator| generator.generate().ok())
        .unwrap_or_else(Ulid::new)
        .to_string()
        .to_ascii_lowercase()
}

/// How long ago a ledger id was generated, from its ULID timestamp.
fn ledger_id_age(id: &str) -> Option<std::time::Duration> {
    let ulid = Ulid::from_string(&id.to_ascii_uppercase()).ok()?;
    std::time::SystemTime::now()
        .duration_since(ulid.datetime())
        .ok()
}

fn ledger_store_path(state_path: &Path) -> PathBuf {
    state_path.with_extension("sqlite")
}

#[allow(clippy::needless_pass_by_value)] // Passed directly to `map_err`.
fn store_error(error: vulcan_app::AppError) -> SupervisorError {
    SupervisorError::InvalidState(format!("supervisor ledger: {error}"))
}

fn idempotency_key(record: &SyncIdempotencyRecord) -> String {
    format!(
        "{}{LEDGER_KEY_SEPARATOR}{}{LEDGER_KEY_SEPARATOR}{}",
        record.job_id, record.scope, record.key
    )
}

fn aggregate_idempotency_key(record: &AggregateSyncIdempotencyRecord) -> String {
    format!(
        "{}{LEDGER_KEY_SEPARATOR}{}{LEDGER_KEY_SEPARATOR}{}",
        record.aggregate_id, record.scope, record.key
    )
}

#[derive(Serialize)]
#[serde(untagged)]
enum LedgerRow<'a> {
    Job(&'a SupervisedSyncJob),
    Idempotency(&'a SyncIdempotencyRecord),
    Aggregate(&'a PersistedAggregateSyncJob),
    AggregateIdempotency(&'a AggregateSyncIdempotencyRecord),
}

/// The rows that differ between two ledger states, so a transition writes
/// only what it changed instead of the whole retained history.
#[derive(Default)]
struct LedgerChanges<'a> {
    puts: Vec<(&'static str, String, LedgerRow<'a>)>,
    deletes: Vec<(&'static str, String)>,
}

impl<'a> LedgerChanges<'a> {
    fn between(old: &PersistedSupervisorState, new: &'a PersistedSupervisorState) -> Self {
        let mut changes = Self::default();
        changes.diff(
            LEDGER_JOBS,
            &old.jobs,
            &new.jobs,
            |job| job.job.id.clone(),
            LedgerRow::Job,
        );
        changes.diff(
            LEDGER_IDEMPOTENCY,
            &old.idempotency,
            &new.idempotency,
            idempotency_key,
            LedgerRow::Idempotency,
        );
        changes.diff(
            LEDGER_AGGREGATES,
            &old.aggregates,
            &new.aggregates,
            |aggregate| aggregate.id.clone(),
            LedgerRow::Aggregate,
        );
        changes.diff(
            LEDGER_AGGREGATE_IDEMPOTENCY,
            &old.aggregate_idempotency,
            &new.aggregate_idempotency,
            aggregate_idempotency_key,
            LedgerRow::AggregateIdempotency,
        );
        changes
    }

    /// Whether the change only queues or starts jobs that remote polling
    /// alone asked for. Those need not be durable: a restart forgets them,
    /// and its startup sync of every vault replaces them, so an idle daemon
    /// polling its remotes does not fsync the ledger twice per poll. The
    /// job's terminal state is written in full and stays durable.
    fn only_pending_polls(&self) -> bool {
        !self.puts.is_empty()
            && self.deletes.is_empty()
            && self.puts.iter().all(|(_, _, row)| {
                matches!(row, LedgerRow::Job(job)
                    if matches!(job.job.state, SyncJobState::Queued | SyncJobState::Running)
                        && job.triggers.iter().all(|trigger| *trigger == SyncJobTrigger::Poll))
            })
    }

    /// Every row of `state`, for an initial write.
    fn all(state: &'a PersistedSupervisorState) -> Self {
        Self::between(&PersistedSupervisorState::default(), state)
    }

    fn diff<V: PartialEq>(
        &mut self,
        namespace: &'static str,
        old: &[V],
        new: &'a [V],
        key: impl Fn(&V) -> String,
        row: impl Fn(&'a V) -> LedgerRow<'a>,
    ) {
        let mut previous = old
            .iter()
            .map(|value| (key(value), value))
            .collect::<BTreeMap<_, _>>();
        for value in new {
            let key = key(value);
            if previous.remove(&key) != Some(value) {
                self.puts.push((namespace, key, row(value)));
            }
        }
        self.deletes
            .extend(previous.into_keys().map(|key| (namespace, key)));
    }

    fn write(&self, store: &mut KeyedStateStore) -> Result<(), SupervisorError> {
        store
            .write(|writer| {
                for (namespace, key) in &self.deletes {
                    writer.delete(namespace, key)?;
                }
                for (namespace, key, row) in &self.puts {
                    writer.put(namespace, key, row)?;
                }
                writer.set_meta("version", &SYNC_SUPERVISOR_STATE_VERSION)?;
                writer.mark_initialized()
            })
            .map_err(store_error)
    }
}

/// Where a writable supervisor keeps its ledger rows.
enum LedgerStore {
    /// No ledger exists yet; the store is created by the first write, so an
    /// idle daemon never creates or touches it.
    Unopened(PathBuf),
    Open(KeyedStateStore),
    /// Status inspection must never write.
    ReadOnly,
}

impl std::fmt::Debug for LedgerStore {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unopened(path) => formatter.debug_tuple("Unopened").field(path).finish(),
            Self::Open(store) => formatter.debug_tuple("Open").field(store).finish(),
            Self::ReadOnly => formatter.write_str("ReadOnly"),
        }
    }
}

impl LedgerStore {
    fn open(&mut self) -> Result<&mut KeyedStateStore, SupervisorError> {
        if let Self::Unopened(path) = self {
            *self = Self::Open(KeyedStateStore::open(path).map_err(store_error)?);
        }
        match self {
            Self::Open(store) => Ok(store),
            Self::ReadOnly => Err(SupervisorError::InvalidState(
                "an inspected supervisor ledger is read-only".to_string(),
            )),
            Self::Unopened(_) => unreachable!("the store was just opened"),
        }
    }
}

/// Opens the ledger for writing, importing a JSON ledger from earlier
/// versions once and keeping it as `jobs.json.migrated`.
fn open_ledger(
    state_path: &Path,
) -> Result<(LedgerStore, PersistedSupervisorState), SupervisorError> {
    let store_path = ledger_store_path(state_path);
    if store_path.is_file() {
        let mut store = KeyedStateStore::open(&store_path).map_err(store_error)?;
        if store.is_initialized().map_err(store_error)? {
            let state = load_ledger(&store)?;
            return Ok((LedgerStore::Open(store), state));
        }
        let state = load_legacy_state(state_path)?;
        migrate_legacy_ledger(state_path, &mut store, &state)?;
        return Ok((LedgerStore::Open(store), state));
    }
    if !state_path.is_file() {
        return Ok((
            LedgerStore::Unopened(store_path),
            PersistedSupervisorState::default(),
        ));
    }
    let state = load_legacy_state(state_path)?;
    let mut store = KeyedStateStore::open(&store_path).map_err(store_error)?;
    migrate_legacy_ledger(state_path, &mut store, &state)?;
    Ok((LedgerStore::Open(store), state))
}

fn migrate_legacy_ledger(
    state_path: &Path,
    store: &mut KeyedStateStore,
    state: &PersistedSupervisorState,
) -> Result<(), SupervisorError> {
    LedgerChanges::all(state).write(store)?;
    if state_path.is_file() {
        fs::rename(state_path, state_path.with_extension("json.migrated"))?;
    }
    Ok(())
}

/// Reads the ledger without creating or migrating anything.
fn load_state(state_path: &Path) -> Result<PersistedSupervisorState, SupervisorError> {
    match KeyedStateStore::open_read_only(&ledger_store_path(state_path)).map_err(store_error)? {
        Some(store) => load_ledger(&store),
        None => load_legacy_state(state_path),
    }
}

fn load_ledger(store: &KeyedStateStore) -> Result<PersistedSupervisorState, SupervisorError> {
    let version = store
        .meta::<u32>("version")
        .map_err(store_error)?
        .unwrap_or(SYNC_SUPERVISOR_STATE_VERSION);
    if version != SYNC_SUPERVISOR_STATE_VERSION {
        return Err(SupervisorError::InvalidState(format!(
            "unsupported supervisor state version {version}"
        )));
    }
    Ok(PersistedSupervisorState {
        version,
        jobs: ledger_rows(store, LEDGER_JOBS)?,
        idempotency: ledger_rows(store, LEDGER_IDEMPOTENCY)?,
        aggregates: ledger_rows(store, LEDGER_AGGREGATES)?,
        aggregate_idempotency: ledger_rows(store, LEDGER_AGGREGATE_IDEMPOTENCY)?,
    })
}

/// The rows of one collection in key order, which is creation order.
fn ledger_rows<T: serde::de::DeserializeOwned>(
    store: &KeyedStateStore,
    namespace: &str,
) -> Result<Vec<T>, SupervisorError> {
    Ok(store
        .load_entries::<T>(namespace)
        .map_err(store_error)?
        .into_values()
        .collect())
}

/// Reads a JSON ledger written before the keyed store.
fn load_legacy_state(path: &Path) -> Result<PersistedSupervisorState, SupervisorError> {
    let Some(bytes) = vulcan_core::durable::read_bounded(path, MAX_LEGACY_STATE_BYTES)? else {
        return Ok(PersistedSupervisorState::default());
    };
    let state: PersistedSupervisorState = serde_json::from_slice(&bytes)?;
    if state.version != SYNC_SUPERVISOR_STATE_VERSION {
        return Err(SupervisorError::InvalidState(format!(
            "unsupported supervisor state version {}",
            state.version
        )));
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn supervisor(root: &Path) -> SyncSupervisor {
        SyncSupervisor::at(root.join("jobs.json")).expect("supervisor")
    }

    #[test]
    fn pending_poll_jobs_stay_in_memory_until_they_finish() {
        let temporary = tempdir().unwrap();
        let supervisor = supervisor(temporary.path());
        let alpha = temporary.path().join("alpha");
        let queued = supervisor
            .enqueue("alpha", &alpha, SyncJobTrigger::Poll)
            .unwrap();
        let reopened = || SyncSupervisor::at(temporary.path().join("jobs.json")).unwrap();
        assert!(reopened().list().unwrap().is_empty(), "queued poll");
        let claimed = supervisor.claim_next().unwrap().unwrap();
        assert_eq!(claimed.job.job.id, queued.job.job.id);
        assert!(reopened().list().unwrap().is_empty(), "running poll");
        supervisor
            .complete(&queued.job.job.id, SyncJobState::Succeeded, None, None)
            .unwrap();
        let retained = reopened().list().unwrap();
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].job.state, SyncJobState::Succeeded);
        assert_eq!(retained[0].triggers, vec![SyncJobTrigger::Poll]);

        // Any other trigger, alone or joined with a poll, stays durable.
        supervisor
            .enqueue("alpha", &alpha, SyncJobTrigger::Poll)
            .unwrap();
        supervisor
            .enqueue("alpha", &alpha, SyncJobTrigger::Manual)
            .unwrap();
        let pending = reopened()
            .list()
            .unwrap()
            .into_iter()
            .filter(|job| job.job.state == SyncJobState::Queued)
            .collect::<Vec<_>>();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].triggers,
            vec![SyncJobTrigger::Poll, SyncJobTrigger::Manual]
        );
    }

    #[test]
    fn activity_queues_joins_and_skips_a_fresh_sync() {
        let temporary = tempdir().unwrap();
        let supervisor = supervisor(temporary.path());
        let minute = std::time::Duration::from_secs(60);

        let queued = supervisor
            .enqueue_activity("alpha", temporary.path(), minute)
            .unwrap();
        assert_eq!(queued.outcome, ActivityOutcome::Queued);
        assert_eq!(queued.job.job.trigger, SyncJobTrigger::Activity);
        let joined = supervisor
            .enqueue_activity("alpha", temporary.path(), minute)
            .unwrap();
        assert_eq!(joined.outcome, ActivityOutcome::Pending);
        assert_eq!(joined.job.job.id, queued.job.job.id);

        let claimed = supervisor.claim_next().unwrap().unwrap();
        let running = supervisor
            .enqueue_activity("alpha", temporary.path(), minute)
            .unwrap();
        assert_eq!(running.outcome, ActivityOutcome::Pending);
        assert_eq!(running.job.job.id, claimed.job.job.id);
        assert_eq!(
            supervisor.list().unwrap().len(),
            1,
            "a running sync is joined"
        );

        supervisor
            .complete(&claimed.job.job.id, SyncJobState::Succeeded, None, None)
            .unwrap();
        let fresh = supervisor
            .enqueue_activity("alpha", temporary.path(), minute)
            .unwrap();
        assert_eq!(fresh.outcome, ActivityOutcome::Fresh);
        assert_eq!(fresh.job.job.id, claimed.job.job.id);

        let stale = supervisor
            .enqueue_activity("alpha", temporary.path(), std::time::Duration::ZERO)
            .unwrap();
        assert_eq!(stale.outcome, ActivityOutcome::Queued);
        assert_ne!(stale.job.job.id, claimed.job.job.id);
        let other = supervisor
            .enqueue_activity("beta", temporary.path(), minute)
            .unwrap();
        assert_eq!(
            other.outcome,
            ActivityOutcome::Queued,
            "wikis are independent"
        );
    }

    #[test]
    fn repeated_progress_skips_writes_and_notifications() {
        use std::sync::atomic::Ordering;
        let temporary = tempdir().unwrap();
        let supervisor = supervisor(temporary.path());
        supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Manual)
            .unwrap();
        let claimed = supervisor.claim_next().unwrap().unwrap();
        let mut changes = supervisor.subscribe_changes();
        let before = supervisor.persistence_probe.writes.load(Ordering::SeqCst);
        let mut status = claimed.job.job.status.unwrap();
        let claimed_status = status.clone();
        for _ in 0..100 {
            supervisor
                .update_running_status(&claimed.job.job.id, status.clone())
                .unwrap();
        }
        assert_eq!(
            supervisor.persistence_probe.writes.load(Ordering::SeqCst),
            before
        );
        assert!(!changes.has_changed().unwrap());
        status.state = SyncState::Fetching;
        supervisor
            .update_running_status(&claimed.job.job.id, status.clone())
            .unwrap();
        assert!(changes.has_changed().unwrap());
        changes.borrow_and_update();
        for _ in 0..100 {
            supervisor
                .update_running_status(&claimed.job.job.id, status.clone())
                .unwrap();
        }
        assert_eq!(
            supervisor.persistence_probe.writes.load(Ordering::SeqCst),
            before,
            "progress is published in memory, never written to the ledger"
        );
        assert!(!changes.has_changed().unwrap());
        assert_eq!(
            supervisor.list().unwrap()[0].job.status,
            Some(status),
            "readers of the running supervisor see the latest progress"
        );
        assert_eq!(
            load_state(&supervisor.state_path).unwrap().jobs[0]
                .job
                .status,
            Some(claimed_status)
        );
    }

    #[test]
    fn a_running_vault_does_not_hold_up_the_other_executors() {
        let temporary = tempdir().unwrap();
        let supervisor = std::sync::Arc::new(supervisor(temporary.path()));
        supervisor
            .enqueue("grimoire", temporary.path(), SyncJobTrigger::Manual)
            .unwrap();
        // The grimoire job hangs in one executor.
        let stuck = supervisor.claim_next().unwrap().unwrap();
        assert_eq!(stuck.job.job.wiki_id.as_deref(), Some("grimoire"));

        // Another executor parks, then picks up mimir as soon as it is queued.
        let waiting = {
            let supervisor = std::sync::Arc::clone(&supervisor);
            std::thread::spawn(move || {
                let stop = crate::shutdown::ShutdownSignal::default();
                supervisor.wait_for_work(&stop).unwrap();
                supervisor.claim_next().unwrap()
            })
        };
        // A third executor waits too. It is woken with the others, but once
        // mimir is claimed only the blocked grimoire job is left, so it may
        // park again; its own shutdown signal releases it at the end.
        let idle_stop = std::sync::Arc::new(crate::shutdown::ShutdownSignal::default());
        let idle = {
            let supervisor = std::sync::Arc::clone(&supervisor);
            let stop = std::sync::Arc::clone(&idle_stop);
            std::thread::spawn(move || {
                supervisor.wait_for_work(&stop).unwrap();
            })
        };
        let deadline = std::time::Instant::now()
            + vulcan_test_support::patient(std::time::Duration::from_secs(10));
        while std::time::Instant::now() < deadline {
            if supervisor.workers.lock().unwrap().len() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(supervisor.workers.lock().unwrap().len(), 2);
        supervisor
            .enqueue("grimoire", temporary.path(), SyncJobTrigger::Watch)
            .unwrap();
        supervisor
            .enqueue("mimir", temporary.path(), SyncJobTrigger::Manual)
            .unwrap();
        let claimed = waiting.join().unwrap().expect("mimir runs beside grimoire");
        assert_eq!(claimed.job.job.wiki_id.as_deref(), Some("mimir"));
        // The second grimoire job waits for the stuck one: one job per vault.
        idle_stop.cancel();
        idle.join().unwrap();
        assert!(supervisor.claim_next().unwrap().is_none());
    }

    #[test]
    fn empty_claim_retains_queue_cleanup_without_persistence() {
        use std::sync::atomic::Ordering;
        let temporary = tempdir().unwrap();
        let supervisor = supervisor(temporary.path());
        supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Manual)
            .unwrap();
        supervisor.claim_next().unwrap().unwrap();
        let follow_up = supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Watch)
            .unwrap();
        let cancelled = supervisor
            .enqueue("beta", temporary.path(), SyncJobTrigger::Manual)
            .unwrap();
        supervisor.cancel(&cancelled.job.job.id).unwrap();
        supervisor
            .inner
            .lock()
            .unwrap()
            .queue
            .push_front("stale-id".to_string());
        let writes = supervisor.persistence_probe.writes.load(Ordering::SeqCst);
        let changes = supervisor.subscribe_changes();
        assert!(supervisor.claim_next().unwrap().is_none());
        assert_eq!(
            supervisor.inner.lock().unwrap().queue,
            VecDeque::from([follow_up.job.job.id.clone()])
        );
        supervisor.cancel(&follow_up.job.job.id).unwrap();
        assert!(supervisor.claim_next().unwrap().is_none());
        assert!(supervisor.inner.lock().unwrap().queue.is_empty());
        assert_eq!(
            supervisor.persistence_probe.writes.load(Ordering::SeqCst),
            writes + 1
        );
        // Consume only the explicit cancellation, then empty claims stay quiet.
        let mut changes = changes;
        changes.borrow_and_update();
        for _ in 0..100 {
            assert!(supervisor.claim_next().unwrap().is_none());
        }
        assert_eq!(
            supervisor.persistence_probe.writes.load(Ordering::SeqCst),
            writes + 1
        );
        assert!(!changes.has_changed().unwrap());
    }

    #[test]
    fn failed_cancellation_does_not_signal_tokens_or_change_aggregates() {
        use std::sync::atomic::Ordering;
        let temporary = tempdir().unwrap();
        let supervisor = supervisor(temporary.path());
        let aggregate = supervisor
            .enqueue_aggregate_idempotent(
                "scope",
                "key",
                "all",
                vec![
                    ("alpha".to_string(), temporary.path().to_path_buf()),
                    ("beta".to_string(), temporary.path().join("beta")),
                ],
                SyncJobTrigger::Manual,
            )
            .unwrap()
            .aggregate;
        let claimed = supervisor.claim_next().unwrap().unwrap();
        let before = supervisor.list().unwrap();
        let changes = supervisor.subscribe_changes();
        supervisor
            .persistence_probe
            .fail
            .store(true, Ordering::SeqCst);
        assert!(supervisor.cancel(&claimed.job.job.id).is_err());
        assert!(supervisor.cancel_aggregate(&aggregate.id).is_err());
        assert!(!claimed.cancellation.is_cancelled());
        assert_eq!(supervisor.list().unwrap(), before);
        assert!(
            !supervisor
                .aggregate(&aggregate.id)
                .unwrap()
                .unwrap()
                .cancellation_requested
        );
        assert!(!changes.has_changed().unwrap());
        supervisor
            .persistence_probe
            .fail
            .store(false, Ordering::SeqCst);
        supervisor.cancel_aggregate(&aggregate.id).unwrap();
        assert!(claimed.cancellation.is_cancelled());
        let restarted = SyncSupervisor::inspect_at(&supervisor.state_path).unwrap();
        assert!(
            restarted
                .aggregate(&aggregate.id)
                .unwrap()
                .unwrap()
                .cancellation_requested
        );
        assert_eq!(restarted.list().unwrap(), supervisor.list().unwrap());
    }

    #[test]
    fn failed_writes_do_not_publish_or_poison_idempotent_retries() {
        use std::sync::atomic::Ordering;
        let temporary = tempdir().unwrap();
        let supervisor = supervisor(temporary.path());
        let changes = supervisor.subscribe_changes();
        supervisor
            .persistence_probe
            .fail
            .store(true, Ordering::SeqCst);
        assert!(supervisor
            .enqueue_idempotent(
                "scope",
                "key",
                "alpha",
                temporary.path(),
                SyncJobTrigger::Manual
            )
            .is_err());
        assert!(supervisor.list().unwrap().is_empty());
        assert!(!changes.has_changed().unwrap());
        supervisor
            .persistence_probe
            .fail
            .store(false, Ordering::SeqCst);
        let enqueued = supervisor
            .enqueue_idempotent(
                "scope",
                "key",
                "alpha",
                temporary.path(),
                SyncJobTrigger::Manual,
            )
            .unwrap();
        assert!(!enqueued.replay);
        supervisor
            .persistence_probe
            .fail
            .store(true, Ordering::SeqCst);
        assert!(supervisor.claim_next().is_err());
        assert_eq!(
            supervisor
                .get(&enqueued.enqueue.job.job.id)
                .unwrap()
                .unwrap()
                .job
                .state,
            SyncJobState::Queued
        );
        supervisor
            .persistence_probe
            .fail
            .store(false, Ordering::SeqCst);
        let claimed = supervisor.claim_next().unwrap().unwrap();
        let before = supervisor.list().unwrap();
        supervisor
            .persistence_probe
            .fail
            .store(true, Ordering::SeqCst);
        let status = status_for(&claimed.job.job, SyncState::Applying, None);
        // Progress never touches storage, so failing writes cannot stop it.
        supervisor
            .update_running_status(&claimed.job.job.id, status.clone())
            .unwrap();
        assert!(supervisor
            .complete(&claimed.job.job.id, SyncJobState::Succeeded, None, None)
            .is_err());
        let listed = supervisor.list().unwrap();
        assert_eq!(listed[0].job.state, SyncJobState::Running);
        assert_eq!(listed[0].job.status, Some(status.clone()));
        assert_eq!(load_state(&supervisor.state_path).unwrap().jobs, before);
        supervisor
            .persistence_probe
            .fail
            .store(false, Ordering::SeqCst);
        supervisor
            .update_running_status(&claimed.job.job.id, status)
            .unwrap();
        supervisor
            .complete(&claimed.job.job.id, SyncJobState::Succeeded, None, None)
            .unwrap();
        let restarted = SyncSupervisor::at(&supervisor.state_path).unwrap();
        assert!(
            restarted
                .enqueue_idempotent(
                    "scope",
                    "key",
                    "alpha",
                    temporary.path(),
                    SyncJobTrigger::Manual
                )
                .unwrap()
                .replay
        );
        assert_eq!(restarted.list().unwrap(), supervisor.list().unwrap());
    }

    #[test]
    fn slow_persistence_allows_reads_and_orders_concurrent_mutations() {
        use std::sync::{mpsc, Arc};
        let temporary = tempdir().unwrap();
        let supervisor = Arc::new(supervisor(temporary.path()));
        supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Manual)
            .unwrap();
        let claimed = supervisor.claim_next().unwrap().unwrap();
        let before = supervisor.list().unwrap();
        let changes = supervisor.subscribe_changes();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *supervisor.persistence_probe.gate.lock().unwrap() = Some((entered_tx, release_rx));
        let writer = Arc::clone(&supervisor);
        let blocked_vault = temporary.path().to_path_buf();
        let blocked = std::thread::spawn(move || {
            writer
                .enqueue("gamma", blocked_vault, SyncJobTrigger::Manual)
                .unwrap();
        });
        entered_rx
            .recv_timeout(vulcan_test_support::patient(Duration::from_secs(5)))
            .unwrap();
        // Deterministic lock assertion while storage is blocked, not a latency threshold.
        assert!(supervisor.inner.try_lock().is_ok());
        let started = std::time::Instant::now();
        for _ in 0..100 {
            assert_eq!(supervisor.list().unwrap(), before);
            assert!(supervisor.get(&before[0].job.id).unwrap().is_some());
            assert!(supervisor.list_aggregates().unwrap().is_empty());
        }
        eprintln!(
            "stalled writer: 300 committed-state reads in {:?}; inner try_lock succeeds",
            started.elapsed()
        );
        assert!(!changes.has_changed().unwrap());
        let enqueue_supervisor = Arc::clone(&supervisor);
        let vault = temporary.path().to_path_buf();
        let enqueue = std::thread::spawn(move || {
            enqueue_supervisor
                .enqueue("beta", vault, SyncJobTrigger::Manual)
                .unwrap()
        });
        let cancel_supervisor = Arc::clone(&supervisor);
        let id = before[0].job.id.clone();
        let cancel = std::thread::spawn(move || cancel_supervisor.cancel(&id).unwrap());
        release_tx.send(()).unwrap();
        blocked.join().unwrap();
        let queued = enqueue.join().unwrap();
        cancel.join().unwrap();
        assert!(claimed.cancellation.is_cancelled());
        supervisor.cancel(&queued.job.job.id).unwrap();
        supervisor
            .complete(&before[0].job.id, SyncJobState::Cancelled, None, None)
            .unwrap();
        let committed = supervisor.list().unwrap();
        assert_eq!(load_state(&supervisor.state_path).unwrap().jobs, committed);
        // Synchronous completion means shutdown/drop needs no extra flush worker.
        let state_path = supervisor.state_path.clone();
        drop(supervisor);
        assert_eq!(
            SyncSupervisor::at(state_path).unwrap().list().unwrap(),
            committed
        );
    }

    #[test]
    fn empty_claims_do_not_create_or_rewrite_the_ledger() {
        let temporary = tempdir().expect("temporary directory");
        let supervisor = supervisor(temporary.path());
        assert!(supervisor.claim_next().unwrap().is_none());
        assert!(!supervisor.state_path.exists());
        assert!(!ledger_store_path(&supervisor.state_path).exists());

        let first = supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Manual)
            .unwrap();
        supervisor.claim_next().unwrap().unwrap();
        assert_eq!(
            load_state(&supervisor.state_path).unwrap().jobs[0]
                .job
                .state,
            SyncJobState::Running
        );
        supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Watch)
            .unwrap();
        // A queued follow-up blocked by the running job is also an empty claim.
        assert_claim_does_not_write(&supervisor);
        supervisor
            .complete(&first.job.job.id, SyncJobState::Succeeded, None, None)
            .unwrap();
        let follow_up = supervisor.claim_next().unwrap().unwrap();
        supervisor
            .complete(&follow_up.job.job.id, SyncJobState::Succeeded, None, None)
            .unwrap();
        // Retained history and cancelled queue entries must not cause idle I/O.
        let cancelled = supervisor
            .enqueue("beta", temporary.path(), SyncJobTrigger::Manual)
            .unwrap();
        supervisor.cancel(&cancelled.job.job.id).unwrap();
        assert_claim_does_not_write(&supervisor);
    }

    #[test]
    fn ledger_transitions_write_only_the_rows_they_change() {
        let temporary = tempdir().unwrap();
        let supervisor = supervisor(temporary.path());
        for index in 0..100 {
            supervisor
                .enqueue(
                    format!("wiki-{index}"),
                    temporary.path(),
                    SyncJobTrigger::Manual,
                )
                .unwrap();
        }
        let before = supervisor.inner.lock().unwrap().state.clone();
        let mut after = before.clone();
        after.jobs[42].job.state = SyncJobState::Cancelled;
        let changes = LedgerChanges::between(&before, &after);
        assert_eq!(changes.puts.len(), 1);
        assert!(changes.deletes.is_empty());

        let removed = after.jobs.remove(7).job.id;
        let changes = LedgerChanges::between(&before, &after);
        assert_eq!(changes.puts.len(), 1);
        assert_eq!(changes.deletes, vec![(LEDGER_JOBS, removed)]);
    }

    #[test]
    fn ledger_keeps_creation_order_across_restart() {
        let temporary = tempdir().unwrap();
        let supervisor = supervisor(temporary.path());
        let created = (0..50)
            .map(|index| {
                supervisor
                    .enqueue(
                        format!("wiki-{index}"),
                        temporary.path(),
                        SyncJobTrigger::Manual,
                    )
                    .unwrap()
                    .job
                    .job
                    .id
            })
            .collect::<Vec<_>>();
        let state_path = supervisor.state_path.clone();
        drop(supervisor);
        let restarted = SyncSupervisor::at(&state_path).unwrap();
        let reloaded = restarted
            .list()
            .unwrap()
            .into_iter()
            .map(|job| job.job.id)
            .collect::<Vec<_>>();
        assert_eq!(reloaded, created);
        let claimed = restarted.claim_next().unwrap().unwrap();
        assert_eq!(claimed.job.job.id, created[0], "the queue resumes in order");
    }

    #[test]
    fn json_ledger_is_migrated_once_and_kept_as_backup() {
        let temporary = tempdir().unwrap();
        let legacy_path = temporary.path().join("jobs.json");
        let original = supervisor(temporary.path());
        original
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Manual)
            .unwrap();
        let expected = original.list().unwrap();
        let mut legacy = original.inner.lock().unwrap().state.clone();
        legacy.version = SYNC_SUPERVISOR_STATE_VERSION;
        drop(original);
        // Recreate the pre-SQLite layout: only a JSON ledger on disk.
        for extension in ["sqlite", "sqlite-wal", "sqlite-shm"] {
            let _ = fs::remove_file(legacy_path.with_extension(extension));
        }
        fs::write(&legacy_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
        assert_eq!(load_state(&legacy_path).unwrap().jobs, expected);

        let migrated = SyncSupervisor::at(&legacy_path).unwrap();
        assert_eq!(migrated.list().unwrap(), expected);
        assert!(!legacy_path.exists());
        assert!(legacy_path.with_extension("json.migrated").is_file());
        drop(migrated);
        assert_eq!(
            SyncSupervisor::inspect_at(&legacy_path)
                .unwrap()
                .list()
                .unwrap(),
            expected
        );
    }

    fn assert_claim_does_not_write(supervisor: &SyncSupervisor) {
        use std::sync::atomic::Ordering;
        let writes = supervisor.persistence_probe.writes.load(Ordering::SeqCst);
        let before = load_state(&supervisor.state_path).unwrap();
        for _ in 0..10 {
            assert!(supervisor.claim_next().unwrap().is_none());
        }
        assert_eq!(
            supervisor.persistence_probe.writes.load(Ordering::SeqCst),
            writes
        );
        assert_eq!(load_state(&supervisor.state_path).unwrap(), before);
    }

    #[test]
    fn worker_wait_wakes_for_each_enqueue_surface() {
        for surface in 0..3 {
            let temporary = tempdir().unwrap();
            let supervisor = std::sync::Arc::new(supervisor(temporary.path()));
            let waiting = std::sync::Arc::clone(&supervisor);
            let (sender, receiver) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                waiting
                    .wait_for_work(&crate::shutdown::ShutdownSignal::default())
                    .unwrap();
                sender.send(()).unwrap();
            });
            // The empty worker must stay asleep; enqueuing then wakes it long
            // before its shutdown-check deadline, including idempotent routes.
            assert!(receiver.recv_timeout(Duration::from_millis(30)).is_err());
            match surface {
                0 => {
                    supervisor
                        .enqueue("alpha", temporary.path(), SyncJobTrigger::Watch)
                        .unwrap();
                }
                1 => {
                    supervisor
                        .enqueue_idempotent(
                            "test",
                            "key",
                            "alpha",
                            temporary.path(),
                            SyncJobTrigger::Manual,
                        )
                        .unwrap();
                }
                _ => {
                    supervisor
                        .enqueue_aggregate_idempotent(
                            "test",
                            "key",
                            "all",
                            vec![("alpha".into(), temporary.path().into())],
                            SyncJobTrigger::Manual,
                        )
                        .unwrap();
                }
            }
            receiver
                .recv_timeout(vulcan_test_support::patient(Duration::from_secs(2)))
                .unwrap();
            worker.join().unwrap();
            // Work queued before waiting must also return without a new signal.
            let start = std::time::Instant::now();
            supervisor
                .wait_for_work(&crate::shutdown::ShutdownSignal::default())
                .unwrap();
            // Without queued work it parks until a signal that never comes.
            assert!(start.elapsed() < vulcan_test_support::patient(Duration::from_secs(10)));
            assert!(supervisor.claim_next().unwrap().is_some());
        }
    }

    #[test]
    fn worker_waits_for_blocked_follow_up_and_wakes_on_completion_or_shutdown() {
        use std::sync::{mpsc, Arc};
        for cancel in [false, true] {
            let temporary = tempdir().unwrap();
            let supervisor = Arc::new(supervisor(temporary.path()));
            let first = supervisor
                .enqueue("alpha", temporary.path(), SyncJobTrigger::Manual)
                .unwrap();
            supervisor.claim_next().unwrap().unwrap();
            supervisor
                .enqueue("alpha", temporary.path(), SyncJobTrigger::Watch)
                .unwrap();
            let signal = Arc::new(crate::shutdown::ShutdownSignal::default());
            let waiting = Arc::clone(&supervisor);
            let thread_signal = Arc::clone(&signal);
            let (sender, receiver) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                waiting.wait_for_work(&thread_signal).unwrap();
                sender.send(()).unwrap();
            });
            assert!(receiver.recv_timeout(Duration::from_millis(30)).is_err());
            if cancel {
                signal.cancel();
            } else {
                supervisor
                    .complete(&first.job.job.id, SyncJobState::Succeeded, None, None)
                    .unwrap();
            }
            receiver
                .recv_timeout(vulcan_test_support::patient(Duration::from_secs(2)))
                .unwrap();
            worker.join().unwrap();
        }
    }

    #[test]
    fn queued_triggers_coalesce_and_different_wikis_can_run_together() {
        let temporary = tempdir().expect("temporary directory");
        let supervisor = supervisor(temporary.path());
        let first = supervisor
            .enqueue(
                "alpha",
                temporary.path().join("alpha"),
                SyncJobTrigger::Watch,
            )
            .expect("enqueue alpha");
        let coalesced = supervisor
            .enqueue(
                "alpha",
                temporary.path().join("alpha"),
                SyncJobTrigger::Poll,
            )
            .expect("coalesce alpha");
        assert!(coalesced.coalesced);
        assert_eq!(first.job.job.id, coalesced.job.job.id);
        assert_eq!(
            coalesced.job.triggers,
            vec![SyncJobTrigger::Watch, SyncJobTrigger::Poll]
        );
        supervisor
            .enqueue(
                "beta",
                temporary.path().join("beta"),
                SyncJobTrigger::Manual,
            )
            .expect("enqueue beta");

        let alpha = supervisor
            .claim_next()
            .expect("claim alpha")
            .expect("alpha job");
        let beta = supervisor
            .claim_next()
            .expect("claim beta")
            .expect("beta job");
        assert_ne!(alpha.job.job.wiki_id, beta.job.job.wiki_id);
        assert!(supervisor.claim_next().expect("empty queue").is_none());
    }

    #[test]
    fn trigger_during_running_job_creates_one_follow_up() {
        let temporary = tempdir().expect("temporary directory");
        let supervisor = supervisor(temporary.path());
        let initial = supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Manual)
            .expect("initial");
        supervisor.claim_next().expect("claim").expect("job");
        let follow_up = supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Watch)
            .expect("follow up");
        assert_ne!(initial.job.job.id, follow_up.job.job.id);
        assert!(supervisor.claim_next().expect("blocked").is_none());
        supervisor
            .complete(&initial.job.job.id, SyncJobState::Succeeded, None, None)
            .expect("complete");
        assert_eq!(
            supervisor
                .claim_next()
                .expect("claim follow up")
                .expect("follow up job")
                .job
                .job
                .id,
            follow_up.job.job.id
        );
    }

    #[test]
    fn restart_requeues_running_jobs_as_recovery() {
        let temporary = tempdir().expect("temporary directory");
        let state_path = temporary.path().join("jobs.json");
        let supervisor = SyncSupervisor::at(&state_path).expect("supervisor");
        supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Watch)
            .expect("enqueue");
        let running = supervisor.claim_next().expect("claim").expect("job");
        drop(supervisor);

        let restarted = SyncSupervisor::at(&state_path).expect("restart");
        let recovered = restarted
            .claim_next()
            .expect("claim recovered")
            .expect("recovered job");
        assert_eq!(running.job.job.id, recovered.job.job.id);
        assert!(recovered.job.triggers.contains(&SyncJobTrigger::Recovery));
    }

    #[test]
    fn status_inspection_preserves_running_jobs_without_recovery_mutation() {
        let temporary = tempdir().expect("temporary directory");
        let state_path = temporary.path().join("jobs.json");
        let supervisor = SyncSupervisor::at(&state_path).expect("supervisor");
        supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Watch)
            .expect("enqueue");
        let running = supervisor.claim_next().expect("claim").expect("job");

        let inspected = SyncSupervisor::inspect_at(&state_path).expect("inspect");
        let jobs = inspected.list().expect("inspect jobs");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job.id, running.job.job.id);
        assert_eq!(jobs[0].job.state, SyncJobState::Running);
        assert!(!jobs[0].triggers.contains(&SyncJobTrigger::Recovery));

        let inspected_again = SyncSupervisor::inspect_at(&state_path).expect("inspect again");
        let jobs = inspected_again.list().expect("inspect jobs again");
        assert_eq!(jobs[0].job.state, SyncJobState::Running);
        assert!(!jobs[0].triggers.contains(&SyncJobTrigger::Recovery));
    }

    #[test]
    fn version_one_ledgers_without_aggregate_fields_remain_readable() {
        let temporary = tempdir().expect("temporary directory");
        let state_path = temporary.path().join("jobs.json");
        fs::write(&state_path, r#"{"version":1,"jobs":[],"idempotency":[]}"#)
            .expect("legacy ledger");

        let supervisor = SyncSupervisor::at(state_path).expect("load legacy ledger");
        assert!(supervisor.list().expect("jobs").is_empty());
        assert!(supervisor
            .list_aggregates()
            .expect("aggregate jobs")
            .is_empty());
    }

    #[test]
    fn watch_metadata_coalesces_bounded_and_survives_restart() {
        let temporary = tempdir().expect("temporary directory");
        let state_path = temporary.path().join("jobs.json");
        let supervisor = SyncSupervisor::at(&state_path).expect("supervisor");
        let first = supervisor
            .enqueue_watch(
                "alpha",
                temporary.path(),
                SyncWatchMetadata {
                    event_count: 2,
                    untagged_events: 1,
                    paths: vec!["b.md".to_string(), "a.md".to_string()],
                    self_generated_transactions: vec!["tx-b".to_string()],
                    safety_rescan: false,
                    watcher_errors: Vec::new(),
                },
            )
            .expect("first watch batch");
        assert!(!first.coalesced);
        let second = supervisor
            .enqueue_watch(
                "alpha",
                temporary.path(),
                SyncWatchMetadata {
                    event_count: 3,
                    untagged_events: 2,
                    paths: vec!["a.md".to_string(), "c.md".to_string()],
                    self_generated_transactions: vec!["tx-a".to_string()],
                    safety_rescan: true,
                    watcher_errors: vec!["overflow".to_string()],
                },
            )
            .expect("coalesced watch batch");
        assert!(second.coalesced);
        assert!(second.job.triggers.contains(&SyncJobTrigger::Watch));
        assert!(second.job.triggers.contains(&SyncJobTrigger::Recovery));
        let metadata = second.job.watch.expect("watch metadata");
        assert_eq!(metadata.event_count, 5);
        assert_eq!(metadata.untagged_events, 3);
        assert_eq!(metadata.paths, vec!["a.md", "b.md", "c.md"]);
        assert_eq!(metadata.self_generated_transactions, vec!["tx-a", "tx-b"]);
        assert!(metadata.safety_rescan);
        drop(supervisor);

        let restarted = SyncSupervisor::at(&state_path).expect("restart");
        assert_eq!(
            restarted
                .list()
                .expect("jobs")
                .into_iter()
                .next()
                .expect("job")
                .watch,
            Some(metadata)
        );
    }

    #[test]
    fn idempotent_enqueue_replays_across_restart_and_rejects_key_reuse() {
        let temporary = tempdir().expect("temporary directory");
        let state_path = temporary.path().join("jobs.json");
        let supervisor = SyncSupervisor::at(&state_path).expect("supervisor");
        let first = supervisor
            .enqueue_idempotent(
                "credential-a",
                "request-1",
                "alpha",
                temporary.path().join("alpha"),
                SyncJobTrigger::Manual,
            )
            .expect("initial enqueue");
        assert!(!first.replay);
        let replay = supervisor
            .enqueue_idempotent(
                "credential-a",
                "request-1",
                "alpha",
                temporary.path().join("alpha"),
                SyncJobTrigger::Manual,
            )
            .expect("in-process replay");
        assert!(replay.replay);
        assert_eq!(first.enqueue.job.job.id, replay.enqueue.job.job.id);
        assert!(supervisor
            .enqueue_idempotent(
                "credential-a",
                "request-1",
                "beta",
                temporary.path().join("beta"),
                SyncJobTrigger::Manual,
            )
            .is_err());
        drop(supervisor);

        let restarted = SyncSupervisor::at(&state_path).expect("restart");
        let replay = restarted
            .enqueue_idempotent(
                "credential-a",
                "request-1",
                "alpha",
                temporary.path().join("alpha"),
                SyncJobTrigger::Manual,
            )
            .expect("durable replay");
        assert!(replay.replay);
        assert_eq!(first.enqueue.job.job.id, replay.enqueue.job.job.id);
    }

    #[test]
    fn idempotency_components_are_bounded_and_scoped() {
        let temporary = tempdir().expect("temporary directory");
        let supervisor = supervisor(temporary.path());
        assert!(supervisor
            .enqueue_idempotent(
                "",
                "request",
                "alpha",
                temporary.path(),
                SyncJobTrigger::Manual,
            )
            .is_err());
        let first = supervisor
            .enqueue_idempotent(
                "credential-a",
                "same-key",
                "alpha",
                temporary.path(),
                SyncJobTrigger::Manual,
            )
            .expect("first scope");
        let second = supervisor
            .enqueue_idempotent(
                "credential-b",
                "same-key",
                "alpha",
                temporary.path(),
                SyncJobTrigger::Manual,
            )
            .expect("second scope");
        assert!(!first.replay);
        assert!(!second.replay);
        assert_eq!(first.enqueue.job.job.id, second.enqueue.job.job.id);
        assert!(second.enqueue.coalesced);
    }

    #[test]
    fn cancellation_is_immediate_for_queued_and_cooperative_for_running_jobs() {
        let temporary = tempdir().expect("temporary directory");
        let supervisor = supervisor(temporary.path());
        let queued = supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Manual)
            .expect("enqueue queued");
        assert_eq!(
            supervisor
                .cancel(&queued.job.job.id)
                .expect("cancel queued")
                .job
                .state,
            SyncJobState::Cancelled
        );
        let running = supervisor
            .enqueue("beta", temporary.path(), SyncJobTrigger::Manual)
            .expect("enqueue running");
        let claimed = supervisor.claim_next().expect("claim").expect("job");
        supervisor
            .cancel(&running.job.job.id)
            .expect("cancel running");
        assert!(claimed.cancellation.is_cancelled());
        assert_eq!(
            supervisor
                .get(&running.job.job.id)
                .expect("get")
                .expect("running")
                .job
                .state,
            SyncJobState::Running
        );
    }

    #[test]
    fn aggregate_jobs_replay_and_derive_independent_child_results() {
        let temporary = tempdir().expect("temporary directory");
        let state_path = temporary.path().join("jobs.json");
        let supervisor = SyncSupervisor::at(&state_path).expect("supervisor");
        let children = vec![
            ("beta".to_string(), temporary.path().join("beta")),
            ("alpha".to_string(), temporary.path().join("alpha")),
        ];
        let first = supervisor
            .enqueue_aggregate_idempotent(
                "credential-a",
                "group-1",
                "group:team",
                children.clone(),
                SyncJobTrigger::Manual,
            )
            .expect("aggregate enqueue");
        assert!(!first.replay);
        assert_eq!(first.aggregate.state, SyncJobState::Queued);
        assert_eq!(first.aggregate.total, 2);
        assert_eq!(first.aggregate.children[0].wiki_id, "alpha");

        let alpha = supervisor.claim_next().expect("claim").expect("alpha");
        supervisor
            .complete(&alpha.job.job.id, SyncJobState::Succeeded, None, None)
            .expect("complete alpha");
        let beta = supervisor.claim_next().expect("claim").expect("beta");
        supervisor
            .complete(&beta.job.job.id, SyncJobState::Conflicted, None, None)
            .expect("complete beta");
        let aggregate = supervisor
            .aggregate(&first.aggregate.id)
            .expect("aggregate")
            .expect("retained");
        assert_eq!(aggregate.state, SyncJobState::Conflicted);
        assert_eq!(aggregate.succeeded, 1);
        assert_eq!(aggregate.conflicted, 1);

        drop(supervisor);
        let restarted = SyncSupervisor::at(&state_path).expect("restart");
        let replay = restarted
            .enqueue_aggregate_idempotent(
                "credential-a",
                "group-1",
                "group:team",
                children,
                SyncJobTrigger::Manual,
            )
            .expect("replay");
        assert!(replay.replay);
        assert_eq!(replay.aggregate.id, first.aggregate.id);
        assert_eq!(replay.aggregate.state, SyncJobState::Conflicted);
    }

    #[test]
    fn aggregate_cancellation_cascades_without_erasing_completed_children() {
        let temporary = tempdir().expect("temporary directory");
        let supervisor = supervisor(temporary.path());
        let aggregate = supervisor
            .enqueue_aggregate_idempotent(
                "credential-a",
                "all-1",
                "all",
                vec![
                    ("alpha".to_string(), temporary.path().join("alpha")),
                    ("beta".to_string(), temporary.path().join("beta")),
                ],
                SyncJobTrigger::Manual,
            )
            .expect("aggregate")
            .aggregate;
        let alpha = supervisor.claim_next().expect("claim").expect("alpha");
        supervisor
            .complete(&alpha.job.job.id, SyncJobState::Succeeded, None, None)
            .expect("complete alpha");

        let cancelled = supervisor
            .cancel_aggregate(&aggregate.id)
            .expect("cancel aggregate");
        assert_eq!(cancelled.state, SyncJobState::Cancelled);
        assert_eq!(cancelled.succeeded, 1);
        assert_eq!(cancelled.cancelled, 1);
        drop(supervisor);
        let restarted = SyncSupervisor::at(temporary.path().join("jobs.json")).expect("restart");
        let retained = restarted
            .aggregate(&aggregate.id)
            .expect("aggregate")
            .expect("retained aggregate");
        assert!(retained.cancellation_requested);
        assert_eq!(retained.state, SyncJobState::Cancelled);
    }

    #[test]
    fn cancelling_one_aggregate_preserves_children_shared_by_an_active_request() {
        let temporary = tempdir().expect("temporary directory");
        let supervisor = supervisor(temporary.path());
        let children = vec![("alpha".to_string(), temporary.path().join("alpha"))];
        let first = supervisor
            .enqueue_aggregate_idempotent(
                "scope",
                "first",
                "all",
                children.clone(),
                SyncJobTrigger::Manual,
            )
            .expect("first aggregate")
            .aggregate;
        let second = supervisor
            .enqueue_aggregate_idempotent(
                "scope",
                "second",
                "all",
                children,
                SyncJobTrigger::Manual,
            )
            .expect("second aggregate")
            .aggregate;
        assert_eq!(first.children[0].job.job.id, second.children[0].job.job.id);

        let cancelled = supervisor
            .cancel_aggregate(&first.id)
            .expect("cancel first");
        assert_eq!(cancelled.state, SyncJobState::Cancelled);
        assert!(cancelled.cancellation_requested);
        assert_eq!(
            supervisor
                .aggregate(&second.id)
                .expect("second aggregate")
                .expect("retained")
                .state,
            SyncJobState::Queued
        );
        assert!(supervisor.claim_next().expect("claim").is_some());
    }

    #[test]
    fn aggregate_requests_reject_empty_duplicate_and_changed_replays() {
        let temporary = tempdir().expect("temporary directory");
        let supervisor = supervisor(temporary.path());
        assert!(supervisor
            .enqueue_aggregate_idempotent(
                "scope",
                "empty",
                "all",
                Vec::new(),
                SyncJobTrigger::Manual,
            )
            .is_err());
        assert!(supervisor
            .enqueue_aggregate_idempotent(
                "scope",
                "duplicate",
                "all",
                vec![
                    ("alpha".to_string(), temporary.path().join("a")),
                    ("alpha".to_string(), temporary.path().join("b")),
                ],
                SyncJobTrigger::Manual,
            )
            .is_err());
        supervisor
            .enqueue_aggregate_idempotent(
                "scope",
                "changed",
                "all",
                vec![("alpha".to_string(), temporary.path().join("a"))],
                SyncJobTrigger::Manual,
            )
            .expect("first request");
        assert!(supervisor
            .enqueue_aggregate_idempotent(
                "scope",
                "changed",
                "all",
                vec![("beta".to_string(), temporary.path().join("b"))],
                SyncJobTrigger::Manual,
            )
            .is_err());
    }
}
