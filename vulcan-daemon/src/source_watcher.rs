//! The daemon's calendar and contact source watcher
//! (`docs/specs/calendars-and-contacts.md`, "Live refresh").
//!
//! One schedule per enabled source route of every hosted vault. A source is
//! refreshed when its adaptive poll is due or when something triggered it (a
//! signed webhook). Triggers within [`MIN_GAP`] of each other share one
//! refresh, and one source is never refreshed twice at once. Refreshes go
//! through [`vulcan_app::pim::refresh_route`], so they share the route's run
//! lock with `vulcan integration run` and `vulcan calendar refresh`, and a
//! device that is not the route's owner refreshes its own replica silently:
//! only side effects are owner-only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use vulcan_app::pim::{reference_routes, route_poll_bounds_seconds, RefreshReport};
use vulcan_app::AppError;
use vulcan_core::{load_vault_config, VaultConfig, VaultPaths};

use crate::adaptive_poll::{PollBounds, SourcePolling};
use crate::registry::{WikiRegistration, WikiRegistry};
use crate::shutdown::ShutdownSignal;
use crate::watcher_health::WatcherHealthRegistry;

/// Triggers closer together than this share one refresh.
const MIN_GAP: Duration = Duration::from_secs(2);
/// How often the watcher looks at its schedules and triggers.
const TICK: Duration = Duration::from_millis(250);
/// How often the registered vaults' configuration is read again.
const RECONCILE_EVERY: Duration = Duration::from_secs(5);

/// Refreshes one source of a vault.
pub type Refresher =
    Arc<dyn Fn(&VaultPaths, &VaultConfig, &str) -> Result<RefreshReport, AppError> + Send + Sync>;

/// The refresher the daemon uses: the route run `calendar refresh` does, with
/// credentials from the daemon's environment.
#[must_use]
pub fn route_refresher() -> Refresher {
    Arc::new(|paths, config, name| {
        vulcan_app::pim::refresh_route(paths, config, name, &|variable| {
            std::env::var(variable).ok()
        })
    })
}

/// The key of one source of one vault.
#[must_use]
pub fn source_key(vault_id: &str, source: &str) -> String {
    format!("{vault_id}/{source}")
}

/// Requests for an immediate refresh, from webhooks (and later push
/// connections). Shared between the HTTP server and the watcher.
#[derive(Debug, Default)]
pub struct SourceTriggers {
    requested: Mutex<BTreeSet<String>>,
    /// Sources a healthy push connection currently covers.
    pushed: Mutex<BTreeSet<String>>,
}

impl SourceTriggers {
    /// Asks the watcher to refresh `source` of `vault_id` soon.
    pub fn request(&self, vault_id: &str, source: &str) {
        self.requested
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(source_key(vault_id, source));
    }

    /// Records whether a push connection covers `source` of `vault_id`.
    pub fn set_pushed(&self, vault_id: &str, source: &str, connected: bool) {
        let mut pushed = self.pushed.lock().unwrap_or_else(PoisonError::into_inner);
        let key = source_key(vault_id, source);
        if connected {
            pushed.insert(key);
        } else {
            pushed.remove(&key);
        }
    }

    #[cfg(all(test, feature = "web"))]
    pub(crate) fn pushed_count(&self) -> usize {
        self.pushed().len()
    }

    /// The requests so far, without taking them.
    #[cfg(all(test, feature = "web"))]
    pub(crate) fn peek(&self) -> BTreeSet<String> {
        self.requested
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn pushed(&self) -> BTreeSet<String> {
        self.pushed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn drain(&self) -> BTreeSet<String> {
        std::mem::take(
            &mut *self
                .requested
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }
}

/// One configured source of a hosted vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DesiredSource {
    pub vault_id: String,
    pub path: PathBuf,
    pub name: String,
    pub bounds: PollBounds,
}

impl DesiredSource {
    fn key(&self) -> String {
        source_key(&self.vault_id, &self.name)
    }
}

/// The enabled sources of `vaults`.
pub(crate) fn desired_sources(vaults: &[WikiRegistration]) -> Vec<DesiredSource> {
    let mut desired = Vec::new();
    for vault in vaults {
        let config = load_vault_config(&VaultPaths::new(&vault.path)).config;
        for (name, route) in reference_routes(&config) {
            if !route.enabled {
                continue;
            }
            desired.push(DesiredSource {
                vault_id: vault.id.as_str().to_string(),
                path: vault.path.clone(),
                name: name.clone(),
                bounds: PollBounds::from_seconds(route_poll_bounds_seconds(route)),
            });
        }
    }
    desired
}

struct Completed {
    key: String,
    result: Result<RefreshReport, String>,
}

/// The watcher's state; [`run_source_watcher`] drives it from a loop.
pub(crate) struct SourceWatcher {
    refresher: Refresher,
    health: WatcherHealthRegistry,
    polling: SourcePolling,
    sources: BTreeMap<String, DesiredSource>,
    in_flight: BTreeSet<String>,
    wanted: BTreeSet<String>,
    last_start: BTreeMap<String, Instant>,
    completed: Receiver<Completed>,
    reporter: Sender<Completed>,
}

impl SourceWatcher {
    pub(crate) fn new(refresher: Refresher, health: WatcherHealthRegistry) -> Self {
        let (reporter, completed) = channel();
        Self {
            refresher,
            health,
            polling: SourcePolling::default(),
            sources: BTreeMap::new(),
            in_flight: BTreeSet::new(),
            wanted: BTreeSet::new(),
            last_start: BTreeMap::new(),
            completed,
            reporter,
        }
    }

    /// Brings the schedules in line with the configured sources.
    pub(crate) fn reconcile(&mut self, desired: Vec<DesiredSource>, now: Instant) {
        self.polling.reconcile(
            desired.iter().map(|source| (source.key(), source.bounds)),
            now,
        );
        let current: BTreeSet<String> = desired.iter().map(DesiredSource::key).collect();
        for (key, gone) in &self.sources {
            if !current.contains(key) {
                self.health.stopped(&gone.vault_id, &component(&gone.name));
            }
        }
        self.sources = desired
            .into_iter()
            .map(|source| (source.key(), source))
            .collect();
        self.wanted.retain(|key| current.contains(key));
        self.last_start.retain(|key, _| current.contains(key));
    }

    /// Tells the schedules which sources a push connection covers: those poll
    /// only as a safety net, the others at their adaptive interval.
    pub(crate) fn apply_pushed(&mut self, pushed: &BTreeSet<String>, now: Instant) {
        for key in self.sources.keys() {
            self.polling.set_pushed(key, pushed.contains(key), now);
        }
    }

    /// Notes that these sources should be refreshed as soon as allowed.
    pub(crate) fn trigger(&mut self, keys: BTreeSet<String>) {
        self.wanted.extend(
            keys.into_iter()
                .filter(|key| self.sources.contains_key(key)),
        );
    }

    /// Processes finished refreshes, then starts the ones that are due or
    /// wanted. Returns the keys started.
    pub(crate) fn step(&mut self, now: Instant) -> Vec<String> {
        while let Ok(done) = self.completed.try_recv() {
            self.finish(done, now);
        }
        self.wanted.extend(self.polling.take_due(now));
        let ready: Vec<String> = self
            .wanted
            .iter()
            .filter(|key| {
                !self.in_flight.contains(*key)
                    && self
                        .last_start
                        .get(*key)
                        .is_none_or(|started| now.duration_since(*started) >= MIN_GAP)
            })
            .cloned()
            .collect();
        for key in &ready {
            self.wanted.remove(key);
            self.start(key, now);
        }
        ready
    }

    /// When the next poll is due, if any.
    #[cfg(test)]
    pub(crate) fn next_due(&self) -> Option<Instant> {
        self.polling.next_due()
    }

    /// Whether `key` has a refresh running.
    #[cfg(test)]
    pub(crate) fn is_running(&self, key: &str) -> bool {
        self.in_flight.contains(key)
    }

    fn start(&mut self, key: &str, now: Instant) {
        let Some(source) = self.sources.get(key).cloned() else {
            return;
        };
        self.in_flight.insert(key.to_string());
        self.last_start.insert(key.to_string(), now);
        let refresher = Arc::clone(&self.refresher);
        let reporter = self.reporter.clone();
        let thread_key = key.to_string();
        let spawned = std::thread::Builder::new()
            .name(format!("vulcan-source-{}", source.name))
            .spawn(move || {
                let paths = VaultPaths::new(&source.path);
                let config = load_vault_config(&paths).config;
                let result =
                    refresher(&paths, &config, &source.name).map_err(|error| error.to_string());
                let _ = reporter.send(Completed {
                    key: thread_key,
                    result,
                });
            });
        if let Err(error) = spawned {
            self.in_flight.remove(key);
            self.finish(
                Completed {
                    key: key.to_string(),
                    result: Err(format!("cannot start a refresh: {error}")),
                },
                now,
            );
        }
    }

    fn finish(&mut self, done: Completed, now: Instant) {
        self.in_flight.remove(&done.key);
        let Some(source) = self.sources.get(&done.key) else {
            return;
        };
        let name = component(&source.name);
        match done.result {
            Ok(report) => {
                if !report.delta.is_empty() {
                    self.polling.mark_active(&done.key, now);
                }
                for problem in fan_out_problems(&report) {
                    eprintln!(
                        "level=warning event=source_change_fan_out vault={} source={}; {problem}",
                        source.vault_id, source.name
                    );
                }
                self.health.observe(&source.vault_id, &name, Some(true));
            }
            // Another process (a CLI refresh) holds the route's run lock and
            // is doing the same work.
            Err(error) if error.contains("is already running") => {}
            Err(error) => {
                self.health.exited(&source.vault_id, &name, &error);
            }
        }
    }
}

/// What a change's fan-out could not do: diagnostics and hooks that failed
/// or were skipped. The refresh itself succeeded.
fn fan_out_problems(report: &RefreshReport) -> Vec<String> {
    let Some(fan_out) = &report.fan_out else {
        return Vec::new();
    };
    fan_out
        .diagnostics
        .iter()
        .cloned()
        .chain(fan_out.hooks.iter().filter_map(|hook| {
            hook.message
                .as_ref()
                .map(|message| format!("plugin `{}`: {message}", hook.plugin))
        }))
        .collect()
}

fn component(source: &str) -> String {
    format!("source:{source}")
}

/// Watches every source of every hosted vault until `stop`.
pub fn run_source_watcher(
    registry: &WikiRegistry,
    triggers: &SourceTriggers,
    health: &WatcherHealthRegistry,
    refresher: Refresher,
    stop: &ShutdownSignal,
) -> Result<(), String> {
    let mut watcher = SourceWatcher::new(refresher, health.clone());
    let mut next_reconcile = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next_reconcile {
            if let Ok(config) = registry.poll() {
                watcher.reconcile(desired_sources(&config.vaults), now);
            }
            next_reconcile = now + RECONCILE_EVERY;
        }
        watcher.apply_pushed(&triggers.pushed(), now);
        watcher.trigger(triggers.drain());
        watcher.step(now);
        if stop.wait_timeout(TICK) {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use vulcan_app::pim::{ItemKey, SourceDelta};
    use vulcan_core::config::IntegrationConnectorConfig;

    use super::*;

    fn report(changed: bool) -> RefreshReport {
        RefreshReport {
            source: "team".into(),
            connector: IntegrationConnectorConfig::Caldav,
            outcome: vulcan_app::pim::RefreshOutcome::NotModified,
            resources: 0,
            events: 0,
            contacts: 0,
            bytes: 0,
            refreshed_unix_seconds: 0,
            generation: 0,
            delta: SourceDelta {
                added: if changed {
                    vec![ItemKey {
                        uid: "a".into(),
                        recurrence_id: None,
                    }]
                } else {
                    Vec::new()
                },
                ..SourceDelta::default()
            },
            fan_out: None,
            task_inbox: None,
        }
    }

    #[test]
    fn fan_out_problems_name_diagnostics_and_hooks_that_did_not_run() {
        use vulcan_app::plugins::{PluginHookOutcome, PluginHookStatus};
        let mut changed = report(true);
        assert!(fan_out_problems(&changed).is_empty());
        changed.fan_out = Some(vulcan_app::pim::SourceFanOut {
            hub_recorded: false,
            hooks: vec![
                PluginHookOutcome {
                    plugin: "ok".into(),
                    status: PluginHookStatus::Ran,
                    message: None,
                },
                PluginHookOutcome {
                    plugin: "blind".into(),
                    status: PluginHookStatus::Skipped,
                    message: Some("may not read source `team`".into()),
                },
            ],
            diagnostics: vec!["the hub did not record the change: closed".into()],
        });
        assert_eq!(
            fan_out_problems(&changed),
            [
                "the hub did not record the change: closed",
                "plugin `blind`: may not read source `team`"
            ]
        );
    }

    fn source(name: &str) -> DesiredSource {
        DesiredSource {
            vault_id: "v".into(),
            path: PathBuf::from("/nonexistent-vault"),
            name: name.into(),
            bounds: PollBounds {
                min: Duration::from_secs(30),
                max: Duration::from_secs(120),
            },
        }
    }

    fn watcher(
        outcome: impl Fn() -> Result<RefreshReport, AppError> + Send + Sync + 'static,
    ) -> (SourceWatcher, Arc<AtomicUsize>, WatcherHealthRegistry) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let health = WatcherHealthRegistry::default();
        let refresher: Refresher = Arc::new(move |_, _, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            outcome()
        });
        (SourceWatcher::new(refresher, health.clone()), calls, health)
    }

    /// Steps until nothing runs, so the test sees the refresh's effects.
    fn settle(watcher: &mut SourceWatcher, key: &str, now: Instant) {
        let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(10));
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            watcher.step(now);
            if !watcher.is_running(key) {
                return;
            }
        }
        panic!("refresh did not finish");
    }

    #[test]
    fn a_due_poll_refreshes_once_and_never_overlaps() {
        let (mut watcher, calls, _health) = watcher(|| Ok(report(false)));
        let start = Instant::now();
        watcher.reconcile(vec![source("team")], start);
        assert!(watcher.step(start).is_empty());

        let due = watcher.next_due().expect("scheduled");
        assert_eq!(watcher.step(due), ["v/team"]);
        // A second tick while it runs starts nothing, even with a trigger.
        watcher.trigger(BTreeSet::from(["v/team".to_string()]));
        watcher.step(due);
        settle(&mut watcher, "v/team", due);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "{}",
            calls.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn triggers_within_the_gap_share_one_refresh_and_later_ones_follow() {
        let (mut watcher, calls, _health) = watcher(|| Ok(report(false)));
        let start = Instant::now();
        watcher.reconcile(vec![source("team")], start);
        let key = BTreeSet::from(["v/team".to_string()]);

        watcher.trigger(key.clone());
        assert_eq!(watcher.step(start), ["v/team"]);
        settle(&mut watcher, "v/team", start);

        // A burst right after the first refresh waits out the gap, then runs once.
        watcher.trigger(key.clone());
        watcher.trigger(key.clone());
        assert!(watcher.step(start + Duration::from_millis(500)).is_empty());
        assert_eq!(watcher.step(start + MIN_GAP), ["v/team"]);
        settle(&mut watcher, "v/team", start + MIN_GAP);
        assert!(watcher.step(start + MIN_GAP * 2).is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_push_connection_slows_polling_to_the_maximum_until_it_drops() {
        let (mut watcher, _calls, _health) = watcher(|| Ok(report(false)));
        let start = Instant::now();
        watcher.reconcile(vec![source("team")], start);
        let keys = BTreeSet::from(["v/team".to_string()]);

        watcher.apply_pushed(&keys, start);
        // Covered by push: the next safety-net poll is a full maximum away.
        assert_eq!(watcher.next_due(), Some(start + Duration::from_secs(120)));
        assert!(watcher.step(start + Duration::from_secs(60)).is_empty());

        // Push drops: polling returns to the minimum interval at once.
        let lost = start + Duration::from_secs(60);
        watcher.apply_pushed(&BTreeSet::new(), lost);
        assert_eq!(watcher.next_due(), Some(lost + Duration::from_secs(30)));
        assert_eq!(watcher.step(lost + Duration::from_secs(30)), ["v/team"]);
    }

    #[test]
    fn triggers_for_unknown_sources_are_ignored() {
        let (mut watcher, calls, _health) = watcher(|| Ok(report(false)));
        let start = Instant::now();
        watcher.reconcile(vec![source("team")], start);
        watcher.trigger(BTreeSet::from(["v/other".to_string()]));
        assert!(watcher.step(start).is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_refresh_that_found_changes_resets_the_poll_interval() {
        let (mut watcher, _calls, _health) = watcher(|| Ok(report(true)));
        let start = Instant::now();
        watcher.reconcile(vec![source("team")], start);
        // Two quiet polls would have backed off to 120 s; a change resets it.
        let first = watcher.next_due().expect("scheduled");
        watcher.step(first);
        settle(&mut watcher, "v/team", first);
        watcher.step(first);
        assert!(
            watcher
                .next_due()
                .is_some_and(|due| due <= first + Duration::from_secs(30)),
            "activity brings the next poll within the minimum interval"
        );
    }

    #[test]
    fn failures_are_recorded_as_health_and_a_busy_route_lock_is_not_a_failure() {
        let (mut watcher, _calls, health) =
            watcher(|| Err(AppError::operation("the server answered 500")));
        let start = Instant::now();
        watcher.reconcile(vec![source("team")], start);
        watcher.trigger(BTreeSet::from(["v/team".to_string()]));
        watcher.step(start);
        settle(&mut watcher, "v/team", start);
        watcher.step(start);
        let components = health.get("v").expect("vault health").components;
        let team = &components["source:team"];
        assert!(!team.running);
        assert_eq!(team.last_error.as_deref(), Some("the server answered 500"));

        let (mut busy, _calls, health) = watcher_busy();
        busy.reconcile(vec![source("team")], start);
        busy.trigger(BTreeSet::from(["v/team".to_string()]));
        busy.step(start);
        settle(&mut busy, "v/team", start);
        busy.step(start);
        assert!(health.get("v").is_none());
    }

    fn watcher_busy() -> (SourceWatcher, Arc<AtomicUsize>, WatcherHealthRegistry) {
        watcher(|| {
            Err(AppError::operation(
                "integration route `team` is already running",
            ))
        })
    }

    #[test]
    fn removed_sources_stop_being_watched() {
        let (mut watcher, calls, health) = watcher(|| Ok(report(false)));
        let start = Instant::now();
        watcher.reconcile(vec![source("team")], start);
        watcher.trigger(BTreeSet::from(["v/team".to_string()]));
        watcher.step(start);
        settle(&mut watcher, "v/team", start);
        watcher.step(start);
        assert!(health
            .get("v")
            .is_some_and(|vault| vault.components.contains_key("source:team")));

        watcher.reconcile(Vec::new(), start);
        assert!(watcher.next_due().is_none());
        assert!(health
            .get("v")
            .is_none_or(|vault| !vault.components.contains_key("source:team")));
        watcher.trigger(BTreeSet::from(["v/team".to_string()]));
        assert!(watcher.step(start + MIN_GAP).is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
