//! Bounded fan-out of filesystem hints and authoritative post-scan events.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, Weak};
use std::thread::Thread;
use std::time::{Duration, Instant};

const MAX_CONSUMERS: usize = 32;
const MAX_QUEUE_CAPACITY: usize = 1_024;
const MAX_FILTER_PREFIXES: usize = 128;
const MAX_EVENT_PATHS: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ObservationConsumerId(String);

impl ObservationConsumerId {
    pub fn parse(value: impl Into<String>) -> Result<Self, ObservationError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 96
            || value.chars().any(char::is_control)
            || value.contains(['/', '\\'])
        {
            return Err(ObservationError::InvalidConsumerId(value));
        }
        Ok(Self(value))
    }
}

impl Display for ObservationConsumerId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationConsumerKind {
    Index,
    Sync,
    AutoCommit,
    Preview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservationFilter {
    /// Empty means all vault-relative paths.
    pub include_prefixes: BTreeSet<String>,
    pub exclude_prefixes: BTreeSet<String>,
}

impl Default for ObservationFilter {
    fn default() -> Self {
        Self {
            include_prefixes: BTreeSet::new(),
            exclude_prefixes: BTreeSet::from([".vulcan/".to_string()]),
        }
    }
}

impl ObservationFilter {
    fn accepts(&self, path: &str) -> bool {
        !self
            .exclude_prefixes
            .iter()
            .any(|prefix| path.starts_with(prefix))
            && (self.include_prefixes.is_empty()
                || self
                    .include_prefixes
                    .iter()
                    .any(|prefix| path.starts_with(prefix)))
    }

    fn validate(&self) -> Result<(), ObservationError> {
        let count = self
            .include_prefixes
            .len()
            .saturating_add(self.exclude_prefixes.len());
        if count > MAX_FILTER_PREFIXES {
            return Err(ObservationError::TooManyFilterPrefixes(count));
        }
        if self
            .include_prefixes
            .iter()
            .chain(&self.exclude_prefixes)
            .any(|prefix| prefix.len() > 512 || prefix.starts_with('/') || prefix.contains(".."))
        {
            return Err(ObservationError::InvalidFilterPrefix);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservationConsumerPolicy {
    pub kind: ObservationConsumerKind,
    pub queue_capacity: usize,
    pub quiet_period_ms: u64,
    pub maximum_dirty_ms: u64,
    pub filter: ObservationFilter,
}

impl ObservationConsumerPolicy {
    fn validate(&self) -> Result<(), ObservationError> {
        if self.queue_capacity == 0 || self.queue_capacity > MAX_QUEUE_CAPACITY {
            return Err(ObservationError::InvalidQueueCapacity(self.queue_capacity));
        }
        if self.quiet_period_ms == 0 || self.maximum_dirty_ms < self.quiet_period_ms {
            return Err(ObservationError::InvalidDebounce);
        }
        self.filter.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesystemHint {
    pub sequence: u64,
    pub event_count: usize,
    pub untagged_events: usize,
    pub paths: BTreeSet<String>,
    pub self_generated_transactions: BTreeSet<String>,
    pub safety_rescan: bool,
    pub watcher_errors: Vec<String>,
    /// Freshness barriers whose marker files this batch observed: every
    /// change before them has reached this hint or an earlier one.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub barriers: BTreeSet<u64>,
}

impl FilesystemHint {
    /// A hint that carries only barriers, no observed change.
    #[must_use]
    pub fn barrier_only(&self) -> bool {
        self.event_count == 0
            && self.paths.is_empty()
            && !self.safety_rescan
            && self.watcher_errors.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostScanEvent {
    pub scan_generation: u64,
    pub changed_paths: BTreeSet<String>,
    pub scan_errors: Vec<String>,
    pub fingerprint: String,
}

impl PostScanEvent {
    pub fn new(
        scan_generation: u64,
        changed_paths: BTreeSet<String>,
        scan_errors: Vec<String>,
    ) -> Result<Self, ObservationError> {
        validate_event_bounds(&changed_paths)?;
        let canonical = serde_json::to_vec(&(
            scan_generation,
            changed_paths.iter().collect::<Vec<_>>(),
            &scan_errors,
        ))
        .map_err(|error| ObservationError::Fingerprint(error.to_string()))?;
        let fingerprint = blake3::hash(&canonical).to_hex().to_string();
        Ok(Self {
            scan_generation,
            changed_paths,
            scan_errors,
            fingerprint,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservationEvent {
    FilesystemHint(FilesystemHint),
    PostScan(PostScanEvent),
}

impl ObservationEvent {
    fn filtered(&self, filter: &ObservationFilter) -> Option<Self> {
        match self {
            Self::FilesystemHint(event) => {
                let mut event = event.clone();
                event.paths.retain(|path| filter.accepts(path));
                if event.paths.is_empty()
                    && !event.safety_rescan
                    && event.watcher_errors.is_empty()
                    && event.barriers.is_empty()
                {
                    None
                } else {
                    Some(Self::FilesystemHint(event))
                }
            }
            Self::PostScan(event) => Some(Self::PostScan(event.clone())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishReport {
    pub delivered: Vec<ObservationConsumerId>,
    pub reconciliation_required: Vec<ObservationConsumerId>,
}

#[derive(Debug, Clone)]
pub struct VaultObservationHub {
    inner: Arc<HubInner>,
}

#[derive(Debug)]
struct HubInner {
    consumers: Mutex<BTreeMap<ObservationConsumerId, ConsumerEntry>>,
    next_generation: AtomicU64,
    /// Whether the vault's observer is watching (or has stopped trying).
    watching: Mutex<bool>,
    watching_changed: Condvar,
}

#[derive(Debug)]
struct ConsumerEntry {
    generation: u64,
    policy: ObservationConsumerPolicy,
    sender: mpsc::SyncSender<ObservationEvent>,
    reconciliation_required: Arc<AtomicBool>,
    dropped_events: Arc<AtomicU64>,
    waiter: Waiter,
}

/// The thread parked in [`ObservationSubscription::recv_until`], woken on
/// each delivery and when the hub goes away.
type Waiter = Arc<Mutex<Option<Thread>>>;

fn wake(waiter: &Waiter) {
    if let Some(thread) = waiter.lock().ok().and_then(|thread| thread.clone()) {
        thread.unpark();
    }
}

impl Drop for HubInner {
    fn drop(&mut self) {
        // Close every channel before waking its consumer, so that the woken
        // consumer sees the disconnection rather than parking again.
        let consumers = std::mem::take(
            self.consumers
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let waiters = consumers
            .into_values()
            .map(|consumer| consumer.waiter)
            .collect::<Vec<_>>();
        for waiter in &waiters {
            wake(waiter);
        }
    }
}

impl Default for VaultObservationHub {
    fn default() -> Self {
        Self {
            inner: Arc::new(HubInner {
                consumers: Mutex::new(BTreeMap::new()),
                next_generation: AtomicU64::new(1),
                watching: Mutex::new(false),
                watching_changed: Condvar::new(),
            }),
        }
    }
}

impl VaultObservationHub {
    /// Records that the vault's observer watches the file system, or that it
    /// stopped trying, so no change made from now on goes unreported by it.
    pub fn mark_watching(&self) {
        let mut watching = self
            .inner
            .watching
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *watching = true;
        self.inner.watching_changed.notify_all();
    }

    /// Waits until [`Self::mark_watching`] ran, `stop` holds, or `within`
    /// passed. Returns whether the observer is watching.
    pub fn wait_until_watching(&self, within: Duration, stop: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + within;
        let mut watching = self
            .inner
            .watching
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*watching && !stop() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            // Short slices, so that `stop` is noticed.
            let slice = (deadline - now).min(Duration::from_millis(100));
            watching = self
                .inner
                .watching_changed
                .wait_timeout(watching, slice)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        *watching
    }

    pub fn subscribe(
        &self,
        id: ObservationConsumerId,
        policy: ObservationConsumerPolicy,
    ) -> Result<ObservationSubscription, ObservationError> {
        policy.validate()?;
        let mut consumers = self
            .inner
            .consumers
            .lock()
            .map_err(|_| ObservationError::Poisoned)?;
        if consumers.contains_key(&id) {
            return Err(ObservationError::DuplicateConsumer(id));
        }
        if consumers.len() >= MAX_CONSUMERS {
            return Err(ObservationError::TooManyConsumers(consumers.len() + 1));
        }
        let generation = self.inner.next_generation.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::sync_channel(policy.queue_capacity);
        let reconciliation_required = Arc::new(AtomicBool::new(true));
        let dropped_events = Arc::new(AtomicU64::new(0));
        let waiter = Waiter::default();
        consumers.insert(
            id.clone(),
            ConsumerEntry {
                generation,
                policy: policy.clone(),
                sender,
                reconciliation_required: Arc::clone(&reconciliation_required),
                dropped_events: Arc::clone(&dropped_events),
                waiter: Arc::clone(&waiter),
            },
        );
        Ok(ObservationSubscription {
            id,
            generation,
            policy,
            receiver,
            reconciliation_required,
            dropped_events,
            waiter,
            hub: Arc::downgrade(&self.inner),
        })
    }

    pub fn publish(&self, event: &ObservationEvent) -> Result<PublishReport, ObservationError> {
        validate_observation_event(event)?;
        let consumers = self
            .inner
            .consumers
            .lock()
            .map_err(|_| ObservationError::Poisoned)?;
        let mut report = PublishReport {
            delivered: Vec::new(),
            reconciliation_required: Vec::new(),
        };
        for (id, consumer) in consumers.iter() {
            let Some(event) = event.filtered(&consumer.policy.filter) else {
                continue;
            };
            let sent = consumer.sender.try_send(event);
            wake(&consumer.waiter);
            match sent {
                Ok(()) => report.delivered.push(id.clone()),
                Err(mpsc::TrySendError::Full(_)) => {
                    consumer
                        .reconciliation_required
                        .store(true, Ordering::Release);
                    consumer.dropped_events.fetch_add(1, Ordering::Relaxed);
                    report.reconciliation_required.push(id.clone());
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    consumer
                        .reconciliation_required
                        .store(true, Ordering::Release);
                    report.reconciliation_required.push(id.clone());
                }
            }
        }
        Ok(report)
    }
}

#[derive(Debug)]
pub struct ObservationSubscription {
    id: ObservationConsumerId,
    generation: u64,
    pub policy: ObservationConsumerPolicy,
    receiver: mpsc::Receiver<ObservationEvent>,
    reconciliation_required: Arc<AtomicBool>,
    dropped_events: Arc<AtomicU64>,
    waiter: Waiter,
    hub: Weak<HubInner>,
}

impl ObservationSubscription {
    pub fn try_recv(&self) -> Result<ObservationEvent, mpsc::TryRecvError> {
        self.receiver.try_recv()
    }

    pub fn recv_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<ObservationEvent, mpsc::RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }

    /// Waits for the next event without polling: until `timeout` passes
    /// (forever when `None`) or `stopped` holds, which both report
    /// `Timeout`. The hub wakes the waiting thread on each delivery and when
    /// it goes away; whatever makes `stopped` true must wake it too, as
    /// [`crate::shutdown::ShutdownSignal`] does for registered threads.
    pub fn recv_until(
        &self,
        timeout: Option<Duration>,
        stopped: impl Fn() -> bool,
    ) -> Result<ObservationEvent, mpsc::RecvTimeoutError> {
        if let Ok(mut waiter) = self.waiter.lock() {
            *waiter = Some(std::thread::current());
        }
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        loop {
            match self.receiver.try_recv() {
                Ok(event) => return Ok(event),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(mpsc::RecvTimeoutError::Disconnected);
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if stopped() {
                return Err(mpsc::RecvTimeoutError::Timeout);
            }
            // A wake that arrived since `try_recv` makes the park return
            // at once, so no delivery is missed.
            match deadline {
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(mpsc::RecvTimeoutError::Timeout);
                    }
                    std::thread::park_timeout(deadline - now);
                }
                None => std::thread::park(),
            }
        }
    }

    #[must_use]
    pub fn take_reconciliation_required(&self) -> bool {
        self.reconciliation_required.swap(false, Ordering::AcqRel)
    }

    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events.load(Ordering::Acquire)
    }
}

impl Drop for ObservationSubscription {
    fn drop(&mut self) {
        let Some(hub) = self.hub.upgrade() else {
            return;
        };
        if let Ok(mut consumers) = hub.consumers.lock() {
            let remove = consumers
                .get(&self.id)
                .is_some_and(|consumer| consumer.generation == self.generation);
            if remove {
                consumers.remove(&self.id);
            }
        };
    }
}

#[derive(Debug)]
pub enum ObservationError {
    InvalidConsumerId(String),
    DuplicateConsumer(ObservationConsumerId),
    TooManyConsumers(usize),
    InvalidQueueCapacity(usize),
    InvalidDebounce,
    TooManyFilterPrefixes(usize),
    InvalidFilterPrefix,
    TooManyEventPaths(usize),
    Fingerprint(String),
    Poisoned,
}

impl Display for ObservationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConsumerId(id) => write!(formatter, "invalid observation consumer `{id}`"),
            Self::DuplicateConsumer(id) => write!(formatter, "observation consumer `{id}` exists"),
            Self::TooManyConsumers(count) => {
                write!(
                    formatter,
                    "observation consumer count {count} exceeds {MAX_CONSUMERS}"
                )
            }
            Self::InvalidQueueCapacity(capacity) => write!(
                formatter,
                "observation queue capacity {capacity} must be between 1 and {MAX_QUEUE_CAPACITY}"
            ),
            Self::InvalidDebounce => formatter.write_str(
                "observation maximum dirty age must be at least its non-zero quiet period",
            ),
            Self::TooManyFilterPrefixes(count) => write!(
                formatter,
                "observation filter prefix count {count} exceeds {MAX_FILTER_PREFIXES}"
            ),
            Self::InvalidFilterPrefix => formatter.write_str("invalid observation filter prefix"),
            Self::TooManyEventPaths(count) => write!(
                formatter,
                "observation event path count {count} exceeds {MAX_EVENT_PATHS}"
            ),
            Self::Fingerprint(detail) => {
                write!(formatter, "cannot fingerprint scan event: {detail}")
            }
            Self::Poisoned => formatter.write_str("observation hub lock is poisoned"),
        }
    }
}

impl Error for ObservationError {}

fn validate_observation_event(event: &ObservationEvent) -> Result<(), ObservationError> {
    match event {
        ObservationEvent::FilesystemHint(event) => validate_event_bounds(&event.paths),
        ObservationEvent::PostScan(event) => validate_event_bounds(&event.changed_paths),
    }
}

fn validate_event_bounds(paths: &BTreeSet<String>) -> Result<(), ObservationError> {
    if paths.len() > MAX_EVENT_PATHS {
        return Err(ObservationError::TooManyEventPaths(paths.len()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumers_can_wait_for_the_observer_to_watch() {
        let hub = VaultObservationHub::default();
        assert!(!hub.wait_until_watching(Duration::from_millis(50), || false));
        let started = Instant::now();
        assert!(!hub.wait_until_watching(Duration::from_secs(60), || true));
        assert!(started.elapsed() < vulcan_test_support::patient(Duration::from_secs(10)));
        let observer = {
            let hub = hub.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                hub.mark_watching();
            })
        };
        assert!(hub.wait_until_watching(
            vulcan_test_support::patient(Duration::from_secs(30)),
            || false
        ));
        observer.join().unwrap();
        assert!(hub.wait_until_watching(Duration::ZERO, || false));
    }

    fn policy(kind: ObservationConsumerKind, capacity: usize) -> ObservationConsumerPolicy {
        ObservationConsumerPolicy {
            kind,
            queue_capacity: capacity,
            quiet_period_ms: 100,
            maximum_dirty_ms: 1_000,
            filter: ObservationFilter::default(),
        }
    }

    fn hint(sequence: u64, path: &str) -> ObservationEvent {
        ObservationEvent::FilesystemHint(FilesystemHint {
            sequence,
            event_count: 1,
            untagged_events: 1,
            paths: BTreeSet::from([path.to_string()]),
            self_generated_transactions: BTreeSet::new(),
            safety_rescan: false,
            watcher_errors: vec![],
            barriers: BTreeSet::new(),
        })
    }

    #[test]
    fn two_consumers_share_events_with_independent_filters() {
        let hub = VaultObservationHub::default();
        let index = hub
            .subscribe(
                ObservationConsumerId::parse("index").unwrap(),
                policy(ObservationConsumerKind::Index, 4),
            )
            .unwrap();
        let mut preview_policy = policy(ObservationConsumerKind::Preview, 4);
        preview_policy.filter.include_prefixes = BTreeSet::from(["Public/".to_string()]);
        let preview = hub
            .subscribe(
                ObservationConsumerId::parse("preview").unwrap(),
                preview_policy,
            )
            .unwrap();
        assert!(index.take_reconciliation_required());
        assert!(preview.take_reconciliation_required());

        let report = hub.publish(&hint(1, "Private/Note.md")).unwrap();
        assert_eq!(
            report.delivered,
            [ObservationConsumerId::parse("index").unwrap()]
        );
        assert!(index.try_recv().is_ok());
        assert!(matches!(preview.try_recv(), Err(mpsc::TryRecvError::Empty)));
    }

    #[test]
    fn a_slow_consumer_overflow_does_not_block_another_consumer() {
        let hub = VaultObservationHub::default();
        let slow = hub
            .subscribe(
                ObservationConsumerId::parse("slow").unwrap(),
                policy(ObservationConsumerKind::Preview, 1),
            )
            .unwrap();
        let fast = hub
            .subscribe(
                ObservationConsumerId::parse("fast").unwrap(),
                policy(ObservationConsumerKind::Sync, 4),
            )
            .unwrap();
        assert!(slow.take_reconciliation_required());
        assert!(fast.take_reconciliation_required());
        hub.publish(&hint(1, "One.md")).unwrap();
        assert!(fast.try_recv().is_ok());
        let report = hub.publish(&hint(2, "Two.md")).unwrap();

        assert!(report
            .reconciliation_required
            .contains(&ObservationConsumerId::parse("slow").unwrap()));
        assert!(report
            .delivered
            .contains(&ObservationConsumerId::parse("fast").unwrap()));
        assert!(slow.take_reconciliation_required());
        assert_eq!(slow.dropped_events(), 1);
        assert!(fast.try_recv().is_ok());
    }

    #[test]
    fn dropping_one_consumer_keeps_the_shared_observation_live() {
        let hub = VaultObservationHub::default();
        let first = hub
            .subscribe(
                ObservationConsumerId::parse("first").unwrap(),
                policy(ObservationConsumerKind::Index, 2),
            )
            .unwrap();
        let second = hub
            .subscribe(
                ObservationConsumerId::parse("second").unwrap(),
                policy(ObservationConsumerKind::Preview, 2),
            )
            .unwrap();
        drop(first);

        let report = hub.publish(&hint(1, "Note.md")).unwrap();
        assert_eq!(
            report.delivered,
            [ObservationConsumerId::parse("second").unwrap()]
        );
        assert!(second.try_recv().is_ok());
    }

    #[test]
    fn post_scan_fingerprints_are_stable_and_distinct_from_raw_hints() {
        let paths = BTreeSet::from(["A.md".to_string(), "B.md".to_string()]);
        let first = PostScanEvent::new(7, paths.clone(), vec![]).unwrap();
        let second = PostScanEvent::new(7, paths, vec![]).unwrap();
        assert_eq!(first.fingerprint, second.fingerprint);
        assert_ne!(
            first.fingerprint,
            PostScanEvent::new(8, BTreeSet::new(), vec![])
                .unwrap()
                .fingerprint
        );
        assert_eq!(first.fingerprint.len(), 64);
    }

    fn subscribed(hub: &VaultObservationHub) -> ObservationSubscription {
        hub.subscribe(
            ObservationConsumerId::parse("parked").expect("id"),
            policy(ObservationConsumerKind::Sync, 4),
        )
        .expect("subscribe")
    }

    #[test]
    fn a_parked_consumer_wakes_on_delivery_stop_and_hub_drop() {
        use crate::shutdown::ShutdownSignal;
        use std::thread;

        // A delivery wakes a consumer that waits without a timeout.
        let hub = VaultObservationHub::default();
        let subscription = subscribed(&hub);
        let consumer = thread::spawn(move || subscription.recv_until(None, || false));
        thread::sleep(Duration::from_millis(50));
        hub.publish(&hint(1, "a.md")).expect("publish");
        assert_eq!(consumer.join().expect("join"), Ok(hint(1, "a.md")));

        // A stop signal wakes it with `Timeout`.
        let hub = VaultObservationHub::default();
        let subscription = subscribed(&hub);
        let stop = Arc::new(ShutdownSignal::default());
        let thread_stop = Arc::clone(&stop);
        let consumer = thread::spawn(move || {
            thread_stop.register_current_thread();
            subscription.recv_until(None, || thread_stop.is_cancelled())
        });
        thread::sleep(Duration::from_millis(50));
        stop.cancel();
        assert_eq!(
            consumer.join().expect("join"),
            Err(mpsc::RecvTimeoutError::Timeout)
        );

        // The hub going away wakes it with `Disconnected`.
        let hub = VaultObservationHub::default();
        let subscription = subscribed(&hub);
        let consumer = thread::spawn(move || subscription.recv_until(None, || false));
        thread::sleep(Duration::from_millis(50));
        drop(hub);
        assert_eq!(
            consumer.join().expect("join"),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );

        // A timeout still bounds the wait, and queued events come first.
        let hub = VaultObservationHub::default();
        let subscription = subscribed(&hub);
        let started = Instant::now();
        assert_eq!(
            subscription.recv_until(Some(Duration::from_millis(30)), || false),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        assert!(started.elapsed() >= Duration::from_millis(30));
        hub.publish(&hint(2, "b.md")).expect("publish");
        assert_eq!(
            subscription.recv_until(Some(Duration::ZERO), || true),
            Ok(hint(2, "b.md"))
        );
    }
}
