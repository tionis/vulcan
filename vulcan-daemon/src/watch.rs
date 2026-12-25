//! Filesystem watcher scheduling for registered synchronized wikis.

use crate::observation::{
    FilesystemHint, ObservationError, ObservationEvent, ObservationSubscription,
    VaultObservationHub,
};
use crate::registry::WikiRegistration;
use crate::shutdown::ShutdownSignal;
use crate::supervisor::{SupervisorError, SyncSupervisor, SyncWatchMetadata};
use notify::{Config, Event, EventKind, PollWatcher, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use vulcan_app::sync_state::SyncStateStore;
use vulcan_core::VaultPaths;
use vulcan_sync::{GitCliEngine, GitEngine, GitEngineError, GitRepository, SyncJobTrigger};

const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(50);
// Content comparison reads the whole worktree. Use it only as a fallback,
// at a modest cadence; the runtime also schedules periodic reconciliation.
const WATCH_FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Minimum interval between Recovery wake-ups for an unchanged watcher error
/// set. A persistently failing path (dangling symlink, denied file) must not
/// schedule a full sync on every poll scan; one retry per cooldown preserves
/// eventual safety while the failure persists.
const WATCH_ERROR_COOLDOWN: Duration = Duration::from_secs(300);
const MAX_REPORTED_PATHS: usize = 256;
const MAX_REPORTED_ERRORS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaemonWatchOptions {
    pub debounce_ms: u64,
    pub max_dirty_ms: u64,
}

impl Default for DaemonWatchOptions {
    fn default() -> Self {
        Self {
            debounce_ms: 250,
            max_dirty_ms: 2_000,
        }
    }
}

#[derive(Debug)]
pub enum DaemonWatchError {
    InvalidOptions(String),
    Git(GitEngineError),
    Notify(notify::Error),
    ChannelClosed,
    Supervisor(SupervisorError),
    Observation(ObservationError),
    Index(String),
}

impl Display for DaemonWatchError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidOptions(detail) => formatter.write_str(detail),
            Self::Git(error) => Display::fmt(error, formatter),
            Self::Notify(error) => Display::fmt(error, formatter),
            Self::ChannelClosed => formatter.write_str("watch channel closed unexpectedly"),
            Self::Supervisor(error) => Display::fmt(error, formatter),
            Self::Observation(error) => Display::fmt(error, formatter),
            Self::Index(detail) => write!(formatter, "index consumer failed: {detail}"),
        }
    }
}

impl Error for DaemonWatchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Git(error) => Some(error),
            Self::Notify(error) => Some(error),
            Self::Supervisor(error) => Some(error),
            Self::Observation(error) => Some(error),
            Self::InvalidOptions(_) | Self::ChannelClosed | Self::Index(_) => None,
        }
    }
}

impl From<GitEngineError> for DaemonWatchError {
    fn from(error: GitEngineError) -> Self {
        Self::Git(error)
    }
}

impl From<notify::Error> for DaemonWatchError {
    fn from(error: notify::Error) -> Self {
        Self::Notify(error)
    }
}

impl From<SupervisorError> for DaemonWatchError {
    fn from(error: SupervisorError) -> Self {
        Self::Supervisor(error)
    }
}

impl From<ObservationError> for DaemonWatchError {
    fn from(error: ObservationError) -> Self {
        Self::Observation(error)
    }
}

#[derive(Debug, Default)]
struct WatchBatch {
    /// Freshness barriers observed in this batch; their batch flushes at once.
    barriers: BTreeSet<u64>,
    first_dirty: Option<Instant>,
    last_dirty: Option<Instant>,
    event_count: usize,
    untagged_events: usize,
    paths: BTreeSet<String>,
    self_generated_transactions: BTreeSet<String>,
    safety_rescan: bool,
    watcher_errors: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchSource {
    Native,
    Polling,
    /// The checked-out branch's refs in the Git directory, which the
    /// worktree watchers ignore. Commits change nothing else.
    GitRefs,
}

struct RegisteredWatchers {
    _native: Option<RecommendedWatcher>,
    _polling: Option<PollWatcher>,
}

struct WatchEventSender {
    sender: Option<mpsc::Sender<(WatchSource, notify::Result<Event>)>>,
    thread: std::thread::Thread,
}

impl WatchEventSender {
    fn send(&self, source: WatchSource, event: notify::Result<Event>) {
        let _ = self
            .sender
            .as_ref()
            .expect("live watcher sender")
            .send((source, event));
        self.thread.unpark();
    }
}

impl Drop for WatchEventSender {
    fn drop(&mut self) {
        // Also wake on backend failure/disconnection, when no callback arrives.
        drop(self.sender.take());
        self.thread.unpark();
    }
}

/// Watches one registered worktree and turns event batches into idempotent
/// supervisor triggers. Startup always schedules reconciliation before the
/// event loop begins.
pub fn watch_registered_wiki_until<S>(
    registration: &WikiRegistration,
    supervisor: &SyncSupervisor,
    state_store: &SyncStateStore,
    options: &DaemonWatchOptions,
    should_stop: S,
) -> Result<(), DaemonWatchError>
where
    S: Fn() -> bool,
{
    watch_registered_wiki(
        registration,
        supervisor,
        state_store,
        options,
        should_stop,
        false,
    )
}

#[cfg(all(test, unix))]
pub(crate) fn watch_registered_wiki_with_stop(
    registration: &WikiRegistration,
    supervisor: &SyncSupervisor,
    state_store: &SyncStateStore,
    options: &DaemonWatchOptions,
    stop: &ShutdownSignal,
) -> Result<(), DaemonWatchError> {
    stop.register_current_thread();
    watch_registered_wiki(
        registration,
        supervisor,
        state_store,
        options,
        || stop.is_cancelled(),
        true,
    )
}

fn watch_registered_wiki<S>(
    registration: &WikiRegistration,
    supervisor: &SyncSupervisor,
    state_store: &SyncStateStore,
    options: &DaemonWatchOptions,
    should_stop: S,
    wakeable: bool,
) -> Result<(), DaemonWatchError>
where
    S: Fn() -> bool,
{
    let repository = GitCliEngine::default().discover_repository(&registration.path)?;
    enqueue_sync_startup(registration, supervisor, state_store, &repository.git_dir)?;

    observe_vault_batches(
        &registration.path,
        Some(&repository),
        options,
        should_stop,
        wakeable,
        || {
            state_store
                .load_apply_marker(&repository.git_dir)
                .map(|marker| {
                    marker.map(|marker| marker.transaction_id.to_string().to_ascii_lowercase())
                })
                .map_err(|error| error.to_string())
        },
        || {},
        |metadata, _barriers| {
            // Barriers concern the index; a batch of only barriers is no change.
            if metadata.event_count == 0
                && metadata.paths.is_empty()
                && !metadata.safety_rescan
                && metadata.watcher_errors.is_empty()
            {
                return Ok(());
            }
            supervisor
                .enqueue_watch(registration.id.as_str(), &registration.path, metadata)
                .map(|_| ())
                .map_err(DaemonWatchError::from)
        },
    )
}

fn enqueue_sync_startup(
    registration: &WikiRegistration,
    supervisor: &SyncSupervisor,
    state_store: &SyncStateStore,
    git_dir: &Path,
) -> Result<(), DaemonWatchError> {
    match state_store.load_apply_marker(git_dir) {
        Ok(Some(_)) => {
            supervisor.enqueue(
                registration.id.as_str(),
                &registration.path,
                SyncJobTrigger::Recovery,
            )?;
        }
        Ok(None) => {
            supervisor.enqueue(
                registration.id.as_str(),
                &registration.path,
                SyncJobTrigger::Resume,
            )?;
        }
        Err(error) => {
            supervisor.enqueue_watch(
                registration.id.as_str(),
                &registration.path,
                SyncWatchMetadata {
                    safety_rescan: true,
                    watcher_errors: vec![format!("cannot read sync apply marker: {error}")],
                    ..SyncWatchMetadata::default()
                },
            )?;
        }
    }
    Ok(())
}

pub(crate) fn consume_sync_observations_with_stop(
    registration: &WikiRegistration,
    supervisor: &SyncSupervisor,
    state_store: &SyncStateStore,
    subscription: &ObservationSubscription,
    stop: &ShutdownSignal,
) -> Result<(), DaemonWatchError> {
    stop.register_current_thread();
    let repository = GitCliEngine::default().discover_repository(&registration.path)?;
    enqueue_sync_startup(registration, supervisor, state_store, &repository.git_dir)?;
    let _ = subscription.take_reconciliation_required();
    std::thread::scope(|scope| {
        scope.spawn(|| watch_branch_refs(registration, supervisor, &repository, stop));
        let result = consume_hints(registration, supervisor, subscription, stop);
        // The signal belongs to this consumer; stop the ref watcher with it.
        stop.cancel();
        result
    })
}

/// How long branch refs must stay still before their change enqueues a
/// sync, so one commit (several ref writes) is one cycle.
const BRANCH_REF_QUIET: Duration = Duration::from_secs(2);

/// Enqueues a sync when the checked-out branch or `HEAD` moves, so a commit
/// (by auto-commit, an agent, or a person) publishes without waiting for a
/// worktree event or the next poll. Vulcan's own refs live under
/// `refs/vulcan`, so its captures never retrigger it.
fn watch_branch_refs(
    registration: &WikiRegistration,
    supervisor: &SyncSupervisor,
    repository: &GitRepository,
    stop: &ShutdownSignal,
) {
    stop.register_current_thread();
    let repository = GitRepository {
        git_dir: canonical_or_original(&repository.git_dir),
        common_dir: canonical_or_original(&repository.common_dir),
        ..repository.clone()
    };
    let (sender, receiver) = mpsc::channel();
    // Best effort: without it, commits still sync on the next poll.
    let Some(_watcher) = register_ref_watcher(&repository, &sender) else {
        return;
    };
    drop(sender);
    let mut pending: Option<Instant> = None;
    while !stop.is_cancelled() {
        loop {
            match receiver.try_recv() {
                Ok((_, Ok(event))) if touches_branch_refs(&repository, &event) => {
                    pending = Some(Instant::now());
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        match pending {
            None => std::thread::park(),
            Some(changed) if changed.elapsed() >= BRANCH_REF_QUIET => {
                pending = None;
                let _ = supervisor.enqueue_watch(
                    registration.id.as_str(),
                    &registration.path,
                    SyncWatchMetadata {
                        event_count: 1,
                        ..SyncWatchMetadata::default()
                    },
                );
            }
            Some(changed) => {
                std::thread::park_timeout(BRANCH_REF_QUIET.saturating_sub(changed.elapsed()));
            }
        }
    }
}

/// Drains worktree hints. Sync moves only commits, so an edit alone needs no
/// cycle; the branch-ref watcher covers commits. Lost events still queue a
/// reconciling cycle.
fn consume_hints(
    registration: &WikiRegistration,
    supervisor: &SyncSupervisor,
    subscription: &ObservationSubscription,
    stop: &ShutdownSignal,
) -> Result<(), DaemonWatchError> {
    stop.register_current_thread();
    while !stop.is_cancelled() {
        if subscription.take_reconciliation_required() {
            supervisor.enqueue_watch(
                registration.id.as_str(),
                &registration.path,
                SyncWatchMetadata {
                    safety_rescan: true,
                    watcher_errors: vec![
                        "observation consumer lost events; reconciliation required".to_string(),
                    ],
                    ..SyncWatchMetadata::default()
                },
            )?;
        }
        match subscription.recv_until(None, || stop.is_cancelled()) {
            // Worktree edits travel only once committed; the Git-ref watch
            // enqueues those cycles.
            Ok(ObservationEvent::FilesystemHint(_) | ObservationEvent::PostScan(_))
            | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(DaemonWatchError::ChannelClosed);
            }
        }
    }
    Ok(())
}

/// Runs the shared low-level observer and publishes bounded raw hints. The
/// caller supplies transaction provenance without coupling observation to a
/// particular mutation engine.
pub(crate) fn observe_vault_with_stop<M>(
    path: &Path,
    options: &DaemonWatchOptions,
    hub: &VaultObservationHub,
    marker_transaction: M,
    stop: &ShutdownSignal,
) -> Result<(), DaemonWatchError>
where
    M: Fn() -> Result<Option<String>, String>,
{
    stop.register_current_thread();
    let mut sequence = 0_u64;
    observe_vault_batches(
        path,
        None,
        options,
        || stop.is_cancelled(),
        true,
        marker_transaction,
        || hub.mark_watching(),
        |metadata, barriers| {
            sequence = sequence.saturating_add(1);
            hub.publish(&ObservationEvent::FilesystemHint(FilesystemHint {
                sequence,
                event_count: metadata.event_count,
                untagged_events: metadata.untagged_events,
                paths: metadata.paths.into_iter().collect(),
                self_generated_transactions: metadata
                    .self_generated_transactions
                    .into_iter()
                    .collect(),
                safety_rescan: metadata.safety_rescan,
                watcher_errors: metadata.watcher_errors,
                barriers,
            }))?;
            Ok(())
        },
    )
}

/// `on_watching` runs once the watchers are registered: from then on no
/// change goes unreported.
#[allow(clippy::too_many_arguments)]
fn observe_vault_batches<S, M, W, B>(
    path: &Path,
    branch_refs: Option<&GitRepository>,
    options: &DaemonWatchOptions,
    should_stop: S,
    wakeable: bool,
    marker_transaction: M,
    on_watching: W,
    mut on_batch: B,
) -> Result<(), DaemonWatchError>
where
    S: Fn() -> bool,
    M: Fn() -> Result<Option<String>, String>,
    W: FnOnce(),
    B: FnMut(SyncWatchMetadata, BTreeSet<u64>) -> Result<(), DaemonWatchError>,
{
    validate_options(options)?;
    let (sender, receiver) = mpsc::channel::<(WatchSource, notify::Result<Event>)>();
    let _watchers = register_watchers(path, &sender, WATCH_FALLBACK_POLL_INTERVAL)?;
    // Best effort: without it, commits still sync on the next worktree
    // change, notification, or periodic reconciliation.
    // Native events name canonical paths (macOS reports `/private/var`).
    let branch_refs = branch_refs.map(|repository| GitRepository {
        git_dir: canonical_or_original(&repository.git_dir),
        common_dir: canonical_or_original(&repository.common_dir),
        ..repository.clone()
    });
    let branch_refs = branch_refs.as_ref();
    let _ref_watcher = branch_refs.and_then(|repository| register_ref_watcher(repository, &sender));
    drop(sender);
    on_watching();

    let paths = VaultPaths::new(path);
    let debounce = Duration::from_millis(options.debounce_ms);
    let max_dirty = Duration::from_millis(options.max_dirty_ms);
    let mut batch = WatchBatch::default();
    let mut last_error_only: Option<(BTreeSet<String>, Instant)> = None;
    loop {
        if should_stop() {
            return Ok(());
        }
        let now = Instant::now();
        let message = if wakeable {
            match receiver.try_recv() {
                Ok(event) => Ok(event),
                Err(mpsc::TryRecvError::Disconnected) => Err(mpsc::RecvTimeoutError::Disconnected),
                Err(mpsc::TryRecvError::Empty) if !batch.is_ready(now, debounce, max_dirty) => {
                    if let Some(timeout) = batch.deadline_timeout(now, debounce, max_dirty) {
                        std::thread::park_timeout(timeout);
                    } else {
                        std::thread::park();
                    }
                    continue;
                }
                Err(mpsc::TryRecvError::Empty) => Err(mpsc::RecvTimeoutError::Timeout),
            }
        } else {
            receiver.recv_timeout(batch.next_timeout(now, debounce, max_dirty))
        };
        match message {
            Ok((WatchSource::GitRefs, Ok(event))) => {
                if branch_refs.is_some_and(|repository| touches_branch_refs(repository, &event)) {
                    batch.push_ref_change(Instant::now());
                }
            }
            // A failed ref watch only delays commits to the next trigger.
            Ok((WatchSource::GitRefs, Err(_))) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Ok((_, Ok(event))) => {
                let now = Instant::now();
                batch.push_event(&paths, &event, now, &marker_transaction);
            }
            Ok((_, Err(error))) if notify_error_is_internal(&paths, &error) => {}
            Ok((_, Err(error))) if error_paths_are_symlinks(&error) => {}
            Ok((source, Err(error))) => batch.push_watcher_error(
                Instant::now(),
                format!("{} watcher: {error}", source.label()),
            ),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(DaemonWatchError::ChannelClosed);
            }
        }
        if batch.is_ready(Instant::now(), debounce, max_dirty) {
            let barriers = std::mem::take(&mut batch.barriers);
            let metadata = batch.take_metadata();
            if barriers.is_empty()
                && suppress_unchanged_error_batch(&metadata, &mut last_error_only, Instant::now())
            {
                continue;
            }
            on_batch(metadata, barriers)?;
        }
    }
}

/// Returns true when an error-only batch repeats the last reported error set
/// within cooldown and must not schedule another sync. Batches carrying paths
/// or events always schedule and reset the suppression, as does a changed
/// error set; an expired cooldown schedules one retry and restarts the wait.
fn suppress_unchanged_error_batch(
    metadata: &SyncWatchMetadata,
    last_reported: &mut Option<(BTreeSet<String>, Instant)>,
    now: Instant,
) -> bool {
    let errors: BTreeSet<String> = metadata.watcher_errors.iter().cloned().collect();
    if metadata.paths.is_empty() && metadata.event_count == 0 && !errors.is_empty() {
        if let Some((previous, at)) = last_reported {
            if *previous == errors && now.duration_since(*at) < WATCH_ERROR_COOLDOWN {
                return true;
            }
        }
        *last_reported = Some((errors, now));
        return false;
    }
    *last_reported = None;
    false
}

fn register_watchers(
    path: &Path,
    sender: &mpsc::Sender<(WatchSource, notify::Result<Event>)>,
    fallback_poll_interval: Duration,
) -> Result<RegisteredWatchers, notify::Error> {
    let native_sender = WatchEventSender {
        sender: Some(sender.clone()),
        thread: std::thread::current(),
    };
    let native = notify::recommended_watcher(move |event| {
        native_sender.send(WatchSource::Native, event);
    })
    .and_then(|mut watcher| {
        watcher.watch(path, RecursiveMode::Recursive)?;
        Ok(watcher)
    });

    finish_watcher_registration(path, sender, fallback_poll_interval, native)
}

/// Watches the Git directory's `HEAD`, `packed-refs`, and `refs/heads/`
/// without recursing into objects or other private state.
fn register_ref_watcher(
    repository: &GitRepository,
    sender: &mpsc::Sender<(WatchSource, notify::Result<Event>)>,
) -> Option<RecommendedWatcher> {
    let ref_sender = WatchEventSender {
        sender: Some(sender.clone()),
        thread: std::thread::current(),
    };
    let mut watcher = notify::recommended_watcher(move |event| {
        ref_sender.send(WatchSource::GitRefs, event);
    })
    .ok()?;
    watcher
        .watch(&repository.git_dir, RecursiveMode::NonRecursive)
        .ok()?;
    if repository.common_dir != repository.git_dir {
        let _ = watcher.watch(&repository.common_dir, RecursiveMode::NonRecursive);
    }
    let heads = repository.common_dir.join("refs").join("heads");
    if heads.is_dir() {
        let _ = watcher.watch(&heads, RecursiveMode::Recursive);
    }
    Some(watcher)
}

fn canonical_or_original(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Whether an event in the Git directory may have moved a branch or `HEAD`.
/// Lock files, `FETCH_HEAD`, the index, and other private state do not.
fn touches_branch_refs(repository: &GitRepository, event: &Event) -> bool {
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    let heads = repository.common_dir.join("refs").join("heads");
    event.paths.iter().any(|path| {
        if path
            .extension()
            .is_some_and(|extension| extension == "lock")
        {
            return false;
        }
        *path == repository.git_dir.join("HEAD")
            || *path == repository.common_dir.join("packed-refs")
            || path.starts_with(&heads)
    })
}

fn finish_watcher_registration(
    path: &Path,
    sender: &mpsc::Sender<(WatchSource, notify::Result<Event>)>,
    fallback_poll_interval: Duration,
    native: Result<RecommendedWatcher, notify::Error>,
) -> Result<RegisteredWatchers, notify::Error> {
    // Do not construct a PollWatcher when native registration succeeded:
    // filtering its events cannot avoid the recursive reads and hashing.
    let native_error = match native {
        Ok(native) => {
            return Ok(RegisteredWatchers {
                _native: Some(native),
                _polling: None,
            })
        }
        Err(error) => error,
    };
    let polling_sender = WatchEventSender {
        sender: Some(sender.clone()),
        thread: std::thread::current(),
    };
    let polling = PollWatcher::new(
        move |event| {
            polling_sender.send(WatchSource::Polling, event);
        },
        Config::default()
            .with_poll_interval(fallback_poll_interval)
            .with_compare_contents(true),
    )
    .and_then(|mut watcher| {
        watcher.watch(path, RecursiveMode::Recursive)?;
        Ok(watcher)
    });

    match polling {
        Ok(polling) => Ok(RegisteredWatchers {
            _native: None,
            _polling: Some(polling),
        }),
        Err(_) => Err(native_error),
    }
}

impl WatchSource {
    fn label(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Polling => "polling",
            Self::GitRefs => "Git ref",
        }
    }
}

fn validate_options(options: &DaemonWatchOptions) -> Result<(), DaemonWatchError> {
    if options.debounce_ms == 0 {
        return Err(DaemonWatchError::InvalidOptions(
            "watch debounce must be greater than zero".to_string(),
        ));
    }
    if options.max_dirty_ms < options.debounce_ms {
        return Err(DaemonWatchError::InvalidOptions(
            "watch maximum dirty age must be at least the debounce interval".to_string(),
        ));
    }
    Ok(())
}

impl WatchBatch {
    fn push_event<F>(
        &mut self,
        paths: &VaultPaths,
        event: &Event,
        now: Instant,
        marker_transaction: F,
    ) -> bool
    where
        F: FnOnce() -> Result<Option<String>, String>,
    {
        let safety_rescan = event.need_rescan();
        if matches!(event.kind, EventKind::Access(_)) && !safety_rescan {
            return false;
        }
        if matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_)) {
            let barriers = event
                .paths
                .iter()
                .filter_map(|path| index_barrier_id(paths, path))
                .collect::<Vec<_>>();
            if !barriers.is_empty() {
                self.barriers.extend(barriers);
                return true;
            }
        }
        let relevant_paths = event
            .paths
            .iter()
            .filter_map(|path| normalize_watch_path(paths, path))
            .collect::<Vec<_>>();
        if relevant_paths.is_empty() && !safety_rescan {
            return false;
        }

        self.mark_dirty(now);
        self.event_count = self.event_count.saturating_add(1);
        self.safety_rescan |= safety_rescan;
        for path in relevant_paths {
            if self.paths.len() < MAX_REPORTED_PATHS {
                self.paths.insert(path);
            }
        }
        match marker_transaction() {
            Ok(Some(transaction)) => {
                self.self_generated_transactions.insert(transaction);
            }
            Ok(None) => self.untagged_events = self.untagged_events.saturating_add(1),
            Err(error) => {
                self.untagged_events = self.untagged_events.saturating_add(1);
                self.safety_rescan = true;
                if self.watcher_errors.len() < MAX_REPORTED_ERRORS {
                    self.watcher_errors.insert(error);
                }
            }
        }
        true
    }

    /// A branch or `HEAD` change: schedules a cycle without naming paths.
    fn push_ref_change(&mut self, now: Instant) {
        self.mark_dirty(now);
        self.event_count = self.event_count.saturating_add(1);
        self.untagged_events = self.untagged_events.saturating_add(1);
    }

    fn push_watcher_error(&mut self, now: Instant, error: String) {
        self.mark_dirty(now);
        self.safety_rescan = true;
        if self.watcher_errors.len() < MAX_REPORTED_ERRORS {
            self.watcher_errors.insert(error);
        }
    }

    fn mark_dirty(&mut self, now: Instant) {
        self.first_dirty.get_or_insert(now);
        self.last_dirty = Some(now);
    }

    fn next_timeout(&self, now: Instant, debounce: Duration, max_dirty: Duration) -> Duration {
        self.deadline_timeout(now, debounce, max_dirty)
            .unwrap_or(WATCH_POLL_INTERVAL)
            .min(WATCH_POLL_INTERVAL)
    }

    fn deadline_timeout(
        &self,
        now: Instant,
        debounce: Duration,
        max_dirty: Duration,
    ) -> Option<Duration> {
        if !self.barriers.is_empty() {
            return Some(Duration::ZERO);
        }
        let first_dirty = self.first_dirty?;
        let debounce_remaining = self
            .last_dirty
            .unwrap_or(first_dirty)
            .checked_add(debounce)
            .unwrap_or(now)
            .saturating_duration_since(now);
        let max_remaining = first_dirty
            .checked_add(max_dirty)
            .unwrap_or(now)
            .saturating_duration_since(now);
        Some(debounce_remaining.min(max_remaining))
    }

    fn is_ready(&self, now: Instant, debounce: Duration, max_dirty: Duration) -> bool {
        !self.barriers.is_empty()
            || self.first_dirty.is_some_and(|first| {
                now.saturating_duration_since(first) >= max_dirty
                    || self
                        .last_dirty
                        .is_some_and(|last| now.saturating_duration_since(last) >= debounce)
            })
    }

    fn take_metadata(&mut self) -> SyncWatchMetadata {
        let metadata = SyncWatchMetadata {
            event_count: std::mem::take(&mut self.event_count),
            untagged_events: std::mem::take(&mut self.untagged_events),
            paths: std::mem::take(&mut self.paths).into_iter().collect(),
            self_generated_transactions: std::mem::take(&mut self.self_generated_transactions)
                .into_iter()
                .collect(),
            safety_rescan: std::mem::take(&mut self.safety_rescan),
            watcher_errors: std::mem::take(&mut self.watcher_errors)
                .into_iter()
                .collect(),
        };
        self.first_dirty = None;
        self.last_dirty = None;
        metadata
    }
}

fn normalize_watch_path(paths: &VaultPaths, path: &Path) -> Option<String> {
    let relative = relative_watch_path(paths, path)?;
    let normalized = relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::CurDir => None,
            other => Some(other.as_os_str().to_string_lossy().into_owned()),
        })
        .collect::<Vec<_>>();
    if normalized.is_empty()
        || normalized
            .first()
            .is_some_and(|part| matches!(part.as_str(), ".vulcan" | ".git"))
    {
        return None;
    }
    Some(normalized.join("/"))
}

fn notify_error_is_internal(paths: &VaultPaths, error: &notify::Error) -> bool {
    !error.paths.is_empty()
        && error
            .paths
            .iter()
            .all(|path| normalize_watch_path(paths, path).is_none())
}

/// Returns true when every path attached to a watcher error is a symlink.
/// Git versions the link itself — target path as blob content, never
/// resolved — so content observed *through* a link is irrelevant to sync:
/// link creation, deletion, and retargeting are all visible in the parent
/// directory scan without reading through the link, and a dangling link has
/// no observable content at all. Such scan errors (the polling watcher reads
/// file contents to compare) carry no sync signal and must not schedule
/// safety rescans; other errors keep the existing rescan behavior.
fn error_paths_are_symlinks(error: &notify::Error) -> bool {
    !error.paths.is_empty()
        && error.paths.iter().all(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
        })
}

/// Marker files under `.vulcan/` that request a freshness barrier.
pub(crate) const INDEX_BARRIER_PREFIX: &str = ".index-barrier-";

/// The barrier a marker file at `path` requests, if it is one.
fn index_barrier_id(paths: &VaultPaths, path: &Path) -> Option<u64> {
    let relative = relative_watch_path(paths, path)?;
    let mut components = relative.components();
    let (Some(first), Some(name), None) = (components.next(), components.next(), components.next())
    else {
        return None;
    };
    if first.as_os_str() != ".vulcan" {
        return None;
    }
    name.as_os_str()
        .to_str()?
        .strip_prefix(INDEX_BARRIER_PREFIX)?
        .parse()
        .ok()
}

fn relative_watch_path(paths: &VaultPaths, path: &Path) -> Option<PathBuf> {
    // FSEvents reports canonical paths (`/private/var/...`) even when the
    // vault root was given through an alias such as `/var/...`.
    paths
        .resolve_relative_to_vault(path)
        .or_else(|| windows_relative_watch_path(paths, path))
}

#[cfg(windows)]
fn windows_relative_watch_path(paths: &VaultPaths, path: &Path) -> Option<PathBuf> {
    path.as_os_str()
        .to_string_lossy()
        .strip_prefix(r"\\?\")
        .map(PathBuf::from)
        .and_then(|normalized| paths.relative_to_vault(&normalized))
}

#[cfg(not(windows))]
fn windows_relative_watch_path(_: &VaultPaths, _: &Path) -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{WikiId, WikiRegistration};
    use notify::event::{AccessKind, Flag, ModifyKind};
    use std::process::Command;
    use tempfile::tempdir;
    use ulid::Ulid;

    /// `FSEvents` reports canonical paths; a vault reached through an alias
    /// (macOS `/var` → `/private/var`) must still see its barriers and notes.
    #[test]
    #[cfg(unix)]
    fn canonical_event_paths_resolve_under_an_aliased_vault_root() {
        let temporary = tempdir().expect("temporary directory");
        let real = temporary.path().join("real");
        std::fs::create_dir_all(real.join(".vulcan")).expect("vault");
        let alias = temporary.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).expect("alias");
        let paths = VaultPaths::new(&alias);
        let canonical = real.canonicalize().expect("canonical vault");
        assert_eq!(
            index_barrier_id(&paths, &canonical.join(".vulcan/.index-barrier-42")),
            Some(42)
        );
        assert_eq!(
            normalize_watch_path(&paths, &canonical.join("Note.md")).as_deref(),
            Some("Note.md")
        );
    }

    fn change(path: PathBuf) -> Event {
        Event::new(EventKind::Modify(ModifyKind::Any)).add_path(path)
    }

    fn error_only_batch(errors: &[&str]) -> SyncWatchMetadata {
        SyncWatchMetadata {
            event_count: 0,
            untagged_events: 0,
            paths: Vec::new(),
            self_generated_transactions: Vec::new(),
            safety_rescan: true,
            watcher_errors: errors.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn unchanged_error_batches_cool_down_while_new_signals_schedule() {
        let now = Instant::now();
        let mut last_reported = None;

        // First occurrence always schedules and records the signature.
        assert!(!suppress_unchanged_error_batch(
            &error_only_batch(&["polling watcher: dangling symlink"]),
            &mut last_reported,
            now,
        ));
        // Identical errors within cooldown suppress the wake-up.
        assert!(suppress_unchanged_error_batch(
            &error_only_batch(&["polling watcher: dangling symlink"]),
            &mut last_reported,
            now,
        ));
        // A changed error set schedules again and becomes the signature.
        assert!(!suppress_unchanged_error_batch(
            &error_only_batch(&[
                "polling watcher: dangling symlink",
                "native watcher: denied"
            ]),
            &mut last_reported,
            now,
        ));
        assert!(suppress_unchanged_error_batch(
            &error_only_batch(&[
                "polling watcher: dangling symlink",
                "native watcher: denied"
            ]),
            &mut last_reported,
            now,
        ));
        // An expired cooldown schedules one retry.
        let expired = now
            .checked_sub(WATCH_ERROR_COOLDOWN + Duration::from_secs(1))
            .map(|at| {
                (
                    ["polling watcher: dangling symlink"]
                        .into_iter()
                        .map(str::to_string)
                        .collect(),
                    at,
                )
            });
        let mut last_expired = expired;
        assert!(!suppress_unchanged_error_batch(
            &error_only_batch(&["polling watcher: dangling symlink"]),
            &mut last_expired,
            now,
        ));
        // Real paths or events always schedule and clear the suppression.
        let mut with_paths = error_only_batch(&["polling watcher: dangling symlink"]);
        with_paths.paths.push("Notes/todo.md".to_string());
        assert!(!suppress_unchanged_error_batch(
            &with_paths,
            &mut last_reported,
            now,
        ));
        assert!(!suppress_unchanged_error_batch(
            &error_only_batch(&["polling watcher: dangling symlink"]),
            &mut last_reported,
            now,
        ));
    }

    #[test]
    fn batches_ignore_internal_and_access_events_but_tag_apply_events() {
        let temporary = tempdir().expect("temporary directory");
        let paths = VaultPaths::new(temporary.path());
        let now = Instant::now();
        let mut batch = WatchBatch::default();
        assert!(!batch.push_event(
            &paths,
            &Event::new(EventKind::Access(AccessKind::Any))
                .add_path(temporary.path().join("note.md")),
            now,
            || panic!("ignored events must not inspect marker state")
        ));
        assert!(!batch.push_event(
            &paths,
            &change(temporary.path().join(".git/index")),
            now,
            || panic!("internal events must not inspect marker state")
        ));
        assert!(batch.push_event(
            &paths,
            &change(temporary.path().join("notes/alpha.md")),
            now,
            || Ok(Some("transaction-a".to_string()))
        ));
        let metadata = batch.take_metadata();
        assert_eq!(metadata.event_count, 1);
        assert_eq!(metadata.paths, vec!["notes/alpha.md"]);
        assert_eq!(metadata.self_generated_transactions, vec!["transaction-a"]);
        assert_eq!(metadata.untagged_events, 0);
    }

    #[test]
    fn concurrent_external_edit_is_not_hidden_by_an_apply_marker() {
        let temporary = tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let now = Instant::now();
        let mut batch = WatchBatch::default();
        assert!(batch.push_event(
            &paths,
            &change(temporary.path().join("Applied.md")),
            now,
            || Ok(Some("transaction-a".to_string()))
        ));
        assert!(batch.push_event(
            &paths,
            &change(temporary.path().join("External.md")),
            now,
            || Ok(None)
        ));

        let metadata = batch.take_metadata();
        assert_eq!(metadata.event_count, 2);
        assert_eq!(metadata.untagged_events, 1);
        assert_eq!(
            metadata.paths,
            ["Applied.md".to_string(), "External.md".to_string()]
        );
        assert_eq!(metadata.self_generated_transactions, ["transaction-a"]);
    }

    #[test]
    fn maximum_dirty_age_caps_continuous_save_sequences() {
        let temporary = tempdir().expect("temporary directory");
        let paths = VaultPaths::new(temporary.path());
        let start = Instant::now();
        let debounce = Duration::from_millis(250);
        let maximum = Duration::from_secs(2);
        let mut batch = WatchBatch::default();
        for offset in [0_u64, 200, 400, 1_800] {
            assert!(batch.push_event(
                &paths,
                &change(temporary.path().join("note.md")),
                start + Duration::from_millis(offset),
                || Ok(None)
            ));
        }
        assert!(!batch.is_ready(start + Duration::from_millis(1_999), debounce, maximum));
        assert!(batch.is_ready(start + maximum, debounce, maximum));
        assert_eq!(batch.take_metadata().event_count, 4);
        assert!(!batch.is_ready(start + maximum, debounce, maximum));
    }

    #[test]
    #[cfg(unix)]
    fn symlink_scan_errors_carry_no_sync_signal() {
        use std::os::unix::fs::symlink;

        fn scan_error(paths: Vec<PathBuf>) -> notify::Error {
            notify::Error {
                kind: notify::ErrorKind::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "No such file or directory",
                )),
                paths,
            }
        }

        let temporary = tempdir().expect("temporary directory");
        let dangling = temporary.path().join("dead-link");
        symlink("/nonexistent-target", &dangling).expect("symlink");
        let target = temporary.path().join("target");
        std::fs::write(&target, "contents").expect("target");
        let healthy = temporary.path().join("live-link");
        symlink(&target, &healthy).expect("symlink");
        let regular = temporary.path().join("note.md");
        std::fs::write(&regular, "note").expect("note");

        assert!(error_paths_are_symlinks(&scan_error(vec![dangling])));
        assert!(error_paths_are_symlinks(&scan_error(vec![healthy])));
        assert!(!error_paths_are_symlinks(&scan_error(vec![regular])));
        assert!(!error_paths_are_symlinks(&scan_error(vec![temporary
            .path()
            .join("missing.md")])));
        assert!(!error_paths_are_symlinks(&scan_error(Vec::new())));
    }

    #[test]
    #[cfg(unix)]
    fn dangling_symlink_never_schedules_recovery() {
        use std::sync::Arc;

        let temporary = tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        std::fs::create_dir(&vault).expect("vault directory");
        let output = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&vault)
            .output()
            .expect("run git init");
        assert!(output.status.success());
        std::os::unix::fs::symlink("/nonexistent-target", vault.join("dead-link"))
            .expect("symlink");
        let registration = WikiRegistration {
            source: None,
            config: None,
            profile: crate::registry::ManagedDirectoryProfile::Knowledge,
            profile_version: None,
            materialization: crate::registry::MaterializationProfile::Full,
            id: WikiId::parse("alpha").expect("wiki id"),
            registration_id: Ulid::new(),
            path: vault.clone(),
            work_tree: None,
            groups: Vec::new(),
            git_dir: None,
            permissions_profile: None,
            sync_backend: Some("git".to_string()),
            platform_profile: None,
            sync_paused: false,
            execution_trust: None,
            mcp_remote: None,
            site: None,
        };
        let supervisor = std::sync::Arc::new(
            SyncSupervisor::at(temporary.path().join("jobs.json")).expect("supervisor"),
        );
        let state_store = SyncStateStore::at(temporary.path().join("state"));
        let stop = Arc::new(ShutdownSignal::default());
        let task_stop = Arc::clone(&stop);
        let task_supervisor = Arc::clone(&supervisor);
        let watcher = std::thread::spawn(move || {
            watch_registered_wiki_with_stop(
                &registration,
                &task_supervisor,
                &state_store,
                &DaemonWatchOptions::default(),
                &task_stop,
            )
            .expect("watcher runs");
        });
        // Allow watcher batches to settle without generating recovery work.
        std::thread::sleep(Duration::from_secs(5));
        stop.cancel();
        watcher.join().expect("watcher thread");

        let jobs = supervisor.list().expect("jobs");
        assert!(
            jobs.iter()
                .all(|job| !job.triggers.contains(&SyncJobTrigger::Recovery)),
            "dangling symlink must not schedule recovery: {jobs:?}"
        );
        assert_eq!(jobs.len(), 1, "only the startup job should exist");
    }

    #[test]
    fn rescan_and_callback_errors_force_recovery_metadata() {
        let temporary = tempdir().expect("temporary directory");
        let paths = VaultPaths::new(temporary.path());
        let now = Instant::now();
        let mut batch = WatchBatch::default();
        assert!(batch.push_event(
            &paths,
            &Event::new(EventKind::Other).set_flag(Flag::Rescan),
            now,
            || Err("malformed apply marker".to_string())
        ));
        batch.push_watcher_error(now, "watch queue overflow".to_string());
        let metadata = batch.take_metadata();
        assert!(metadata.safety_rescan);
        assert_eq!(metadata.untagged_events, 1);
        assert_eq!(
            metadata.watcher_errors,
            vec!["malformed apply marker", "watch queue overflow"]
        );
    }

    #[test]
    fn idle_watch_has_no_timer_and_dirty_watch_uses_its_deadline() {
        let mut batch = WatchBatch::default();
        let now = Instant::now();
        let debounce = Duration::from_millis(250);
        let maximum = Duration::from_secs(2);
        assert_eq!(batch.deadline_timeout(now, debounce, maximum), None);
        batch.mark_dirty(now);
        assert_eq!(
            batch.deadline_timeout(now, debounce, maximum),
            Some(debounce)
        );
        assert_eq!(
            batch.deadline_timeout(now + debounce, debounce, maximum),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn backend_disconnect_wakes_a_parked_watcher() {
        let (sender, receiver) = mpsc::channel();
        let (ready, thread_receiver) = mpsc::channel();
        let (done, completion) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            ready.send(std::thread::current()).unwrap();
            loop {
                match receiver.try_recv() {
                    Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) => std::thread::park(),
                    Ok(_) => panic!("no event was sent"),
                }
            }
            done.send(()).unwrap();
        });
        drop(WatchEventSender {
            sender: Some(sender),
            thread: thread_receiver.recv().unwrap(),
        });
        completion
            .recv_timeout(vulcan_test_support::patient(Duration::from_secs(2)))
            .unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn invalid_timing_options_are_rejected() {
        assert!(validate_options(&DaemonWatchOptions {
            debounce_ms: 0,
            max_dirty_ms: 2_000,
        })
        .is_err());
        assert!(validate_options(&DaemonWatchOptions {
            debounce_ms: 500,
            max_dirty_ms: 499,
        })
        .is_err());
    }

    fn git_vault(root: &Path) -> (PathBuf, WikiRegistration) {
        let vault = root.join("vault");
        std::fs::create_dir(&vault).expect("vault directory");
        for arguments in [
            &["init", "--quiet", "-b", "main"][..],
            &["config", "user.name", "Vulcan Test"],
            &["config", "user.email", "test@example.invalid"],
            &["commit", "--quiet", "--allow-empty", "-m", "initial"],
        ] {
            let output = Command::new("git")
                .args(arguments)
                .current_dir(&vault)
                .output()
                .expect("run git");
            assert!(output.status.success(), "{arguments:?}");
        }
        let vault = vault.canonicalize().expect("canonical vault");
        let registration = WikiRegistration {
            source: None,
            config: None,
            profile: crate::registry::ManagedDirectoryProfile::Knowledge,
            profile_version: None,
            materialization: crate::registry::MaterializationProfile::Full,
            id: WikiId::parse("alpha").expect("wiki id"),
            registration_id: Ulid::new(),
            path: vault.clone(),
            work_tree: None,
            groups: Vec::new(),
            git_dir: None,
            permissions_profile: None,
            sync_backend: Some("git".to_string()),
            platform_profile: None,
            sync_paused: false,
            execution_trust: None,
            mcp_remote: None,
            site: None,
        };
        (vault, registration)
    }

    fn wait_for_jobs(supervisor: &SyncSupervisor, within: Duration) -> usize {
        let deadline = Instant::now() + within;
        loop {
            let jobs = supervisor.list().expect("jobs").len();
            if jobs > 0 || Instant::now() >= deadline {
                return jobs;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn a_commit_enqueues_a_sync_without_a_worktree_event() {
        let temporary = tempdir().expect("temporary directory");
        let (vault, registration) = git_vault(temporary.path());
        let supervisor =
            SyncSupervisor::at(temporary.path().join("jobs.json")).expect("supervisor");
        let repository = GitCliEngine::default()
            .discover_repository(&vault)
            .expect("repository");
        let stop = ShutdownSignal::default();

        std::thread::scope(|scope| {
            let watcher =
                scope.spawn(|| watch_branch_refs(&registration, &supervisor, &repository, &stop));
            // Nothing reports the ref watcher armed; give a loaded runner
            // longer to get there.
            std::thread::sleep(vulcan_test_support::patient(Duration::from_millis(500)));
            let output = Command::new("git")
                .args(["commit", "--quiet", "--allow-empty", "-m", "agent"])
                .current_dir(&vault)
                .output()
                .expect("commit");
            assert!(output.status.success());
            let jobs = wait_for_jobs(
                &supervisor,
                vulcan_test_support::patient(BRANCH_REF_QUIET * 4),
            );
            stop.cancel();
            watcher.join().expect("watcher");
            assert_eq!(jobs, 1, "the commit enqueues one sync");
        });
        assert_eq!(
            supervisor.list().expect("jobs")[0].triggers,
            vec![SyncJobTrigger::Watch]
        );
    }

    #[test]
    fn worktree_hints_never_enqueue_syncs() {
        use crate::observation::{
            ObservationConsumerId, ObservationConsumerKind, ObservationConsumerPolicy,
            ObservationFilter,
        };
        // Even a leftover whole-worktree setting no longer syncs uncommitted edits.
        for (worktree, expected) in [("all", 0), ("none", 0)] {
            let temporary = tempdir().expect("temporary directory");
            let (vault, registration) = git_vault(temporary.path());
            std::fs::create_dir_all(vault.join(".vulcan")).expect("config dir");
            std::fs::write(
                vault.join(".vulcan/config.toml"),
                format!("[sync]\nworktree = \"{worktree}\"\n"),
            )
            .expect("config");
            let supervisor =
                SyncSupervisor::at(temporary.path().join("jobs.json")).expect("supervisor");
            let hub = VaultObservationHub::default();
            let subscription = hub
                .subscribe(
                    ObservationConsumerId::parse("sync-alpha").expect("id"),
                    ObservationConsumerPolicy {
                        kind: ObservationConsumerKind::Sync,
                        queue_capacity: 8,
                        quiet_period_ms: 10,
                        maximum_dirty_ms: 100,
                        filter: ObservationFilter::default(),
                    },
                )
                .expect("subscribe");
            // As the consumer's startup does: a new subscription asks for one
            // reconciliation, which startup already enqueued.
            let _ = subscription.take_reconciliation_required();
            let stop = ShutdownSignal::default();

            std::thread::scope(|scope| {
                let (registration, supervisor, stop) = (&registration, &supervisor, &stop);
                let consumer = scope
                    .spawn(move || consume_hints(registration, supervisor, &subscription, stop));
                hub.publish(&ObservationEvent::FilesystemHint(FilesystemHint {
                    sequence: 1,
                    event_count: 1,
                    untagged_events: 1,
                    paths: BTreeSet::from(["Home.md".to_string()]),
                    self_generated_transactions: BTreeSet::new(),
                    safety_rescan: false,
                    watcher_errors: Vec::new(),
                    barriers: BTreeSet::new(),
                }))
                .expect("publish");
                // A job that is expected may come late; proving none comes
                // needs only the second.
                let within = if expected > 0 {
                    vulcan_test_support::patient(Duration::from_secs(10))
                } else {
                    Duration::from_secs(1)
                };
                let jobs = wait_for_jobs(supervisor, within);
                stop.cancel();
                consumer.join().expect("consumer").expect("consume");
                assert_eq!(jobs, expected, "worktree = {worktree}");
            });
        }
    }

    #[test]
    fn watcher_schedules_startup_reconciliation_before_stopping() {
        let temporary = tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        std::fs::create_dir(&vault).expect("vault directory");
        let output = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&vault)
            .output()
            .expect("run git init");
        assert!(output.status.success());
        let registration = WikiRegistration {
            source: None,
            config: None,
            profile: crate::registry::ManagedDirectoryProfile::Knowledge,
            profile_version: None,
            materialization: crate::registry::MaterializationProfile::Full,
            id: WikiId::parse("alpha").expect("wiki id"),
            registration_id: Ulid::new(),
            path: vault.clone(),
            work_tree: None,
            groups: Vec::new(),
            git_dir: None,
            permissions_profile: None,
            sync_backend: Some("git".to_string()),
            platform_profile: None,
            sync_paused: false,
            execution_trust: None,
            mcp_remote: None,
            site: None,
        };
        let supervisor =
            SyncSupervisor::at(temporary.path().join("jobs.json")).expect("supervisor");
        let state_store = SyncStateStore::at(temporary.path().join("state"));

        watch_registered_wiki_until(
            &registration,
            &supervisor,
            &state_store,
            &DaemonWatchOptions::default(),
            || true,
        )
        .expect("watch startup");

        let jobs = supervisor.list().expect("jobs");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].triggers, vec![SyncJobTrigger::Resume]);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[allow(clippy::used_underscore_binding)] // Inspect watcher lifetime guards in regression tests.
    fn native_watcher_detects_changes_without_content_polling_when_available() {
        let temporary = tempdir().expect("temporary directory");
        // Match registry registration: FSEvents reports canonical paths, while
        // macOS temporary directories can be reached through /var aliases.
        let root = temporary.path().canonicalize().expect("canonical vault");
        let note = root.join("note.md");
        std::fs::write(&note, "alpha\n").expect("initial note");
        let (sender, receiver) = mpsc::channel();
        let watchers = register_watchers(&root, &sender, Duration::from_millis(25))
            .expect("register native watcher");
        if watchers._native.is_none() {
            assert!(
                watchers._polling.is_some(),
                "native watcher failure must retain the supported polling fallback"
            );
            eprintln!("native watcher unavailable in this environment; verified polling fallback");
            return;
        }
        assert!(
            watchers._polling.is_none(),
            "native watching must not hash the worktree on a timer"
        );
        std::fs::write(&note, "bravo\n").expect("same-size update");
        let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(3));
        let mut batch = WatchBatch::default();
        let paths = VaultPaths::new(&root);
        while Instant::now() < deadline {
            if let Ok((source, Ok(event))) = receiver.recv_timeout(Duration::from_millis(50)) {
                assert_eq!(source, WatchSource::Native);
                if batch.push_event(&paths, &event, Instant::now(), || Ok(None))
                    && batch.paths.contains("note.md")
                {
                    return;
                }
            }
        }
        panic!("native watcher did not detect the content change");
    }

    #[test]
    fn branch_ref_events_are_limited_to_head_packed_refs_and_heads() {
        let repository = GitRepository {
            git_dir: PathBuf::from("/repo/.git/worktrees/side"),
            common_dir: PathBuf::from("/repo/.git"),
            work_tree: Some(PathBuf::from("/side")),
            layout: vulcan_sync::GitRepositoryLayout::Colocated,
            object_format: vulcan_sync::GitObjectFormat::Sha1,
        };
        let event = |path: &str| change(PathBuf::from(path));
        for path in [
            "/repo/.git/worktrees/side/HEAD",
            "/repo/.git/packed-refs",
            "/repo/.git/refs/heads/main",
            "/repo/.git/refs/heads/topic/nested",
        ] {
            assert!(touches_branch_refs(&repository, &event(path)), "{path}");
        }
        for path in [
            "/repo/.git/HEAD",
            "/repo/.git/worktrees/side/FETCH_HEAD",
            "/repo/.git/worktrees/side/index",
            "/repo/.git/refs/heads/main.lock",
            "/repo/.git/refs/remotes/origin/main",
            "/repo/.git/refs/vulcan/sync/local",
        ] {
            assert!(!touches_branch_refs(&repository, &event(path)), "{path}");
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn ref_watcher_reports_a_new_commit() {
        let temporary = tempdir().expect("temporary directory");
        let root = temporary.path().canonicalize().expect("canonical vault");
        let git = |arguments: &[&str]| {
            let output = Command::new("git")
                .args(arguments)
                .current_dir(&root)
                .output()
                .expect("run git");
            assert!(output.status.success(), "{arguments:?}: {output:?}");
        };
        git(&["-c", "init.defaultBranch=main", "init", "--quiet"]);
        git(&["config", "user.name", "Vulcan Test"]);
        git(&["config", "user.email", "vulcan@example.invalid"]);
        git(&["commit", "--quiet", "--allow-empty", "-m", "initial"]);
        let repository = GitCliEngine::default()
            .discover_repository(&root)
            .expect("repository");
        let (sender, receiver) = mpsc::channel();
        let Some(_watcher) = register_ref_watcher(&repository, &sender) else {
            eprintln!("native watcher unavailable in this environment");
            return;
        };

        git(&["commit", "--quiet", "--allow-empty", "-m", "second"]);

        let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(3));
        while Instant::now() < deadline {
            if let Ok((source, Ok(event))) = receiver.recv_timeout(Duration::from_millis(50)) {
                assert_eq!(source, WatchSource::GitRefs);
                if touches_branch_refs(&repository, &event) {
                    let mut batch = WatchBatch::default();
                    batch.push_ref_change(Instant::now());
                    assert_eq!(batch.take_metadata().event_count, 1);
                    return;
                }
            }
        }
        panic!("the ref watcher did not report the commit");
    }

    #[test]
    #[allow(clippy::used_underscore_binding)] // Inspect watcher lifetime guards in regression tests.
    fn polling_fallback_detects_same_size_content_changes() {
        let temporary = tempdir().expect("temporary directory");
        let note = temporary.path().join("note.md");
        std::fs::write(&note, "alpha\n").expect("initial note");
        let (sender, receiver) = mpsc::channel();
        let watchers = finish_watcher_registration(
            temporary.path(),
            &sender,
            Duration::from_millis(25),
            Err(notify::Error::generic("native backend unavailable")),
        )
        .expect("register fallback watcher");
        assert!(watchers._native.is_none());
        assert!(watchers._polling.is_some());
        drop(sender);
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(&note, "bravo\n").expect("same-size update");

        let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(2));
        let mut detected_by_polling = false;
        while Instant::now() < deadline {
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok((WatchSource::Polling, Ok(event))) if event.paths.contains(&note) => {
                    detected_by_polling = true;
                    break;
                }
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(detected_by_polling);
    }
}
